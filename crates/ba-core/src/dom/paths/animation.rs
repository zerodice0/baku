//! Animation, constraints and rigging.

use super::{ACTION_KINDS, BONE_KINDS, OBJECT_KINDS, is_pointer_field};
use super::{Handle, NativeEngine, Result, TargetCheck, Value};

pub(super) fn pointer_field(v: Value<'_>, key: &str) -> Option<String> {
    if key == "animation_data" && is_pointer_field(v, "adt") {
        return Some("adt".to_owned());
    }
    if v.ty() == "NlaStrip" && key == "action" {
        return Some("act".to_owned());
    }
    if v.ty() == "FCurve" && key == "group" {
        return Some("grp".to_owned());
    }
    let mapped = match (v.ty(), key) {
        ("Object" | "bPoseChannel", "motion_path") => "mpath",
        ("bPoseChannel", "custom_shape_transform") => "custom_tx",
        ("bPoseChannel", "bbone_custom_handle_start") => "bbone_prev",
        ("bPoseChannel", "bbone_custom_handle_end") => "bbone_next",
        ("Curve", "bevel_object") => "bevobj",
        ("Curve", "taper_object") => "taperobj",
        ("Curve", "follow_curve") if v.int("type") == 4 => "textoncurve",
        _ => "",
    };
    if !mapped.is_empty() {
        return Some(mapped.to_owned());
    }
    if v.ty() == "bConstraintTarget" && key == "target" {
        return Some("tar".to_owned());
    }
    constraint_target_field(v, key).map(|_| key.to_owned())
}

pub(super) fn set_apimesh_pointer(
    e: &mut NativeEngine,
    h: Handle,
    key: &str,
    target: Option<Handle>,
) -> Result<bool> {
    let v = e.value(h)?;
    match (v.ty(), key) {
        ("FCurve", "group") => {
            e.api_fcurve_assign_group(h, target)?;
            return Ok(true);
        }
        ("bPoseChannel", "custom_shape") => {
            if let Some(target) = target
                && e.value(target)?.int("type") == 25
            {
                return Err(super::ShimError::value(
                    "Cannot use armature object as custom bone shape",
                ));
            }
        }
        ("bPoseChannel", "custom_shape_transform") => {
            e.writable(h)?;
            let owner = e
                .document()
                .get(h.owner())
                .ok_or_else(|| super::ShimError::missing("pose owner"))?;
            let value = match target {
                Some(target) => {
                    let target = e.value(target)?;
                    if target.ty() != "bPoseChannel" {
                        return Err(super::ShimError::value(
                            "custom_shape_transform must be a PoseBone",
                        ));
                    }
                    owner
                        .follow("pose")
                        .and_then(|p| {
                            p.list("chanbase")
                                .find(|b| b.string("name") == target.string("name"))
                        })
                        .map_or(0, |b| b.old())
                }
                None => 0,
            };
            e.edit(|edit| edit.ptr(h.key, "custom_tx", value))?;
            return Ok(true);
        }
        ("bConstraint", "camera" | "depth_object") => {
            let required = match (v.follow("data").map(|d| d.ty()), key) {
                (Some("bFollowTrackConstraint" | "bObjectSolverConstraint"), "camera") => 11,
                (Some("bFollowTrackConstraint"), "depth_object") => 1,
                _ => return Ok(false),
            };
            if let Some(target) = target {
                let object = e.value(target)?;
                if object.ty() == "Object"
                    && (target.old() == h.owner() || object.int("type") != required)
                {
                    return Ok(true);
                }
            }
        }
        ("Curve", "bevel_object" | "taper_object" | "follow_curve") => {
            e.writable(h)?;
            let field = match key {
                "bevel_object" => "bevobj",
                "taper_object" => "taperobj",
                "follow_curve" if v.int("type") == 4 => "textoncurve",
                _ => return Ok(false),
            };
            let value = match target {
                Some(target) => {
                    let ob = e.value(target)?;
                    if ob.ty() != "Object" {
                        return Err(super::ShimError::value("expected an Object"));
                    }
                    if ob.int("type") != 2 || ob.ptr("data") == h.old() {
                        return Ok(true);
                    }
                    target.old()
                }
                None => 0,
            };
            e.edit(|edit| edit.ptr(h.key, field, value))?;
            if value != 0 {
                e.warn_stored_rna(h, key)?;
            }
            return Ok(true);
        }
        _ => {}
    }
    Ok(false)
}

