use super::{
    Handle, Host, HostValue, Kind, Rna, RnaRef, Run, ShimError, number, optional_text, step, text,
    wrap_record,
};

pub(super) const PLAIN: &[(&str, fn(Vec<HostValue>) -> Host)] = &[
    ("particleFrame", frame),
    ("particleEmitterValues", emitter_values),
    ("particleActive", active),
    ("particleSetActive", set_active),
    ("particleTextureSlots", texture_slots),
    ("particleTextureSlotCreate", texture_slot_create),
    ("particleTextureSlotClear", texture_slot_clear),
];
pub(super) fn create_texture(run: &mut Run<'_>, args: &[HostValue]) -> Rna<Handle> {
    let name = text(args, 1)?;
    let kind = optional_text(args, 2)
        .or_else(|| {
            args.get(2)
                .and_then(|arg| arg.get("type"))
                .and_then(|arg| match arg {
                    HostValue::String(s) => Some(s.to_string()),
                    _ => None,
                })
        })
        .ok_or_else(|| ShimError::value("D.textures.new requires a texture type"))?;
    run.engine.transaction(|engine| {
        let tex = engine.create(Kind::Texture, &name)?;
        engine.set_json(tex, "type", serde_json::json!(kind))?;
        Ok(tex)
    })
}

fn texture_slots(args: Vec<HostValue>) -> Host {
    step("ParticleSettings.texture_slots", |run| {
        let part = run.refs.record(number(&args, 0)?)?;
        let records = run.engine.particle_texture_slots(part)?;
        Ok(HostValue::array(records.into_iter().map(|slot| {
            slot.map_or(HostValue::Null, |h| wrap_record(run, h))
        })))
    })
}
fn slot_index(args: &[HostValue]) -> Rna<usize> {
    let i = number(args, 1)?;
    if i.fract() != 0. || !(0. ..18.).contains(&i) {
        return Err(ShimError::range("particle texture slot index out of range"));
    }
    Ok(i as usize)
}
fn texture_slot_create(args: Vec<HostValue>) -> Host {
    step("ParticleSettings.texture_slots.create", |run| {
        let part = run.refs.record(number(&args, 0)?)?;
        let index = match args.get(1) {
            None | Some(HostValue::Undefined) => None,
            _ => Some(slot_index(&args)?),
        };
        let slot = run.engine.particle_texture_slot_create(part, index)?;
        run.touched = true;
        Ok(wrap_record(run, slot))
    })
}
fn texture_slot_clear(args: Vec<HostValue>) -> Host {
    step("ParticleSettings.texture_slots.clear", |run| {
        let part = run.refs.record(number(&args, 0)?)?;
        run.engine
            .particle_texture_slot_clear(part, slot_index(&args)?)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn frame(args: Vec<HostValue>) -> Host {
    step("ParticleSystem.particles", |run| {
        let system = run.refs.record(number(&args, 0)?)?;
        let include_hair_keys = matches!(args.get(1), Some(HostValue::Bool(true)));
        // Simulation results live on the evaluated copy; the original holds only stored particles.
        if !matches!(args.get(2), Some(HostValue::Bool(true))) && run.engine.value(system)?.ptr("particles") == 0 {
            return Ok(HostValue::from_json(&serde_json::json!({"particles": []})));
        }
        if include_hair_keys && let Some((bytes, warnings)) = run.engine.particle_rna_live_buffer(system)? {
            append_warnings(run, warnings);
            return Ok(HostValue::TypedArray(
                psychoscript::TypedArray::new(psychoscript::TypedKind::F32, bytes).expect("whole particle words"),
            ));
        }
        if include_hair_keys {
            use ba_core::dom::ParticleRnaFrame;
            let (data, warnings) = run.engine.particle_rna_data(system, None)?;
            append_warnings(run, warnings);
            return Ok(match data {
                ParticleRnaFrame::Rows(rows) => HostValue::from_json(&rows),
                ParticleRnaFrame::Hair { parents, keys } => {
                    let words = |bytes| HostValue::TypedArray(
                        psychoscript::TypedArray::new(psychoscript::TypedKind::F32, bytes).expect("whole hair words"),
                    );
                    HostValue::object([("hair_parents", words(parents)), ("hair_keys", words(keys))])
                }
            });
        }
        let (data, warnings) = run.engine.particle_frame_data(system, None)?;
        append_warnings(run, warnings);
        Ok(HostValue::from_json(&data))
    })
}

fn append_warnings(run: &mut Run<'_>, warnings: Vec<String>) {
    for w in warnings {
        if run.warnings.len() >= 20 { break; }
        if !run.warnings.contains(&w) { run.warnings.push(w); }
    }
}
fn emitter_values(args: Vec<HostValue>) -> Host {
    step("ParticleSystem.uv_on_emitter", |run| {
        let system = run.refs.record(number(&args, 0)?)?;
        let color = matches!(args.get(1), Some(HostValue::Bool(true)));
        let layer = match args.get(2) {
            None | Some(HostValue::Undefined | HostValue::Null) => None,
            _ => Some(number(&args, 2)? as usize),
        };
        let values = run.engine.particle_emitter_values(system, color, layer)?;
        Ok(HostValue::array(values.into_iter().map(|v| {
            HostValue::array(v.map(|c| HostValue::Number(f64::from(c))))
        })))
    })
}
fn active(args: Vec<HostValue>) -> Host {
    step("particle_systems.active", |run| {
        let RnaRef::Children(owner, _) = run.refs.get(number(&args, 0)?)? else {
            return Err(ShimError::invalid("expected particle systems"));
        };
        Ok(run
            .engine
            .active_particle_system(owner)?
            .map_or(HostValue::Number(-1.), |h| wrap_record(run, h)))
    })
}
fn set_active(args: Vec<HostValue>) -> Host {
    step("particle_systems.active_index", |run| {
        let RnaRef::Children(owner, _) = run.refs.get(number(&args, 0)?)? else {
            return Err(ShimError::invalid("expected particle systems"));
        };
        let index = number(&args, 1)?;
        if index.fract() != 0. || index < 0. {
            return Err(ShimError::range("invalid active particle system index"));
        }
        run.engine
            .set_particle_active_index(owner, index as usize)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}
