//! Animation, constraints and rigging.

use super::{Edit, Key, Result, ShimError, floats_if, has_field, normalize_kind};

const IDENTITY4: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

#[derive(Clone, Copy)]
pub(super) struct ConstraintSpec {
    name: &'static str,
    pub(super) id: i32,
    pub(super) ty: &'static str,
}

const CONSTRAINT_SPECS: &[ConstraintSpec] = &[
    ConstraintSpec {
        name: "CHILD_OF",
        id: 1,
        ty: "bChildOfConstraint",
    },
    ConstraintSpec {
        name: "TRACK_TO",
        id: 2,
        ty: "bTrackToConstraint",
    },
    ConstraintSpec {
        name: "IK",
        id: 3,
        ty: "bKinematicConstraint",
    },
    ConstraintSpec {
        name: "FOLLOW_PATH",
        id: 4,
        ty: "bFollowPathConstraint",
    },
    ConstraintSpec {
        name: "LIMIT_ROTATION",
        id: 5,
        ty: "bRotLimitConstraint",
    },
    ConstraintSpec {
        name: "LIMIT_LOCATION",
        id: 6,
        ty: "bLocLimitConstraint",
    },
    ConstraintSpec {
        name: "LIMIT_SCALE",
        id: 7,
        ty: "bSizeLimitConstraint",
    },
    ConstraintSpec {
        name: "COPY_ROTATION",
        id: 8,
        ty: "bRotateLikeConstraint",
    },
    ConstraintSpec {
        name: "COPY_LOCATION",
        id: 9,
        ty: "bLocateLikeConstraint",
    },
    ConstraintSpec {
        name: "COPY_SCALE",
        id: 10,
        ty: "bSizeLikeConstraint",
    },
    ConstraintSpec {
        name: "ACTION",
        id: 12,
        ty: "bActionConstraint",
    },
    ConstraintSpec {
        name: "LOCKED_TRACK",
        id: 13,
        ty: "bLockTrackConstraint",
    },
    ConstraintSpec {
        name: "LOCK_TRACK",
        id: 13,
        ty: "bLockTrackConstraint",
    },
    ConstraintSpec {
        name: "LIMIT_DISTANCE",
        id: 14,
        ty: "bDistLimitConstraint",
    },
    ConstraintSpec {
        name: "STRETCH_TO",
        id: 15,
        ty: "bStretchToConstraint",
    },
    ConstraintSpec {
        name: "FLOOR",
        id: 16,
        ty: "bMinMaxConstraint",
    },
    ConstraintSpec {
        name: "MIN_MAX",
        id: 16,
        ty: "bMinMaxConstraint",
    },
    ConstraintSpec {
        name: "CLAMP_TO",
        id: 18,
        ty: "bClampToConstraint",
    },
    ConstraintSpec {
        name: "TRANSFORM",
        id: 19,
        ty: "bTransformConstraint",
    },
    ConstraintSpec {
        name: "SHRINKWRAP",
        id: 20,
        ty: "bShrinkwrapConstraint",
    },
    ConstraintSpec {
        name: "DAMPED_TRACK",
        id: 21,
        ty: "bDampTrackConstraint",
    },
    ConstraintSpec {
        name: "SPLINE_IK",
        id: 22,
        ty: "bSplineIKConstraint",
    },
    ConstraintSpec {
        name: "COPY_TRANSFORMS",
        id: 23,
        ty: "bTransLikeConstraint",
    },
    ConstraintSpec {
        name: "MAINTAIN_VOLUME",
        id: 24,
        ty: "bSameVolumeConstraint",
    },
    ConstraintSpec {
        name: "SAME_VOLUME",
        id: 24,
        ty: "bSameVolumeConstraint",
    },
    ConstraintSpec {
        name: "PIVOT",
        id: 25,
        ty: "bPivotConstraint",
    },
    ConstraintSpec {
        name: "FOLLOW_TRACK",
        id: 26,
        ty: "bFollowTrackConstraint",
    },
    ConstraintSpec {
        name: "CAMERA_SOLVER",
        id: 27,
        ty: "bCameraSolverConstraint",
    },
    ConstraintSpec {
        name: "OBJECT_SOLVER",
        id: 28,
        ty: "bObjectSolverConstraint",
    },
    ConstraintSpec {
        name: "TRANSFORM_CACHE",
        id: 29,
        ty: "bTransformCacheConstraint",
    },
    ConstraintSpec {
        name: "ARMATURE",
        id: 30,
        ty: "bArmatureConstraint",
    },
    ConstraintSpec {
        name: "GEOMETRY_ATTRIBUTE",
        id: 31,
        ty: "bGeometryAttributeConstraint",
    },
];

pub(super) fn spec(kind: &str) -> Result<ConstraintSpec> {
    let key = normalize_kind(kind);
    CONSTRAINT_SPECS
        .iter()
        .find(|spec| spec.name == key)
        .copied()
        .ok_or_else(|| ShimError::unsupported(format!("unsupported constraint kind {kind:?}")))
}

pub(super) fn kind_name(id: i32) -> &'static str {
    CONSTRAINT_SPECS
        .iter()
        .find(|spec| spec.id == id)
        .map_or("OTHER", |spec| spec.name)
}

