use super::*;
use ba_alembic::{Archive, Object, Schema};
use std::path::Path;

const IO: &str = "cachefile.reload";
const OPEN: &str = "cachefile.open";
const ADD_LAYER: &str = "cachefile.layer_add";

fn cache(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("edit_cachefile").or_else(|| t.member("cachefile")).or(t.id)
        .filter(|&h| e.kind(h).is_ok_and(|k| k == Kind::CacheFile))
}

fn select(r: &mut Run<'_>, operator: &'static str, title: &'static str, path: &str, properties: &Map<String, Value>) {
    if r.engine.screen_editor_attached() {
        let filepath = if path.is_empty() { r.engine.file_path() } else { path.to_owned() };
        r.engine.push_file_editor_request(ba_core::dom::FileEditorRequest {
            kind: "FILE_SELECTOR", operator, title, mode: "open", filepath, properties: properties.clone(),
        });
    }
}

pub(super) fn open(r: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let path = text(a, "filepath", "")?;
    if t.invoked() {
        if let (Some(owner), Some(property)) = (t.member("button_pointer"), t.member_value("button_prop").and_then(Value::as_str))
            && r.engine.operator_path_is_pointer(owner, property)
        {
            r.engine.file_dialog_path_target(OPEN, owner, property);
        }
        select(r, OPEN, "Open Cache File", path, a);
        return Ok("RUNNING_MODAL");
    }
    let target = r.engine.take_file_dialog_path_target(OPEN);
    let Some(name) = path.rsplit(['/', '\\']).next().filter(|name| !name.is_empty()) else { return Ok("CANCELLED"); };
    let cache = r.engine.create(Kind::CacheFile, name)?;
    r.engine.set_json(cache, "filepath", Value::String(path.to_owned()))?;
    if let Some((owner, property)) = target {
        r.engine.operator_path_set_pointer(owner, &property, cache)?;
    }
    Ok("FINISHED")
}

pub(super) fn layer_add(r: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let path = text(a, "filepath", "")?;
    if t.invoked() {
        let Some(cache) = cache(r.engine, t) else { return Ok("CANCELLED"); };
        r.engine.file_dialog_path_target(ADD_LAYER, cache, "");
        select(r, ADD_LAYER, "Add Layer", path, a);
        return Ok("RUNNING_MODAL");
    }
    let Some((cache, _)) = r.engine.take_file_dialog_path_target(ADD_LAYER) else { return Ok("CANCELLED"); };
    if path.is_empty() || r.engine.kind(cache).ok() != Some(Kind::CacheFile) { return Ok("CANCELLED"); }
    let absolute = expanded(r.engine, path)?;
    let resolved = r.jail.resolve("cachefile.layer_add", &absolute, false).map_err(ShimError::invalid)?;
    let path = r.engine.object_relative_file_path(&resolved.to_string_lossy(), flag(a, "relative_path", true)?);
    if !r.engine.object_cache_layer_add(cache, &path)? { return Ok("CANCELLED"); }
    refresh(r, t, cache, w)?;
    Ok("FINISHED")
}

pub(super) fn layer_remove(r: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let Some(cache) = cache(r.engine, t) else { return Ok("CANCELLED"); };
    r.engine.object_cache_layer_remove(cache)?;
    refresh(r, t, cache, w)?;
    Ok("FINISHED")
}

pub(super) fn layer_move(r: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let Some(cache) = cache(r.engine, t) else { return Ok("CANCELLED"); };
    let direction = if choice(a, "direction", "UP", &["UP", "DOWN"])? == "UP" { -1 } else { 1 };
    match r.engine.object_cache_layer_move(cache, direction)? {
        None => return Ok("CANCELLED"),
        Some(true) => refresh(r, t, cache, w)?,
        Some(false) => (),
    }
    Ok("FINISHED")
}

/// `CacheFile.object_paths`: Blender reads them from the file when it loads the data-block.
pub(in crate::native_script_ops) fn file_object_paths(r: &Run<'_>, cache: Handle, read: &dyn Fn(&str) -> Rna<Option<Vec<u8>>>) -> Rna<Vec<String>> {
    let scene = r.engine.active_scene()?;
    Ok(collect_paths(r, scene, cache, read, &mut Vec::new())?.unwrap_or_default())
}

pub(super) fn reload(r: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let Some(cache) = cache(r.engine, t) else { return Ok("CANCELLED"); };
    refresh(r, t, cache, w)?;
    r.engine.depsgraph_update()?;
    Ok("FINISHED")
}

fn expanded(e: &NativeEngine, path: &str) -> Rna<String> {
    crate::expand_path(path, &e.file_path()).map_err(|err| ShimError::invalid(err.message))
}

fn read(r: &Run<'_>, path: &str) -> Rna<Option<Vec<u8>>> {
    if r.policy.root.is_some() {
        if !r.jail.exists(path).map_err(|e| ShimError::invalid(e.message))? { return Ok(None); }
        return r.jail.read_bytes("read_bytes", path, 0, None, u64::MAX, u64::MAX)
            .map(Some).map_err(|e| ShimError::invalid(e.message));
    }
    // Refreshing an existing archive uses the same caller-media access as CacheFile.object_paths.
    use super::super::super::rna::{apidata::read_bounded, resolve_caller_media_path};
    if !r.policy.confined() && !Path::new(path).is_file() { return Ok(None); }
    let file = resolve_caller_media_path(r, path, "CacheFile.object_paths")?;
    read_bounded(&file).map(Some)
}

