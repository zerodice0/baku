use super::{Op, Rna, Targets, choice, count, object_author::{flag, require_active, text}};
use ba_core::dom::NativeEngine;
use serde_json::{Map, Value};

macro_rules! fx {
    ($id:literal, $keys:expr, $run:expr) => { Op { id: concat!("object.shaderfx_", $id), keys: $keys, poll: effect_editable, run: $run } };
}
macro_rules! segment {
    ($family:literal, $id:literal, $keys:expr, $op:ident) => { Op {
        id: concat!("object.grease_pencil_", $family, "_modifier_segment_", $id), keys: $keys,
        poll: |e, t, mode| segment_editable(e, t, mode, $family),
        run: |e, a, t, _| segment(e, a, t, $family, Segment::$op),
    } };
}

pub(super) const OPS: &[Op] = &[
    fx!("add", &["type"], |e, a, t, _| {
        let types = ["FX_BLUR", "FX_COLORIZE", "FX_FLIP", "FX_GLOW", "FX_PIXEL", "FX_RIM", "FX_SHADOW", "FX_SWIRL", "FX_WAVE"];
        let names = ["Blur", "Colorize", "Flip", "Glow", "Pixelate", "Rim", "Shadow", "Swirl", "Wave"];
        let kind = choice(a, "type", "FX_BLUR", &types)?;
        if t.invoked() { return Ok("INTERFACE"); }
        let object = require_active(e, t)?;
        if e.value(object)?.int("type") != 30 { return Ok("CANCELLED"); }
        let name = names[types.iter().position(|ty| *ty == kind).unwrap()];
        e.gp_add_effect(object, name, kind)?;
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

fn effect_editable(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| {
        v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0
            && (ba_blend::scene::object_restrict_bits(v) & 1 == 0 || mode == "EDIT")
    }))
}

fn segment_editable(e: &NativeEngine, t: &Targets, mode: &str, family: &str) -> bool {
    if mode.starts_with("EDIT") || t.member("edit_object").is_some() {return false;}
    let expected=segment_kind(family);
    let contextual=t.member("modifier").filter(|&m|e.modifier_kind(m).is_ok_and(|kind|kind==expected));
    let object=contextual.and_then(|m|e.document().get(m.owner()))
        .or_else(||t.active(e).and_then(|ob|e.value(ob).ok()));
    let Some(object)=object.filter(|ob|ob.ptr("id.lib")==0) else{return false;};
    if object.ptr("id.override_library")==0 {return true;}
    let modifier=contextual.or_else(||t.active(e).and_then(|ob|e.active_modifier(ob).ok().flatten()));
    modifier.and_then(|m|e.value(m).ok()).is_some_and(|m|m.int("modifier.flag")&1!=0)
}

enum Effect { Copy, Remove, Up, Down, Index }
fn change_fx(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, op: Effect) -> Rna<&'static str> {
    let object = require_active(e, t)?;
    if e.value(object)?.int("type") != 30 { return Ok("CANCELLED"); }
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

fn segment_kind(family: &str) -> &'static str {
    if family=="dash" {"GREASE_PENCIL_DASH"}else{"GREASE_PENCIL_TIME"}
}

fn segment(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, family: &str, op: Segment) -> Rna<&'static str> {
    let Some(object)=t.active(e) else{return Ok("CANCELLED");};
    let name=text(a,"modifier","")?;
    let modifier=if t.invoked() && !a.contains_key("modifier") {
        t.member("modifier").filter(|m|m.owner()==object.old())
    }else{
        e.find_modifier(object,name).ok()
    };
    let Some(modifier)=modifier else{return Ok("CANCELLED");};
    if e.modifier_kind(modifier)? != segment_kind(family) {return Ok("CANCELLED");}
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
