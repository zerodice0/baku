use super::{Field, Handle, Key, NativeEngine, Record, Result, ShimError, Value, json, number};
use crate::dom::animation::author::{MODIFIER_TYPES, recalculate_editor_handles};

const MAX: f64 = f32::MAX as f64;
const BLEND: &[(&str, i64)] = &[
    ("REPLACE", 0),
    ("ADD", 1),
    ("SUBTRACT", 2),
    ("MULTIPLY", 3),
    ("COMBINE", 4),
];
const EXTEND: &[(&str, i64)] = &[("HOLD", 0), ("HOLD_FORWARD", 1), ("NOTHING", 2)];
const CYCLE: &[(&str, i64)] = &[
    ("NONE", 0),
    ("REPEAT", 1),
    ("REPEAT_OFFSET", 2),
    ("MIRROR", 3),
];

pub(super) fn mapping(v: Record<'_>, key: &str) -> Option<Field> {
    use Field::*;
    Some(match (v.ty(), key) {
        ("FCurve", "extrapolation") => Enum("extend", &[("CONSTANT", 0), ("LINEAR", 1)]),
        ("FCurve", "auto_smoothing") => Enum("auto_smoothing", &[("NONE", 0), ("CONT_ACCEL", 1)]),
        ("FCurve", "select") => Bit("flag", 1 << 1),
        ("FCurve", "lock") => Bit("flag", 1 << 3),
        ("FCurve", "hide") => InvBit("flag", 1),
        ("FCurve", "is_valid") => InvBit("flag", 1 << 10),
        ("FModifier", "mute") => Bit("flag", 1 << 3),
        ("FModifier", "active") => Bit("flag", 1 << 2),
        ("FModifier", "is_valid") => InvBit("flag", 1),
        ("FModifier", "show_expanded") => Bit("ui_expand_flag", 1),
        ("FModifier", "use_restricted_range") => Bit("flag", 1 << 4),
        ("FModifier", "use_influence") => Bit("flag", 1 << 5),
        ("FModifier", "influence") => Number("influence", 0., 1.),
        ("FModifier", "frame_start") => Number("sfra", -1_048_574., 1_048_574.),
        ("FModifier", "frame_end") => Number("efra", -1_048_574., 1_048_574.),
        ("FModifier", "blend_in") => Number("blendin", 0., MAX),
        ("FModifier", "blend_out") => Number("blendout", 0., MAX),
        ("NlaTrack", "active") => Bit("flag", 1),
        ("NlaTrack", "select") => Bit("flag", 1 << 1),
        ("NlaTrack", "mute") => Bit("flag", 1 << 2),
        ("NlaTrack", "is_solo") => Bit("flag", 1 << 3),
        ("NlaTrack", "lock") => Bit("flag", 1 << 4),
        ("NlaStrip", "type") => Enum(
            "type",
            &[("CLIP", 0), ("TRANSITION", 1), ("META", 2), ("SOUND", 3)],
        ),
        ("NlaStrip", "extrapolation") => Enum("extendmode", EXTEND),
        ("NlaStrip", "blend_type") => Enum("blendmode", BLEND),
        ("NlaStrip", "frame_start" | "frame_start_raw" | "frame_start_ui") => {
            Number("start", -MAX, MAX)
        }
        ("NlaStrip", "frame_end" | "frame_end_raw" | "frame_end_ui") => Number("end", -MAX, MAX),
        ("NlaStrip", "action_frame_start") => Number("actstart", -MAX, MAX),
        ("NlaStrip", "action_frame_end") => Number("actend", -MAX, MAX),
        ("NlaStrip", "blend_in") => Number("blendin", 0., MAX),
        ("NlaStrip", "blend_out") => Number("blendout", 0., MAX),
        ("NlaStrip", "repeat") => Number("repeat", 0.01, 1000.),
        ("NlaStrip", "scale") => Number("scale", 0.0001, 1000.),
        ("NlaStrip", "influence") => Number("influence", 0., 1.),
        ("NlaStrip", "strip_time") => Number("strip_time", -MAX, MAX),
        ("NlaStrip", "active") => Bit("flag", 1),
        ("NlaStrip", "select") => Bit("flag", 1 << 1),
        ("NlaStrip", "mute") => Bit("flag", 1 << 12),
        ("NlaStrip", "use_animated_influence") => Bit("flag", 1 << 5),
        ("NlaStrip", "use_animated_time") => Bit("flag", 1 << 6),
        ("NlaStrip", "use_animated_time_cyclic") => Bit("flag", 1 << 7),
        ("NlaStrip", "use_sync_length") => Bit("flag", 1 << 9),
        ("NlaStrip", "use_auto_blend") => Bit("flag", 1 << 10),
        ("NlaStrip", "use_reverse") => Bit("flag", 1 << 11),
        ("NlaStrip", "action_slot_handle") => Int("action_slot_handle", 0, i32::MAX as i64),
        ("NlaStrip" | "AnimData", "last_slot_identifier") => {
            Text(crate::dom::animation::author::slot_identifier_field(v)?)
        }
        ("AnimData", "use_nla") => InvBit("flag", 1 << 1),
        ("AnimData", "use_tweak_mode") => Bit("flag", 1 << 2),
        ("AnimData", "action_extrapolation") => Enum("act_extendmode", EXTEND),
        ("AnimData", "action_blend_type") => Enum("act_blendmode", BLEND),
        ("AnimData", "action_influence") => Number("act_influence", 0., 1.),
        ("AnimData", "action_slot_handle") => Int(
            if v.field("slot_handle").is_some() {
                "slot_handle"
            } else {
                "action_slot_handle"
            },
            0,
            i32::MAX as i64,
        ),
        ("ActionSlot", "identifier") => Text(if v.field("identifier").is_some() {
            "identifier"
        } else {
            "name"
        }),
        ("ActionSlot", "handle") => Int("handle", 0, i32::MAX as i64),
        ("ActionSlot", "active" | "select" | "show_expanded") => {
            let flags = if v.field("slot_flags").is_some() {
                "slot_flags"
            } else {
                "flag"
            };
            let bit = match key {
                "active" => 4,
                "select" => 2,
                _ => 1,
            };
            Bit(flags, bit)
        }
        ("ActionChannelBag", "slot_handle") => Int("slot_handle", 0, i32::MAX as i64),
        ("ActionLayer", "influence") => Number("influence", 0., 1.),
        ("ActionStrip", "type") => Enum("strip_type", &[("KEYFRAME", 0)]),
        ("bAction", "use_frame_range") => Bit("flag", 1 << 12),
        ("bAction", "use_cyclic") => Bit("flag", 1 << 13),
        ("bAction", "frame_start") => Number("frame_start", -MAX, MAX),
        ("bAction", "frame_end") => Number("frame_end", -MAX, MAX),
        ("BoneCollection", "is_visible") => Bit("flags", 1),
        ("BoneCollection", "is_solo") => Bit("flags", 1 << 4),
        ("BoneCollection", "is_expanded") => Bit("flags", 1 << 5),
        _ => return None,
    })
}

