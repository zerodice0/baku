use super::{Op, Rna, Targets, choice, count, object_author::{flag, require_active, text}};
use ba_core::dom::NativeEngine;
use serde_json::{Map, Value};

macro_rules! fx {
    ($id:literal, $keys:expr, $run:expr) => { Op { id: concat!("object.shaderfx_", $id), keys: $keys, poll: editable, run: $run } };
}
macro_rules! segment {
    ($family:literal, $id:literal, $keys:expr, $op:ident) => { Op {
        id: concat!("object.grease_pencil_", $family, "_modifier_segment_", $id), keys: $keys, poll: editable,
        run: |e, a, t, _| segment(e, a, t, $family, Segment::$op),
    } };
}

pub(super) const OPS: &[Op] = &[
    fx!("add", &["type"], |e, a, t, _| {
        let types = ["FX_BLUR", "FX_COLORIZE", "FX_FLIP", "FX_GLOW", "FX_PIXEL", "FX_RIM", "FX_SHADOW", "FX_SWIRL", "FX_WAVE"];
        let names = ["Blur", "Colorize", "Flip", "Glow", "Pixelate", "Rim", "Shadow", "Swirl", "Wave"];
        let kind = choice(a, "type", "FX_BLUR", &types)?;
        let name = names[types.iter().position(|ty| *ty == kind).unwrap()];
        e.gp_add_effect(require_active(e, t)?, name, kind)?;
        Ok("FINISHED")
    }),
    fx!("copy", &["shaderfx"], |e, a, t, _| change_fx(e, a, t, Effect::Copy)),
    fx!("remove", &["shaderfx", "report"], |e, a, t, _| change_fx(e, a, t, Effect::Remove)),
    fx!("move_up", &["shaderfx"], |e, a, t, _| change_fx(e, a, t, Effect::Up)),
    fx!("move_down", &["shaderfx"], |e, a, t, _| change_fx(e, a, t, Effect::Down)),
    fx!("move_to_index", &["shaderfx", "index"], |e, a, t, _| change_fx(e, a, t, Effect::Index)),
    segment!("dash", "add", &["modifier"], Add),
    segment!("dash", "move", &["modifier", "type"], Move),
    segment!("dash", "remove", &["modifier", "index"], Remove),
    segment!("time", "add", &["modifier"], Add),
    segment!("time", "move", &["modifier", "type"], Move),
    segment!("time", "remove", &["modifier", "index"], Remove),
];

fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.int("type") == 30 && v.ptr("id.lib") == 0))
}

enum Effect { Copy, Remove, Up, Down, Index }
fn change_fx(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, op: Effect) -> Rna<&'static str> {
    let object = require_active(e, t)?;
    let name = text(a, "shaderfx", "")?;
    if matches!(op, Effect::Remove) { flag(a, "report", false)?; }
    let effects = e.gp_effects(object)?;
    let Some(index) = effects.iter().position(|&h| e.value(h).is_ok_and(|v| v.string("shaderfx.name") == name)) else { return Ok("CANCELLED"); };
    let effect = effects[index];
    match op {
        Effect::Copy => e.gp_copy_effect(object, effect)?,
        Effect::Remove => e.gp_remove_effect(object, effect)?,
        _ => {
            let to = match op {
                Effect::Up => index.checked_sub(1),
                Effect::Down => index.checked_add(1),
                Effect::Index => Some(count(a, "index", 0, 0, i32::MAX as u32)?),
                _ => unreachable!(),
            };
            let Some(to) = to.filter(|&i| i < effects.len()) else { return Ok("CANCELLED"); };
            e.gp_move_effect(object, index, to)?;
        }
    }
    Ok("FINISHED")
}

enum Segment { Add, Move, Remove }
fn segment(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, family: &str, op: Segment) -> Rna<&'static str> {
    let object = require_active(e, t)?;
    let name = text(a, "modifier", "")?;
    let modifier = if name.is_empty() { e.active_modifier(object)? } else { e.find_modifier(object, name).ok() };
    let Some(modifier) = modifier else { return Ok("CANCELLED"); };
    let expected = if family == "dash" { "GREASE_PENCIL_DASH" } else { "GREASE_PENCIL_TIME" };
    if e.modifier_kind(modifier)? != expected { return Ok("CANCELLED"); }
    let active = e.value(modifier)?.int("segment_active_index") as usize;
    let len = e.value(modifier)?.int("segments_num").max(0) as usize;
    match op {
        Segment::Add => e.gp_modifier_segment_insert(modifier)?,
        Segment::Remove => {
            count(a, "index", 0, 0, i32::MAX as u32)?;
            if active >= len { return Ok("CANCELLED"); }
            e.gp_modifier_segment_remove(modifier)?;
        }
        Segment::Move => {
            let direction = choice(a, "type", "UP", &["UP", "DOWN"])?;
            let to = if direction == "UP" { active.checked_sub(1) } else { active.checked_add(1).filter(|&i| i < len) };
            let Some(to) = to.filter(|_| active < len) else { return Ok("CANCELLED"); };
            e.gp_modifier_segment_move(modifier, to)?;
        }
    }
    Ok("FINISHED")
}
