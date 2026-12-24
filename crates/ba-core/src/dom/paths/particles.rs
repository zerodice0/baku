use super::{Handle, Kind, NativeEngine, Result, ShimError, TargetCheck, Value, is_pointer_field};

pub(super) fn computed_pointer(
    engine: &NativeEngine,
    h: Handle,
    value: Value<'_>,
    key: &str,
) -> Result<Option<Option<Handle>>> {
    let address = match (value.ty(), key) {
        ("ParticleSettings", "active_texture") => {
            let index = value.int("texact") as usize;
            engine
                .particle_texture_slots(h)?
                .get(index)
                .copied()
                .flatten()
                .map(|slot| engine.value(slot).map(|r| r.ptr("tex")))
                .transpose()?
                .unwrap_or(0)
        }
        ("ParticleSettings", "active_instanceweight") => value
            .list("dupliweights")
            .find(|item| item.int("flag") & 1 != 0)
            .map_or(0, |item| item.old()),
        ("ParticleSystem", "active_particle_target") => value
            .list("targets")
            .find(|item| item.int("flag") & 1 != 0)
            .map_or(0, |item| item.old()),
        ("ParticleInstanceModifierData", "particle_system") => {
            let index = value.int("psys");
            let target = engine.ptr(h, "object")?;
            return Ok(Some(match target {
                Some(object) if index > 0 => engine
                    .collection_items(object, "particle_systems")?
                    .get(index as usize - 1)
                    .copied(),
                _ => None,
            }));
        }
        _ => return Ok(None),
    };
    Ok(Some(if address == 0 {
        None
    } else {
        Some(engine.paths_pointer_target_handle(h.owner(), address)?)
    }))
}

pub(super) fn set_active_texture(
    engine: &mut NativeEngine,
    h: Handle,
    target: Option<Handle>,
) -> Result<()> {
    engine.writable(h)?;
    let index = engine.value(h)?.int("texact") as usize;
    match target {
        Some(target) => {
            if engine.kind(target)? != Kind::Texture {
                return Err(ShimError::value("active_texture expects a Texture"));
            }
            let slot = match engine
                .particle_texture_slots(h)?
                .get(index)
                .copied()
                .flatten()
            {
                Some(slot) => slot,
                None => engine.particle_texture_slot_create(h, Some(index))?,
            };
            engine.set_ptr(slot, "texture", Some(target))
        }
        None => engine.particle_texture_slot_clear(h, index),
    }
}

pub(super) fn set_instance_system(
    engine: &mut NativeEngine,
    h: Handle,
    target: Option<Handle>,
) -> Result<()> {
    engine.writable(h)?;
    let Some(object) = engine.ptr(h, "object")? else {
        return Ok(());
    };
    let index = match target {
        None => 1,
        Some(target) => {
            engine
                .collection_items(object, "particle_systems")?
                .iter()
                .position(|item| *item == target)
                .ok_or_else(|| {
                    ShimError::value(
                        "particle system must belong to the instance modifier's object",
                    )
                })?
                + 1
        }
    };
    engine.edit(|edit| edit.int(h.key, "psys", index as i64))?;
    engine.warn_stored_rna(h, "particle_system")
}

pub(super) fn pointer_field(value: Value<'_>, name: &str) -> Option<String> {
    let field = match (value.ty(), name) {
        ("ParticleSystem", "settings") => "part",
        ("ParticleSettings", "instance_object") => "dup_ob",
        ("ParticleSystem", "point_cache") => "pointcache",
        ("ParticleSettings", "force_field_1") => "pd",
        ("ParticleSettings", "force_field_2") => "pd2",
        ("MTex" | "PartDeflect", "texture") => "tex",
        ("Tex", "image") => "ima",
        ("ParticleSystemModifierData", "particle_system") => "psys",
        ("ParticleInstanceModifierData", "object") => "ob",
        ("Object", "field" | "collision") => "pd",
        ("EffectorWeights", "collection") => "group",
        ("ParticleTarget" | "BoidRuleGoalAvoid" | "BoidRuleFollowLeader", "object") => "ob",
        _ => return None,
    };
    is_pointer_field(value, field).then(|| field.to_owned())
}

pub(super) fn pointer_check(ty: &str, name: &str) -> Option<(TargetCheck, bool)> {
    let kinds: &'static [Kind] = match (ty, name) {
        ("ParticleSystem", "settings" | "part") => &[Kind::ParticleSettings],
        ("MTex" | "PartDeflect", "texture" | "tex") => &[Kind::Texture],
        ("Tex", "image" | "ima") => &[Kind::Image],
        ("MTex", "object") => &[Kind::Object],
        ("ParticleInstanceModifierData", "object") => &[Kind::Object],
        ("ParticleSettings", "instance_collection" | "collision_group")
        | ("EffectorWeights", "collection" | "group") => &[Kind::Collection],
        ("ParticleSettings", "instance_object")
        | ("ParticleTarget" | "BoidRuleGoalAvoid" | "BoidRuleFollowLeader", "object" | "ob") => {
            &[Kind::Object]
        }
        _ => return None,
    };
    Some((TargetCheck::Kinds(kinds), false))
}

pub(super) fn items(engine: &NativeEngine, h: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
    let field = match (engine.value(h)?.ty(), key) {
        ("BoidSettings", "states") | ("BoidState", "rules") | ("ParticleSystem", "targets") => key,
        ("ParticleSettings", "instance_weights") => "dupliweights",
        _ => return Ok(None),
    };
    engine.paths_list_handles(h, field).map(Some)
}
