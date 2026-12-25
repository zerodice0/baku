use super::{Field, Handle, Key, NativeEngine, Record, Result, ShimError, Value, json};
use crate::dom::nested::vse::{
    self, BLENDS, MAX_CHANNEL, MODS, TYPES, bounds, content_length, fps, name, split_path, tree,
};
use std::collections::HashSet;

pub(super) fn mapping(v: Record<'_>, key: &str) -> Option<Field> {
    use Field::*;
    const M: f64 = f32::MAX as f64;
    const ZERO_ONE: &[(&str, i64)] = &[("STRIP", 0), ("ID", 1)];
    const ALIGN: &[(&str, i64)] = &[("LEFT", 0), ("CENTER", 1), ("RIGHT", 2)];
    Some(match (vse::record_type(v), key) {
        ("Mask", "frame_start") => Int("sfra", -1048574, 1048574),
        ("Mask", "frame_end") => Int("efra", -1048574, 1048574),
        ("Mask", "active_layer_index") => Int("masklay_act", -1, 4096),
        ("MaskLayer", "hide" | "hide_select" | "hide_render") => Bit(
            if v.field("restrictflag").is_some() {"restrictflag"} else {"visibility_flag"},
            match key {"hide"=>1,"hide_select"=>2,_=>4},
        ),
        ("MaskLayer", "select") => Bit("flag", 32),
        ("MaskLayer", "alpha") => Number("alpha", 0., 1.),
        ("MaskLayer", "blend") => Enum(
            "blend",
            &[
                ("ADD", 0),
                ("SUBTRACT", 1),
                ("LIGHTEN", 2),
                ("DARKEN", 3),
                ("MUL", 4),
                ("REPLACE", 5),
                ("DIFFERENCE", 6),
                ("MERGE_ADD", 7),
                ("MERGE_SUBTRACT", 8),
            ],
        ),
        ("MaskLayer", "invert") => Bit("blend_flag", 1),
        ("MaskLayer", "falloff") => Enum(
            "falloff",
            &[
                ("SMOOTH", 0),
                ("SPHERE", 1),
                ("ROOT", 2),
                ("SHARP", 3),
                ("LINEAR", 4),
                ("INVERSE_SQUARE", 7),
            ],
        ),
        ("MaskLayer", "fill_solver") => Enum("fill_solver", &[("SWEEP_LINE", 0), ("CDT", 1)]),
        ("MaskLayer", "use_fill_overlap") => Bit("flag", 128),
        ("MaskSpline", "offset_mode") => Enum("offset_mode", &[("EVEN", 0), ("SMOOTH", 1)]),
        ("MaskSpline", "weight_interpolation") => {
            Enum("weight_interp", &[("LINEAR", 1), ("EASE", 2)])
        }
        ("MaskSpline", "use_self_intersection_check") => Bit("flag", 8),
        ("Scene", "sequencer_colorspace_settings.name") => {
            Text("sequencer_colorspace_settings.name")
        }
        ("Editing", "proxy_storage") => Enum("proxy_storage", &[("PER_STRIP", 0), ("PROJECT", 1)]),
        ("SeqTimelineChannel", "name") => Text("name"),
        ("SeqTimelineChannel", "lock") => Bit("flag", 1),
        ("SeqTimelineChannel", "mute") => Bit("flag", 2),
        ("Strip", "channel") => Int("channel", 1, MAX_CHANNEL.into()),
        ("Strip", "color_tag") => Enum("color_tag", &[
            ("NONE", -1), ("COLOR_01", 0), ("COLOR_02", 1), ("COLOR_03", 2),
            ("COLOR_04", 3), ("COLOR_05", 4), ("COLOR_06", 5),
            ("COLOR_07", 6), ("COLOR_08", 7), ("COLOR_09", 8),
        ]),
        ("Strip", "frame_offset_start" | "left_handle_offset") => Number("startofs", -M, M),
        ("Strip", "frame_offset_end" | "right_handle_offset") => Number("endofs", -M, M),
        ("Strip", "animation_offset_start" | "content_trim_start") => {
            Int("anim_startofs", 0, i32::MAX.into())
        }
        ("Strip", "animation_offset_end" | "content_trim_end") => {
            Int("anim_endofs", 0, i32::MAX.into())
        }
        ("Strip", "blend_type") => Enum("blend_mode", BLENDS),
        ("Strip", "effect_fader") => Number("effect_fader", 0.0, 1.0),
        ("Strip", "use_default_fade") => Bit("flag", 1 << 22),
        ("Strip", "use_proxy") => Bit("flag", 1 << 15),
        ("Strip", "mute") => Bit("flag", 1 << 5),
        ("Strip", "lock") => Bit("flag", 1 << 14),
        ("Strip", "select") => Bit("flag", 1),
        ("Strip", "select_left_handle") => Bit("flag", 2),
        ("Strip", "select_right_handle") => Bit("flag", 4),
        ("Strip", "show_retiming_keys") => Bit("flag", 1 << 19),
        ("Strip", "use_reverse_frames") => Bit("flag", 1 << 7),
        ("Strip", "use_deinterlace") if v.int("type") != 4 => Bit("flag", 1 << 4),
        ("Strip", "use_flip_x") => Bit("flag", 1 << 11),
        ("Strip", "use_flip_y") => Bit("flag", 1 << 12),
        ("Strip", "use_float") => Bit("flag", 1 << 13),
        ("Strip", "use_auto_playback_rate") => Bit("flag", 1 << 17),
        ("Strip", "use_linear_modifiers") => Bit("flag", 1 << 21),
        ("Strip", "color_saturation") => Number("sat", 0.0, 20.0),
        ("Strip", "color_multiply") => Number("mul", 0.0, M),
        ("Strip", "strobe") => Number("strobe", 1.0, M),
        ("Strip", "volume") if matches!(v.int("type"), 1 | 2 | 4) => Number("volume", 0.0, M),
        ("Strip", "pan") => Number("pan", -2.0, 2.0),
        ("Strip", "sound_offset") => Number("sound_offset", -M, M),
        ("Strip", "show_waveform") => Bit("flag", 1 << 27),
        ("Strip", "pitch_correction") => Bit("flag", 1 << 31),
        ("Strip", "pitch" | "speed_factor" | "speed_multiplier") if v.int("type") != 29 => {
            Number("speed_factor", 0.0001, 100.0)
        }
        ("Strip", "scene_input") => {
            MaskedEnum("flag", 1 << 30, &[("CAMERA", 0), ("SEQUENCER", 1 << 30)])
        }
        ("Strip", "multicam_source") if v.int("type") == 30 => Int("multicam_source", 0, 128),
        ("Strip", "alpha_mode") => Enum("alpha_mode", &[("STRAIGHT", 0), ("PREMUL", 1)]),
        ("StripTransform", "offset_x") => Number("xofs", -M, M),
        ("StripTransform", "offset_y") => Number("yofs", -M, M),
        ("StripTransform", "scale_x") => Number("scale_x", 0.0, M),
        ("StripTransform", "scale_y") => Number("scale_y", 0.0, M),
        ("StripTransform", "rotation") => Number("rotation", -M, M),
        ("StripTransform", "origin") => Vector("origin", 2),
        ("StripTransform", "filter") => Enum(
            "filter",
            &[
                ("AUTO", -1),
                ("NEAREST", 0),
                ("BILINEAR", 1),
                ("BOX", 2),
                ("CUBIC_BSPLINE", 3),
                ("CUBIC_MITCHELL", 4),
            ],
        ),
        ("StripCrop", "min_x") => Int("left", 0, i32::MAX.into()),
        ("StripCrop", "max_x") => Int("right", 0, i32::MAX.into()),
        ("StripCrop", "min_y") => Int("bottom", 0, i32::MAX.into()),
        ("StripCrop", "max_y") => Int("top", 0, i32::MAX.into()),
        ("StripData", "directory") => Text("dirpath"),
        ("StripData", "colorspace_settings.name") => Text("colorspace_settings.name"),
        ("StripElem", "filename") => Text("filename"),
        ("StripProxy", "directory") => Text("dirpath"),
        ("bSound", "filepath") => Text("filepath"),
        ("SolidColorVars", "color") => Vector("col", 3),
        ("SolidColorVars", "width") => Int("width", 1, 65536),
        ("SolidColorVars", "height") => Int("height", 1, 65536),
        ("WipeVars", "angle") => Number("angle", -M, M),
        ("WipeVars", "blur_width") => Number("edgeWidth", 0.0, 1.0),
        ("WipeVars", "direction") => Enum("forward", &[("OUT", 0), ("IN", 1)]),
        ("WipeVars", "transition_type") => Enum(
            "wipetype",
            &[("SINGLE", 0), ("DOUBLE", 1), ("IRIS", 2), ("CLOCK", 3)],
        ),
        ("GlowVars", "threshold") => Number("fMini", 0.0, M),
        ("GlowVars", "clamp") => Number("fClamp", 0.0, M),
        ("GlowVars", "boost_factor") => Number("fBoost", 0.0, M),
        ("GlowVars", "blur_radius") => Number("dDist", 0.0, M),
        ("GlowVars", "quality") => Int("dQuality", 1, 5),
        ("GlowVars", "use_only_boost") => Bit("bNoComp", 1),
        ("GaussianBlurVars", "size_x") => Number("size_x", 0.0, M),
        ("GaussianBlurVars", "size_y") => Number("size_y", 0.0, M),
        ("ColorMixVars", "blend_effect") => Enum("blend_effect", BLENDS),
        ("ColorMixVars", "factor") => Number("factor", 0.0, 1.0),
        ("SpeedControlVars", "speed_control") => Enum(
            "speed_control_type",
            &[
                ("STRETCH", 0),
                ("MULTIPLY", 1),
                ("LENGTH", 2),
                ("FRAME_NUMBER", 3),
            ],
        ),
        ("SpeedControlVars", "speed_factor") => Number("speed_fader", -M, M),
        ("SpeedControlVars", "speed_length") => Number("speed_fader_length", 0.0, 100.0),
        ("SpeedControlVars", "speed_frame_number") => Number("speed_fader_frame_number", 0.0, M),
        ("SpeedControlVars", "use_frame_interpolate") => Bit("flags", 1 << 3),
        ("TextVars", "font_size") => Number("text_size", 0.0, M),
        ("TextVars", "space_line") => Number("space_line", 0.0, M),
        ("TextVars", "abs_space_line") => Number("abs_space_line", 0.0, M),
        ("TextVars", "color") => Vector("color", 4),
        ("TextVars", "shadow_color") => Vector("shadow_color", 4),
        ("TextVars", "box_color") => Vector("box_color", 4),
        ("TextVars", "outline_color") => Vector("outline_color", 4),
        ("TextVars", "location") => Vector("loc", 2),
        ("TextVars", "wrap_width") => Number("wrap_width", 0.0, 1.0),
        ("TextVars", "box_margin") => Number("box_margin", 0.0, 1.0),
        ("TextVars", "box_roundness") => Number("box_roundness", 0.0, 1.0),
        ("TextVars", "shadow_angle") => Number("shadow_angle", -M, M),
        ("TextVars", "shadow_offset") => Number("shadow_offset", 0.0, M),
        ("TextVars", "shadow_blur") => Number("shadow_blur", 0.0, M),
        ("TextVars", "outline_width") => Number("outline_width", 0.0, M),
        ("TextVars", "alignment_x") => Enum("align", ALIGN),
        ("TextVars", "anchor_x") => Enum("anchor_x", ALIGN),
        ("TextVars", "anchor_y") => Enum("anchor_y", &[("TOP", 0), ("CENTER", 1), ("BOTTOM", 2)]),
        ("TextVars", "use_shadow") => Bit("flag", 1),
        ("TextVars", "use_box") => Bit("flag", 2),
        ("TextVars", "use_bold") => Bit("flag", 4),
        ("TextVars", "use_italic") => Bit("flag", 8),
        ("TextVars", "use_outline") => Bit("flag", 16),
        ("TextVars", "use_absolute_line_spacing") => Bit("flag", 32),
        ("BrightContrastModifierData", "bright") => Number("bright", -100.0, 100.0),
        ("BrightContrastModifierData", "contrast") => Number("contrast", -100.0, 100.0),
        ("ColorBalanceModifierData", "color_multiply") => Number("color_multiply", 0.0, M),
        ("ColorBalanceModifierData", "color_balance.correction_method") => Enum(
            "color_balance.method",
            &[("LIFT_GAMMA_GAIN", 0), ("SLOPE_OFFSET_POWER", 1)],
        ),
        ("ColorBalanceModifierData", "color_balance.lift") => Vector("color_balance.lift", 3),
        ("ColorBalanceModifierData", "color_balance.gamma") => Vector("color_balance.gamma", 3),
        ("ColorBalanceModifierData", "color_balance.gain") => Vector("color_balance.gain", 3),
        ("ColorBalanceModifierData", "color_balance.slope") => Vector("color_balance.slope", 3),
        ("ColorBalanceModifierData", "color_balance.offset") => Vector("color_balance.offset", 3),
        ("ColorBalanceModifierData", "color_balance.power") => Vector("color_balance.power", 3),
        ("ColorBalanceModifierData", "color_balance.invert_gain") => Bit("color_balance.flag", 1),
        ("ColorBalanceModifierData", "color_balance.invert_gamma") => Bit("color_balance.flag", 2),
        ("ColorBalanceModifierData", "color_balance.invert_lift") => Bit("color_balance.flag", 4),
        ("ColorBalanceModifierData", "color_balance.invert_slope") => Bit("color_balance.flag", 8),
        ("ColorBalanceModifierData", "color_balance.invert_offset") => {
            Bit("color_balance.flag", 16)
        }
        ("ColorBalanceModifierData", "color_balance.invert_power") => Bit("color_balance.flag", 32),
        ("WhiteBalanceModifierData", "white_value") => Vector("white_value", 3),
        ("SequencerTonemapModifierData", "tonemap_type") => {
            Enum("type", &[("RH_SIMPLE", 0), ("RD_PHOTORECEPTOR", 1)])
        }
        ("SequencerTonemapModifierData", "key") => Number("key", 0.0, 1.0),
        ("SequencerTonemapModifierData", "offset") => Number("offset", 0.0, M),
        ("SequencerTonemapModifierData", "gamma") => Number("gamma", 0.0, M),
        ("SequencerTonemapModifierData", "intensity") => Number("intensity", -M, M),
        ("SequencerTonemapModifierData", "contrast") => Number("contrast", 0.0, 1.0),
        ("SequencerTonemapModifierData", "adaptation") => Number("adaptation", 0.0, 1.0),
        ("SequencerTonemapModifierData", "correction") => Number("correction", 0.0, 1.0),
        ("PitchModifierData", "mode") => Enum("mode", &[("SEMITONES", 0), ("RATIO", 1)]),
        ("PitchModifierData", "semitones") => Int("semitones", -48, 48),
        ("PitchModifierData", "cents") => Int("cents", -100, 100),
        ("PitchModifierData", "ratio") => Number("ratio", 0.01, 16.0),
        ("PitchModifierData", "preserve_formant") => Bit("preserve_formant", 1),
        ("PitchModifierData", "quality") => {
            Enum("quality", &[("HIGH", 0), ("FAST", 1), ("CONSISTENT", 2)])
        }
        ("EchoModifierData", "delay") => Number("delay", 0.0, 10.0),
        ("EchoModifierData", "feedback") => Number("feedback", 0.0, 1.0),
        ("EchoModifierData", "mix") => Number("mix", 0.0, 1.0),
        ("StripModifierData", "name") => Text("name"),
        ("StripModifierData", "mute") => Bit("flag", 1),
        ("StripModifierData", "show_expanded") => Bit("layout_panel_open_flag", 1),
        ("StripModifierData", "is_active") => Bit("flag", 4),
        ("StripModifierData", "show_preview") => Bit("flag", 8),
        ("StripModifierData", "input_mask_type") => Enum("mask_input_type", ZERO_ONE),
        ("StripModifierData", "mask_time") => Enum("mask_time", &[("RELATIVE", 0), ("ABSOLUTE", 1)]),
        (ty, key) if MODS.iter().any(|m| m.2 == ty) => match key {
            "name" => Text("modifier.name"),
            "mute" => Bit("modifier.flag", 1),
            "show_expanded" => Bit("modifier.layout_panel_open_flag", 1),
            "is_active" => Bit("modifier.flag", 4),
            "show_preview" => Bit("modifier.flag", 8),
            "input_mask_type" => Enum("modifier.mask_input_type", ZERO_ONE),
            "mask_time" => Enum("modifier.mask_time", &[("RELATIVE", 0), ("ABSOLUTE", 1)]),
            _ => return None,
        },
        _ => return None,
    })
}

