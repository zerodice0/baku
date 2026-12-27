//! Geometry Nodes cache lifecycle shared by ba.bake and the bpy operators.
use super::{Host, NativeContext, bake::Removal};
use crate::native_assets_ops::files::{DirectFiles, FileHost, Output};
#[cfg(feature = "script")]
use crate::native_script_ops::{
    HostIoCall,
    fs::{FileTracking, Jail},
};
use ba_core::dom::{Handle, Kind, NativeEngine, SimzoneBake, SimzoneTarget};
use ba_protocol::{CommandError, ErrorCode};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::Instant,
};

type Result<T, E = CommandError> = std::result::Result<T, E>;
fn bad(message: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::InvalidState, message)
}
fn io(error: std::io::Error) -> CommandError {
    CommandError::new(ErrorCode::BlenderError, error.to_string())
}

#[cfg(feature = "script")]
struct ScriptHost<'a> {
    jail: &'a Jail,
    files: &'a mut dyn FileTracking,
}
#[cfg(feature = "script")]
impl Host for ScriptHost<'_> {
    fn resolve(&self, path: &Path, write: bool) -> Result<PathBuf> {
        let s = path.to_str().ok_or_else(|| bad("invalid bake path"))?;
        if write {
            self.jail.destination("geometry_nodes_bake", s)
        } else {
            self.jail.output("geometry_nodes_bake", s)
        }
    }
    fn before_write(&mut self, path: &Path) -> Result<()> {
        self.files.before_write(path).map(|_| ())
    }
    fn after_write(&mut self, path: &Path) {
        self.files.after_write(path);
    }
}

// These are Blender's frame-named leaves, not a recursive removal of an
// arbitrary directory named by the file or shared with a different bake.
fn cache_file(name: &str, extension: &str) -> bool {
    let Some(stem) = name.strip_suffix(extension) else {
        return false;
    };
    let Some((whole, sub)) = stem.split_once('_') else {
        return false;
    };
    !whole.is_empty()
        && whole.parse::<i32>().is_ok()
        && sub.len() == 5
        && sub.bytes().all(|c| c.is_ascii_digit())
}

