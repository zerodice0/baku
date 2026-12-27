//! Animation, constraints and rigging.

use super::{Field, Handle, Key, NativeEngine, Record, Result, ShimError, Value, json, number};

#[path = "animation_fields.rs"]
mod fields;

impl NativeEngine {
    pub fn driver_target_fallback(
        &mut self,
        variable: Handle,
        index: usize,
        property: &str,
        set: Option<&Value>,
    ) -> Result<Value> {
        if index >= self.driver_target_count(variable)? {
            return Err(ShimError::range("driver target index"));
        }
        let targets = self.value(variable)?
            .field("targets")
            .ok_or_else(|| ShimError::missing("driver targets"))?;
        let target = targets.at(index).ok_or_else(|| ShimError::missing("driver target"))?;
        let (field, mask): (&str, i16) = match property {
            "fallback_value" => ("fallback_value", 0),
            "use_fallback_value" => ("options", 1),
            "is_fallback_used" => ("flag", 32),
            _ => return Err(ShimError::missing(property)),
        };
        let data = target.field(field).ok_or_else(|| ShimError::missing(property))?;
        if let Some(value) = set {
            self.writable(variable)?;
            let bits = match property {
                "fallback_value" => number(value)? as f32,
                "use_fallback_value" => {
                    let enabled = value.as_bool().ok_or_else(|| ShimError::value("expected boolean"))?;
                    let options = data.int("") as i16;
                    let options = if enabled { options | mask } else { options & !mask };
                    let bytes = match data.header().endian {
                        ba_blend::Endian::Little => options.to_le_bytes(),
                        ba_blend::Endian::Big => options.to_be_bytes(),
                    };
                    if data.bytes().len() != bytes.len() {
                        return Err(ShimError::value("invalid DriverTarget.options width"));
                    }
                    let offset = data.offset() - targets.offset();
                    self.edit(|e| {
                        e.field(variable.key, "targets")?[offset..offset + bytes.len()]
                            .copy_from_slice(&bytes);
                        Ok(())
                    })?;
                    return Ok(Value::Null);
                }
                _ => return Err(ShimError::read_only(property)),
            };
            if !bits.is_finite() || data.bytes().len() != 4 {
                return Err(ShimError::range(property));
            }
            let bytes = match data.header().endian {
                ba_blend::Endian::Little => bits.to_le_bytes(),
                ba_blend::Endian::Big => bits.to_be_bytes(),
            };
            let offset = data.offset() - targets.offset();
            self.edit(|e| {
                e.field(variable.key, "targets")?[offset..offset + bytes.len()].copy_from_slice(&bytes);
                Ok(())
            })?;
            Ok(Value::Null)
        } else if mask == 0 {
            Ok(json!(data.float("")))
        } else {
            Ok(json!(data.int("") & i64::from(mask) != 0))
        }
    }
}

const TRACK: &[(&str, i64)] = &[
    ("TRACK_X", 0),
    ("TRACK_Y", 1),
    ("TRACK_Z", 2),
    ("TRACK_NEGATIVE_X", 3),
    ("TRACK_NEGATIVE_Y", 4),
    ("TRACK_NEGATIVE_Z", 5),
];
const UP: &[(&str, i64)] = &[("UP_X", 0), ("UP_Y", 1), ("UP_Z", 2)];
const BONE_PALETTES: &[(&str, i64)] = &[
    ("DEFAULT", 0),
    ("CUSTOM", -1),
    ("THEME01", 1),
    ("THEME02", 2),
    ("THEME03", 3),
    ("THEME04", 4),
    ("THEME05", 5),
    ("THEME06", 6),
    ("THEME07", 7),
    ("THEME08", 8),
    ("THEME09", 9),
    ("THEME10", 10),
    ("THEME11", 11),
    ("THEME12", 12),
    ("THEME13", 13),
    ("THEME14", 14),
    ("THEME15", 15),
    ("THEME16", 16),
    ("THEME17", 17),
    ("THEME18", 18),
    ("THEME19", 19),
    ("THEME20", 20),
];
const SPACE: &[(&str, i64)] = &[
    ("WORLD", 0),
    ("LOCAL", 1),
    ("POSE", 2),
    ("LOCAL_WITH_PARENT", 3),
    ("CUSTOM", 5),
    ("LOCAL_OWNER_ORIENT", 6),
];
const EULER: &[(&str, i64)] = &[
    ("AUTO", 0),
    ("XYZ", 1),
    ("XZY", 2),
    ("YXZ", 3),
    ("YZX", 4),
    ("ZXY", 5),
    ("ZYX", 6),
];
const FULL_MIX: &[(&str, i64)] = &[
    ("REPLACE", 0),
    ("BEFORE", 1),
    ("AFTER", 2),
    ("BEFORE_SPLIT", 3),
    ("AFTER_SPLIT", 4),
    ("BEFORE_FULL", 5),
    ("AFTER_FULL", 6),
];

