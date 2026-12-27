use super::*;
use super::previews::write_path;
use std::path::{Path, PathBuf};

const FILE: &str = "blender_assets.cats.txt";

fn browser(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    let (kind, space) = t.area_space(e)?;
    (kind == 5 && e.value(space).ok()?.int("browse_mode") == 1).then_some(space)
}

fn configured_root(t: &Targets) -> Option<&str> {
    t.member_value("asset_library_reference")?.get("directory")?.as_str().filter(|p| !p.is_empty())
}

fn library_key(e: &NativeEngine, t: &Targets) -> Option<String> {
    catalog_key(e,browser(e,t)?,configured_root(t))
}

fn catalog_key(e: &NativeEngine,space: Handle,configured: Option<&str>) -> Option<String> {
    let params = e.value(space).ok()?.follow("asset_params")?;
    match params.int("asset_library_ref.type") {
        1 => Some(String::new()),
        100.. => {
            if let Some(dir) = configured { return Some(dir.to_owned()); }
            let index = usize::try_from(params.int("asset_library_ref.custom_library_index")).ok()?;
            e.with_user_preferences(|user| Ok(user.list(user.root(), "asset_libraries").nth(index).and_then(|entry| {
                if user.int(entry, "flag").unwrap_or(0) & 6 != 0 { return None; }
                user.text(entry, "resolved_dirpath").filter(|path| !path.is_empty())
                    .or_else(|| user.text(entry, "dirpath")).filter(|path| !path.is_empty()).map(str::to_owned)
            }))).ok().flatten()
        }
        _ => None,
    }
}

fn catalog_path(e: &NativeEngine, key: &str) -> Option<PathBuf> {
    if !key.is_empty() { return Some(Path::new(key).join(FILE)); }
    let path = e.file_path();
    if path.is_empty() { return None; }
    Some(Path::new(&path).parent()?.join(FILE))
}

fn catalog_text(run: &Run<'_>, path: Option<&Path>) -> Rna<String> {
    let Some(path) = path else { return Ok(String::new()); };
    let raw = path.to_str().ok_or_else(|| ShimError::value("asset catalog path is not UTF-8"))?;
    let resolved = run.jail.resolve("read", raw, false).map_err(ShimError::value)?;
    if !resolved.exists() { return Ok(String::new()); }
    run.jail.read(raw).map_err(|err| ShimError::value(err.message))
}

pub(in crate::native_script_ops) fn studio_asset_catalogs(run: &Run<'_>,space: Handle) -> Rna<Value> {
    let all=run.engine.value(space)?.follow("asset_params").is_some_and(|p|p.int("asset_library_ref.type")==2);
    let key=if all{String::new()}else if let Some(key)=catalog_key(run.engine,space,None){key}else{return Ok(Value::Null);};
    let path=catalog_path(run.engine,&key);
    let text=if run.engine.asset_catalog_initialized(&key) {String::new()}else{catalog_text(run,path.as_deref())?};
    Ok(json!({"rows":run.engine.asset_catalog_rows(&key,&text)?,"edit":!all,"library":&key,
        "save":!all&&run.engine.asset_catalog_dirty(&key)&&path.is_some(),
        "undo":run.engine.asset_catalog_step_available(&key,false),"redo":run.engine.asset_catalog_step_available(&key,true)}))
}

pub(in crate::native_script_ops) fn studio_asset_catalog_rename(run: &mut Run<'_>,space: Handle,id: &str,name: &str) -> Rna<()> {
    let key=catalog_key(run.engine,space,None).ok_or_else(||ShimError::value("asset catalogs are read-only"))?;
    if !run.engine.asset_catalog_initialized(&key) {
        let text=catalog_text(run,catalog_path(run.engine,&key).as_deref())?;
        run.engine.asset_catalog_load(&key,&text)?;
    }
    run.engine.asset_catalog_rename(&key,id,name)
}

