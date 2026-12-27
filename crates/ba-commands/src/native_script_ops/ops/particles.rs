use super::{Op, Rna, Run, RunOp, Targets, choice};
use ba_core::dom::{Handle, NativeEngine, ShimError};
use serde_json::{Map, Value};
type Args = Map<String, Value>;
const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";

pub(super) const OPS: &[Op] = &[
    Op {
        id: "object.particle_system_add",
        keys: &[],
        poll: editable_object,
        run: add,
    },
    Op {
        id: "object.particle_system_remove",
        keys: &[],
        poll: editable_object,
        run: remove,
    },
    Op {
        id: "boid.rule_add",
        keys: &["type"],
        poll: |_, _, _| true,
        run: boid_add,
    },
    Op {
        id: "particle.new_target",
        keys: &[],
        poll: scene,
        run: target_add,
    },
    Op {
        id: "ptcache.free_bake",
        keys: &[],
        poll: has_cache,
        run: free,
    },
    Op {
        id: "ptcache.free_bake_all",
        keys: &[],
        poll: |engine, target, _| target.scene(engine).is_ok(),
        run: free_all,
    },
];
pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("ptcache.bake", &["bake"], has_cache, bake::<false>),
    RunOp::new("ptcache.bake_all", &["bake"], scene, bake::<true>),
];

fn scene(engine: &NativeEngine, _: &Targets, _: &str) -> bool {
    engine.active_scene().is_ok()
}
fn editable_object(engine: &NativeEngine, target: &Targets, _: &str) -> bool {
    target.active(engine).is_some_and(|h| {
        engine.value(h).is_ok_and(|ob| ob.ptr("id.lib") == 0)
    })
}
fn cache(engine: &NativeEngine, target: &Targets) -> Rna<Option<Handle>> {
    if let Some(cache) = target.point_cache { return Ok(Some(cache)); }
    if let Some(system) = target.particle_system { return engine.ptr(system, "point_cache"); }
    Ok(None)
}

pub(super) fn context_system(engine:&NativeEngine,target:&Targets)->Rna<Option<Handle>>{
    if let Some(system)=target.particle_system{return Ok(Some(system));}
    let Some((4,space))=target.area_space(engine) else{return Ok(None);};
    let space=engine.value(space)?;
    if space.int("mainb")!=7{return Ok(None);}
    let object=if space.int("flag")&2!=0 && space.ptr("pinid")!=0 {
        engine.items(ba_core::dom::Kind::Object).into_iter().find(|h|h.old()==space.ptr("pinid"))
    } else {target.active(engine)};
    object.map(|h|engine.active_particle_system(h)).transpose().map(Option::flatten)
}

fn has_cache(engine: &NativeEngine, target: &Targets, _: &str) -> bool {
    cache(engine, target).is_ok_and(|c| c.is_some_and(|h| engine.point_cache_editable(h, false)))
}
fn add(
    engine: &mut NativeEngine,
    _: &Args,
    target: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let Some(ob) = target.active(engine) else {
        return Ok(CANCELLED);
    };
    if engine.value(ob)?.int("type") == 1 {
        let m = engine.create_modifier(ob, "PARTICLE_SYSTEM", "ParticleSystem")?;
        engine.set_active_modifier(ob, Some(m))?;
    }
    Ok(FINISHED)
}
fn remove(
    engine: &mut NativeEngine,
    _: &Args,
    target: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let Some(ob) = target.active(engine) else {
        return Ok(CANCELLED);
    };
    engine.remove_active_particle_system(ob)?;
    Ok(FINISHED)
}
fn boid_add(
    engine: &mut NativeEngine,
    args: &Args,
    target: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    if target.invoked() && !args.contains_key("type") {
        return Ok("INTERFACE");
    }
    let part = if let Some(part) = target.member("particle_settings") {
        Some(part)
    } else {
        context_system(engine, target)?.map(|system| engine.ptr(system, "settings")).transpose()?.flatten()
    };
    let Some(part) = part.filter(|&h| engine.value(h).is_ok_and(|v| v.ty() == "ParticleSettings" && v.int("phystype") == 3)) else {
        return Ok(CANCELLED);
    };
    let name = choice(
        args,
        "type",
        "GOAL",
        &[
            "GOAL",
            "AVOID",
            "AVOID_COLLISION",
            "SEPARATE",
            "FLOCK",
            "FOLLOW_LEADER",
            "AVERAGE_SPEED",
            "FIGHT",
        ],
    )?;
    engine.add_particle_boid_rule(part, name)?;
    Ok(FINISHED)
}
fn target_add(
    engine: &mut NativeEngine,
    _: &Args,
    target: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let Some(ps)=context_system(engine,target)? else{return Ok(CANCELLED);};
    engine.add_particle_target(ps)?;
    Ok(FINISHED)
}
fn bake_option(args: &Args, default: bool) -> Rna<bool> {
    args.get("bake").map_or(Ok(default), |v| {
        v.as_bool()
            .ok_or_else(|| ShimError::value("bake: expected a boolean"))
    })
}

fn bake<const ALL: bool>(
    run: &mut Run<'_>, args: &Args, target: &Targets, warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    use super::physics_cache::jobs;
    let bake = bake_option(args, ALL)?;
    let scene = target.scene(run.engine)?;
    let caches = if ALL {
        run.engine.point_caches_to_bake(scene)?
    } else {
        let Some(cache) = cache(run.engine, target)? else { return Ok(CANCELLED); };
        vec![cache]
    };
    if run.engine.session_job_running("ptcache.bake") || run.engine.session_job_running("ptcache.bake_all") {
        return Err(ShimError::value("A point cache bake is already running"));
    }
    if jobs::interactive(run, target) {
        let op = if ALL { "ptcache.bake_all" } else { "ptcache.bake" };
        let work = run.engine.point_cache_bake_job(scene, caches, bake)?;
        let jail = run.jail.clone();
        return jobs::start(run.engine, op, move |control|
            jobs::confined(jail.clone(), || work(control, &mut |path, bytes| jobs::write(&jail, op, path, bytes))),
            |apply, engine| apply(engine));
    }
    let cancelled = || run.cancel.as_ref().is_some_and(|c| c());
    let files = run.commands.files();
    let mut write = |path: &std::path::Path, bytes: &[u8]| {
        let mut tracked = None;
        let result = run.jail.write("ptcache.bake", &path.to_string_lossy(), bytes, &mut |path| {
            tracked = files.before_write(path)?;
            Ok(())
        });
        if let Some(key) = tracked { files.after_write(&key); }
        let full = result.map_err(|error| ShimError::invalid(error.message))?.to_string_lossy().into_owned();
        if !run.files.contains(&full) { run.files.push(full); }
        Ok(())
    };
    for cache in caches {
        if cancelled() { break; }
        if let Err(error) = run.engine.point_cache_bake(scene, cache, bake, cancelled, &mut write, warnings) {
            if !ALL { return Err(error); }
            let owner = run.engine.point_cache_owner(cache)?;
            warnings.push(format!("'{}': {}", run.engine.value(owner)?.id_name(), error.message));
        }
    }
    Ok(FINISHED)
}

fn free(
    engine: &mut NativeEngine,
    _: &Args,
    target: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let Some(cache) = cache(engine, target)? else { return Ok(CANCELLED); };
    engine.point_cache_free(cache)?;
    Ok(FINISHED)
}
fn free_all(
    engine: &mut NativeEngine,
    _: &Args,
    target: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    engine.point_cache_free_all(target.scene(engine)?)?;
    Ok(FINISHED)
}
