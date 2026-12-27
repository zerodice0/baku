use super::super::data_blocks::{operator_bool, operator_string};
use super::*;
use ba_blend::{Blend, rig::Action};
use ba_core::dom::decode_pose_action;
use std::path::{Path, PathBuf};

pub(super) const APPLY_KEYS: &[&str] = &["asset_library_type", "asset_library_identifier", "relative_asset_identifier", "blend_factor", "flipped"];
pub(super) const BLEND_KEYS: &[&str] = &["asset_library_type", "asset_library_identifier", "relative_asset_identifier", "blend_factor", "flipped", "release_confirm"];

enum Asset {
    Local(Handle),
    File { path: PathBuf, name: String },
}

fn file_asset(path: impl Into<PathBuf>, name: &str) -> Asset {
    Asset::File { path: path.into(), name: name.to_owned() }
}

fn library_path(engine: &NativeEngine, config: Option<&ba_protocol::BaConfig>, root: &str) -> Option<PathBuf> {
    if let Some(config) = config {
        engine.seed_user_asset_libraries(&config.filepaths.asset_libraries).ok()?;
        if let Some(path) = engine.user_asset_library_path(root).ok()? { return Some(path); }
    }
    Some(PathBuf::from(root))
}

fn context_library(t: &Targets) -> Option<&str> {
    let value = t.member_value("asset_library_reference")?;
    value.as_str()
        .or_else(|| value.get("name").and_then(Value::as_str))
        .or_else(|| value.get("directory").and_then(Value::as_str))
}

fn reference(e: &NativeEngine, t: &Targets, name: &str, config: Option<&ba_protocol::BaConfig>) -> Option<Asset> {
    // Blender identifies an external blend ID with a path of the form file.blend/Action/Name.
    if let Some((path, name)) = name.split_once("/Action/") {
        let path = Path::new(path);
        let asset_root = context_library(t);
        let full = match asset_root {
            Some(root) => library_path(e,config,root)?.join(path),
            None => path.to_owned(),
        };
        return Some(file_asset(full, name));
    }
    let name = name.strip_prefix("Action/").or_else(|| name.strip_prefix("AC").filter(|_| e.find(Kind::Action, name).is_err())).unwrap_or(name);
    let action = e.find(Kind::Action, name).ok()?;
    from_handle(e, action)
}

fn from_handle(e: &NativeEngine, action: Handle) -> Option<Asset> {
    let raw = e.value(action).ok()?;
    if raw.ty() != "bAction" || raw.ptr("id.asset_data") == 0 { return None; }
    if let Some(library) = raw.follow("id.lib") {
        let stored = library.string("filepath");
        let document = e.file_path();
        let path = if let Some(rel) = stored.strip_prefix("//") {
            Path::new(&document).parent()?.join(rel)
        } else { PathBuf::from(stored) };
        Some(file_asset(path, raw.id_name()))
    } else {
        Some(Asset::Local(action))
    }
}

fn asset(e: &NativeEngine, t: &Targets, config: Option<&ba_protocol::BaConfig>) -> Option<Asset> {
    t.member("asset").and_then(|action| from_handle(e, action))
        .or_else(|| reference(e, t, t.member_value("asset")?.as_str()?, config))
}

fn editable_path(path: &Path) -> bool {
    path.file_name().and_then(|p| p.to_str()).is_some_and(|p| p.ends_with(".asset.blend"))
}

pub(super) fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    match asset(e, t, None) {
        Some(Asset::Local(_)) => true,
        Some(Asset::File { path, .. }) => editable_path(&path),
        None => false,
    }
}

pub(super) fn modify_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "POSE" && t.active(e).is_some_and(|object| has_pose(e, object)) && editable(e, t, mode)
}

fn has_pose(e: &NativeEngine, object: Handle) -> bool {
    e.value(object).is_ok_and(|o| o.ptr("pose") != 0)
}

pub(super) fn apply_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|object| has_pose(e, object)) || t.selected(e).is_ok_and(|objects| objects.into_iter().any(|o| has_pose(e, o)))
}

fn io_error(error: impl std::fmt::Display) -> ShimError { ShimError::invalid(error.to_string()) }

fn read(run: &Run<'_>, path: &Path) -> Rna<Vec<u8>> {
    let path = path.to_str().ok_or_else(|| ShimError::value("invalid asset path"))?;
    run.jail.read_bytes("read_bytes", path, 0, None, run.max_heap_bytes, run.max_heap_bytes).map_err(io_error)
}

fn file_action<'a>(file: &'a Blend<'_>, name: &str) -> Option<ba_blend::Value<'a>> {
    file.ids("AC").find(|a| a.id_name() == name && a.ptr("id.lib") == 0 && a.ptr("id.asset_data") != 0)
}

fn editable_file(file: &Blend<'_>, path: &Path, name: &str) -> bool {
    editable_path(path) && file.ids("GLOB").next().is_some_and(|g| g.int("fileflags") & (1 << 29) != 0)
        && file_action(file, name).is_some()
}

fn resolve_action(run: &Run<'_>, asset: Asset) -> Rna<Option<Action>> {
    match asset {
        Asset::Local(action) => Ok(decode_pose_action(run.engine.value(action)?)),
        Asset::File { path, name } => {
            let bytes = read(run, &path)?;
            let file = Blend::parse_with_limit(&bytes, run.max_heap_bytes as usize).map_err(io_error)?;
            Ok(file_action(&file, &name).and_then(decode_pose_action))
        }
    }
}

