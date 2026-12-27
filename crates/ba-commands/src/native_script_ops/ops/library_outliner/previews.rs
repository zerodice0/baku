use super::*;
use std::path::Path;

fn button_target<'a>(e: &NativeEngine, t: &'a Targets) -> Rna<(Handle, &'a str, Handle)> {
    let owner = t.member("button_pointer").ok_or_else(|| ShimError::value("Incorrect context: no data-block button pointer"))?;
    let prop = t.member_value("button_prop").and_then(Value::as_str).filter(|s| !s.is_empty())
        .ok_or_else(|| ShimError::value("Incorrect context: no data-block button property"))?;
    let id = e.ptr(owner, prop)?.filter(|id| id.old() == id.owner())
        .ok_or_else(|| ShimError::value("Incorrect context: button property does not reference an ID"))?;
    Ok((owner, prop, id))
}

pub(super) fn fake(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (_, _, id) = button_target(e, t)?;
    let v = e.value(id)?;
    if v.ptr("id.lib") != 0 || matches!(v.ty(), "ID" | "Collection" | "Scene" | "bScreen" | "Text" | "Object" | "WorkSpace") {
        return Err(ShimError::value("Data-block type does not support fake user"));
    }
    let value = v.int("id.flag") & (1 << 9) == 0;
    e.set_bool(id, "use_fake_user", value)?;
    Ok(FINISHED)
}

pub(super) fn unlink(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (owner, prop, _) = button_target(e, t)?;
    e.set_ptr(owner, prop, None)?;
    Ok(FINISHED)
}

pub(super) fn override_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.id.is_some_and(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0
        && v.follow("id.override_library").is_some_and(|over| over.ptr("reference") != 0)))
}

pub(super) fn override_toggle(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(id) = t.id else { return Ok(CANCELLED); };
    let system = e.value(id)?.follow("id.override_library").is_some_and(|v| v.int("flag") & 2 != 0);
    if system { e.library_override_editable(id)?; }
    else { e.reset_object_library_override(id, true)?; }
    Ok(FINISHED)
}

pub(super) fn preview_targets(t: &Targets) -> impl Iterator<Item = Handle> + '_ {
    t.selected_ids.iter().flatten().copied().chain(t.id.filter(|h| !t.selected_ids.as_ref().is_some_and(|ids| ids.contains(h))))
}

pub(super) fn editable(e: &NativeEngine, id: Handle) -> bool {
    e.value(id).is_ok_and(|v| v.ptr("id.lib") == 0 && v.field("preview").is_some())
}

pub(super) fn custom_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { t.id.is_some_and(|h| editable(e, h)) }
pub(super) fn remove_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    preview_targets(t).any(|h| editable(e, h) && e.value(h).is_ok_and(|v| v.ptr("preview") != 0))
}

pub(super) fn remove(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    for id in preview_targets(t) { if editable(e, id) { e.editor_preview_remove(id)?; } }
    Ok(FINISHED)
}

pub(super) fn custom(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(id) = t.id else { return Ok(CANCELLED); };
    if t.invoked() { return Ok("RUNNING_MODAL"); }
    let filepath = operator_string(k, "filepath", "")?;
    if filepath.is_empty() { return Err(ShimError::value("File not found ''")); }
    let data = read_file(run, filepath)?;
    run.engine.editor_preview_load(id, &data)?;
    Ok(FINISHED)
}

pub(super) fn read_file(run: &Run<'_>, path: &str) -> Rna<Vec<u8>> {
    let expanded = crate::expand_path(path, &run.engine.file_path()).map_err(|e| ShimError::value(e.message))?;
    run.jail.read_bytes("read_bytes", &expanded, 0, None, run.max_array_length, run.max_heap_bytes)
        .map_err(|e| ShimError::value(e.message))
}

pub(super) fn write_path(run: &Run<'_>, path: &str) -> Rna<std::path::PathBuf> {
    let expanded = crate::expand_path(path, &run.engine.file_path()).map_err(|e| ShimError::value(e.message))?;
    run.jail.resolve("write", &expanded, true).map_err(ShimError::value)
}

pub(super) fn clear(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let mut types = Vec::new();
    let value = k.get("id_type");
    let mut add = |v: &str| -> Rna<()> {
        let codes: &[&str] = match v {
            "ALL" => &["OB", "GR", "MA", "WO", "LA", "TE", "IM"],
            "GEOMETRY" => &["OB", "GR"],
            "SHADING" => &["MA", "WO", "LA", "TE", "IM"],
            "SCENE" => &[], "COLLECTION" => &["GR"], "OBJECT" => &["OB"], "MATERIAL" => &["MA"],
            "LIGHT" => &["LA"], "WORLD" => &["WO"], "TEXTURE" => &["TE"], "IMAGE" => &["IM"],
            _ => return Err(ShimError::value(format!("invalid preview data-block type {v:?}"))),
        };
        for &code in codes { if !types.contains(&code) { types.push(code); } }
        Ok(())
    };
    match value {
        None => add("ALL")?,
        Some(Value::Array(items)) => {
            if items.is_empty() { add("ALL")?; }
            for item in items { add(item.as_str().ok_or_else(|| ShimError::value("invalid preview type"))?)?; }
        }
        _ => add(operator_string(k, "id_type", "ALL")?)?,
    }
    e.editor_previews_clear(&types)?;
    Ok(FINISHED)
}

pub(super) fn batch_clear(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("RUNNING_MODAL"); }
    let mut types = Vec::new();
    for (key, codes) in [("use_scenes", &["SC"][..]), ("use_collections", &["GR"]), ("use_objects", &["OB"]),
        ("use_intern_data", &["MA", "WO", "LA", "TE", "IM"])] {
        if operator_bool(k, key, true)? { types.extend_from_slice(codes); }
    }
    let backup = operator_bool(k, "use_backups", true)?;
    let dir = Path::new(operator_string(k, "directory", "")?);
    let Some(items) = k.get("files") else { return Ok(FINISHED); };
    let items = items.as_array().ok_or_else(|| ShimError::value("'files' expects file elements"))?;
    for item in items {
        let name = item.get("name").and_then(Value::as_str).ok_or_else(|| ShimError::value("file element needs a name"))?;
        let path = dir.join(name);
        let path = path.to_str().ok_or_else(|| ShimError::value("path is not UTF-8"))?;
        let dest = write_path(run, path)?;
        let data = read_file(run, path)?;
        let mut engine = NativeEngine::from_bytes(&data)?;
        engine.editor_previews_clear(&types)?;
        if backup {
            let path = write_path(run, &format!("{path}1"))?;
            ba_supervisor::durable::write_atomic(&path, &data).map_err(ShimError::value)?;
        }
        engine.file_save(&dest, true, false)?;
    }
    Ok(FINISHED)
}

pub(super) fn flush(run: &mut Run<'_>, _: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    run.flush_keyframes()?;
    Ok(FINISHED)
}
