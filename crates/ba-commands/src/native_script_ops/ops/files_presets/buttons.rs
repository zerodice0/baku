use super::*;

fn space(e: &NativeEngine,t: &Targets) -> Option<Handle> {
    let h = t.member("space_data").or_else(||t.area_space(e).map(|(_,h)|h))?;
    (e.value(h).ok()?.ty()=="SpaceButs").then_some(h)
}

pub(super) fn poll(e: &NativeEngine,t: &Targets,_: &str) -> bool { space(e,t).is_some() }

pub(super) fn search<const CLEAR: bool>(run: &mut Run<'_>,_: &Kw,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let h = space(run.engine,t).ok_or_else(|| ShimError::missing("properties editor"))?;
    let state = run.engine.file_browser_state_mut(h);
    if CLEAR { state.filter.clear(); }
    else {
        state.focus = Some("search_filter");
        if let Some(value) = t.member_value("event").and_then(|e| e.get("text")).and_then(Value::as_str) { state.filter = value.to_owned(); }
    }
    Ok(FINISHED)
}

pub(super) fn menu(_: &mut Run<'_>,_: &Kw,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    Ok(if t.invoked() { INTERFACE } else { CANCELLED })
}

pub(super) fn pin(run: &mut Run<'_>,_: &Kw,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let e = &mut *run.engine;
    let h = space(e,t).ok_or_else(|| ShimError::missing("properties editor"))?;
    let v = e.value(h)?;
    let obj = t.active(e);
    let scene = t.scene(e).ok();
    let target = if v.int("flag") & 2 != 0 { None } else {
        t.id.or_else(|| match v.int("mainb") {
            2 => t.world.or_else(|| scene.and_then(|s| e.ptr(s,"world").ok().flatten())),
            3 | 7..=12 | 15 => obj,
            4 => obj.and_then(|o| e.ptr(o,"data").ok().flatten()),
            5 => t.material.flatten().or_else(||obj.and_then(|o|e.ptr(o,"active_material").ok().flatten())),
            17 => t.collection.or_else(||super::super::object_author::current_collection(e).ok()),
            18 | 19 => t.member("active_strip").or(scene),
            _ => scene,
        })
    };
    e.properties_pin(h,target)?;
    Ok(FINISHED)
}

fn points_to(t: &Targets) -> Option<(Handle,&str)> {
    let ptr = t.member("button_pointer")?;
    let name = t.member_value("button_prop").and_then(|p| p.as_str().or_else(||p.get("identifier").and_then(Value::as_str)))?;
    Some((ptr,name))
}

pub(super) fn browse_poll<const DIR: bool>(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    points_to(t).is_some_and(|(h,name)| e.operator_path_get(h,name).is_ok_and(|v| v.is_string()))
        || e.pending_file_dialog_path(if DIR { "buttons.directory_browse" } else { "buttons.file_browse" })
}

pub(super) fn browse<const DIR: bool>(run: &mut Run<'_>, k: &Kw, t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let operator = if DIR { "buttons.directory_browse" } else { "buttons.file_browse" };
    let path = string(k,if DIR { "directory" } else { "filepath" },"")?;
    let pending;
    let (ptr,property) = if let Some(target) = points_to(t) {
        target
    } else if !t.invoked() && !path.is_empty() {
        pending = run.engine.take_file_dialog_path_target(operator);
        let Some((ptr,property)) = &pending else { return Ok(CANCELLED); };
        (*ptr,property.as_str())
    } else { return Ok(CANCELLED); };
    let original = run.engine.operator_path_get(ptr,property)?;
    let original = original.as_str().unwrap_or("");
    if t.invoked() {
        let event = t.member_value("event");
        let alt = event.and_then(|e|e.get("alt")).and_then(Value::as_bool).unwrap_or(false);
        let shift = event.and_then(|e|e.get("shift")).and_then(Value::as_bool).unwrap_or(false);
        if (alt || shift) && !original.is_empty() {
            let path = resolve_blender(original,run.engine);
            session::use_external(run,if alt && !DIR { path.parent().unwrap_or(&path) } else { &path })?;
            return Ok(CANCELLED);
        }
        if path.is_empty() {
            if run.engine.screen_editor_attached() {
                run.engine.file_dialog_path_target(operator,ptr,property);
                let (title,mode) = if DIR { ("Select Directory","directory") } else { ("Select File","open") };
                let start = if original.is_empty() { run.engine.file_path() }
                    else { resolve_blender(original,run.engine).to_string_lossy().into_owned() };
                session::queue(run,"FILE_SELECTOR",operator,title,mode,&start,k);
            }
            return Ok(MODAL);
        }
    } else if path.is_empty() { return Ok(CANCELLED); }
    let full = checked_path(run,"exists",path,false)?;
    if DIR && !full.is_dir() { return Ok(CANCELLED); }
    let blend = run.engine.file_path();
    let rel = flag(k,"relative_path",original.starts_with("//"))?;
    let mut selected = if rel && let Some(dir) = Path::new(&blend).parent().filter(|p| p.is_absolute()) {
        super::media::relative(dir,&full)
    } else { full.to_string_lossy().into_owned() };
    if DIR && !selected.ends_with(std::path::MAIN_SEPARATOR) { selected.push(std::path::MAIN_SEPARATOR); }
    run.engine.operator_path_set(ptr,property,Value::String(selected))?;
    Ok(FINISHED)
}