fn modifier_field(ty: &str, key: &str) -> Option<Field> {
    use Field::*;
    Some(match (ty, key) {
        ("FMod_Generator" | "FMod_FunctionGenerator", "use_additive") => Bit("flag", 1),
        ("FMod_FunctionGenerator", "amplitude") => Number("amplitude", -MAX, MAX),
        ("FMod_FunctionGenerator", "phase_multiplier") => Number("phase_multiplier", -MAX, MAX),
        ("FMod_FunctionGenerator", "phase_offset") => Number("phase_offset", -MAX, MAX),
        ("FMod_FunctionGenerator", "value_offset") => Number("value_offset", -MAX, MAX),
        ("FMod_FunctionGenerator", "function_type") => Enum(
            "type",
            &[
                ("SIN", 0),
                ("COS", 1),
                ("TAN", 2),
                ("SQRT", 3),
                ("LN", 4),
                ("SINC", 5),
            ],
        ),
        ("FMod_Envelope", "reference_value") => Number("midval", -MAX, MAX),
        ("FMod_Envelope", "default_min") => Number("min", -MAX, MAX),
        ("FMod_Envelope", "default_max") => Number("max", -MAX, MAX),
        ("FMod_Cycles", "mode_before") => Enum("before_mode", CYCLE),
        ("FMod_Cycles", "mode_after") => Enum("after_mode", CYCLE),
        ("FMod_Cycles", "cycles_before") => Int("before_cycles", 0, i16::MAX as i64),
        ("FMod_Cycles", "cycles_after") => Int("after_cycles", 0, i16::MAX as i64),
        ("FMod_Noise", "blend_type") => Enum("modification", &BLEND[..4]),
        ("FMod_Noise", "scale") => Number("size", 0., MAX),
        ("FMod_Noise", "strength") => Number("strength", -MAX, MAX),
        ("FMod_Noise", "phase") => Number("phase", -MAX, MAX),
        ("FMod_Noise", "offset") => Number("offset", -MAX, MAX),
        ("FMod_Noise", "lacunarity") => Number("lacunarity", 0., MAX),
        ("FMod_Noise", "roughness") => Number("roughness", 0., 1.),
        ("FMod_Noise", "depth") => Int("depth", 0, 30),
        ("FMod_Noise", "use_legacy_noise") => Bit("legacy_noise", 1),
        ("FMod_Limits", "use_min_x") => Bit("flag", 1),
        ("FMod_Limits", "use_max_x") => Bit("flag", 2),
        ("FMod_Limits", "use_min_y") => Bit("flag", 4),
        ("FMod_Limits", "use_max_y") => Bit("flag", 8),
        ("FMod_Limits", "min_x") => Number("rect.xmin", -MAX, MAX),
        ("FMod_Limits", "max_x") => Number("rect.xmax", -MAX, MAX),
        ("FMod_Limits", "min_y") => Number("rect.ymin", -MAX, MAX),
        ("FMod_Limits", "max_y") => Number("rect.ymax", -MAX, MAX),
        ("FMod_Stepped", "frame_step") => Number("step_size", 1., MAX),
        ("FMod_Stepped", "frame_offset") => Number("offset", -MAX, MAX),
        ("FMod_Stepped", "use_frame_start") => Bit("flag", 1),
        ("FMod_Stepped", "use_frame_end") => Bit("flag", 2),
        ("FMod_Stepped", "frame_start") => Number("start_frame", -MAX, MAX),
        ("FMod_Stepped", "frame_end") => Number("end_frame", -MAX, MAX),
        ("FMod_Smooth", "sigma") => Number("sigma", 0.1, 100.),
        ("FMod_Smooth", "filter_width") => Int("filter_width", 1, 32),
        _ => return None,
    })
}