pub(in crate::dom) fn constraint_target_field(v: Value<'_>, key: &str) -> Option<&'static str> {
    if v.ty() != "bConstraint" {
        return None;
    }
    let data = v.follow("data")?;
    let field = match key {
        "target" if matches!(data.ty(), "bShrinkwrapConstraint" | "bGeometryAttributeConstraint") => "target",
        "target" => "tar",
        "pole_target" => "poletar",
        "action" if data.ty() == "bActionConstraint" => "act",
        "cache_file" if data.ty() == "bTransformCacheConstraint" => "cache_file",
        _ => return None,
    };
    data.field(field).map(|_| field)
}

pub(super) fn pointer_check(ty: &str, key: &str) -> Option<(TargetCheck, bool)> {
    let (kinds, cycle) = match (ty, key) {
        ("AnimData", "action" | "tmpact") | ("NlaStrip", "act" | "action") => (ACTION_KINDS, false),
        ("Bone", "parent") => (BONE_KINDS, true),
        ("bConstraint", "space_object" | "target" | "pole_target")
        | ("bConstraintTarget", "target" | "tar") => (OBJECT_KINDS, false),
        ("bConstraint", "action") => (ACTION_KINDS, false),
        ("bConstraint", "cache_file") => (&[super::Kind::CacheFile][..], false),
        _ => return None,
    };
    Some((TargetCheck::Kinds(kinds), cycle))
}

pub(super) fn items(e: &NativeEngine, h: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
    Ok(match (e.value(h)?.ty(), key) {
        ("Object" | "bPoseChannel", "constraints") => Some(e.paths_list_handles(h, "constraints")?),
        ("bConstraint", "targets") => {
            let v = e.value(h)?;
            if let Some(data) = v.follow("data").filter(|v| v.ty() == "bArmatureConstraint") {
                let key = super::Key::data(h.owner(), data.old());
                Some(e.paths_list_handles(e.handle(key)?, "targets")?)
            } else {
                None
            }
        }
        ("bAction", "fcurves") => Some(e.paths_action_fcurves(h)?),
        ("bAction", "pose_markers") => Some(e.paths_list_handles(h, "markers")?),
        ("Camera", "background_images") => Some(e.paths_list_handles(h, "bg_images")?),
        ("bAction", "slots") => {
            Some(e.paths_pointer_array_handles(h, "slot_array", "slot_array_num")?)
        }
        ("bAction", "layers") => {
            Some(e.paths_pointer_array_handles(h, "layer_array", "layer_array_num")?)
        }
        ("bAction", "strips") => Some(e.paths_action_strips(h)?),
        ("bAction", "channelbags") => Some(e.paths_action_channelbags(h)?),
        ("ActionLayer", "strips") => {
            Some(e.paths_pointer_array_handles(h, "strip_array", "strip_array_num")?)
        }
        ("ActionStrip", "channelbags") => Some(e.paths_action_strip_channelbags(h)?),
        ("ActionChannelBag", "fcurves") => {
            Some(e.paths_pointer_array_handles(h, "fcurve_array", "fcurve_array_num")?)
        }
        ("ActionChannelBag", "groups") => {
            Some(e.paths_pointer_array_handles(h, "group_array", "group_array_num")?)
        }
        ("FCurve", "modifiers") => Some(e.paths_list_handles(h, "modifiers")?),
        ("AnimData", "drivers") => Some(e.paths_list_handles(h, "drivers")?),
        ("AnimData", "nla_tracks") => Some(e.paths_list_handles(h, "nla_tracks")?),
        ("NlaTrack", "strips") => Some(e.paths_list_handles(h, "strips")?),
        ("NlaStrip", "fcurves") => Some(e.paths_list_handles(h, "fcurves")?),
        ("NlaStrip", "modifiers") => Some(e.paths_list_handles(h, "modifiers")?),
        ("NlaStrip", "strips") => Some(e.paths_list_handles(h, "strips")?),
        ("bPose", "bones" | "chanbase") => Some(e.paths_list_handles(h, "chanbase")?),
        ("bArmature", "bonebase") => Some(e.paths_list_handles(h, "bonebase")?),
        ("bArmature", "bones" | "edit_bones") => Some(e.paths_all_bones(h)?),
        ("bArmature", "collections" | "collections_all")
        | ("Bone", "collections")
        | ("BoneCollection", "bones" | "children") => Some(e.bone_collection_items(h, key)?),
        ("Bone", "childbase" | "children") => Some(e.paths_list_handles(h, "childbase")?),
        ("Key", "key_blocks" | "block") => Some(e.paths_list_handles(h, "block")?),
        _ => None,
    })
}
