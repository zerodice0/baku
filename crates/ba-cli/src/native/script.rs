//! A CLI script can reset, save and export at arbitrary points in a draft.
//! Resolve every destination and check project ownership before publishing
//! anything from the staged document.
use super::{document, fallback, write_atomic};
use anyhow::{Context, Result, ensure};
use ba_core::blend_bridge;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashSet,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

fn source<'a>(p: &'a Value, root: Option<&Path>) -> Result<Cow<'a, str>> {
    match (p["code"].as_str(), p["path"].as_str()) {
        (Some(code), None) => Ok(Cow::Borrowed(code)),
        (None, Some(entry)) => {
            let mut path = PathBuf::from(entry);
            if path.extension().is_some_and(|e| e == "ts" || e == "mts") {
                return Err(fallback("TypeScript"));
            }
            if let Some(root) = root
                && path.is_relative()
            {
                path = root.join(path).canonicalize()?;
                ensure!(path.starts_with(root), "source outside root");
            }
            let file = fs::File::open(path)?;
            ensure!(file.metadata()?.is_file(), "expected a regular script file");
            let mut source = String::new();
            file.take((4 << 20) + 1).read_to_string(&mut source)?;
            Ok(Cow::Owned(source))
        }
        _ => anyhow::bail!("expected exactly one of code or path"),
    }
}

thread_local! {
    static EMPTY_OUTPUTS: RefCell<Option<tempfile::TempDir>> = const { RefCell::new(None) };
}

struct Outputs(Option<tempfile::TempDir>);

impl Outputs {
    fn new(dir: &Path) -> Result<Self> {
        let temp = match crate::resident::scratch() {
            Some(scratch) => match EMPTY_OUTPUTS.take() {
                Some(temp) => temp,
                None => tempfile::tempdir_in(scratch)?,
            },
            None => tempfile::tempdir_in(dir)?,
        };
        Ok(Self(Some(temp)))
    }

    fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
}

impl Drop for Outputs {
    fn drop(&mut self) {
        let Some(dir) = self.0.take() else { return };
        if crate::resident::scratch().is_some() {
            // Also catches effects from internal host calls or a failed publication.
            if fs::read_dir(dir.path()).is_ok_and(|mut entries| entries.next().is_none()) {
                EMPTY_OUTPUTS.set(Some(dir));
            } else {
                crate::resident::after_reply(move || drop(dir));
            }
        }
    }
}

pub(super) fn run(dir: &Path, p: &Value) -> Result<Value> {
    let root = p["root"].as_str().map(fs::canonicalize).transpose()?;
    let outputs = Outputs::new(dir)?;
    let mut request = Value::Object(
        p.as_object()
            .context("script options")?
            .iter()
            .filter(|(key, _)| *key != "path")
            .map(|(key, value)| (key.clone(), if key == "code" { Value::Null } else { value.clone() }))
            .collect(),
    );
    let body = ba_native_script::lower_imports(&source(p, root.as_deref())?)?;
    let mut execute = |code: &str| {
        request["code"] = Value::String(format!("{}{code}\n}},ba);", include_str!("script.js")));
        ba_native_script::stage(dir, Some(outputs.path()), "script.run", &request)
    };
    // Psychoscript returns the value of a lone expression. An async
    // function would otherwise discard it. Only a parser rejection (before
    // any host call) can select the statement form; never retry execution.
    let expression = body.trim().trim_end_matches(';');
    let is_return = expression.strip_prefix("return")
        .is_some_and(|tail| tail.as_bytes().first().is_some_and(u8::is_ascii_whitespace));
    let mut staged = if !is_return && !expression.contains(';') && !expression.is_empty() {
        match execute(&format!("return (\n{expression}\n);")) {
            Err(e) if e.to_string().starts_with("ParseError:") => execute(&body)?,
            other => other?,
        }
    } else {
        execute(&body)?
    };
    let mut reply = staged.take_reply();
    let mut effects = reply["result"].take();
    let resets = effects["resets"]
        .as_u64()
        .context("missing script reset count")?;
    let files = effects["outputs"]
        .as_array()
        .context("missing script file effects")?;
    ensure!(files.len() <= 16, "too many script outputs");
    let previous = document::settings(dir)?;
    if resets == 0 && files.is_empty() {
        staged.commit()?;
        reply["result"] = effects["result"].take();
        return Ok(reply);
    }
    let mut settings = if resets == 0 {
        previous.clone()
    } else {
        json!({})
    };
    let mut destinations = HashSet::new();
    let mut pending = vec![];
    let mut latest = None;
    for (i, file) in files.iter().enumerate() {
        let kind = file["kind"].as_str().context("missing output type")?;
        ensure!(matches!(kind, "blend" | "glb"), "invalid script output");
        let raw =
            ba_protocol::platform::expand_home(file["path"].as_str().context("missing path")?);
        let dest = match &root {
            Some(root) => root.join(raw),
            None => std::path::absolute(raw)?,
        };
        ensure!(
            dest.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(kind)),
            "expected .{kind} path"
        );
        let parent = dest
            .parent()
            .context("missing output parent")?
            .canonicalize()?;
        ensure!(
            root.as_ref().is_none_or(|root| parent.starts_with(root)),
            "output escapes script root"
        );
        let dest = parent.join(dest.file_name().context("missing filename")?);
        ensure!(
            destinations.insert(dest.clone())
                && !fs::symlink_metadata(&dest).is_ok_and(|m| m.is_dir() || m.file_type().is_symlink()),
            "duplicate or invalid script destination"
        );
        let overwrite = file["overwrite"] == true;
        ensure!(
            overwrite || !dest.try_exists()?,
            "output exists: {}",
            dest.display()
        );
        let src = outputs.path().join(format!("{i}.{kind}"));
        let mut tmp = tempfile::NamedTempFile::new_in(&parent)?;
        if kind == "blend" {
            if !matches!(ba_edit::lineage::Scene::find(&dest), Ok(None)) {
                return Err(fallback(
                    "script save requires edit project checkout and lineage validation",
                ));
            }
            let mut at_save = if file["resets"] == 0 {
                previous.clone()
            } else {
                json!({})
            };
            at_save["placeholders"] = file["placeholders"].clone();
            let bytes = blend_bridge::studio_bytes(&src, &at_save, true)?;
            tmp.write_all(&bytes)?;
            if file["resets"] == resets {
                latest = Some(src);
                settings["filepath"] = json!(dest);
            }
        } else {
            std::io::copy(&mut fs::File::open(src)?, &mut tmp)?;
        }
        tmp.as_file().sync_all()?;
        pending.push((tmp, dest, overwrite));
    }
    if let Some(saved) = latest {
        let final_scene = document::temp_blend(dir)?;
        staged.save_blend(&final_scene)?;
        settings["clean_revision"] = if ba_core::studio::equivalent(&saved, &final_scene)? {
            reply["revision"].clone()
        } else {
            Value::Null
        };
    } else if resets != 0 && reply["entities"] == 0 {
        settings["clean_revision"] = reply["revision"].clone();
    }
    for (tmp, path, overwrite) in pending {
        if overwrite {
            tmp.persist(path)?;
        } else {
            tmp.persist_noclobber(path)?;
        }
    }
    staged.commit()?;
    if settings != previous {
        write_atomic(&dir.join("settings.json"), &serde_json::to_vec(&settings)?)?;
    }
    reply["result"] = effects["result"].take();
    Ok(reply)
}