pub(super) fn mapping(record: Record<'_>, name: &str) -> Option<Field> {
    if let Some(field) = fields::mapping(record, name) {
        return Some(field);
    }
    use Field::*;
    const MAX: f64 = f32::MAX as f64;
    Some(match (record.ty(), name) {
        ("bConstraint", "influence") => Number("enforce", 0., 1.),
        ("bConstraint", "head_tail") => Number("headtail", 0., 1.),
        ("bConstraint", "mute") => Bit("flag", 1 << 9),
        ("bConstraint", "use_bbone_shape") => Bit("flag", 1 << 10),
        ("bConstraint", "owner_space") => Enum("ownspace", SPACE),
        ("bConstraint", "target_space") => Enum("tarspace", SPACE),
        ("bConstraint", "space_subtarget") => Text("space_subtarget"),
        ("bConstraintTarget", "subtarget") => Text("subtarget"),
        ("bConstraintTarget", "weight") => Number("weight", 0., 1.),
        ("FCurve", "mute") => Bit("flag", 1 << 4),
        ("FCurve", "array_index") => Int("array_index", 0, i32::MAX as i64),
        ("Object", "animation_visualization.motion_path.frame_start") => {
            Int("avs.path_sf", i32::MIN.into(), i32::MAX.into())
        }
        ("Object", "animation_visualization.motion_path.frame_end") => {
            Int("avs.path_ef", i32::MIN.into(), i32::MAX.into())
        }
        ("Object", "animation_visualization.motion_path.frame_before") => Int("avs.path_bc", 1, 524_287),
        ("Object", "animation_visualization.motion_path.frame_after") => Int("avs.path_ac", 1, 524_287),
        ("Object", "animation_visualization.motion_path.frame_step") => Int("avs.path_step", 1, 100),
        ("Bone", "head") => Vector("head", 3),
        ("Bone", "tail") => Vector("tail", 3),
        ("Bone", "roll") => Number("roll", -MAX, MAX),
        ("Bone", "length") => Number("length", 0., MAX),
        ("Bone", "select") => Bit("flag", 1 << 0),
        ("Bone", "select_head") => Bit("flag", 1 << 1),
        ("Bone", "select_tail") => Bit("flag", 1 << 2),
        ("Bone", "hide") => Bit("flag", 1 << 10),
        ("Bone", "hide_edit") => Bit("flag", 1 << 10),
        ("Bone", "use_connect") => Bit("flag", 1 << 4),
        ("Bone", "use_deform") => InvBit("flag", 1 << 12),
        ("Bone" | "bPoseChannel", "bbone_curveinx") => Number("curveInX", -MAX, MAX),
        ("Bone" | "bPoseChannel", "bbone_curveinz") => Number("curveInY", -MAX, MAX),
        ("Bone" | "bPoseChannel", "bbone_curveoutx") => Number("curveOutX", -MAX, MAX),
        ("Bone" | "bPoseChannel", "bbone_curveoutz") => Number("curveOutY", -MAX, MAX),
        ("Bone" | "bPoseChannel", "bbone_rollin") => Number("roll1", -MAX, MAX),
        ("Bone" | "bPoseChannel", "bbone_rollout") => Number("roll2", -MAX, MAX),
        ("Bone" | "bPoseChannel", "bbone_easein") => Number("ease1", -MAX, MAX),
        ("Bone" | "bPoseChannel", "bbone_easeout") => Number("ease2", -MAX, MAX),
        ("Bone" | "bPoseChannel", "bbone_scalein") => Vector("scale_in", 3),
        ("Bone" | "bPoseChannel", "bbone_scaleout") => Vector("scale_out", 3),
        ("Bone", "bbone_segments") => Int("segments", 1, 32),
        ("Bone", "bbone_x") => Number("xwidth", 0., MAX),
        ("Bone", "bbone_z") => Number("zwidth", 0., MAX),
        ("Bone" | "bPoseChannel", "color.palette") => Enum("color.palette_index", BONE_PALETTES),
        ("Bone" | "bPoseChannel", "color.custom.normal") => ByteRgb("color.custom.solid"),
        ("Bone" | "bPoseChannel", "color.custom.select") => ByteRgb("color.custom.select"),
        ("Bone" | "bPoseChannel", "color.custom.active") => ByteRgb("color.custom.active"),
        ("bPoseChannel", "select") => Bit("flag", 1 << 6),
        ("bPoseChannel", "location") => Vector("loc", 3),
        ("bPoseChannel", "scale") => Vector(
            if record.field("scale").is_some() {
                "scale"
            } else {
                "size"
            },
            3,
        ),
        ("bPoseChannel", "rotation_euler") => Vector("eul", 3),
        ("bPoseChannel", "rotation_quaternion") => Vector("quat", 4),
        ("bPoseChannel", "rotation_mode") => Enum(
            "rotmode",
            &[
                ("AXIS_ANGLE", -1),
                ("QUATERNION", 0),
                ("XYZ", 1),
                ("XZY", 2),
                ("YXZ", 3),
                ("YZX", 4),
                ("ZXY", 5),
                ("ZYX", 6),
            ],
        ),
        _ => return constraint_data_mapping(record, name),
    })
}

