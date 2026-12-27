use super::*;
use super::super::object_author::session_id;
use crate::handlers::assets::{Journal, SessionFiles};
use crate::native_assets_ops::files::{FileHost, Output};
use std::{collections::HashSet, io::Read, path::{Component, Path, PathBuf}};

const MAX_ARCHIVE: usize = 512 << 20;
const MAX_FILES: usize = 100_000;

fn io(err: impl std::fmt::Display) -> ShimError { ShimError::invalid(err.to_string()) }

fn bake_target(e: &NativeEngine, args: &Map<String, Value>) -> Rna<Option<(Handle, Handle, i32)>> {
    let object = if args.get("session_uid").and_then(Value::as_u64).is_some_and(|id| id != 0) {
        session_id(e, args, Kind::Object).ok().flatten()
    } else {
        let name = text(args, "name", "")?;
        e.find(Kind::Object, name).ok()
    };
    let Some(object) = object else { return Ok(None); };
    let Some(modifier) = e.find_modifier(object, text(args, "modifier_name", "")?).ok() else { return Ok(None); };
    let id = args.get("bake_id").map_or(Ok(0), |v| v.as_i64().and_then(|i| i32::try_from(i).ok()).filter(|&i| i >= 0)
        .ok_or_else(|| ShimError::value("expected a nonnegative integer bake ID")))?;
    Ok(Some((object, modifier, id)))
}

fn entries(files: &dyn FileHost, directory: &Path) -> Rna<Vec<(String, PathBuf)>> {
    let root = files.locate(directory).map_err(io)?;
    let listing = match std::fs::read_dir(root) {
        Ok(listing) => listing,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(io(err)),
    };
    let mut out = Vec::new();
    for (i, entry) in listing.enumerate() {
        if i >= MAX_FILES { return Err(ShimError::range("Geometry Nodes cache file count limit")); }
        let entry = entry.map_err(io)?;
        let name = entry.file_name().into_string().map_err(|_| ShimError::invalid("invalid bake cache filename"))?;
        if entry.file_type().map_err(io)?.is_file() {
            out.push((name, entry.path()));
        }
    }
    out.sort_unstable();
    Ok(out)
}

pub(super) fn pack_node(r: &mut Run<'_>, args: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((object, modifier, id)) = bake_target(r.engine, args)? else { return Ok("CANCELLED"); };
    let Some((packed, Some(root), _)) = r.engine.simzone_archive_paths(object, modifier, id)? else { return Ok("CANCELLED"); };
    if packed { return Ok("FINISHED"); }
    let files = SessionFiles::new(Journal::Run(r.commands.files()), Some(&r.jail));
    let mut archive = [Vec::new(), Vec::new()];
    let mut total = 0usize;
    for (index, folder) in ["meta", "blobs"].into_iter().enumerate() {
        for (name, path) in entries(&files, &root.join(folder))? {
            let path = files.source(&path).map_err(io)?;
            let file = std::fs::File::open(path).map_err(io)?;
            let mut bytes = Vec::new();
            file.take((MAX_ARCHIVE - total + 1) as u64).read_to_end(&mut bytes).map_err(io)?;
            total += bytes.len();
            if total > MAX_ARCHIVE { return Err(ShimError::range("Geometry Nodes bake archive size limit")); }
            archive[index].push((name, bytes));
        }
        if index == 0 && archive[index].is_empty() { return Ok("FINISHED"); }
    }
    r.engine.simzone_archive_pack(modifier, id, archive)?;
    Ok("FINISHED")
}

pub(super) fn unpack_node(r: &mut Run<'_>, args: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let Some((object, modifier, id)) = bake_target(r.engine, args)? else { return Ok("CANCELLED"); };
    let Some((true, original, local)) = r.engine.simzone_archive_paths(object, modifier, id)? else { return Ok("CANCELLED"); };
    if local.is_empty() { return Ok("CANCELLED"); }
    let method = choice(args, "method", "USE_LOCAL", &["USE_LOCAL", "WRITE_LOCAL", "USE_ORIGINAL", "WRITE_ORIGINAL"])?;
    let (root, custom) = if let Some(root) = original.filter(|_| method.ends_with("ORIGINAL")) {
        (root, None)
    } else {
        (PathBuf::from(crate::expand_path(&local, &r.engine.file_path()).map_err(io)?), Some(local.as_str()))
    };
    let mut files = SessionFiles::new(Journal::Run(r.commands.files()), Some(&r.jail));
    let use_existing = method.starts_with("USE") && !entries(&files, &root.join("meta"))?.is_empty();
    if !use_existing {
        let archive = r.engine.simzone_archive_read(modifier, id)?;
        let mut outputs = Vec::new();
        let mut stale = Vec::new();
        for (folder, data) in ["meta", "blobs"].into_iter().zip(archive) {
            let directory = root.join(folder);
            let names = data.iter().map(|(name, _)| name.as_str()).collect::<HashSet<_>>();
            stale.extend(entries(&files, &directory)?.into_iter().filter_map(|(name, path)|
                (!names.contains(name.as_str())).then_some(path)));
            for (name, bytes) in data {
                let mut parts = Path::new(&name).components();
                if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
                    return Err(ShimError::invalid("packed bake contains an invalid filename"));
                }
                let destination = files.destination(&directory.join(name)).map_err(io)?;
                outputs.push(Output::bytes(destination, bytes));
            }
        }
        files.publish(outputs).map_err(io)?;
        for path in stale { files.remove_regular_file(&path).map_err(io)?; }
    }
    r.engine.simzone_archive_unpack(modifier, id, custom)?;
    Ok("FINISHED")
}

