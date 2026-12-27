use super::*;

fn modifier(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("fmodifier").filter(|&h| e.value(h).is_ok_and(|v| v.ty() == "FModifier"))
}

pub(super) fn modifier_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    modifier(e, t).is_some() && t.member("fmodifier_owner").is_some_and(|h| {
        e.value(h).is_ok_and(|v| matches!(v.ty(), "FCurve" | "NlaStrip"))
    })
}

pub(super) fn envelope_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    modifier(e, t).is_some_and(|h| e.value(h).ok().and_then(|v| v.follow("data"))
        .is_some_and(|v| v.ty() == "FMod_Envelope"))
}

pub(super) fn remove_modifier(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(item) = modifier(e, t) else { return Ok(CANCELLED); };
    let Some(parent) = t.member("fmodifier_owner") else { return Ok(CANCELLED); };
    e.fmodifier_remove(parent, item)?;
    Ok(FINISHED)
}

pub(super) fn envelope_point<const ADD: bool>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(item) = modifier(e, t) else { return Ok(CANCELLED); };
    if ADD {
        let frame = e.value(t.scene(e)?)?.int("r.cfra") as f32;
        e.fmodifier_envelope_point(item, "add", 0, "", Some(frame))?;
    } else {
        let index = usize::try_from(operator_int(kw, "index", 0)?)
            .map_err(|_| ShimError::range("envelope point index"))?;
        e.fmodifier_envelope_point(item, "remove", index, "", None)?;
    }
    Ok(FINISHED)
}

fn driver(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("active_editable_fcurve").filter(|&h| {
        e.value(h).is_ok_and(|v| v.ty() == "FCurve" && v.ptr("driver") != 0)
    })
}

pub(super) fn driver_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    driver(e, t).is_some()
}

pub(super) fn driver_variable<const ADD: bool>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(curve) = driver(e, t) else { return Ok(CANCELLED); };
    if ADD {
        e.driver_variable_new(curve)?;
    } else {
        let index = usize::try_from(operator_int(kw, "index", 0)?)
            .map_err(|_| ShimError::range("driver variable index"))?;
        let variables = e.driver_variables(curve)?;
        let Some(&variable) = variables.get(index) else { return Ok(CANCELLED); };
        if !e.driver_variable_remove(variable)? { return Ok(CANCELLED); }
    }
    Ok(FINISHED)
}

pub(super) fn update_driver(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(curve) = driver(e, t) else { return Ok(CANCELLED); };
    e.editor_driver_update_dependencies(curve)?;
    Ok(FINISHED)
}