pub(super) fn get(e: &NativeEngine, h: Handle, v: Record<'_>, path: &str) -> Result<Option<Value>> {
    let out = match (v.ty(), path) {
        ("FCurve", "data_path") => json!(if v.field("rna_path").is_some() {
            v.string("rna_path")
        } else {
            v.string("rna_path_ptr")
        }),
        ("FModifier", "type") => json!(
            MODIFIER_TYPES
                .iter()
                .find(|m| m.1 == v.int("type"))
                .map_or("NULL", |m| m.0)
        ),
        ("FModifier", path) => {
            if let Some(value) = e.fmodifier_generator_get(h, path)? {
                return Ok(Some(value));
            }
            let Some(data) = v.follow("data") else {
                return Ok(None);
            };
            if matches!(path, "frame_start" | "frame_end") && data.ty() == "FMod_Stepped"
                || mapping(v, path).is_none()
            {
                let Some(field) = modifier_field(data.ty(), path) else {
                    return Ok(None);
                };
                match field {
                    Field::Number(f, ..) => json!(data.float(f)),
                    Field::Int(f, ..) => json!(data.int(f)),
                    Field::Bit(f, bit) => json!(data.int(f) & bit != 0),
                    Field::Enum(f, names) => json!(
                        names
                            .iter()
                            .find(|x| x.1 == data.int(f))
                            .map_or(names[0].0, |x| x.0)
                    ),
                    _ => unreachable!(),
                }
            } else {
                return Ok(None);
            }
        }
        ("ActionSlot", "name" | "name_display") => json!(
            v.string(if v.field("identifier").is_some() {
                "identifier"
            } else {
                "name"
            })
            .get(2..)
            .unwrap_or_default()
        ),
        ("ActionSlot", "target_id_type") => json!(e.action_slot_type(h)?),
        ("BoneCollection", "is_visible_effectively" | "is_visible_ancestors") => {
            json!(e.bone_collection_visibility(h, path == "is_visible_effectively")?)
        }
        _ => return Ok(None),
    };
    Ok(Some(out))
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, arg: &Value) -> Result<bool> {
    let v = e.value(h)?;
    let boolean = || {
        arg.as_bool()
            .ok_or_else(|| ShimError::value("expected a boolean"))
    };
    match (v.ty(), path) {
        ("NlaTrack", "is_solo") => e.nla_track_solo(h, boolean()?)?,
        ("NlaStrip", path) => {
            if matches!(path, "type" | "action_slot_handle") {
                return Err(ShimError::read_only(path));
            }
            return e.nla_strip_set(h, path, arg);
        }
        ("AnimData", "use_tweak_mode") => {
            let upper_tracks = v.int("flag") & (1 << 5) != 0;
            e.nla_tweak(h, boolean()?, upper_tracks)?;
        }
        ("AnimData", "action_slot_handle") => return Err(ShimError::read_only(path)),
        ("FCurve", "data_path") => e.fcurve_set_path(
            h,
            arg.as_str()
                .ok_or_else(|| ShimError::value("expected a data path"))?,
        )?,
        ("FModifier", "type" | "is_valid") => return Err(ShimError::read_only(path)),
        ("FModifier", path) => {
            if e.fmodifier_generator_set(h, path, arg)? {
                return Ok(true);
            }
            let v = e.value(h)?;
            let data = v.follow("data");
            let curve = v.ptr("curve");
            let cycle = (v.int("type") == 4 && curve != 0).then(|| Key::data(h.owner(), curve));
            if let Some(curve) = cycle
                && let Some(bit) = match path { "mute" => Some(8), "use_restricted_range" => Some(16), "use_influence" => Some(32), _ => None }
            {
                let flags = v.int("flag");
                let next = if boolean()? { flags | bit } else { flags & !bit };
                return e.edit(|e| {
                    e.int(h.key, "flag", next)?;
                    recalculate_editor_handles(e, curve)?;
                    Ok(true)
                });
            }
            if (!matches!(path, "frame_start" | "frame_end")
                || data.is_some_and(|d| d.ty() == "FMod_Stepped"))
                && (mapping(v, path).is_none() || matches!(path, "frame_start" | "frame_end"))
                && let Some(d) = data
                && let Some(field) = modifier_field(d.ty(), path)
            {
                let key = Key::data(h.owner(), d.old());
                let bits = match field {
                    Field::Bit(f, _) => d.int(f),
                    _ => 0,
                };
                e.edit(|e| {
                    match field {
                        Field::Number(f, min, max) => {
                            e.floats(key, f, &[number(arg)?.clamp(min, max) as f32])
                        }
                        Field::Int(f, min, max) => e.int(
                            key,
                            f,
                            arg.as_i64()
                                .ok_or_else(|| ShimError::value("expected an integer"))?
                                .clamp(min, max),
                        ),
                        Field::Bit(f, bit) => {
                            e.int(key, f, if boolean()? { bits | bit } else { bits & !bit })
                        }
                        Field::Enum(f, names) => {
                            let val = arg
                                .as_str()
                                .and_then(|name| names.iter().find(|x| x.0 == name))
                                .ok_or_else(|| ShimError::value(format!("invalid {path}")))?;
                            e.int(key, f, val.1)
                        }
                        _ => unreachable!(),
                    }?;
                    if let Some(curve) = cycle { recalculate_editor_handles(e, curve)?; }
                    Ok(())
                })?;
            } else if matches!(path, "frame_start" | "frame_end" | "blend_in" | "blend_out") {
                let (start, end) = (v.float("sfra"), v.float("efra"));
                let x = number(arg)?.clamp(-1_048_574., 1_048_574.) as f32;
                e.edit(|e| match path {
                    "frame_start" => {
                        e.floats(h.key, "sfra", &[x])?;
                        e.floats(h.key, "efra", &[end.max(x)])
                    }
                    "frame_end" => {
                        e.floats(h.key, "efra", &[x])?;
                        e.floats(h.key, "sfra", &[start.min(x)])
                    }
                    "blend_in" => e.floats(h.key, "blendin", &[x.clamp(0., (end - start).max(0.))]),
                    _ => e.floats(h.key, "blendout", &[x.clamp(0., (end - start).max(0.))]),
                })?;
            } else {
                return Ok(false);
            }
        }
        ("BoneCollection", "is_solo") => e.bone_collection_solo(h, boolean()?)?,
        ("ActionSlot", "target_id_type" | "handle" | "active" | "identifier")
        | ("ActionStrip", "type")
        | ("ActionChannelBag", "slot_handle") => return Err(ShimError::read_only(path)),
        _ => return Ok(false),
    }
    Ok(true)
}