pub(super) fn get(
    engine: &NativeEngine,
    h: Handle,
    v: Record<'_>,
    key: &str,
) -> Result<Option<Value>> {
    let out = match (vse::record_type(v), key) {
        ("SeqTimelineChannel", "number") => json!(v.int("index")),
        ("MaskLayer", "use_fill_holes") => json!(v.int("flag") & 64 == 0),
        ("MaskSpline", "use_fill") => json!(v.int("flag") & 4 == 0),
        ("MaskSpline", "use_cyclic") => json!(v.int("flag") & 2 != 0),
        ("Strip", "name") => json!(name(v)),
        ("Strip", "type") => json!(
            TYPES
                .iter()
                .find(|(_, n)| *n == v.int("type"))
                .map_or("UNKNOWN", |p| p.0)
        ),
        ("Strip", "input_count") => json!(vse::input_count(v.int("type"))),
        ("Strip", "blend_alpha") => json!(v.float("blend_opacity") / 100.0),
        ("Strip", "frame_start" | "content_start") => json!(v.float("start")),
        (
            "Strip",
            "frame_final_start"
            | "left_handle"
            | "frame_final_end"
            | "right_handle"
            | "frame_final_duration"
            | "duration"
            | "frame_duration"
            | "content_duration"
            | "content_end"
            | "fps",
        ) => {
            let rate = v.file().get(h.owner()).map_or(24.0, fps);
            let [l, r] = bounds(v, rate);
            match key {
                "left_handle" | "frame_final_start" => json!(l),
                "right_handle" | "frame_final_end" => json!(r),
                "frame_final_duration" | "duration" => json!(r - l),
                "fps" => json!(v.float("media_playback_rate")),
                "content_end" => json!(v.float("start") + content_length(v, rate) as f32),
                _ => json!(content_length(v, rate)),
            }
        }
        ("Strip", "filepath") if v.int("type") == 3 => {
            let d = v
                .follow("data")
                .ok_or_else(|| ShimError::missing("strip data"))?;
            json!(format!(
                "{}{}",
                d.string("dirpath"),
                d.follow("stripdata").map_or("", |s| s.string("filename"))
            ))
        }
        ("Strip", "directory" | "colorspace_settings.name") => {
            let field = if key == "directory" { "dirpath" } else { key };
            json!(v.follow("data").map_or("", |d| d.string(field)))
        }
        ("StripElem", "orig_width" | "orig_height") => json!(v.int(key)),
        ("StripElem", "orig_fps") => json!(v.float(key)),
        ("TextVars", "text") => json!(v.string("text_ptr")),
        (ty, "type") if MODS.iter().any(|m| m.2 == ty) => {
            json!(MODS.iter().find(|m| m.2 == ty).unwrap().0)
        }
        ("Strip", _) => {
            let Some(effect) = v.follow("effectdata") else {
                return Ok(None);
            };
            if key != "text" && mapping(effect, key).is_none() {
                return Ok(None);
            }
            return engine
                .get_json(engine.handle(Key::data(h.owner(), effect.old()))?, key)
                .map(Some);
        }
        _ => return Ok(None),
    };
    Ok(Some(out))
}