fn constraint_data_mapping(record: Record<'_>, name: &str) -> Option<Field> {
    use Field::*;
    const MAX: f64 = f32::MAX as f64;
    let ty = record.ty();
    if !ty.starts_with('b') || !ty.ends_with("Constraint") || ty == "bConstraint" {
        return None;
    }
    let field = match (ty, name) {
        (_, "subtarget") if record.field("subtarget").is_some() => Text("subtarget"),
        ("bTransformCacheConstraint", "object_path") => Text("object_path"),
        ("bLocateLikeConstraint" | "bRotateLikeConstraint" | "bSizeLikeConstraint", "use_x") => {
            Bit("flag", 1)
        }
        ("bLocateLikeConstraint" | "bRotateLikeConstraint" | "bSizeLikeConstraint", "use_y") => {
            Bit("flag", 2)
        }
        ("bLocateLikeConstraint" | "bRotateLikeConstraint" | "bSizeLikeConstraint", "use_z") => {
            Bit("flag", 4)
        }
        ("bLocateLikeConstraint" | "bRotateLikeConstraint", "invert_x") => Bit("flag", 16),
        ("bLocateLikeConstraint" | "bRotateLikeConstraint", "invert_y") => Bit("flag", 32),
        ("bLocateLikeConstraint" | "bRotateLikeConstraint", "invert_z") => Bit("flag", 64),
        ("bLocateLikeConstraint", "use_offset") => Bit("flag", 128),
        ("bSizeLikeConstraint", "use_offset") => Bit("flag", 8),
        ("bSizeLikeConstraint", "use_add") => InvBit("flag", 16),
        ("bSizeLikeConstraint", "use_make_uniform") => Bit("flag", 32),
        ("bSizeLikeConstraint", "power") => Number("power", -MAX, MAX),
        ("bRotateLikeConstraint", "mix_mode") => Enum(
            "mix_mode",
            &[
                ("REPLACE", 0),
                ("OFFSET", 1),
                ("ADD", 2),
                ("BEFORE", 3),
                ("AFTER", 4),
            ],
        ),
        ("bRotateLikeConstraint" | "bRotLimitConstraint", "euler_order") => {
            Enum("euler_order", EULER)
        }
        ("bTransLikeConstraint", "mix_mode") => Enum("mix_mode", FULL_MIX),
        ("bTransLikeConstraint", "remove_target_shear") => Bit("flag", 1),
        ("bTrackToConstraint", "track_axis") => Enum("reserved1", TRACK),
        ("bTrackToConstraint", "up_axis") => Enum("reserved2", UP),
        ("bTrackToConstraint", "use_target_z") => Bit(
            if record.field("flags").is_some() {
                "flags"
            } else {
                "flag"
            },
            1,
        ),
        ("bDampTrackConstraint" | "bLockTrackConstraint", "track_axis") => Enum("trackflag", TRACK),
        ("bLockTrackConstraint", "lock_axis") => {
            Enum("lockflag", &[("LOCK_X", 0), ("LOCK_Y", 1), ("LOCK_Z", 2)])
        }
        ("bLocLimitConstraint" | "bSizeLimitConstraint" | "bRotLimitConstraint", name) => {
            match name {
                "min_x" => Number("xmin", -MAX, MAX),
                "min_y" => Number("ymin", -MAX, MAX),
                "min_z" => Number("zmin", -MAX, MAX),
                "max_x" => Number("xmax", -MAX, MAX),
                "max_y" => Number("ymax", -MAX, MAX),
                "max_z" => Number("zmax", -MAX, MAX),
                "use_min_x" if ty != "bRotLimitConstraint" => Bit("flag", 1),
                "use_max_x" if ty != "bRotLimitConstraint" => Bit("flag", 2),
                "use_min_y" if ty != "bRotLimitConstraint" => Bit("flag", 4),
                "use_max_y" if ty != "bRotLimitConstraint" => Bit("flag", 8),
                "use_min_z" if ty != "bRotLimitConstraint" => Bit("flag", 16),
                "use_max_z" if ty != "bRotLimitConstraint" => Bit("flag", 32),
                "use_limit_x" if ty == "bRotLimitConstraint" => Bit("flag", 1),
                "use_limit_y" if ty == "bRotLimitConstraint" => Bit("flag", 2),
                "use_limit_z" if ty == "bRotLimitConstraint" => Bit("flag", 4),
                "use_transform_limit" => Bit("flag2", 2),
                "use_legacy_behavior" if ty == "bRotLimitConstraint" => Bit("flag", 8),
                _ => return None,
            }
        }
        ("bDistLimitConstraint", "distance") => Number("dist", 0., MAX),
        ("bDistLimitConstraint", "limit_mode") => Enum(
            "mode",
            &[
                ("LIMITDIST_INSIDE", 0),
                ("LIMITDIST_OUTSIDE", 1),
                ("LIMITDIST_ONSURFACE", 2),
            ],
        ),
        ("bDistLimitConstraint", "use_transform_limit") => Bit("flag", 2),
        ("bMinMaxConstraint", "floor_location") => Enum(
            "minmaxflag",
            &[
                ("FLOOR_X", 0),
                ("FLOOR_Y", 1),
                ("FLOOR_Z", 2),
                ("FLOOR_NEGATIVE_X", 3),
                ("FLOOR_NEGATIVE_Y", 4),
                ("FLOOR_NEGATIVE_Z", 5),
            ],
        ),
        ("bMinMaxConstraint", "use_rotation") => Bit("flag", 4),
        ("bMinMaxConstraint" | "bFollowPathConstraint", "offset") => Number("offset", -MAX, MAX),
        ("bSameVolumeConstraint", "free_axis") => Enum(
            if record.field("free_axis").is_some() {
                "free_axis"
            } else {
                "flag"
            },
            &[("SAMEVOL_X", 0), ("SAMEVOL_Y", 1), ("SAMEVOL_Z", 2)],
        ),
        ("bSameVolumeConstraint", "mode") => {
            Enum("mode", &[("STRICT", 0), ("UNIFORM", 1), ("SINGLE_AXIS", 2)])
        }
        ("bSameVolumeConstraint", "volume") => Number("volume", 0., MAX),
        ("bPivotConstraint", "offset") => Vector("offset", 3),
        ("bPivotConstraint", "use_relative_location") => InvBit("flag", 1),
        ("bPivotConstraint", "rotation_range") => Enum(
            "rotAxis",
            &[
                ("ALWAYS_ACTIVE", -1),
                ("NX", 0),
                ("NY", 1),
                ("NZ", 2),
                ("X", 3),
                ("Y", 4),
                ("Z", 5),
            ],
        ),
        ("bFollowPathConstraint", "offset_factor") => Number("offset_fac", 0., 1.),
        ("bFollowPathConstraint", "forward_axis") => Enum(
            "trackflag",
            &[
                ("FORWARD_X", 0),
                ("FORWARD_Y", 1),
                ("FORWARD_Z", 2),
                ("TRACK_NEGATIVE_X", 3),
                ("TRACK_NEGATIVE_Y", 4),
                ("TRACK_NEGATIVE_Z", 5),
            ],
        ),
        ("bFollowPathConstraint", "up_axis") => Enum("upflag", UP),
        ("bFollowPathConstraint", "use_curve_follow") => Bit("followflag", 1),
        ("bFollowPathConstraint", "use_fixed_location") => Bit("followflag", 2),
        ("bFollowPathConstraint", "use_curve_radius") => Bit("followflag", 4),
        ("bClampToConstraint", "main_axis") => Enum(
            "flag",
            &[
                ("CLAMPTO_AUTO", 0),
                ("CLAMPTO_X", 1),
                ("CLAMPTO_Y", 2),
                ("CLAMPTO_Z", 3),
            ],
        ),
        ("bClampToConstraint", "use_cyclic") => Bit("flag2", 1),
        ("bStretchToConstraint", "rest_length") => Number("orglength", 0., MAX),
        ("bStretchToConstraint", "volume") => Enum(
            "volmode",
            &[
                ("VOLUME_XZX", 0),
                ("VOLUME_X", 1),
                ("VOLUME_Z", 2),
                ("NO_VOLUME", 3),
            ],
        ),
        ("bStretchToConstraint", "keep_axis") => {
            Enum("plane", &[("PLANE_X", 0), ("SWING_Y", 1), ("PLANE_Z", 2)])
        }
        ("bStretchToConstraint" | "bSplineIKConstraint", "bulge") => Number("bulge", 0., MAX),
        ("bStretchToConstraint" | "bSplineIKConstraint", "bulge_min") => {
            Number("bulge_min", 0., MAX)
        }
        ("bStretchToConstraint" | "bSplineIKConstraint", "bulge_max") => {
            Number("bulge_max", 0., MAX)
        }
        ("bStretchToConstraint" | "bSplineIKConstraint", "bulge_smooth") => {
            Number("bulge_smooth", 0., 1.)
        }
        ("bStretchToConstraint", "use_bulge_min") => Bit("flag", 1),
        ("bStretchToConstraint", "use_bulge_max") => Bit("flag", 2),
        ("bSplineIKConstraint", "use_bulge_min") => Bit("flag", 32),
        ("bSplineIKConstraint", "use_bulge_max") => Bit("flag", 64),
        ("bSplineIKConstraint", "chain_count") => Int("chainlen", 1, 255),
        ("bSplineIKConstraint", "use_chain_offset") => Bit("flag", 2),
        ("bSplineIKConstraint", "use_even_divisions") => Bit("flag", 8),
        ("bSplineIKConstraint", "use_curve_radius") => InvBit("flag", 16),
        ("bSplineIKConstraint", "use_original_scale") => Bit("flag", 128),
        ("bSplineIKConstraint", "xz_scale_mode") => Enum(
            "xzScaleMode",
            &[
                ("NONE", 0),
                ("BONE_ORIGINAL", 1),
                ("INVERSE_PRESERVE", 2),
                ("VOLUME_PRESERVE", 3),
            ],
        ),
        ("bSplineIKConstraint", "y_scale_mode") => Enum(
            "yScaleMode",
            &[("NONE", 0), ("FIT_CURVE", 1), ("BONE_ORIGINAL", 2)],
        ),
        ("bTransformConstraint", "mix_mode") => Enum("mix_mode_loc", &[("REPLACE", 1), ("ADD", 0)]),
        ("bTransformConstraint", "mix_mode_rot") => Enum(
            "mix_mode_rot",
            &[("REPLACE", 1), ("ADD", 0), ("BEFORE", 2), ("AFTER", 3)],
        ),
        ("bTransformConstraint", "mix_mode_scale") => {
            Enum("mix_mode_scale", &[("REPLACE", 0), ("MULTIPLY", 1)])
        }
        ("bTransformConstraint", "to_euler_order") => Enum("to_euler_order", EULER),
        ("bTransformConstraint", "from_rotation_mode") => Enum(
            "from_rotation_mode",
            &[
                ("AUTO", 0),
                ("XYZ", 1),
                ("XZY", 2),
                ("YXZ", 3),
                ("YZX", 4),
                ("ZXY", 5),
                ("ZYX", 6),
                ("QUATERNION", 7),
                ("SWING_TWIST_X", 8),
                ("SWING_TWIST_Y", 9),
                ("SWING_TWIST_Z", 10),
            ],
        ),
        ("bShrinkwrapConstraint", "shrinkwrap_type") => Enum(
            "shrinkType",
            &[
                ("NEAREST_SURFACE", 0),
                ("PROJECT", 1),
                ("NEAREST_VERTEX", 2),
                ("TARGET_PROJECT", 3),
            ],
        ),
        ("bShrinkwrapConstraint", "wrap_mode") => Enum(
            "shrinkMode",
            &[
                ("ON_SURFACE", 0),
                ("INSIDE", 1),
                ("OUTSIDE", 2),
                ("OUTSIDE_SURFACE", 3),
                ("ABOVE_SURFACE", 4),
            ],
        ),
        ("bShrinkwrapConstraint", "distance") => Number("dist", 0., MAX),
        ("bShrinkwrapConstraint", "project_axis") => Enum(
            "projAxis",
            &[
                ("POS_X", 0),
                ("POS_Y", 1),
                ("POS_Z", 2),
                ("NEG_X", 3),
                ("NEG_Y", 4),
                ("NEG_Z", 5),
            ],
        ),
        ("bShrinkwrapConstraint", "project_axis_space") => Enum("projAxisSpace", SPACE),
        ("bShrinkwrapConstraint", "project_limit") => Number("projLimit", 0., MAX),
        ("bShrinkwrapConstraint", "use_project_opposite") => Bit("flag", 1),
        ("bShrinkwrapConstraint", "use_invert_cull") => Bit("flag", 2),
        ("bShrinkwrapConstraint", "use_track_normal") => Bit("flag", 4),
        ("bShrinkwrapConstraint", "cull_face") => {
            MaskedEnum("flag", 24, &[("OFF", 0), ("FRONT", 8), ("BACK", 16)])
        }
        ("bShrinkwrapConstraint", "track_axis") => Enum("trackAxis", TRACK),
        ("bArmatureConstraint", "use_deform_preserve_volume") => Bit("flag", 1),
        ("bArmatureConstraint", "use_bone_envelopes") => Bit("flag", 2),
        ("bArmatureConstraint", "use_current_location") => Bit("flag", 4),
        ("bActionConstraint", "transform_channel") => Enum(
            "type",
            &[
                ("ROTATION_X", 0),
                ("ROTATION_Y", 1),
                ("ROTATION_Z", 2),
                ("SCALE_X", 10),
                ("SCALE_Y", 11),
                ("SCALE_Z", 12),
                ("LOCATION_X", 20),
                ("LOCATION_Y", 21),
                ("LOCATION_Z", 22),
            ],
        ),
        ("bActionConstraint", "mix_mode") => Enum(
            "mix_mode",
            &[
                ("AFTER_FULL", 0),
                ("AFTER", 1),
                ("BEFORE", 2),
                ("BEFORE_FULL", 3),
                ("AFTER_SPLIT", 4),
                ("BEFORE_SPLIT", 5),
                ("REPLACE", 6),
            ],
        ),
        ("bActionConstraint", "frame_start") => Int("start", -1048574, 1048574),
        ("bActionConstraint", "frame_end") => Int("end", -1048574, 1048574),
        ("bActionConstraint", "min") => Number("min", -MAX, MAX),
        ("bActionConstraint", "max") => Number("max", -MAX, MAX),
        ("bActionConstraint", "use_bone_object_action") => Bit("flag", 1),
        ("bActionConstraint", "use_eval_time") => Bit("flag", 2),
        ("bActionConstraint", "eval_time") => Number("eval_time", 0., 1.),
        ("bActionConstraint", "action_slot_handle") => {
            Int("action_slot_handle", 0, i32::MAX as i64)
        }
        ("bChildOfConstraint", "use_location_x") => Bit("flag", 1),
        ("bChildOfConstraint", "use_location_y") => Bit("flag", 2),
        ("bChildOfConstraint", "use_location_z") => Bit("flag", 4),
        ("bChildOfConstraint", "use_rotation_x") => Bit("flag", 8),
        ("bChildOfConstraint", "use_rotation_y") => Bit("flag", 16),
        ("bChildOfConstraint", "use_rotation_z") => Bit("flag", 32),
        ("bChildOfConstraint", "use_scale_x") => Bit("flag", 64),
        ("bChildOfConstraint", "use_scale_y") => Bit("flag", 128),
        ("bChildOfConstraint", "use_scale_z") => Bit("flag", 256),
        ("bChildOfConstraint", "set_inverse_pending") => Bit("flag", 512),
        ("bKinematicConstraint", "use_location") => Bit("flag", 32),
        ("bKinematicConstraint", "use_rotation") => Bit("flag", 2),
        ("bKinematicConstraint", "use_stretch") => Bit("flag", 16),
        ("bKinematicConstraint", "weight") => Number("weight", 0., 1.),
        ("bKinematicConstraint", "orient_weight") => Number("orientweight", 0., 1.),
        ("bKinematicConstraint", "distance") => Number("dist", 0., MAX),
        _ => return None,
    };
    Some(field)
}