fn disk_files(host: &dyn Host, root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for (folder, extension) in [("meta", ".json"), ("blobs", ".blob")] {
        let dir = host.resolve(&root.join(folder), false)?;
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(io(err)),
        };
        for (i, entry) in entries.enumerate() {
            if i >= 100_000 {
                return Err(bad("geometry bake file count limit"));
            }
            let entry = entry.map_err(io)?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|s| cache_file(s, extension))
                && entry.file_type().map_err(io)?.is_file()
            {
                out.push(host.resolve(&entry.path(), true)?);
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn mutate_files(
    host: &mut dyn Host,
    paths: &[PathBuf],
    run: impl FnOnce() -> Result<()>,
) -> Result<()> {
    for (i, path) in paths.iter().enumerate() {
        if let Err(err) = host.before_write(path) {
            for old in &paths[..i] {
                host.after_write(old);
            }
            return Err(err);
        }
    }
    let result = run();
    for path in paths {
        host.after_write(path);
    }
    result
}

fn publish(
    host: &mut dyn Host,
    engine: &mut NativeEngine,
    bakes: &mut [SimzoneBake],
    old: Vec<PathBuf>,
) -> Result<()> {
    let mut outputs = Vec::new();
    let mut seen = HashSet::new();
    for bake in bakes.iter_mut() {
        let Some(root) = &bake.target.disk else {
            continue;
        };
        for (folder, files) in [("meta", &mut bake.meta), ("blobs", &mut bake.blobs)] {
            for (leaf, data) in files.iter_mut() {
                let path = host.resolve(&root.join(folder).join(leaf), true)?;
                if !seen.insert(path.clone()) {
                    return Err(bad("two geometry bake nodes have the same destination"));
                }
                outputs.push(Output::bytes(path, std::mem::take(data)));
            }
        }
    }
    let paths: Vec<_> = seen
        .iter()
        .cloned()
        .chain(old.iter().filter(|p| !seen.contains(*p)).cloned())
        .collect();
    let prior = engine.checkpoint();
    engine.simzone_install(bakes)?;
    let result = mutate_files(host, &paths, || {
        let mut removal = Removal::default();
        for path in old.iter().filter(|p| !seen.contains(*p)) {
            removal.park(path).map_err(io)?;
        }
        DirectFiles.publish(outputs)?;
        removal.commit();
        Ok(())
    });
    if result.is_err() {
        engine.restore(&prior)?;
    }
    result
}

#[derive(Default, Clone, Copy)]
struct Selection<'a> {
    modifier: Option<&'a str>,
    id: Option<i32>,
    simulation_only: bool,
    range: Option<(i32, i32)>,
}

fn bake(
    engine: &mut NativeEngine,
    host: &mut dyn Host,
    object: Handle,
    selection: Selection<'_>,
    overwrite: bool,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let started = Instant::now();
    let name = engine.value(object)?.id_name().to_owned();
    let targets = engine.simzone_targets(
        object,
        selection.modifier,
        selection.id,
        selection.simulation_only,
        selection.range,
    )?;
    let mut pending = Vec::new();
    let mut skipped = Vec::new();
    let mut old = Vec::new();
    for target in targets {
        let existing = target
            .disk
            .as_deref()
            .map(|root| disk_files(host, root))
            .transpose()?
            .unwrap_or_default();
        if !overwrite && (target.packed || !existing.is_empty()) {
            skipped.push(json!({"object":name,"kind":"GEONODES","reason":"already baked"}));
        } else {
            old.extend(existing);
            pending.push(target);
        }
    }
    let bakes = engine.simzone_collect(object, pending, || host.cancelled());
    if host.cancelled() {
        return Err(CommandError::new(
            ErrorCode::JobCancelled,
            "The bake was cancelled",
        ));
    }
    let mut bakes = bakes?;
    let rows=bakes.iter().map(|bake|json!({"object":name,"objects":[name],"kind":"GEONODES","frame_start":bake.target.first,"frame_end":bake.target.last,"frame_count":bake.meta.len(),"elapsed_ms":started.elapsed().as_secs_f64()*1000.0})).collect();
    old.sort();
    old.dedup();
    publish(host, engine, &mut bakes, old)?;
    Ok((rows, skipped))
}

fn clear(
    engine: &mut NativeEngine,
    host: &mut dyn Host,
    object: Handle,
    selection: Selection<'_>,
) -> Result<usize> {
    let targets = engine.simzone_targets(
        object,
        selection.modifier,
        selection.id,
        selection.simulation_only,
        None,
    )?;
    let mut paths = Vec::new();
    let mut packed: Vec<SimzoneTarget> = Vec::new();
    let mut count = 0;
    for target in targets {
        let disk = target
            .disk
            .as_deref()
            .map(|root| disk_files(host, root))
            .transpose()?
            .unwrap_or_default();
        if !disk.is_empty() || target.packed {
            count += 1;
        }
        paths.extend(disk);
        if target.packed || target.disk.is_some() {
            packed.push(target);
        }
    }
    paths.sort();
    paths.dedup();
    let checkpoint = engine.checkpoint();
    engine.simzone_clear_packed(&packed)?;
    let result = mutate_files(host, &paths, || {
        let mut removal = Removal::default();
        for path in &paths {
            removal.park(path).map_err(io)?;
        }
        removal.commit();
        Ok(())
    });
    if result.is_err() {
        engine.restore(&checkpoint)?;
    }
    result?;
    engine.simzone_forget(object);
    Ok(count)
}

pub(super) fn native_bake(
    ctx: &mut NativeContext<'_>,
    request: &super::bake::PhysicsRequest,
    name: &str,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let object = ctx.engine.find(Kind::Object, name)?;
    let range = (
        i32::try_from(request.frame_start).map_err(|_| bad("invalid bake start"))?,
        i32::try_from(request.frame_end).map_err(|_| bad("invalid bake end"))?,
    );
    bake(
        ctx.engine,
        ctx.host,
        object,
        Selection {
            range: Some(range),
            ..Default::default()
        },
        request.overwrite,
    )
}

pub(super) fn native_clear(ctx: &mut NativeContext<'_>, name: &str) -> Result<usize> {
    let object = ctx.engine.find(Kind::Object, name)?;
    clear(ctx.engine, ctx.host, object, Selection::default())
}

#[cfg(feature = "script")]
fn objects(call: &HostIoCall<'_>) -> Result<Vec<Handle>> {
    if call.kwargs.get("selected").is_some_and(|v| !v.is_boolean()) {
        return Err(bad("selected expects a boolean"));
    }
    let selected = call
        .kwargs
        .get("selected")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if selected {
        if let Some(names) = call
            .overrides
            .get("selected_objects")
            .or_else(|| call.overrides.get("selected_editable_objects"))
            .and_then(Value::as_array)
        {
            return names
                .iter()
                .map(|name| {
                    Ok(call.engine.find(
                        Kind::Object,
                        name.as_str()
                            .ok_or_else(|| bad("invalid selected object"))?,
                    )?)
                })
                .collect();
        }
        return Ok(call.engine.selected_objects()?);
    }
    if let Some(name) = call
        .kwargs
        .get("name")
        .or_else(|| call.overrides.get("object"))
        .or_else(|| call.overrides.get("active_object"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(vec![call.engine.find(Kind::Object, name)?]);
    }
    if let Some(uid) = call
        .kwargs
        .get("session_uid")
        .and_then(Value::as_i64)
        .filter(|&i| i != 0)
    {
        let scene = call.engine.active_scene()?;
        let object = call
            .engine
            .collection_items(scene, "objects")?
            .into_iter()
            .find(|&h| {
                call.engine
                    .value(h)
                    .is_ok_and(|v| v.int("id.session_uid") == uid)
            })
            .ok_or_else(|| bad("unknown object session_uid"))?;
        return Ok(vec![object]);
    }
    Ok(call.engine.active_object().into_iter().collect())
}

#[cfg(feature = "script")]
fn check_keys(call: &HostIoCall<'_>, allowed: &[&str]) -> Result<()> {
    if let Some(unknown) = call.kwargs.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(bad(format!("unknown bake operator argument {unknown}")));
    }
    Ok(())
}

#[cfg(feature = "script")]
fn apply(call: &mut HostIoCall<'_>, single: bool, clear_cache: bool) -> Result<Value> {
    check_keys(
        call,
        if single {
            &["modifier_name", "bake_id", "session_uid", "name"]
        } else {
            &["selected"]
        },
    )?;
    let selection = if single {
        let name = call.kwargs.get("modifier_name").map_or(Ok(""), |v| v.as_str().ok_or_else(|| bad("modifier_name expects a string")))?;
        let id = call.kwargs.get("bake_id").map_or(Ok(0), |v| {
            v.as_i64().and_then(|id| i32::try_from(id).ok()).ok_or_else(|| bad("bake_id expects an integer"))
        })?;
        if name.is_empty()
            || (!call.kwargs.get("name").and_then(Value::as_str).is_some_and(|v| !v.is_empty())
                && !call.kwargs.get("session_uid").and_then(Value::as_i64).is_some_and(|v| v != 0))
        {
            return Ok(json!({"status":"CANCELLED"}));
        }
        Selection { modifier: Some(name), id: Some(id.max(0)), ..Default::default() }
    } else {
        Selection {
            simulation_only: !clear_cache,
            ..Default::default()
        }
    };
    let objects = if single {
        let uid = call.kwargs.get("session_uid").and_then(Value::as_i64).unwrap_or(0);
        let object = if uid != 0 {
            call.engine.items(Kind::Object).into_iter().find(|&object| {
                call.engine.value(object).is_ok_and(|o| o.int("id.session_uid") == uid)
            })
        } else {
            call.kwargs.get("name").and_then(Value::as_str).and_then(|name| call.engine.find(Kind::Object, name).ok())
        };
        let Some(object) = object else { return Ok(json!({"status":"CANCELLED"})); };
        if !call.engine.modifiers(object)?.into_iter().any(|modifier| call.engine.value(modifier)
            .is_ok_and(|m| m.ty() == "NodesModifierData" && Some(m.string("modifier.name")) == selection.modifier)) {
            return Ok(json!({"status":"CANCELLED"}));
        }
        vec![object]
    } else {
        objects(call)?
    };
    let completed_clear = clear_cache && !objects.is_empty();
    let mut touched = 0;
    let mut host = ScriptHost {
        jail: call.jail,
        files: &mut *call.files,
    };
    for object in objects {
        touched += if clear_cache {
            clear(call.engine, &mut host, object, selection)?
        } else {
            bake(call.engine, &mut host, object, selection, true)?
                .0
                .len()
        };
    }
    Ok(json!({"status":if completed_clear || touched > 0 {"FINISHED"} else {"CANCELLED"}}))
}

#[cfg(feature = "script")]
pub(crate) fn bpy_bake(call: &mut HostIoCall<'_>) -> Result<Value> {
    apply(call, false, false)
}
#[cfg(feature = "script")]
pub(crate) fn bpy_delete(call: &mut HostIoCall<'_>) -> Result<Value> {
    apply(call, false, true)
}
#[cfg(feature = "script")]
pub(crate) fn bpy_bake_single(call: &mut HostIoCall<'_>) -> Result<Value> {
    apply(call, true, false)
}
#[cfg(feature = "script")]
pub(crate) fn bpy_delete_single(call: &mut HostIoCall<'_>) -> Result<Value> {
    apply(call, true, true)
}
#[cfg(feature = "script")]
pub(crate) fn bpy_calculate(call: &mut HostIoCall<'_>) -> Result<Value> {
    check_keys(call, &["selected"])?;
    if !call.overrides.get("operator_context").and_then(Value::as_str).is_some_and(|context| context.starts_with("INVOKE")) {
        return Ok(json!({"status":"PASS_THROUGH"}));
    }
    let scene = call.engine.active_scene()?;
    let row = call.engine.value(scene)?;
    let first = row.int("r.sfra") as i32;
    let current = row.int("r.cfra") as i32;
    let subframe = row.float("r.subframe");
    let mut simulated = Vec::new();
    for object in objects(call)? {
        if call.engine.value(object)?.ptr("id.lib") == 0 && call.engine.simzone_has_bakes(object)? {
            call.engine.simzone_forget(object);
            simulated.push(object);
        }
    }
    if simulated.is_empty() { return Ok(json!({"status":"CANCELLED"})); }
    let result = (|| -> Result<()> {
        let mut warnings = Vec::new();
        for frame in first..=current {
            call.engine.frame_set(frame)?;
            for &object in &simulated {
                call.engine.evaluated_polygon_mesh(object, &mut warnings)?;
                if !warnings.is_empty() { return Err(bad(warnings.join("; "))); }
            }
        }
        Ok(())
    })();
    call.engine.frame_set_subframe(current, subframe)?;
    result?;
    Ok(json!({"status":"FINISHED"}))
}