pub(super) fn editor(e: &NativeEngine, t: &Targets, _: &str) -> bool { library_key(e, t).is_some() }
pub(super) fn refresh_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { browser(e, t).is_some() }
pub(super) fn dirty(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    !e.file_path().is_empty() && library_key(e, t).is_some_and(|key| e.asset_catalog_dirty(&key))
}
pub(super) fn available<const REDO: bool>(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    library_key(e, t).is_some_and(|key| e.asset_catalog_step_available(&key, REDO))
}

pub(super) fn catalog<const OP: u8>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(key) = library_key(run.engine, t) else { return Ok(CANCELLED); };
    let path = catalog_path(run.engine, &key);
    if !run.engine.asset_catalog_initialized(&key) {
        let text = catalog_text(run, path.as_deref())?;
        run.engine.asset_catalog_load(&key, &text)?;
    }
    match OP {
        0 => {
            let browser = browser(run.engine, t).ok_or_else(|| ShimError::missing("no Asset Browser"))?;
            run.engine.asset_catalog_new(&key, operator_string(k, "parent_path", "")?, browser)?;
        }
        1 => {
            if !run.engine.asset_catalog_delete(&key, operator_string(k, "catalog_id", "")?) { return Ok(CANCELLED); }
        }
        2 | 3 => if !run.engine.asset_catalog_step(&key, OP == 3) { return Ok(CANCELLED); },
        4 => run.engine.asset_catalog_undo_push(&key),
        _ => {
            let path = path.ok_or_else(|| ShimError::value("Cannot save asset catalogs before the file is saved"))?;
            let text = catalog_text(run, Some(&path))?;
            let raw = path.to_str().ok_or_else(|| ShimError::value("asset catalog path is not UTF-8"))?;
            let dest = write_path(run, raw)?;
            let bytes = run.engine.asset_catalog_save_bytes(&key, &text)?;
            if dest.is_file() {
                let backup = write_path(run, &format!("{raw}~"))?;
                ba_supervisor::durable::write_atomic(&backup, text.as_bytes()).map_err(ShimError::value)?;
            }
            ba_supervisor::durable::write_atomic(&dest, &bytes).map_err(ShimError::value)?;
        }
    }
    Ok(FINISHED)
}

pub(super) fn refresh(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if operator_bool(k, "use_remote_listing", false)? || t.invoked() && operator_bool(k, "use_shift_for_remote_listing", false)?
        && t.member_value("event").and_then(|event| event.get("shift")).and_then(Value::as_bool).unwrap_or(false)
    { return remote_assets::reload(run, k, t, &mut Vec::new()); }
    let Some(key) = library_key(run.engine, t) else { return Ok(CANCELLED); };
    let path = catalog_path(run.engine, &key);
    let text = catalog_text(run, path.as_deref())?;
    run.engine.asset_catalog_load(&key, &text)?;
    Ok(FINISHED)
}

pub(super) fn bundle_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    library_key(e, t).is_some_and(|key| key.is_empty())
        && e.file_path().to_ascii_lowercase().ends_with("_bundle.blend")
}

pub(super) fn bundle(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(root) = configured_root(t) else { return Ok(CANCELLED); };
    let library = run.jail.resolve("write", root, true).map_err(ShimError::value)?;
    if Path::new(&run.engine.file_path()).starts_with(&library) { return Ok(CANCELLED); }
    if t.invoked() { return Ok("RUNNING_MODAL"); }
    let path = operator_string(k, "filepath", "")?;
    if path.is_empty() { return Err(ShimError::value("Path is empty, cannot save")); }
    let dest = write_path(run, path)?;
    if !dest.starts_with(&library) { return Err(ShimError::value("Selected path is outside of the selected asset library")); }
    if run.engine.asset_bundle_has_external_files() { return Ok(CANCELLED); }
    let catalog = library.join(FILE);
    let text = catalog_text(run, Some(&catalog))?;
    let assets = run.engine.asset_catalog_save_bytes("", &text)?;
    run.engine.file_save(&dest, false, false)?;
    let catalog = write_path(run, catalog.to_str().ok_or_else(|| ShimError::value("asset catalog path is not UTF-8"))?)?;
    ba_supervisor::durable::write_atomic(&catalog, &assets).map_err(ShimError::value)?;
    Ok(FINISHED)
}
