use super::super::{data_blocks::{operator_bool, operator_int, operator_string}, pose_edit};
use super::*;

fn object(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.constraint.and_then(|h| e.document().get(h.owner()).and_then(|v| e.find(Kind::Object, v.id_name()).ok()))
        .or_else(|| t.active(e))
}

pub(super) fn edit_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    object(e, t).and_then(|h| e.value(h).ok()).is_some_and(|o| {
        o.ptr("id.lib") == 0 && (o.ptr("id.override_library") == 0 || t.constraint.is_none_or(|c| {
            e.value(c).is_ok_and(|c| c.int("flag") & (1 << 11) != 0)
        }))
    })
}

pub(super) fn clear_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    edit_poll(e, t, mode) && t.constraint.is_none_or(|c| e.object_solver_inverse_is_set(c))
}

pub(super) fn copy_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let Some(ob) = object(e, t) else { return false; };
    if let Some(c) = t.constraint && let Ok(Some(owner)) = owner_of(e, ob, c) && owner != ob {
        return selected_pose(e, t, ob).is_ok_and(|list| list.iter().any(|&p| p != owner));
    }
    t.selected(e).is_ok_and(|list| list.iter().any(|&other| ob != other))
}

fn owner_of(e: &NativeEngine, ob: Handle, c: Handle) -> Rna<Option<Handle>> {
    if e.constraints(ob)?.contains(&c) { return Ok(Some(ob)); }
    for bone in e.pose_bones(ob)? {
        if e.constraints(bone)?.contains(&c) { return Ok(Some(bone)); }
    }
    Ok(None)
}

fn resolve(e: &NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<Option<(Handle, Handle, Handle)>> {
    let Some(ob) = object(e, t) else { return Ok(None); };
    if !a.contains_key("constraint") && let Some(c) = t.constraint {
        return Ok(owner_of(e, ob, c)?.map(|owner| (ob, owner, c)));
    }
    let name = operator_string(a, "constraint", "")?;
    let name = &name[..name.floor_char_boundary(name.len().min(63))];
    let owner = match choice(a, "owner", "OBJECT", &["OBJECT", "BONE"])? {
        "OBJECT" => ob,
        _ => {
            let pose = t.active_pose_bone.filter(|h| h.owner() == ob.old()).or_else(|| {
                let value = e.value(ob).ok()?;
                if value.int("mode") & 64 == 0 { return None; }
                let bone = value.follow("data")?.follow("act_bone")?;
                e.find_pose_bone(ob, bone.string("name")).ok()
            });
            let Some(pose) = pose else { return Ok(None); };
            pose
        }
    };
    Ok(e.constraints(owner)?.into_iter().find(|&c| e.value(c).is_ok_and(|c| c.string("name") == name)).map(|c| (ob, owner, c)))
}

fn selected_pose(e: &NativeEngine, t: &Targets, source: Handle) -> Rna<Vec<Handle>> {
    if let Some(bones) = t.member_list("selected_pose_bones") {
        return Ok(bones.iter().copied().filter(|&b| e.value(b).is_ok_and(|v| v.ty() == "bPoseChannel")).collect());
    }
    let mut objects = t.selected(e)?;
    if !objects.contains(&source) { objects.push(source); }
    let mut out = Vec::new();
    for ob in objects {
        let v = e.value(ob)?;
        if v.int("mode") & 64 == 0 || v.ptr("id.lib") != 0 { continue; }
        if let Some(arm) = e.ptr(ob, "data")? {
            out.extend(pose_edit::pose(e, ob, arm)?.into_iter().filter(|b| b.visible && b.selected).map(|b| b.channel));
        }
    }
    Ok(out)
}

pub(super) fn apply(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let report = operator_bool(a, "report", false)?;
    let Some((_, owner, c)) = resolve(e, a, t)? else { return Ok("CANCELLED"); };
    let scene = e.value(t.scene(e)?)?;
    let frame = scene.int("r.cfra") as f32 + scene.float("r.subframe");
    let report = report.then(|| {
        if e.constraints(owner).is_ok_and(|items| items.first() == Some(&c)) {
            e.value(c).map(|v| format!("Applied constraint: {}", v.string("name")))
        } else { Ok("Applied constraint was not first, result may not be as expected".to_owned()) }
    }).transpose()?;
    e.apply_rig_constraint(owner, c, frame)?;
    if let Some(report) = report { warnings.push(report); }
    Ok("FINISHED")
}

pub(super) fn copy<const SELECTED: bool>(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let report = !SELECTED && operator_bool(a, "report", false)?;
    let Some((ob, owner, c)) = resolve(e, a, t)? else { return Ok("CANCELLED"); };
    let destinations: Vec<_> = if !SELECTED { vec![owner] } else if owner == ob {
        t.selected(e)?.into_iter().filter(|&x| x != owner && e.value(x).is_ok_and(|v| v.ptr("id.lib") == 0)).collect()
    } else {
        selected_pose(e, t, ob)?.into_iter().filter(|&x| x != owner).collect()
    };
    e.duplicate_rig_constraint(c, &destinations, !SELECTED)?;
    if report { warnings.push(format!("Copied constraint: {}", e.value(c)?.string("name"))); }
    Ok("FINISHED")
}

pub(super) fn follow(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let start = operator_int(a, "frame_start", 1)?.clamp(-1_048_574, 1_048_574);
    let length = operator_int(a, "length", 100)?.clamp(0, 1_048_574);
    let missing = || ShimError::missing("Follow Path constraint not found");
    let (_, owner, c) = resolve(e, a, t)?.ok_or_else(missing)?;
    if e.constraint_kind(c)? != "FOLLOW_PATH" { return Err(missing()); }
    if !e.animate_follow_path(owner, c, start, length)? {
        warnings.push("Path is already animated".into());
        return Ok("CANCELLED");
    }
    Ok("FINISHED")
}

pub(super) fn inverse<const CLEAR: bool>(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let missing = || ShimError::missing(if CLEAR { "Child Of constraint not found" }
        else { "Could not find constraint data for ObjectSolver Set Inverse" });
    let (_, _, c) = resolve(e, a, t)?.ok_or_else(missing)?;
    if e.constraint_kind(c)? != "OBJECT_SOLVER" { return Err(missing()); }
    e.edit_object_solver_inverse(t.scene(e)?, c, CLEAR)?;
    Ok("FINISHED")
}
