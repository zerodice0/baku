use super::{Op, Rna, Targets, choice};
use ba_core::dom::{Handle, NativeEngine, ShimError};
use serde_json::{Map, Value};
type Args = Map<String, Value>;
const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";

pub(super) const OPS: &[Op] = &[
    Op {
        id: "object.particle_system_add",
        keys: &[],
        poll: mesh,
        run: add,
    },
    Op {
        id: "object.particle_system_remove",
        keys: &[],
        poll: has_system,
        run: remove,
    },
    Op {
        id: "boid.rule_add",
        keys: &["type"],
        poll: has_system,
        run: boid_add,
    },
    Op {
        id: "particle.new_target",
        keys: &[],
        poll: has_system,
        run: target_add,
    },
    Op {
        id: "ptcache.bake",
        keys: &["bake"],
        poll: has_system,
        run: bake,
    },
    Op {
        id: "ptcache.bake_all",
        keys: &["bake"],
        poll: scene,
        run: bake_all,
    },
    Op {
        id: "ptcache.free_bake",
        keys: &[],
        poll: has_system,
        run: free,
    },
    Op {
        id: "ptcache.free_bake_all",
        keys: &[],
        poll: scene,
        run: free_all,
    },
];
fn scene(engine: &NativeEngine, _: &Targets, _: &str) -> bool {
    engine.active_scene().is_ok()
}
fn mesh(engine: &NativeEngine, target: &Targets, mode: &str) -> bool {
    mode == "OBJECT"
        && target.active(engine).is_some_and(|h| {
            engine
                .value(h)
                .is_ok_and(|ob| ob.int("type") == 1 && ob.ptr("id.lib") == 0)
        })
}
fn system(engine: &NativeEngine, target: &Targets) -> Rna<Option<Handle>> {
    if let Some(cache) = target.point_cache {
        let owner = engine
            .items(ba_core::dom::Kind::Object)
            .into_iter()
            .find(|h| h.old() == cache.owner());
        if let Some(owner) = owner {
            for h in engine.collection_items(owner, "particle_systems")? {
                if engine.ptr(h, "point_cache")? == Some(cache) {
                    return Ok(Some(h));
                }
            }
        }
        return Ok(None);
    }
    if let Some(system) = target.particle_system {
        return Ok(Some(system));
    }
    target
        .active(engine)
        .map(|h| engine.active_particle_system(h))
        .transpose()
        .map(Option::flatten)
}
fn has_system(engine: &NativeEngine, target: &Targets, _: &str) -> bool {
    system(engine, target).is_ok_and(|x| x.is_some())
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
    let m = engine.create_modifier(ob, "PARTICLE_SYSTEM", "ParticleSystem")?;
    engine.set_active_modifier(ob, Some(m))?;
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
    Ok(if engine.remove_active_particle_system(ob)? {
        FINISHED
    } else {
        CANCELLED
    })
}
fn boid_add(
    engine: &mut NativeEngine,
    args: &Args,
    target: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let Some(ps) = system(engine, target)? else {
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
    engine.add_particle_boid_rule(ps, name)?;
    Ok(FINISHED)
}
fn target_add(
    engine: &mut NativeEngine,
    _: &Args,
    target: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let Some(ps) = system(engine, target)? else {
        return Ok(CANCELLED);
    };
    engine.add_particle_target(ps)?;
    Ok(FINISHED)
}
fn bake_option(args: &Args, default: bool) -> Rna<bool> {
    args.get("bake").map_or(Ok(default), |v| {
        v.as_bool()
            .ok_or_else(|| ShimError::value("bake: expected a boolean"))
    })
}

fn bake(
    engine: &mut NativeEngine,
    args: &Args,
    target: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let Some(ps) = system(engine, target)? else {
        return Ok(CANCELLED);
    };
    let (_, notes) = if bake_option(args, false)? {
        engine.bake_particle_system(ps, None, || false)?
    } else {
        engine.calculate_particle_system(ps)?
    };
    warnings.extend(notes);
    Ok(FINISHED)
}
fn bake_all(
    engine: &mut NativeEngine,
    args: &Args,
    _: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let is_bake = bake_option(args, true)?;
    let mut any = false;
    for ob in super::scene_objects(engine)? {
        for ps in engine.collection_items(ob, "particle_systems")? {
            if engine
                .ptr(ps, "settings")?
                .is_some_and(|h| engine.value(h).is_ok_and(|p| p.int("type") == 2))
            {
                if engine.value(ps)?.int("flag") & 4 != 0 {
                    warnings.push(format!(
                        "Object '{}': hair dynamics cache is not evaluated",
                        engine.value(ob)?.id_name()
                    ));
                }
                continue;
            }
            let result = if is_bake {
                engine.bake_particle_system(ps, None, || false)
            } else {
                engine.calculate_particle_system(ps)
            };
            match result {
                Ok((_, notes)) => {
                    warnings.extend(notes);
                    any = true;
                }
                Err(e) => warnings.push(format!(
                    "Object '{}': particle cache: {e}",
                    engine.value(ob)?.id_name()
                )),
            }
        }
    }
    Ok(if any { FINISHED } else { CANCELLED })
}
fn free(
    engine: &mut NativeEngine,
    _: &Args,
    target: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let Some(ps) = system(engine, target)? else {
        return Ok(CANCELLED);
    };
    Ok(if engine.free_particle_bake(ps)? {
        FINISHED
    } else {
        CANCELLED
    })
}
fn free_all(
    engine: &mut NativeEngine,
    _: &Args,
    _: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let mut any = false;
    for ob in super::scene_objects(engine)? {
        for ps in engine.collection_items(ob, "particle_systems")? {
            match engine.free_particle_bake(ps) {
                Ok(freed) => any |= freed,
                Err(e) => warnings.push(format!(
                    "Object '{}': particle cache: {e}",
                    engine.value(ob)?.id_name()
                )),
            }
        }
    }
    Ok(if any { FINISHED } else { CANCELLED })
}