pub(super) fn apply<const BLEND: bool>(run: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let mut objects = t.selected(run.engine)?;
    if let Some(active) = t.active(run.engine) && !objects.contains(&active) { objects.push(active); }
    objects.retain(|&o| has_pose(run.engine, o));
    if objects.is_empty() { return Ok("CANCELLED"); }
    let factor = number(a, "blend_factor", if BLEND { 0. } else { 1. }, f64::from(f32::MIN), f64::from(f32::MAX))?;
    let flipped = operator_bool(a, "flipped", t.member_value("event").and_then(|e| e.get("ctrl")).and_then(Value::as_bool).unwrap_or(false))?;
    if BLEND { operator_bool(a, "release_confirm", false)?; }
    let relative = operator_string(a, "relative_asset_identifier", "")?;
    let library = choice(a, "asset_library_type", "LOCAL", &["LOCAL","CUSTOM","ALL","ESSENTIALS","ONLINE_ESSENTIALS"])?;
    let root = operator_string(a, "asset_library_identifier", "")?;
    let asset = if relative.is_empty() {
        asset(run.engine,t, Some(run.config))
    } else if library == "LOCAL" {
        reference(run.engine,t, &relative, Some(run.config))
    } else if let Some((path,name)) = relative.split_once("/Action/") {
        let base = if root.is_empty() { context_library(t).unwrap_or(&root) } else { &root };
        library_path(run.engine,Some(run.config),base).map(|root|file_asset(root.join(path),name))
    } else { None };
    let Some(asset) = asset else { return Err(ShimError::missing("No asset in context")); };
    let Some(action) = resolve_action(run, asset)? else { return Ok("CANCELLED"); };
    if action.slots.is_empty() {
        warnings.push("This pose asset is empty, and thus has no pose".into());
        return Ok("CANCELLED");
    }
    let scene = t.scene(run.engine)?;
    run.engine.apply_pose_asset(&objects, scene, &action, factor, flipped)?;
    Ok("FINISHED")
}

pub(super) fn modify(run: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = choice(a, "mode", "ADJUST", &["ADJUST","REPLACE","ADD","REMOVE"])?;
    let Some(asset) = asset(run.engine, t, Some(run.config)) else { return Ok("CANCELLED"); };
    let Some(object) = t.active(run.engine).filter(|&o| has_pose(run.engine, o)) else { return Ok("CANCELLED"); };
    let name = run.engine.value(object)?.id_name().to_owned();
    let values = run.engine.pose_asset_channels(object)?;
    let changed = match asset {
        Asset::Local(action) => run.engine.modify_pose_asset(action, &name, &values, mode)?,
        Asset::File { path, name: asset_name } => {
            let bytes = read(run,&path)?;
            let raw = Blend::parse_with_limit(&bytes, run.max_heap_bytes as usize).map_err(io_error)?;
            if !editable_file(&raw, &path, &asset_name) { return Err(ShimError::invalid("Action is not from an editable .asset.blend file")); }
            // Pose assets are standalone Actions. Do not evaluate a general scene, whose data
            // may refer to media and libraries outside this operator's file authority.
            if raw.ids("SC").next().is_some() || raw.ids("OB").next().is_some() || raw.ids("LI").next().is_some() {
                return Err(ShimError::invalid("expected a standalone pose asset without linked libraries"));
            }
            drop(raw);
            let mut source = NativeEngine::from_bytes(&bytes)?;
            let action = source.find(Kind::Action, &asset_name)?;
            let changed = source.modify_pose_asset(action, &name, &values, mode)?;
            if changed {
                let buffer = source.file_save_exact_bytes(&path)?;
                let path = path.to_str().ok_or_else(|| ShimError::value("invalid asset path"))?;
                let files = run.commands.files();
                let mut tracked = None;
                let result = run.jail.write("pose_asset_modify", path, &buffer, &mut |target| {
                    tracked = files.before_write(target)?;
                    Ok(())
                });
                if let Some(key) = &tracked { files.after_write(key); }
                let updated = result.map_err(io_error)?.to_string_lossy().into_owned();
                if !run.files.contains(&updated) { run.files.push(updated); }
            }
            changed
        }
    };
    Ok(if changed { "FINISHED" } else { "CANCELLED" })
}

pub(super) fn delete(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    match asset(run.engine, t, Some(run.config)) {
        Some(Asset::Local(action)) => run.engine.asset_clear(action)?,
        Some(Asset::File { path, name }) => {
            let raw_path = path.to_str().ok_or_else(|| ShimError::value("invalid asset path"))?;
            let destination = run.jail.output("pose_asset_delete", raw_path).map_err(io_error)?;
            if !editable_path(&destination) { return Err(ShimError::invalid("Action is not from an editable .asset.blend file")); }
            let bytes = read(run,&destination)?;
            let raw = Blend::parse_with_limit(&bytes, run.max_heap_bytes as usize).map_err(io_error)?;
            if !editable_file(&raw, &destination, &name) { return Err(ShimError::invalid("Action is not from an editable .asset.blend file")); }
            let files = run.commands.files();
            let tracked = files.before_write(&destination).map_err(io_error)?;
            let result = std::fs::remove_file(destination);
            if let Some(key) = &tracked { files.after_write(key); }
            result.map_err(io_error)?;
        }
        None => return Ok("CANCELLED"),
    }
    Ok("FINISHED")
}
