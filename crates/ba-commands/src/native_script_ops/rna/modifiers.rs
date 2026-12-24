//! Object modifier collection RNA.

use super::{
    Handle, Host, HostValue, Plain, Rna, RnaRef, Run, ShimError, number, record_of, step, text,
    to_json, wrap_record,
};

pub(super) const PLAIN: &[(&str, Plain)] = &[
    ("modmove", move_to),
    ("modactive", active),
    ("modpin", pin),
    ("hookindices", hook_indices),
    ("uvprojector", uv_projector),
];

fn owner(run: &Run<'_>, args: &[HostValue]) -> Rna<Handle> {
    match run.refs.get(number(args, 0)?)? {
        RnaRef::Children(object, key)
            if key == "modifiers" && run.engine.value(object)?.ty() == "Object" =>
        {
            Ok(object)
        }
        _ => Err(ShimError::invalid(
            "expected an object's modifier collection",
        )),
    }
}

fn index(args: &[HostValue], arg: usize) -> Rna<usize> {
    let i = number(args, arg)?;
    if i.fract() != 0.0 || !(0.0..=i32::MAX as f64).contains(&i) {
        return Err(ShimError::range(
            "modifier index must be a non-negative integer",
        ));
    }
    Ok(i as usize)
}

fn move_to(args: Vec<HostValue>) -> Host {
    step("modifiers.move", |run| {
        let object = owner(run, &args)?;
        run.engine
            .move_modifier(object, index(&args, 1)?, index(&args, 2)?)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn active(args: Vec<HostValue>) -> Host {
    step("modifiers.active", |run| {
        let object = owner(run, &args)?;
        if let Some(arg) = args.get(1) {
            let value = if matches!(arg, HostValue::Null) {
                None
            } else {
                Some(record_of(run, Some(arg))?)
            };
            run.engine.set_active_modifier(object, value)?;
            run.touched = true;
            return Ok(HostValue::Undefined);
        }
        Ok(match run.engine.active_modifier(object)? {
            Some(h) => wrap_record(run, h),
            None => HostValue::Number(-1.0),
        })
    })
}

fn pin(args: Vec<HostValue>) -> Host {
    step("Modifier.use_pin_to_last", |run| {
        let modifier = record_of(run, args.first())?;
        if let Some(value) = args.get(1) {
            let HostValue::Bool(pinned) = value else {
                return Err(ShimError::value("use_pin_to_last: expected a boolean"));
            };
            run.engine.set_modifier_pin_last(modifier, *pinned)?;
            run.touched = true;
            return Ok(HostValue::Undefined);
        }
        Ok(HostValue::Bool(run.engine.modifier_pin_last(modifier)?))
    })
}

fn hook_indices(args: Vec<HostValue>) -> Host {
    step("HookModifier.vertex_indices_set", |run| {
        let modifier = record_of(run, args.first())?;
        let value = to_json(
            args.get(1)
                .ok_or_else(|| ShimError::value("expected an index sequence"))?,
        )?;
        let indices = value
            .as_array()
            .ok_or_else(|| ShimError::value("expected an index sequence"))?
            .iter()
            .map(|v| {
                v.as_f64()
                    .filter(|i| i.fract() == 0. && (0.0..=i32::MAX as f64).contains(i))
                    .map(|i| i as i32)
                    .ok_or_else(|| ShimError::value("expected non-negative vertex indices"))
            })
            .collect::<Rna<Vec<_>>>()?;
        run.engine.set_hook_vertex_indices(modifier, &indices)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn uv_projector(args: Vec<HostValue>) -> Host {
    step("UVProjectModifier.projectors", |run| {
        let modifier = record_of(run, args.first())?;
        let index = index(&args, 1)?;
        if let Some(arg) = args.get(2) {
            let value = if matches!(arg, HostValue::Null) {
                None
            } else {
                Some(record_of(run, Some(arg))?)
            };
            run.engine.set_uv_projector(modifier, index, value)?;
            run.touched = true;
            return Ok(HostValue::Undefined);
        }
        Ok(match run.engine.uv_projector(modifier, index)? {
            Some(h) => wrap_record(run, h),
            None => HostValue::Number(-1.0),
        })
    })
}

pub(super) fn create(
    run: &mut Run<'_>,
    owner: &Handle,
    key: &str,
    args: &[HostValue],
) -> Rna<Option<Handle>> {
    if key != "modifiers" {
        return Ok(None);
    }
    let name = text(args, 1)?;
    let kind = text(args, 2)?;
    run.engine
        .add_object_modifier(*owner, &kind, Some(&name))
        .map(Some)
}

pub(super) fn remove(run: &mut Run<'_>, owner: Handle, key: &str, item: Handle) -> Rna<bool> {
    if key != "modifiers" {
        return Ok(false);
    }
    run.engine.remove_object_modifier(owner, item)?;
    Ok(true)
}

pub(super) fn clear(run: &mut Run<'_>, owner: Handle, key: &str) -> Rna<bool> {
    if key != "modifiers" {
        return Ok(false);
    }
    for item in run.engine.modifiers(owner)?.into_iter().rev() {
        run.engine.remove_object_modifier(owner, item)?;
    }
    Ok(true)
}

pub(super) fn item_named(run: &Run<'_>, owner: Handle, name: &str) -> Rna<Option<Handle>> {
    // A modifier's name is in its shared ModifierData header, not on the concrete record.
    run.engine.modifier_named(owner, name)
}
