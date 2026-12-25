//! Object and bone constraint stack operations.

use super::data_blocks::{operator_bool, operator_int, operator_string};
use super::{Handle, Kind, Map, NativeEngine, Op, Rna, Targets, Value, choice};

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const CONSTRAINT: &[&str] = &["constraint", "owner"];

pub(super) const OPS: &[Op] = &[
    Op { id: "constraint.delete", keys: &["constraint", "owner", "report"], poll: editable, run: delete },
    Op { id: "constraint.move_down", keys: CONSTRAINT, poll: editable, run: move_relative::<1> },
    Op { id: "constraint.move_up", keys: CONSTRAINT, poll: editable, run: move_relative::<-1> },
    Op { id: "constraint.move_to_index", keys: &["constraint", "owner", "index"], poll: editable, run: move_to_index },
    Op { id: "constraint.stretchto_reset", keys: CONSTRAINT, poll: editable_with_override, run: reset_length::<true> },
    Op { id: "constraint.limitdistance_reset", keys: CONSTRAINT, poll: editable_with_override, run: reset_length::<false> },
];

fn active_object(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.active(e).or_else(|| {
        let name = e.document().get(t.constraint?.owner())?.id_name();
        e.find(Kind::Object, name).ok()
    })
}

fn editable_with_override(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let object = t.constraint.and_then(|c| e.document().get(c.owner()))
        .or_else(|| active_object(e, t).and_then(|o| e.value(o).ok()));
    object.is_some_and(|v| v.ty() == "Object" && v.ptr("id.lib") == 0)
}

fn editable(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    // BKE treats inherited constraints of a library override as read-only.
    const CONSTRAINT_OVERRIDE_LIBRARY_LOCAL: i64 = 1 << 11;
    editable_with_override(e, t, mode) && t.constraint.is_none_or(|constraint| {
        e.document().get(constraint.owner()).is_none_or(|v| v.ptr("id.override_library") == 0)
            || e.value(constraint).is_ok_and(|v| v.int("flag") & CONSTRAINT_OVERRIDE_LIBRARY_LOCAL != 0)
    })
}

fn owner(e: &NativeEngine, kw: &Map<String, Value>, t: &Targets) -> Rna<Option<Handle>> {
    let ty = choice(kw, "owner", "OBJECT", &["OBJECT", "BONE"])?;
    let Some(ob) = active_object(e, t) else { return Ok(None); };
    if ty == "OBJECT" { return Ok(Some(ob)); }
    if let Some(bone) = t.active_pose_bone {
        return Ok((bone.owner() == ob.old()).then_some(bone));
    }
    let Some(pose) = e.ptr(ob, "pose")? else { return Ok(None); };
    let record = e.value(ob)?;
    if record.int("mode") & 64 == 0 { return Ok(None); }
    let Some(bone) = record.follow("data").and_then(|a| a.follow("act_bone")) else { return Ok(None); };
    Ok(e.collection_items(pose, "bones")?.into_iter()
        .find(|&b| e.value(b).is_ok_and(|v| v.string("name") == bone.string("name"))))
}

fn constraint(e: &NativeEngine, kw: &Map<String, Value>, list: &[Handle]) -> Rna<Option<usize>> {
    let name = operator_string(kw, "constraint", "")?;
    let name = &name[..name.floor_char_boundary(name.len().min(63))];
    Ok(list.iter().position(|&h| e.value(h).is_ok_and(|v| v.string("name") == name)))
}

fn delete(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    operator_bool(kw, "report", false)?;
    let Some(owner) = owner(e, kw, t)? else { return Ok(CANCELLED); };
    let list = e.constraints(owner)?;
    let Some(i) = constraint(e, kw, &list)? else { return Ok(CANCELLED); };
    e.remove_constraint(owner, list[i])?;
    Ok(FINISHED)
}

fn move_relative<const STEP: isize>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(owner) = owner(e, kw, t)? else { return Ok(CANCELLED); };
    let list = e.constraints(owner)?;
    let Some(i) = constraint(e, kw, &list)? else { return Ok(CANCELLED); };
    let Some(dest) = i.checked_add_signed(STEP).filter(|&dest| dest < list.len()) else { return Ok(CANCELLED); };
    e.move_constraint(owner, i, dest)?;
    Ok(FINISHED)
}

fn move_to_index(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let dest = operator_int(kw, "index", 0)?.max(0) as usize;
    let Some(owner) = owner(e, kw, t)? else { return Ok(CANCELLED); };
    let list = e.constraints(owner)?;
    let Some(i) = constraint(e, kw, &list)? else { return Ok(CANCELLED); };
    if dest < list.len() && dest != i { e.move_constraint(owner, i, dest)?; }
    Ok(FINISHED)
}

fn reset_length<const STRETCH: bool>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(owner) = owner(e, kw, t)? else { return Ok(CANCELLED); };
    let list = e.constraints(owner)?;
    let Some(i) = constraint(e, kw, &list)? else { return Ok(CANCELLED); };
    let (kind, field) = if STRETCH { ("STRETCH_TO", "rest_length") } else { ("LIMIT_DISTANCE", "distance") };
    if e.constraint_kind(list[i])? != kind { return Ok(CANCELLED); }
    e.set_f64(list[i], field, 0.)?;
    Ok(FINISHED)
}