pub(super) fn get(e: &NativeEngine, h: Handle, path: &str) -> Result<Option<Value>> {
    let v = e.value(h)?;
    if v.ty() != "bConstraint" {
        return fields::get(e, h, v, path);
    }
    if let Some(data) = v.follow("data") {
        if constraint_data_mapping(data, path).is_some() {
            return e
                .get_json(e.handle(Key::data(h.owner(), data.old()))?, path)
                .map(Some);
        }
        if path == "inverse_matrix" && data.ty() == "bChildOfConstraint" {
            let cols = data.floats::<16>("invmat");
            let rows: [[f32; 4]; 4] =
                std::array::from_fn(|r| std::array::from_fn(|c| cols[4 * c + r]));
            return Ok(Some(json!(rows)));
        }
    }
    if matches!(
        path,
        "subtarget" | "chain_count" | "iterations" | "pole_subtarget" | "pole_angle" | "use_tail"
    ) {
        let Some(data) = v.follow("data") else {
            return Err(ShimError::missing(format!("{}.{path}", v.ty())));
        };
        return match (data.ty(), path) {
            (_, "subtarget") if data.field("subtarget").is_some() => {
                Ok(Some(json!(data.string("subtarget"))))
            }
            ("bKinematicConstraint", "chain_count") => Ok(Some(json!(data.int("rootbone")))),
            ("bKinematicConstraint", "iterations") => Ok(Some(json!(data.int("iterations")))),
            ("bKinematicConstraint", "pole_subtarget") => {
                Ok(Some(json!(data.string("polesubtarget"))))
            }
            ("bKinematicConstraint", "pole_angle") => Ok(Some(json!(data.float("poleangle")))),
            ("bKinematicConstraint", "use_tail") => Ok(Some(json!(data.int("flag") & 1 != 0))),
            _ => Err(ShimError::missing(format!("{}.{path}", v.ty()))),
        };
    }
    let Some(data) = v.follow("data") else {
        return Ok(None);
    };
    if data.ty() != "bTransformConstraint" {
        return Ok(None);
    }
    let axis_name = |i: i64| match i {
        0 => "X",
        1 => "Y",
        _ => "Z",
    };
    let comp_name = |i: i64| match i {
        1 => "ROTATION",
        2 => "SCALE",
        _ => "LOCATION",
    };
    let out = match path {
        "map_from" => json!(comp_name(data.int("from"))),
        "map_to" => json!(comp_name(data.int("to"))),
        "use_motion_extrapolate" => json!(data.int("expo") != 0),
        "map_to_x_from" => json!(axis_name(
            data.field("map")
                .and_then(|f| f.at(0))
                .map_or(0, |e| e.int(""))
        )),
        "map_to_y_from" => json!(axis_name(
            data.field("map")
                .and_then(|f| f.at(1))
                .map_or(1, |e| e.int(""))
        )),
        "map_to_z_from" => json!(axis_name(
            data.field("map")
                .and_then(|f| f.at(2))
                .map_or(2, |e| e.int(""))
        )),
        "from_min_x" => json!(data.floats::<3>("from_min")[0]),
        "from_min_y" => json!(data.floats::<3>("from_min")[1]),
        "from_min_z" => json!(data.floats::<3>("from_min")[2]),
        "from_max_x" => json!(data.floats::<3>("from_max")[0]),
        "from_max_y" => json!(data.floats::<3>("from_max")[1]),
        "from_max_z" => json!(data.floats::<3>("from_max")[2]),
        "to_min_x" => json!(data.floats::<3>("to_min")[0]),
        "to_min_y" => json!(data.floats::<3>("to_min")[1]),
        "to_min_z" => json!(data.floats::<3>("to_min")[2]),
        "to_max_x" => json!(data.floats::<3>("to_max")[0]),
        "to_max_y" => json!(data.floats::<3>("to_max")[1]),
        "to_max_z" => json!(data.floats::<3>("to_max")[2]),
        "from_min_x_rot" => json!(data.floats::<3>("from_min_rot")[0]),
        "from_min_y_rot" => json!(data.floats::<3>("from_min_rot")[1]),
        "from_min_z_rot" => json!(data.floats::<3>("from_min_rot")[2]),
        "from_max_x_rot" => json!(data.floats::<3>("from_max_rot")[0]),
        "from_max_y_rot" => json!(data.floats::<3>("from_max_rot")[1]),
        "from_max_z_rot" => json!(data.floats::<3>("from_max_rot")[2]),
        "to_min_x_rot" => json!(data.floats::<3>("to_min_rot")[0]),
        "to_min_y_rot" => json!(data.floats::<3>("to_min_rot")[1]),
        "to_min_z_rot" => json!(data.floats::<3>("to_min_rot")[2]),
        "to_max_x_rot" => json!(data.floats::<3>("to_max_rot")[0]),
        "to_max_y_rot" => json!(data.floats::<3>("to_max_rot")[1]),
        "to_max_z_rot" => json!(data.floats::<3>("to_max_rot")[2]),
        "from_min_x_scale" => json!(data.floats::<3>("from_min_scale")[0]),
        "from_min_y_scale" => json!(data.floats::<3>("from_min_scale")[1]),
        "from_min_z_scale" => json!(data.floats::<3>("from_min_scale")[2]),
        "from_max_x_scale" => json!(data.floats::<3>("from_max_scale")[0]),
        "from_max_y_scale" => json!(data.floats::<3>("from_max_scale")[1]),
        "from_max_z_scale" => json!(data.floats::<3>("from_max_scale")[2]),
        "to_min_x_scale" => json!(data.floats::<3>("to_min_scale")[0]),
        "to_min_y_scale" => json!(data.floats::<3>("to_min_scale")[1]),
        "to_min_z_scale" => json!(data.floats::<3>("to_min_scale")[2]),
        "to_max_x_scale" => json!(data.floats::<3>("to_max_scale")[0]),
        "to_max_y_scale" => json!(data.floats::<3>("to_max_scale")[1]),
        "to_max_z_scale" => json!(data.floats::<3>("to_max_scale")[2]),
        _ => return Ok(None),
    };
    Ok(Some(out))
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let v = e.value(h)?;
    if matches!(v.ty(), "Bone" | "bPoseChannel") && path == "name" {
        e.set_armature_bone_name(h, value.as_str().ok_or_else(|| ShimError::value("expected a bone name"))?)?;
        return Ok(true);
    }
    if v.ty() == "Bone" && matches!(path, "head" | "tail" | "roll") {
        return Err(ShimError::read_only(path));
    }
    if v.ty() != "bConstraint" {
        return fields::set(e, h, path, value);
    }
    if let Some(data) = v.follow("data") {
        let key = Key::data(h.owner(), data.old());
        if constraint_data_mapping(data, path).is_some() {
            e.set_json(e.handle(key)?, path, value.clone())?;
            return Ok(true);
        }
        if path == "inverse_matrix" && data.ty() == "bChildOfConstraint" {
            let rows: [[f32; 4]; 4] = serde_json::from_value(value.clone())
                .map_err(|_| ShimError::value("expected a 4×4 matrix"))?;
            let cols: [f32; 16] = std::array::from_fn(|i| rows[i % 4][i / 4]);
            if !cols.iter().all(|v| v.is_finite()) {
                return Err(ShimError::range(path));
            }
            e.edit(move |e| {
                let flag = e.value(key)?.int("flag");
                e.floats(key, "invmat", &cols)?;
                e.int(key, "flag", flag & !512)
            })?;
            return Ok(true);
        }
    }
    if matches!(
        path,
        "subtarget" | "chain_count" | "iterations" | "pole_subtarget" | "pole_angle" | "use_tail"
    ) {
        let string = || {
            value
                .as_str()
                .ok_or_else(|| ShimError::value("expected string"))
        };
        let boolean = || {
            value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected boolean"))
        };
        let data_old = v.ptr("data");
        let Some(data) = v.follow("data") else {
            return Err(ShimError::read_only(path));
        };
        let data_ty = data.ty();
        let has_sub = data.field("subtarget").is_some();
        let data_key = Key::data(h.owner(), data_old);
        match (data_ty, path) {
            (_, "subtarget") if has_sub => {
                let s = string()?;
                e.edit(move |e| e.string(data_key, "subtarget", s))?;
            }
            ("bKinematicConstraint", "chain_count") => {
                let n = value
                    .as_i64()
                    .ok_or_else(|| ShimError::value("expected integer"))?;
                if !(0..=255).contains(&n) {
                    return Err(ShimError::range(path));
                }
                e.edit(move |e| e.int(data_key, "rootbone", n))?;
            }
            ("bKinematicConstraint", "iterations") => {
                let n = value
                    .as_i64()
                    .ok_or_else(|| ShimError::value("expected integer"))?;
                if !(0..=10_000).contains(&n) {
                    return Err(ShimError::range(path));
                }
                e.edit(move |e| e.int(data_key, "iterations", n))?;
            }
            ("bKinematicConstraint", "pole_subtarget") => {
                let s = string()?;
                e.edit(move |e| e.string(data_key, "polesubtarget", s))?;
            }
            ("bKinematicConstraint", "pole_angle") => {
                let n = number(value)?;
                e.edit(move |e| e.floats(data_key, "poleangle", &[n as f32]))?;
            }
            ("bKinematicConstraint", "use_tail") => {
                let b = boolean()?;
                e.edit(move |e| {
                    let old = e.value(data_key)?.int("flag");
                    e.int(data_key, "flag", if b { old | 1 } else { old & !1 })
                })?;
            }
            _ => return Err(ShimError::read_only(path)),
        }
        return Ok(true);
    }
    let data_old = v.ptr("data");
    let Some(data) = v.follow("data") else {
        return Ok(false);
    };
    if data.ty() != "bTransformConstraint" {
        return Ok(false);
    }
    let dk = Key::data(h.owner(), data_old);
    let parse_comp = |val: &Value| -> Result<i64> {
        match val.as_str() {
            Some("LOCATION") => Ok(0),
            Some("ROTATION") => Ok(1),
            Some("SCALE") => Ok(2),
            _ => Err(ShimError::value(path)),
        }
    };
    let parse_axis = |val: &Value| -> Result<u8> {
        match val.as_str() {
            Some("X") => Ok(0),
            Some("Y") => Ok(1),
            Some("Z") => Ok(2),
            _ => Err(ShimError::value(path)),
        }
    };
    match path {
        "map_from" => {
            let c = parse_comp(value)?;
            e.edit(move |e| e.int(dk, "from", c))?;
        }
        "map_to" => {
            let c = parse_comp(value)?;
            e.edit(move |e| e.int(dk, "to", c))?;
        }
        "use_motion_extrapolate" => {
            let b = value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected boolean"))?;
            e.edit(move |e| e.int(dk, "expo", i64::from(b)))?;
        }
        "map_to_x_from" | "map_to_y_from" | "map_to_z_from" => {
            let idx = match path {
                "map_to_x_from" => 0,
                "map_to_y_from" => 1,
                _ => 2,
            };
            let ax = parse_axis(value)?;
            e.edit(move |e| {
                let dst = e.field(dk, "map")?;
                if idx < dst.len() {
                    dst[idx] = ax;
                }
                Ok(())
            })?;
        }
        _ => {
            let slot = match path {
                "from_min_x" => Some(("from_min", 0)),
                "from_min_y" => Some(("from_min", 1)),
                "from_min_z" => Some(("from_min", 2)),
                "from_max_x" => Some(("from_max", 0)),
                "from_max_y" => Some(("from_max", 1)),
                "from_max_z" => Some(("from_max", 2)),
                "to_min_x" => Some(("to_min", 0)),
                "to_min_y" => Some(("to_min", 1)),
                "to_min_z" => Some(("to_min", 2)),
                "to_max_x" => Some(("to_max", 0)),
                "to_max_y" => Some(("to_max", 1)),
                "to_max_z" => Some(("to_max", 2)),
                "from_min_x_rot" => Some(("from_min_rot", 0)),
                "from_min_y_rot" => Some(("from_min_rot", 1)),
                "from_min_z_rot" => Some(("from_min_rot", 2)),
                "from_max_x_rot" => Some(("from_max_rot", 0)),
                "from_max_y_rot" => Some(("from_max_rot", 1)),
                "from_max_z_rot" => Some(("from_max_rot", 2)),
                "to_min_x_rot" => Some(("to_min_rot", 0)),
                "to_min_y_rot" => Some(("to_min_rot", 1)),
                "to_min_z_rot" => Some(("to_min_rot", 2)),
                "to_max_x_rot" => Some(("to_max_rot", 0)),
                "to_max_y_rot" => Some(("to_max_rot", 1)),
                "to_max_z_rot" => Some(("to_max_rot", 2)),
                "from_min_x_scale" => Some(("from_min_scale", 0)),
                "from_min_y_scale" => Some(("from_min_scale", 1)),
                "from_min_z_scale" => Some(("from_min_scale", 2)),
                "from_max_x_scale" => Some(("from_max_scale", 0)),
                "from_max_y_scale" => Some(("from_max_scale", 1)),
                "from_max_z_scale" => Some(("from_max_scale", 2)),
                "to_min_x_scale" => Some(("to_min_scale", 0)),
                "to_min_y_scale" => Some(("to_min_scale", 1)),
                "to_min_z_scale" => Some(("to_min_scale", 2)),
                "to_max_x_scale" => Some(("to_max_scale", 0)),
                "to_max_y_scale" => Some(("to_max_scale", 1)),
                "to_max_z_scale" => Some(("to_max_scale", 2)),
                _ => None,
            };
            let Some((field, axis)) = slot else {
                return Ok(false);
            };
            let f = number(value)? as f32;
            let mut cur = data.floats::<3>(field);
            cur[axis] = f;
            e.edit(move |e| e.floats(dk, field, &cur))?;
        }
    }
    Ok(true)
}
