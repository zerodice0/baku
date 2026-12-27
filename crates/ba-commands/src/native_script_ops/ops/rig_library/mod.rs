use super::*;

mod assets;
mod constraint;
pub(super) mod eyedropper;
pub(super) use selection::{bone_menu_hits,pick as pick_bone,select_bone_menu};
mod selection;
mod vrm;

pub(super) const OPS: &[Op] = &[
    Op { id: "armature.select_linked_pick", keys: &["deselect", "all_forks"], poll: selection::linked_poll, run: selection::edit_linked },
    Op { id: "armature.shortest_path_pick", keys: &[], poll: selection::linked_poll, run: selection::shortest },
    Op { id: "constraint.apply", keys: &["constraint", "owner", "report"], poll: constraint::edit_poll, run: constraint::apply },
    Op { id: "constraint.copy", keys: &["constraint", "owner", "report"], poll: constraint::edit_poll, run: constraint::copy::<false> },
    Op { id: "constraint.copy_to_selected", keys: &["constraint", "owner"], poll: constraint::copy_poll, run: constraint::copy::<true> },
    Op { id: "constraint.followpath_path_animate", keys: &["constraint", "owner", "frame_start", "length"], poll: constraint::edit_poll, run: constraint::follow },
    Op { id: "constraint.objectsolver_clear_inverse", keys: &["constraint", "owner"], poll: constraint::clear_poll, run: constraint::inverse::<true> },
    Op { id: "constraint.objectsolver_set_inverse", keys: &["constraint", "owner"], poll: constraint::edit_poll, run: constraint::inverse::<false> },
    Op { id: "icyp.make_basic_armature", keys: vrm::KEYS, poll: vrm::poll, run: vrm::add },
    Op { id: "paint.weight_from_bones", keys: &["type"], poll: weight_poll, run: weight },
    Op { id: "pose.select_linked_pick", keys: &["extend"], poll: selection::pose_poll, run: selection::pose_linked },
];
pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("poselib.apply_pose_asset", assets::APPLY_KEYS, assets::apply_poll, assets::apply::<false>),
    RunOp::new("poselib.asset_delete", &[], assets::editable, assets::delete),
    RunOp::new("poselib.asset_modify", &["mode"], assets::modify_poll, assets::modify),
    RunOp::new("poselib.blend_pose_asset", assets::BLEND_KEYS, assets::apply_poll, assets::apply::<true>),
];

fn weight_object(e: &NativeEngine, t: &Targets) -> Option<(Handle, Handle)> {
    let object = t.active(e)?;
    let raw = e.value(object).ok()?;
    if raw.int("mode") & 8 == 0 || raw.follow("data")?.ty() != "Mesh" { return None; }
    Some((object, e.api_find_armature(object, None).ok()??))
}

fn weight_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    weight_object(e, t).is_some()
}

fn weight(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let heat = choice(a, "type", "AUTOMATIC", &["AUTOMATIC", "ENVELOPES"])? == "AUTOMATIC";
    let Some((object, armature)) = weight_object(e, t) else { return Ok("CANCELLED"); };
    e.weight_from_attached_bones(object, armature, heat, warnings)?;
    Ok("FINISHED")
}