pub(super) fn set(engine: &mut NativeEngine, h: Handle, key: &str, value: &Value) -> Result<bool> {
    let doc = engine.doc.clone();
    let v = h.key.value(doc.blend())?;
    let num = || {
        value
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| ShimError::value("expected a finite number"))
    };
    let string = || {
        value
            .as_str()
            .ok_or_else(|| ShimError::value("expected a string"))
    };
    match (vse::record_type(v), key) {
        ("SeqTimelineChannel", "number") => return Err(ShimError::read_only(key)),
        ("SeqTimelineChannel", "name") => {
            let editing = doc.blend().get(h.owner()).and_then(|scene| scene.follow("ed"))
                .ok_or_else(|| ShimError::missing("sequence editor"))?;
            let owner = if editing.list("channels").any(|item| item.old() == h.old()) {
                editing
            } else {
                tree(editing).into_iter().map(|(_, strip)| strip)
                    .find(|strip| strip.list("channels").any(|item| item.old() == h.old()))
                    .ok_or_else(|| ShimError::missing("timeline channel owner"))?
            };
            let names = || owner.list("channels").filter(|item| item.old() != h.old())
                .map(|item| item.string("name"));
            let requested = string()?;
            let requested = if requested.is_empty() { "Channel" } else { requested };
            let requested = &requested[..requested.floor_char_boundary(requested.len().min(63))];
            if names().any(|name| name == requested) {
                let name = super::super::ids::view_layers::unique_name(&names().collect(), requested);
                engine.edit(|e| e.string(h.key, "name", &name))?;
            } else {
                engine.edit(|e| e.string(h.key, "name", requested))?;
            }
        }
        ("MaskSpline", "use_cyclic") => engine.vse_mask_set_cyclic(
            h,
            value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected a boolean"))?,
        )?,
        ("MaskSpline", "use_fill") | ("MaskLayer", "use_fill_holes") => {
            let flag = v.int("flag");
            let bit = if v.ty() == "MaskSpline" { 4 } else { 64 };
            let enabled = value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected a boolean"))?;
            engine.edit(|e| {
                e.int(
                    h.key,
                    "flag",
                    if enabled { flag & !bit } else { flag | bit },
                )
            })?;
        }
        ("Strip", "name") => {
            let ed = doc
                .blend()
                .get(h.owner())
                .and_then(|s| s.follow("ed"))
                .ok_or_else(|| ShimError::missing("missing sequence editor"))?;
            let used = tree(ed)
                .into_iter()
                .filter(|(_, s)| s.old() != h.old())
                .map(|(_, s)| name(s))
                .collect::<HashSet<_>>();
            let new = vse::unique_name(string()?, &used)?;
            let old = name(v);
            let prefix = |s: &str| {
                format!(
                    "sequence_editor.strips_all[{}]",
                    serde_json::to_string(s).unwrap()
                )
            };
            let (before, after) = (prefix(old), prefix(&new));
            let action = doc
                .blend()
                .get(h.owner())
                .and_then(|s| s.follow("adt"))
                .and_then(|a| a.follow("action"));
            engine.edit(|e| {
                e.string(h.key, "name", &format!("SQ{new}"))?;
                if let Some(action) = action {
                    let layered = action
                        .pointers("strip_keyframe_data_array")
                        .filter_map(|p| action.get(p))
                        .flat_map(|strip| strip.pointers("channelbag_array"))
                        .filter_map(|p| action.get(p))
                        .flat_map(|bag| bag.pointers("fcurve_array"))
                        .filter_map(|p| action.get(p));
                    let mut seen = HashSet::new();
                    for c in action
                        .list("curves")
                        .chain(layered)
                        .filter(|c| seen.insert(c.old()))
                    {
                        if let Some(tail) = c.string("rna_path").strip_prefix(&before) {
                            let mut bytes = format!("{after}{tail}").into_bytes();
                            bytes.push(0);
                            let owner = action.old();
                            let raw = e.raw(owner, &bytes)?;
                            e.ptr(Key::data(owner, c.old()), "rna_path", raw.old)?;
                            if c.ptr("rna_path") != 0 {
                                e.delete(Key::data(owner, c.ptr("rna_path")))?;
                            }
                        }
                    }
                }
                Ok(())
            })?;
        }
        (
            "Strip",
            "frame_start"
            | "content_start"
            | "left_handle"
            | "frame_final_start"
            | "right_handle"
            | "frame_final_end"
            | "frame_final_duration"
            | "duration",
        ) => {
            if v.ptr("input1") != 0 || v.ptr("input2") != 0 {
                return Err(ShimError::read_only(
                    "effect range is derived from its input strips",
                ));
            }
            let n = num()?.clamp(-1_048_574.0, 1_048_574.0) as f32;
            let fps = v.file().get(h.owner()).map_or(24.0, fps);
            let [l, r] = bounds(v, fps);
            let start = v.float("start");
            let (field, n) = match key {
                "frame_start" | "content_start" => {
                    let delta = (n - start).trunc();
                    if delta != 0.0 && v.list("seqbase").next().is_some() {
                        return Err(ShimError::unsupported("moving a populated meta strip requires translating its contents"));
                    }
                    ("start", start + delta)
                }
                "left_handle" | "frame_final_start" => {
                    let frame = n.trunc().min((r - 1) as f32);
                    let offset = frame - start;
                    if v.int("flag") & (1 << 18) != 0 {
                        engine.edit(|e| {
                            e.floats(h.key, "start", &[frame])?;
                            e.floats(h.key, "endofs", &[v.float("endofs") + offset])
                        })?;
                        engine.vse_refresh_ranges(h.owner())?;
                        return Ok(true);
                    }
                    ("startofs", offset)
                }
                _ => {
                    let end = if matches!(key, "duration" | "frame_final_duration") {
                        l as f32 + n
                    } else {
                        n
                    };
                    (
                        "endofs",
                        start + content_length(v, fps) as f32 - end.trunc().max((l + 1) as f32),
                    )
                }
            };
            engine.edit(|e| e.floats(h.key, field, &[n]))?;
            engine.vse_refresh_ranges(h.owner())?;
        }
        ("Strip", "channel") => {
            let requested = value.as_i64().ok_or_else(|| ShimError::value("expected a channel number"))?
                .clamp(1, MAX_CHANNEL.into()) as usize;
            let scene = doc.blend().get(h.owner()).ok_or_else(|| ShimError::missing("strip scene"))?;
            let parent = engine.value(engine.vse_parent(h)?)?;
            let rate = fps(scene);
            let [left, right] = bounds(v, rate);
            let mut occupied = [false; MAX_CHANNEL as usize + 1];
            for other in parent.list("seqbase").filter(|other| other.old() != v.old()) {
                let number = other.int("channel") as usize;
                if number < occupied.len() && !occupied[number] {
                    let [start, end] = bounds(other, rate);
                    occupied[number] = left < end && start < right;
                }
            }
            let channel = if occupied[requested] {
                for channel in parent.list("channels").filter(|channel| channel.int("flag") & 3 != 0) {
                    if let Some(slot) = occupied.get_mut(channel.int("index") as usize) {
                        *slot = true;
                    }
                }
                let free = if requested as i64 >= v.int("channel") {
                    (requested + 1..occupied.len()).find(|&channel| !occupied[channel])
                } else {
                    (1..requested).rev().find(|&channel| !occupied[channel])
                };
                free.ok_or_else(|| ShimError::unsupported("no free channel in that direction; move the strip in time first"))?
            } else {
                requested
            };
            engine.edit(|e| e.int(h.key, "channel", channel as i64))?;
        }
        ("Strip", "blend_alpha") => {
            let n = (num()?.clamp(0.0, 1.0) * 100.0) as f32;
            engine.edit(|e| e.floats(h.key, "blend_opacity", &[n]))?;
        }
        ("Strip", "filepath" | "directory" | "colorspace_settings.name") => {
            let d = v
                .follow("data")
                .ok_or_else(|| ShimError::missing("strip data"))?;
            let data = Key::data(h.owner(), d.old());
            let text = string()?;
            engine.edit(|e| match key {
                "filepath" => {
                    let (dir, file) = split_path(text);
                    let elem = d
                        .follow("stripdata")
                        .ok_or_else(|| ShimError::missing("strip element"))?;
                    e.string(data, "dirpath", dir)?;
                    e.string(Key::data(h.owner(), elem.old()), "filename", file)
                }
                "directory" => e.string(data, "dirpath", text),
                _ => {
                    e.string(data, key, text)?;
                    if d.field("colorspace_settings.interop_id").is_some() {
                        e.string(data, "colorspace_settings.interop_id", "")?;
                    }
                    Ok(())
                }
            })?;
        }
        ("TextVars", "text") => {
            let old = v.ptr("text_ptr");
            engine.edit(|e| {
                vse::text(e, h.key, string()?)?;
                if old != 0 {
                    e.delete(Key::data(h.owner(), old))?;
                }
                Ok(())
            })?;
        }
        (
            "Strip",
            "type" | "frame_duration" | "content_duration" | "content_end" | "input_count" | "fps",
        )
        | ("StripElem", "orig_width" | "orig_height" | "orig_fps") => {
            return Err(ShimError::read_only("derived strip property"));
        }
        ("Strip", _) if mapping(v, key).is_none() => {
            let Some(effect) = v.follow("effectdata") else {
                return Ok(false);
            };
            if key != "text" && mapping(effect, key).is_none() {
                return Ok(false);
            }
            let target = engine.handle(Key::data(h.owner(), effect.old()))?;
            engine.set_json(target, key, value.clone())?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}