pub(super) fn probe_poll(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }

fn probes(e: &NativeEngine, args: &Map<String, Value>, t: &Targets) -> Rna<Vec<Handle>> {
    let subset = choice(args, "subset", "ALL", &["ALL", "SELECTED", "ACTIVE"])?;
    let mut seen = HashSet::new();
    let objects = match subset {
        "ACTIVE" => t.active(e).into_iter().collect(),
        "SELECTED" => t.selected(e)?,
        _ => {
            let in_layer = e.value(e.view_layer()?)?.list("object_bases").map(|base| base.ptr("object")).collect::<HashSet<_>>();
            e.items(Kind::Object).into_iter().filter(|h| in_layer.contains(&h.old())).collect()
        },
    };
    Ok(objects.into_iter().filter(|&ob| e.value(ob).is_ok_and(|row| {
        row.int("type") == 13 && row.follow("data").is_some_and(|data| data.int("type") == 2
            && (subset != "SELECTED" || seen.insert(data.old())))
    })).collect())
}

pub(super) fn probe_free(e: &mut NativeEngine, args: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let objects = probes(e, args, t)?;
    e.object_lightprobe_cache_free(&objects)?;
    Ok("FINISHED")
}

pub(super) fn probe_bake(r: &mut Run<'_>, args: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let objects = probes(r.engine, args, t)?;
    let scene = t.scene(r.engine)?;
    let view = t.member("view_layer").unwrap_or(r.engine.view_layer()?);
    let cancel = r.cancel.as_ref();
    let budget = &r.budget;
    r.engine.object_lightprobe_bake(scene, view, &objects, r.max_heap_bytes, || budget.spent() || cancel.is_some_and(|check| check()))?;
    Ok("FINISHED")
}

pub(super) fn camera_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.scene(e).is_ok_and(|scene| e.value(scene).is_ok_and(|s| s.string("r.engine") == "CYCLES"))
        && t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|row| row.int("type") == 11 && row.follow("data").is_some_and(|camera| {
            camera.int("type") == 3 && if camera.int("custom_mode") == 1 { !camera.string("custom_filepath").is_empty() } else { camera.ptr("custom_shader") != 0 }
        })))
}

pub(super) fn camera_update(r: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let object = require_active(r.engine, t)?;
    let camera = r.engine.ptr(object, "data")?.ok_or_else(|| ShimError::missing("camera"))?;
    let row = r.engine.value(camera)?;
    if r.policy.confined() {
        return Err(ShimError::unsupported("OSL worker compilation requires a caller-authorized script"));
    }
    let internal = row.int("custom_mode") == 0;
    let (filename, source, precompiled) = if internal {
        let shader = r.engine.ptr(camera, "custom_shader")?.ok_or_else(|| ShimError::missing("camera shader"))?;
        (r.engine.value(shader)?.id_name().to_owned(), Some(r.engine.text_string(shader)?), false)
    } else {
        let raw = row.string("custom_filepath");
        match Path::new(raw).extension().and_then(|ext| ext.to_str()) {
            Some(ext @ ("osl" | "oso")) => {
                let base = row.follow("id.lib").map(|lib| lib.string("filepath")).filter(|p| !p.is_empty());
                let blend = r.engine.file_path();
                let base = base.map(|path| crate::expand_path(path, &blend)).transpose().map_err(io)?;
                let path = crate::expand_path(raw, base.as_deref().unwrap_or(&blend)).map_err(io)?;
                let source = match r.jail.read(&path) {
                    Ok(source) => source,
                    Err(err) => { warnings.push(format!("Cannot read custom camera shader: {}", err.message)); return Ok("FINISHED"); }
                };
                (path, Some(source), ext == "oso")
            }
            None if !raw.contains(['/', '\\']) => (raw.to_owned(), None, false),
            _ => { warnings.push("External custom camera shader must use .osl or .oso, or be a module name".into()); return Ok("FINISHED"); }
        }
    };
    match r.engine.object_camera_update_osl(camera, &filename, source.as_deref(), precompiled, internal) {
        Ok((report, sidecar)) => {
            if !report.is_empty() { warnings.push(report); }
            if let Some(bytecode) = sidecar {
                let path = Path::new(&filename).with_extension("oso");
                let path = path.to_str().ok_or_else(|| ShimError::value("OSL bytecode path is not UTF-8"))?;
                if let Err(err) = crate::native_script_ops::vm::fs_write(r, "OSL bytecode", path, bytecode.as_bytes()) {
                    warnings.push(format!("Could not write the .oso beside the .osl: {}", err.message));
                }
            }
        }
        Err(err) => warnings.push(format!("Custom Camera shader compilation failed: {err}")),
    }
    Ok("FINISHED")
}