pub(super) fn init(e: &mut Edit<'_>, key: Key, kind_id: i32) -> Result<()> {
    let ty = CONSTRAINT_SPECS
        .iter()
        .find(|spec| spec.id == kind_id)
        .map_or("", |spec| spec.ty);
    match kind_id {
        1 => {
            e.int(key, "flag", 511 | (1 << 9))?; // CHILDOF_ALL | CHILDOF_SET_INVERSE
            floats_if(e, key, ty, "invmat", &IDENTITY4)?;
        }
        2 => {
            e.int(key, "reserved1", 5)?; // TRACK_NEGATIVE_Z
            e.int(key, "reserved2", 1)?; // UP_Y
        }
        3 => {
            e.int(key, "flag", 1 | 16 | 32)?;
            e.int(key, "iterations", 500)?;
            floats_if(e, key, ty, "weight", &[1.0_f32])?;
            floats_if(e, key, ty, "orientweight", &[1.0_f32])?;
            floats_if(e, key, ty, "dist", &[1.0_f32])?;
        }
        4 => {
            e.int(key, "trackflag", 1)?;
            e.int(key, "upflag", 2)?;
        }
        8..=10 => {
            e.int(key, "flag", if kind_id == 10 { 23 } else { 7 })?;
            if kind_id == 10 {
                floats_if(e, key, ty, "power", &[1.0_f32])?;
            }
        }
        12 => {
            e.int(key, "type", 20)?;
            e.int(key, "mix_mode", 1)?;
        }
        13 => {
            e.int(key, "trackflag", 1)?;
            e.int(key, "lockflag", 2)?;
        }
        15 | 22 => {
            if kind_id == 15 {
                e.int(key, "plane", 1)?;
            } else {
                e.int(key, "chainlen", 1)?;
                e.int(key, "yScaleMode", 1)?;
                e.int(key, "flag", 1 << 7)?;
            }
            for field in ["bulge", "bulge_min", "bulge_max"] {
                e.floats(key, field, &[1.])?;
            }
        }
        16 => {
            e.int(key, "minmaxflag", 2)?;
        }
        19 => {
            if has_field(e, ty, "map") {
                let dst = e.field(key, "map")?;
                if dst.len() >= 3 {
                    dst[..3].copy_from_slice(&[0, 1, 2]);
                }
            }
            for f in [
                "from_min_scale",
                "from_max_scale",
                "to_min_scale",
                "to_max_scale",
            ] {
                floats_if(e, key, ty, f, &[1.0, 1.0, 1.0])?;
            }
        }
        20 => {
            e.int(key, "projAxis", 2)?;
            e.int(key, "projAxisSpace", 1)?;
        }
        21 => {
            e.int(key, "trackflag", 1)?;
        }
        24 => {
            e.int(
                key,
                if has_field(e, ty, "free_axis") {
                    "free_axis"
                } else {
                    "flag"
                },
                1,
            )?;
            e.floats(key, "volume", &[1.])?;
        }
        28 => {
            e.int(key, "flag", 1)?;
            floats_if(e, key, ty, "invmat", &IDENTITY4)?;
        }
        31 => {
            let attribute = e.c_string(key.owner, "position")?;
            e.ptr(key, "attribute_name", attribute.old)?;
            e.int(key, "flags", (1 << 1) | (1 << 2) | (1 << 3))?;
        }
        _ => {}
    }
    Ok(())
}

pub(in crate::dom) fn delete_constraint_children(e: &mut Edit<'_>, data: Key) -> Result<()> {
    let raw = e.value(data)?;
    let reference = match raw.ty() {
        "bActionConstraint" => raw.ptr("act"),
        "bTransformCacheConstraint" => raw.ptr("cache_file"),
        _ => 0,
    };
    if reference != 0 {
        let id = Key::id(reference);
        let users = e.value(id)?.int("id.us");
        if users > 0 { e.int(id, "id.us", users - 1)?; }
    }
    let raw = e.value(data)?;
    if matches!(raw.ty(), "bArmatureConstraint" | "bPythonConstraint") {
        let children: Vec<_> = raw
            .list("targets")
            .map(|t| Key::data(data.owner, t.old()))
            .collect();
        for child in children {
            e.delete(child)?;
        }
    } else if raw.ty() == "bSplineIKConstraint" && raw.ptr("points") != 0 {
        let points = Key::data(data.owner, raw.ptr("points"));
        e.delete(points)?;
    } else if raw.ty() == "bGeometryAttributeConstraint" && raw.ptr("attribute_name") != 0 {
        e.delete(Key::data(data.owner, raw.ptr("attribute_name")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::dom::{Kind, NativeEngine, Result};
    use serde_json::json;

    #[test]
    fn parity_animation_transform_constraint_typed_data() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create(Kind::Object, "Owner")?;
        let constraint = engine.create_constraint(object, "TRANSFORM", "Map")?;
        assert_eq!(engine.get_json(constraint, "map_to_x_from")?, json!("X"));
        assert_eq!(engine.get_json(constraint, "map_to_y_from")?, json!("Y"));
        assert_eq!(engine.get_json(constraint, "map_to_z_from")?, json!("Z"));
        engine.set_str(constraint, "map_to_x_from", "Y")?;
        engine.set_str(constraint, "mix_mode", "REPLACE")?;
        assert_eq!(engine.get_json(constraint, "mix_mode")?, json!("REPLACE"));
        assert_eq!(engine.get_json(constraint, "map_to_x_from")?, json!("Y"));
        assert!(engine.set_str(constraint, "map_to_x_from", "W").is_err());
        Ok(())
    }
}
