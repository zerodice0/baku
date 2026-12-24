//! Cache and keyframe output from the same world replay used by viewport and rendering.
use super::{
    NativeContext, PhysicsRequest, Result, holding_frame, release_bodies, scene, world,
    world_objects,
};
use ba_core::dom::NativeEngine;
use ba_protocol::{CommandError, ErrorCode};
use serde_json::{Value, json};
use std::time::Instant;
use std::{
    collections::BTreeMap,
    path::{Component, Path},
};

type Samples = BTreeMap<String, Vec<super::xform::M4>>;

fn write_disk(
    ctx: &mut NativeContext<'_>,
    order: &[Option<String>],
    frames: &[i32],
    solved: &Samples,
    cache: (i64, i64, String, String),
) -> Result<Value> {
    use super::super::cloth::point_cache::Swap;
    let (flags, index, name, stored_path) = cache;
    let fail = |description: String| CommandError::new(ErrorCode::InvalidState, description);
    let file = ctx.engine.file_path();
    let file = Path::new(&file);
    let stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| fail("Save the .blend before writing a rigid-body disk cache".into()))?;
    let root = file
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|e| {
            fail(format!(
                "Cannot resolve the rigid-body document directory: {e}"
            ))
        })?;
    let name = if name.is_empty() {
        "RigidBodyWorld"
    } else {
        &name
    };
    let external = flags & (1 << 9) != 0;
    let relative = if external && !stored_path.is_empty() {
        stored_path
            .strip_prefix("//")
            .unwrap_or(&stored_path)
            .to_owned()
    } else {
        format!("blendcache_{stem}")
    };
    let rel = Path::new(&relative);
    if name.contains(['/', '\\', ':'])
        || rel
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(fail(
            "The rigid-body cache path must be relative to the document directory".into(),
        ));
    }
    let path = if external {
        format!("//{relative}")
    } else {
        String::new()
    };
    let expected = root.join(rel);
    let folder = ctx.host.resolve(&expected, true)?;
    if folder != expected || folder.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
        return Err(fail(
            "The rigid-body cache folder must be a directory beside the document".into(),
        ));
    }
    let index = index.max(0);
    let mut swap = Swap::default();
    let outcome = (|| {
        if !folder.is_dir() {
            swap.create_folder(&folder)?;
        }
        for (sample, &frame) in frames.iter().enumerate() {
            let expected = folder.join(format!("{name}_{frame:06}_{index:02}.bphys"));
            let target = ctx.host.resolve(&expected, true)?;
            if target != expected || target.symlink_metadata().is_ok_and(|m| !m.is_file()) {
                return Err(fail(format!(
                    "Invalid rigid-body cache frame path: {}",
                    target.display()
                )));
            }
            swap.announce(ctx.host, &target)?;
            let bytes = NativeEngine::rigid_disk_frame(order, sample, solved)?;
            swap.stage(&target, &bytes)?;
        }
        swap.install()?;
        ctx.engine.rigid_stamp_disk_cache(
            name,
            &path,
            index,
            frames[0],
            *frames.last().unwrap(),
            order.len(),
            external,
        )?;
        Ok(json!({"directory": folder, "name": name, "index": index}))
    })();
    swap.settle(ctx.host, outcome.is_ok());
    outcome
}

fn solve(
    engine: &NativeEngine,
    frames: &[i32],
    objects: &[String],
    use_baked: bool,
) -> Result<Samples> {
    let mut warnings = Vec::new();
    let solved = engine.rigid_frames_from_world(frames, use_baked, &mut warnings);
    warnings.sort();
    warnings.dedup();
    if !warnings.is_empty() {
        let message = format!(
            "The rigid-body world could not be fully evaluated: {}",
            warnings.join("; ")
        );
        return Err(CommandError::new(ErrorCode::InvalidState, message)
            .with_details(json!({"warnings":warnings})));
    }
    for name in objects {
        if !solved
            .get(name)
            .is_some_and(|poses| poses.len() == frames.len())
        {
            return Err(CommandError::new(
                ErrorCode::InvalidState,
                format!("Object '{name}': no complete rigid-body transform samples"),
            ));
        }
    }
    Ok(solved)
}