fn append_object_paths<'a>(archive: &Archive<'a>, object: Object<'a>, path: &mut String, out: &mut Vec<String>, depth: usize) -> ba_alembic::Result<bool> {
    if depth > 128 { return Err(ba_alembic::Error::Invalid("object hierarchy too deep")); }
    let start = path.len();
    if !object.name.is_empty() {
        path.push('/');
        path.push_str(object.name);
    }
    let mut child_claims = false;
    for child in archive.children(object)? {
        child_claims |= append_object_paths(archive, child, path, out, depth + 1)?;
    }
    let schema = archive.schema(object)?;
    let claims_parent = matches!(schema, Some(Schema::PolyMesh | Schema::SubD | Schema::Camera | Schema::Points | Schema::Curves));
    if !object.name.is_empty() && (claims_parent || schema == Some(Schema::Xform)
        && (!child_claims || archive.properties(object)?.iter().any(|p| p.name == "locator")))
    {
        out.push(path.clone());
    }
    path.truncate(start);
    Ok(claims_parent)
}

fn usd_paths(read: &dyn Fn(&str) -> Rna<Option<Vec<u8>>>, path: &str, bytes: Vec<u8>) -> Result<Vec<String>, String> {
    ba_blend::mesh::usd::with_stage(bytes, Path::new(path), &|p| {
        read(p).map_err(|e| e.to_string())?.ok_or_else(|| format!("Cannot read USD layer '{p}'"))
    }, |stage, _| {
        let mut stack: Vec<String> = Vec::new();
        let mut out = Vec::new();
        stage.traverse(openusd::usd::PrimPredicate::DEFAULT, |prim| {
            let path = prim.to_string();
            while stack.last().is_some_and(|parent| parent != "/" && !path.strip_prefix(parent.as_str()).is_some_and(|suffix| suffix.starts_with('/'))) {
                out.extend(stack.pop());
            }
            stack.push(path);
        }).map_err(|e| e.to_string())?;
        out.extend(stack.into_iter().rev());
        if out.last().is_none_or(|p| p != "/") { out.push("/".into()); }
        Ok(out)
    })
}

/// The object paths in the cache's file at the scene frame, or `None` while a sequence has no
/// file for that frame.
fn collect_paths(r: &Run<'_>, scene: Handle, cache: Handle, read: &dyn Fn(&str) -> Rna<Option<Vec<u8>>>, warnings: &mut Vec<String>) -> Rna<Option<Vec<String>>> {
    let record = r.engine.value(cache)?;
    let raw = record.string("filepath");
    if raw.is_empty() { return Ok(Some(Vec::new())); }
    let sequence = record.int("is_sequence") != 0;
    let path = if sequence {
        let scene = r.engine.value(scene)?;
        let frame = if record.int("override_frame") != 0 { record.float("frame") }
            else { scene.int("r.cfra") as f32 + scene.float("r.subframe") } as i32;
        let extension = Path::new(raw).extension().and_then(|v| v.to_str()).map_or(0, |v| v.len() + 1);
        let stem_end = raw.len() - extension;
        let digits = raw.as_bytes()[..stem_end].iter().rev().take_while(|b| b.is_ascii_digit()).count();
        if digits != 0 {
            expanded(r.engine, &format!("{}{:0width$}{}", &raw[..stem_end - digits], frame, &raw[stem_end..], width = digits))?
        } else { expanded(r.engine, raw)? }
    } else { expanded(r.engine, raw)? };
    let mut paths = Vec::new();
    let extension = Path::new(&path).extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
    if matches!(extension.as_str(), "abc" | "usd" | "usda" | "usdc" | "usdz") {
        let Some(bytes) = read(&path)? else {
            return Ok((!sequence).then_some(paths));
        };
        if extension == "abc" {
            let mut layers = Vec::new();
            for layer in record.list("layers").filter(|l| l.int("flag") & 1 == 0) {
                let path = expanded(r.engine, layer.string("filepath"))?;
                if let Some(bytes) = read(&path)? { layers.push(bytes); }
            }
            let layers = layers.iter().map(Vec::as_slice).collect::<Vec<_>>();
            let composed = Archive::layered(&bytes, &layers).and_then(|archive|
                append_object_paths(&archive, archive.top(), &mut String::new(), &mut paths, 0));
            if let Err(err) = composed {
                paths.clear();
                warnings.push(format!("{IO}: {err}"));
            }
        } else {
            match usd_paths(read, &path, bytes) {
                Ok(found) => paths = found,
                Err(err) => warnings.push(format!("{IO}: {err}")),
            }
        }
    }
    Ok(Some(paths))
}

fn refresh(r: &mut Run<'_>, t: &Targets, cache: Handle, warnings: &mut Vec<String>) -> Rna<()> {
    let scene = t.scene(r.engine)?;
    let found = collect_paths(r, scene, cache, &|path| read(r, path), warnings)?;
    match found {
        Some(paths) => r.engine.object_cache_store_paths(cache, &paths),
        None => Ok(()),
    }
}
