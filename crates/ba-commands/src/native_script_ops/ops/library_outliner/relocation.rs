use super::*;
use std::path::Path;

pub(super) fn reader(run: &Run<'_>) -> impl FnMut(&str) -> Rna<Vec<u8>> + use<> {
    let jail = run.jail.clone();
    let max_array_length = run.max_array_length;
    let max_heap_bytes = run.max_heap_bytes;
    move |path| jail.read_bytes("read_bytes", path, 0, None, max_array_length, max_heap_bytes)
        .map_err(|e| ShimError::value(e.message))
}

pub(super) fn poll_id(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.member("edit_object").is_none() && !t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.int("mode") & 1 != 0))
}

fn file(k: &Map<String, Value>) -> Rna<String> {
    let path = operator_string(k, "filepath", "")?;
    if !path.is_empty() { return Ok(path.to_owned()); }
    let directory = operator_string(k, "directory", "")?;
    let filename = operator_string(k, "filename", "")?;
    Ok(Path::new(directory).join(filename).to_string_lossy().into_owned())
}

pub(super) fn wm_library(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let name = operator_string(k, "library", "")?;
    let library = if name.is_empty() { run.engine.outliner_pending_relocation(true) } else { run.engine.find(Kind::Library, name).ok() }
        .ok_or_else(|| ShimError::value(format!("No library '{name}' found")))?;
    let path = file(k)?;
    if t.invoked() && path.is_empty() && k.get("files").is_none() {
        run.engine.outliner_request_relocate(library, true);
        return Ok("RUNNING_MODAL");
    }
    let dir = operator_string(k, "directory", "")?;
    let mut paths = Vec::new();
    if let Some(files) = k.get("files") {
        for file in files.as_array().ok_or_else(|| ShimError::value("'files' expects file elements"))? {
            let name = file.get("name").and_then(Value::as_str).ok_or_else(|| ShimError::value("file element needs a name"))?;
            if name.to_ascii_lowercase().ends_with(".blend") {
                paths.push(Path::new(dir).join(name).to_string_lossy().into_owned());
            }
        }
    }
    if paths.is_empty() {
        if path.is_empty() { return Err(ShimError::value("Nothing indicated")); }
        paths.push(path);
    }
    let read = reader(run);
    run.engine.library_relocate(library, &paths, operator_bool(k, "relative_path", true)?, read)?;
    run.engine.outliner_finish_relocation(true);
    Ok(FINISHED)
}

fn linked_selector(path: &str) -> Option<(&str, &str, &str)> {
    let lower = path.to_ascii_lowercase();
    let end = lower.rfind(".blend").map(|i| i + ".blend".len())?;
    let inside = path.get(end..)?.strip_prefix(['/', '\\'])?;
    let (group, name) = inside.split_once(['/', '\\'])?;
    if name.is_empty() { return None; }
    let code = match group {
        "Scene" => "SC", "Object" => "OB", "Mesh" => "ME", "Curve" => "CU", "Curves" => "CV",
        "MetaBall" => "MB", "Light" => "LA", "Camera" => "CA", "Texture" => "TE", "Image" => "IM",
        "Brush" => "BR", "Lattice" => "LT", "Armature" => "AR", "Action" => "AC", "NodeTree" => "NT",
        "Material" => "MA", "World" => "WO", "Collection" => "GR", "Screen" => "SR", "WorkSpace" => "WS",
        "Palette" => "PL", "PaintCurve" => "PC", "ParticleSettings" => "PA", "PointCloud" => "PT",
        "CacheFile" => "CF", "LightProbe" => "LP",
        "Text" => "TX", "Sound" => "SO", "Speaker" => "SK", "MovieClip" => "MC", "Mask" => "MS",
        "FreestyleLineStyle" => "LS", "VFont" | "Font" => "VF", "GreasePencil" => "GP", "Volume" => "VO",
        _ => return None,
    };
    Some((&path[..end], code, name))
}

pub(super) fn wm_id(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let path = file(k)?;
    let uid = k.get("id_session_uid").and_then(Value::as_u64);
    let old = uid.and_then(|uid| run.engine.library_find_session_uid(uid, None))
        .or_else(|| uid.is_none().then(|| run.engine.outliner_pending_relocation(false)).flatten())
        .filter(|&h| run.engine.library_linked_can_relocate(h))
        .ok_or_else(|| ShimError::value("No valid existing linked ID given to relocate"))?;
    if t.invoked() && path.is_empty() {
        run.engine.outliner_request_relocate(old, false);
        return Ok("RUNNING_MODAL");
    }
    let Some((file, code, name)) = linked_selector(&path) else { return Err(ShimError::value(format!("'{path}': not a library data-block path"))); };
    let relative = operator_bool(k, "relative_path", true)?;
    let read = reader(run);
    if operator_bool(k, "autoselect", true)? { run.engine.select(&[], None)?; }
    let found = run.engine.library_relocate_id(old, code, name, file, relative, read)?;
    run.engine.outliner_finish_relocation(false);
    Ok(if found { FINISHED } else { CANCELLED })
}

pub(super) fn outliner_id(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let tree = tree::tree(e, t)?;
    let id = t.id.or_else(|| tree.active().and_then(|i| tree.rows[i].target))
        .ok_or_else(|| ShimError::value("There is no active data-block"))?;
    if !e.library_linked_can_relocate(id) { return Err(ShimError::value("The active data-block is not a relocatable linked ID")); }
    e.outliner_request_relocate(id, false);
    Ok(FINISHED)
}

pub(super) fn outliner_lib(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let Some([_, y]) = tree::point(e, t, false) else { return Ok(CANCELLED); };
    let tree = tree::tree(e, t)?;
    let id = tree::at_y(&tree, y).and_then(|i| tree.rows[i].target);
    let Some(id) = id.filter(|&h| e.kind(h).ok() == Some(Kind::Library)) else { return Ok(CANCELLED); };
    e.outliner_request_relocate(id, true);
    Ok("RUNNING_MODAL")
}

pub(super) fn outliner_operation(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let operation = operator_string(k, "type", "DELETE")?;
    let tree = tree::tree(run.engine, t)?;
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<_> = tree.selected_rows().filter_map(|r| r.target)
        .filter(|&h| seen.insert(h) && run.engine.kind(h).ok() == Some(Kind::Library)).collect();
    match operation {
        "DELETE" => for id in ids { run.engine.outliner_remove_library(id)?; },
        "RELOAD" => {
            let mut read = reader(run);
            for id in ids { run.engine.library_reload(id, &mut read)?; }
        }
        "RELOCATE" => {
            if let Some(&id) = ids.first() { run.engine.outliner_request_relocate(id, true); }
        }
        _ => return Err(ShimError::value(format!("invalid library operation {operation:?}"))),
    }
    Ok(FINISHED)
}