fn write_keys(
    engine: &mut NativeEngine,
    frames: &[i64],
    objects: &[String],
    solved: &Samples,
    hold: Option<i64>,
) -> Result<Value> {
    let keys = scene::write_transform_keys(engine, objects, frames, solved, hold)
        .map_err(|error| error.with_details(json!({"mutated":true})))?;
    release_bodies(engine, objects, frames)
        .map_err(|error| error.with_details(json!({"mutated":true})))?;
    Ok(keys)
}

pub(crate) fn keyframes(
    engine: &mut NativeEngine,
    frames: &[i64],
    objects: &[String],
) -> Result<Value> {
    if frames.len() > 16384 {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            "Rigid-body bake exceeds the 16384-frame limit",
        ));
    }
    let sample: Vec<_> = frames.iter().map(|&frame| frame as i32).collect();
    let solved = solve(engine, &sample, objects, true)?;
    write_keys(engine, frames, objects, &solved, None)
}

pub(in crate::native_physics_bake_ops) fn run(
    ctx: &mut NativeContext<'_>,
    request: &PhysicsRequest,
    objects: &[String],
    to_keyframes: bool,
) -> Result<Value> {
    let started = Instant::now();
    if !request.overwrite && world(ctx.engine)?.is_some_and(|world| world.baked) {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            "The rigid-body cache is already baked",
        )
        .with_hint("Set overwrite: true to replace it."));
    }
    let count = (request.frame_end - request.frame_start) / request.frame_step + 1;
    if count > 16384 || request.frame_end - request.frame_start >= 16384 {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            "Rigid-body bake exceeds the 16384-frame limit",
        ));
    }
    let frames = request.frames();
    let names = world_objects(ctx.engine);
    let order = if to_keyframes {
        Vec::new()
    } else {
        ctx.engine.rigid_cache_order()
    };
    let mut disk = None;
    let sample: Vec<_> = if to_keyframes {
        frames.iter().map(|&frame| frame as i32).collect()
    } else {
        let missing =
            || CommandError::new(ErrorCode::InvalidState, "No rigid-body world point cache");
        let world = ctx
            .engine
            .ptr(ctx.engine.active_scene()?, "rigidbody_world")?
            .ok_or_else(missing)?;
        let cache = ctx.engine.ptr(world, "point_cache")?.ok_or_else(missing)?;
        let cache = ctx.engine.value(cache)?;
        let flags = cache.int("flag");
        if flags & ((1 << 6) | (1 << 9)) != 0 {
            disk = Some((
                flags,
                cache.int("index"),
                cache.string("name").to_owned(),
                cache.string("path").to_owned(),
            ));
        }
        let start = cache.int("startframe").min(request.frame_start);
        let end = request.frame_end;
        if start < 1
            || end - start >= 16384
            || ((end - start + 1) as usize).saturating_mul(order.len()) > 2_000_000
        {
            return Err(CommandError::new(
                ErrorCode::InvalidState,
                "The rigid-body cache exceeds its frame or sample limit",
            ));
        }
        (start as i32..=end as i32).collect()
    };
    let solved = solve(ctx.engine, &sample, objects, to_keyframes)?;
    if ctx.host.cancelled() {
        return Err(CommandError::new(
            ErrorCode::JobCancelled,
            "The rigid bake was cancelled",
        ));
    }
    let mut disk_result = Value::Null;
    let keys = if to_keyframes {
        let hold = holding_frame(ctx.engine, frames[0]);
        write_keys(ctx.engine, &frames, objects, &solved, hold)?
    } else {
        if let Some(disk) = disk {
            disk_result = write_disk(ctx, &order, &sample, &solved, disk)?;
        } else {
            ctx.engine.rigid_store_cache(&order, &sample, &solved)?;
        }
        Value::Null
    };
    let mut result = json!({
        "count": 1,
        "baked": [{"object": names.first().cloned().unwrap_or_default(), "objects": names,
            "kind": "RIGIDBODY", "frame_start": sample[0], "frame_end": sample[sample.len()-1],
            "frame_count": sample.len(), "elapsed_ms": super::super::round_ms(started.elapsed().as_secs_f64()*1000.)}],
        "skipped": [], "errors": [], "frame_start": request.frame_start,
        "frame_end": request.frame_end, "frame_step": request.frame_step, "total_frames": count,
        "solver": "CPU",
    });
    if !disk_result.is_null() {
        result["baked"][0]["disk_cache"] = disk_result;
    }
    if to_keyframes {
        for property in ["keys_inserted", "keyed", "keyed_frames"] {
            result[property] = keys[property].clone();
        }
    }
    Ok(result)
}
