//! Blender 5.3 sequencer records, owned by their Scene.
use super::{Edit, Handle, Key, NativeEngine, Result, ShimError};
use crate::dom::Kind;
use ba_blend::Value;
use std::collections::HashSet;

mod clipboard;
pub(in crate::dom) use clipboard::VseClipboard;
mod curves;
#[path = "../sequencer_modifiers.rs"]
mod sequencer_modifiers;
mod mask;
pub(in crate::dom) use mask::SplineClipboard;

pub(crate) const TYPES: &[(&str, i64)] = &[
    ("IMAGE", 0),
    ("META", 1),
    ("SCENE", 2),
    ("MOVIE", 3),
    ("SOUND", 4),
    ("MOVIECLIP", 6),
    ("MASK", 7),
    ("CROSS", 8),
    ("ADD", 9),
    ("SUBTRACT", 10),
    ("ALPHA_OVER", 11),
    ("ALPHA_UNDER", 12),
    ("GAMMA_CROSS", 13),
    ("MULTIPLY", 14),
    ("OVER_DROP", 15),
    ("COMPOSITOR", 16),
    ("WIPE", 25),
    ("GLOW", 26),
    ("TRANSFORM", 27),
    ("COLOR", 28),
    ("SPEED", 29),
    ("MULTICAM", 30),
    ("ADJUSTMENT", 31),
    ("GAUSSIAN_BLUR", 40),
    ("TEXT", 41),
    ("COLORMIX", 42),
];
pub(crate) const BLENDS: &[(&str, i64)] = &[
    ("REPLACE", 0),
    ("CROSS", 8),
    ("ADD", 9),
    ("SUBTRACT", 10),
    ("ALPHA_OVER", 11),
    ("ALPHA_UNDER", 12),
    ("GAMMA_CROSS", 13),
    ("MULTIPLY", 14),
    ("OVER_DROP", 15),
    ("SCREEN", 43),
    ("LIGHTEN", 44),
    ("DODGE", 45),
    ("DARKEN", 46),
    ("COLOR_BURN", 47),
    ("LINEAR_BURN", 48),
    ("OVERLAY", 49),
    ("HARD_LIGHT", 50),
    ("SOFT_LIGHT", 51),
    ("PIN_LIGHT", 52),
    ("LINEAR_LIGHT", 53),
    ("VIVID_LIGHT", 54),
    ("HUE", 55),
    ("SATURATION", 56),
    ("VALUE", 57),
    ("COLOR", 58),
    ("DIFFERENCE", 59),
    ("EXCLUSION", 60),
];
pub(crate) const MODS: &[(&str, i64, &str)] = &[
    ("", 0, "StripModifierData"),
    ("COLOR_BALANCE", 1, "ColorBalanceModifierData"),
    ("CURVES", 2, "CurvesModifierData"),
    ("HUE_CORRECT", 3, "HueCorrectModifierData"),
    ("BRIGHT_CONTRAST", 4, "BrightContrastModifierData"),
    ("MASK", 5, "SequencerMaskModifierData"),
    ("WHITE_BALANCE", 6, "WhiteBalanceModifierData"),
    ("TONEMAP", 7, "SequencerTonemapModifierData"),
    ("SOUND_EQUALIZER", 8, "SoundEqualizerModifierData"),
    ("COMPOSITOR", 9, "SequencerCompositorModifierData"),
    ("PITCH", 10, "PitchModifierData"),
    ("ECHO", 11, "EchoModifierData"),
];
pub(crate) const MAX_CHANNEL: i32 = 128;
const VALID_FRAME: std::ops::RangeInclusive<i32> = -1_048_574..=1_048_574;

pub fn record_type(value: Value<'_>) -> &str {
    value.file().dna().vse_rna_type(value.ty())
}

pub fn name(strip: Value<'_>) -> &str {
    strip.string("name").get(2..).unwrap_or("")
}
pub fn fps(scene: Value<'_>) -> f64 {
    let base = f64::from(scene.float("r.frs_sec_base"));
    if base > 0.0 {
        scene.int("r.frs_sec").max(1) as f64 / base
    } else {
        24.0
    }
}
pub fn rate(strip: Value<'_>, fps: f64) -> f64 {
    let mut rate = f64::from(strip.float("speed_factor"));
    let media = strip.float("media_playback_rate");
    if strip.int("flag") & (1 << 17) != 0 && media > 0.0 {
        rate *= f64::from(media / fps as f32);
    }
    if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        1.0
    }
}
pub fn content_length(strip: Value<'_>, fps: f64) -> i32 {
    let count = strip.int("retiming_keys_num");
    let rate = rate(strip, fps);
    if (2..=16384).contains(&count)
        && let Some(last) = strip.array("retiming_keys").nth(count as usize - 1)
    {
        return (retiming_index(last) / rate).round() as i32;
    }
    (strip.int("len") as f64 / rate) as i32
}
pub fn nearest_disjoint_offset(range: [i32; 2], blockers: impl Iterator<Item = [i32; 2]>) -> i32 {
    // An obstacle forbids this interval of integer translations, inclusive.
    let [l, r] = range.map(i64::from);
    let mut blocked: Vec<_> = blockers.map(|[a, b]| [i64::from(a) - r + 1, i64::from(b) - l - 1]).collect();
    blocked.sort_unstable();
    let mut merged: Option<[i64; 2]> = None;
    for interval in blocked {
        if let Some(current) = &mut merged {
            if interval[0] <= current[1] + 1 {
                current[1] = current[1].max(interval[1]);
                continue;
            }
            if current[0] <= 0 && current[1] >= 0 { break; }
        }
        if interval[0] > 0 { return 0; }
        merged = Some(interval);
    }
    let Some([a, b]) = merged.filter(|[a, b]| *a <= 0 && *b >= 0) else { return 0; };
    let (left, right) = (a - 1, b + 1);
    (if -left < right { left } else { right }).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

pub fn bounds(strip: Value<'_>, fps: f64) -> [i32; 2] {
    bounds_inner(strip, fps, 0)
}
fn bounds_inner(strip: Value<'_>, fps: f64, depth: u8) -> [i32; 2] {
    let a = strip.ptr("input1");
    let b = strip.ptr("input2");
    if a != 0 || b != 0 {
        if depth < 64 {
            if let Some(a) = (a != 0).then(|| strip.get(a)).flatten() {
                let [l, r] = bounds_inner(a, fps, depth + 1);
                if let Some(b) = (b != 0).then(|| strip.get(b)).flatten() {
                    let [s, t] = bounds_inner(b, fps, depth + 1);
                    let (left, right) = (l.max(s), r.min(t));
                    return [left.min(right), left.max(right)];
                }
                return [l, r];
            }
            if a == 0 && let Some(b) = strip.get(b) {
                return bounds_inner(b, fps, depth + 1);
            }
        }
        return [strip.int("startdisp") as i32, strip.int("enddisp") as i32];
    }
    let start = strip.float("start");
    [
        (start + strip.float("startofs")) as i32,
        (start + content_length(strip, fps) as f32 - strip.float("endofs")) as i32,
    ]
}

fn default_effect_label(ty: i64) -> Option<&'static str> {
    Some(match ty {
        8 => "Crossfade", 9 => "Add", 10 => "Subtract", 11 => "Alpha Over",
        12 => "Alpha Under", 13 => "Gamma Crossfade", 14 => "Multiply",
        16 => "Compositor", 25 => "Wipe", 26 => "Glow", 28 => "Color", 29 => "Speed",
        30 => "Multicam", 31 => "Adjustment", 40 => "Gaussian Blur", 41 => "Text",
        42 => "Color Mix",
        _ => return None,
    })
}

pub(crate) fn input_count(ty: i64) -> usize {
    match ty {
        8..=15 | 25 | 42 => 2,
        26 | 27 | 29 | 40 => 1,
        _ => 0,
    }
}

pub(crate) fn tree<'a>(parent: Value<'a>) -> Vec<(Value<'a>, Value<'a>)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    fn visit<'a>(
        parent: Value<'a>,
        out: &mut Vec<(Value<'a>, Value<'a>)>,
        seen: &mut HashSet<u64>,
        depth: u8,
    ) {
        if depth >= 64 {
            return;
        }
        for strip in parent
            .list("seqbase")
            .filter(|s| record_type(*s) == "Strip")
        {
            if !seen.insert(strip.old()) {
                break;
            }
            out.push((parent, strip));
            if strip.int("type") == 1 {
                visit(strip, out, seen, depth + 1);
            }
        }
    }
    visit(parent, &mut out, &mut seen, 0);
    out
}

#[derive(Default)]
pub struct NewStrip<'a> {
    pub name: &'a str,
    pub kind: &'a str,
    pub channel: i32,
    pub start: i32,
    pub length: i32,
    pub path: &'a str,
    pub dimensions: [u32; 2],
    pub source_fps: f32,
    pub fit: &'a str,
    pub stream: i32,
    pub source: Option<Handle>,
    pub inputs: [Option<Handle>; 2],
}

fn channels(e: &mut Edit<'_>, parent: Key) -> Result<()> {
    for i in 0..=MAX_CHANNEL {
        let ch = e.add(parent.owner, "SeqTimelineChannel", 1)?;
        e.int(ch, "index", i.into())?;
        e.string(ch, "name", &format!("Channel {i}"))?;
        e.push(parent, "channels", ch)?;
    }
    Ok(())
}

pub(crate) fn text(e: &mut Edit<'_>, key: Key, value: &str) -> Result<()> {
    if value.len() > 1 << 20 || value.contains('\0') {
        return Err(ShimError::range("invalid text strip length"));
    }
    let mut bytes = Vec::with_capacity(value.len() + 1);
    bytes.extend_from_slice(value.as_bytes());
    bytes.push(0);
    let raw = e.raw(key.owner, &bytes)?;
    e.ptr(key, "text_ptr", raw.old)?;
    e.int(key, "text_len_bytes", value.len() as i64)?;
    e.int(key, "cursor_offset", value.chars().count() as i64)?;
    let mut n = value.len().min(511);
    while !value.is_char_boundary(n) {
        n -= 1;
    }
    e.string(key, "text_legacy", &value[..n])
}

fn effect(e: &mut Edit<'_>, strip: Key, ty: i64) -> Result<()> {
    let data = match ty {
        16 => "CompositorEffectVars",
        25 => "WipeVars",
        26 => "GlowVars",
        27 => "TransformVarsLegacy",
        28 => "SolidColorVars",
        29 => "SpeedControlVars",
        40 => "GaussianBlurVars",
        41 => "TextVars",
        42 => "ColorMixVars",
        _ => return Ok(()),
    };
    let data = e.add(strip.owner, e.file.dna().vse_disk_type(data), 1)?;
    e.ptr(strip, "effectdata", data.old)?;
    let f = |e: &mut Edit<'_>, key, value| e.floats(data, key, &[value]);
    match ty {
        26 => {
            for (k, v) in [
                ("fMini", 0.25),
                ("fClamp", 1.0),
                ("fBoost", 0.5),
                ("dDist", 3.0),
            ] {
                f(e, k, v)?;
            }
            e.int(data, "dQuality", 3)?;
        }
        27 => {
            f(e, "ScalexIni", 1.0)?;
            f(e, "ScaleyIni", 1.0)?;
        }
        28 => {
            e.floats(data, "col", &[0.5; 3])?;
            e.int(data, "width", 1)?;
            e.int(data, "height", 1)?;
        }
        29 => {
            f(e, "speed_fader", 1.0)?;
            f(e, "speed_fader_length", 100.0)?;
        }
        40 => {
            f(e, "size_x", 9.0)?;
            f(e, "size_y", 9.0)?;
        }
        41 => {
            e.int(data, "text_blf_id", -1)?;
            for (k, v) in [
                ("text_size", 60.0),
                ("space_line", 1.0),
                ("abs_space_line", 60.0),
                ("shadow_angle", 65.0_f32.to_radians()),
                ("shadow_offset", 0.04),
                ("box_margin", 0.01),
                ("outline_width", 0.05),
                ("wrap_width", 1.0),
            ] {
                f(e, k, v)?;
            }
            for (k, v) in [
                ("color", [1.0; 4]),
                ("shadow_color", [0.0, 0.0, 0.0, 0.7]),
                ("box_color", [0.2, 0.2, 0.2, 0.7]),
                ("outline_color", [0.0, 0.0, 0.0, 0.7]),
            ] {
                e.floats(data, k, &v)?;
            }
            e.floats(data, "loc", &[0.5; 2])?;
            for field in ["anchor_x", "anchor_y", "align"] {
                e.int(data, field, 1)?;
            }
            text(e, data, "Text")?;
        }
        42 => {
            e.int(data, "blend_effect", 49)?;
            f(e, "factor", 1.0)?;
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once(['/', '\\'])
        .map_or(("", path), |(directory, file)| {
            (&path[..directory.len() + 1], file)
        })
}

fn strip_key(owner: u64, strip: Value<'_>) -> Key {
    Key::data(owner, strip.old())
}

impl NativeEngine {
    pub fn vse_editor_create(&mut self, scene: Handle) -> Result<Handle> {
        self.writable(scene)?;
        let value = self.value(scene)?;
        if value.ty() != "Scene" {
            return Err(ShimError::value("expected a Scene"));
        }
        if let Some(ed) = value.follow("ed") {
            return self.handle(strip_key(scene.owner(), ed));
        }
        let ed = self.edit(|e| {
            let ed = e.add(scene.owner(), "Editing", 1)?;
            e.int(ed, "cache_flag", (1 << 10) | (1 << 3) | 1)?;
            e.int(ed, "show_missing_media_flag", 1)?;
            e.ptr(scene.key, "ed", ed.old)?;
            channels(e, ed)?;
            Ok(ed)
        })?;
        self.handle(ed)
    }

    pub fn vse_editor_clear(&mut self, scene: Handle) -> Result<()> {
        self.writable(scene)?;
        let doc = self.doc.clone();
        let Some(ed) = scene.key.value(doc.blend())?.follow("ed") else {
            return Ok(());
        };
        let children = tree(ed);
        let owned = children
            .iter()
            .flat_map(|(_, s)| owned_aux(*s))
            .chain(ed.list("channels"))
            .chain(ed.list("metastack"))
            .chain(std::iter::once(ed))
            .map(|v| strip_key(scene.owner(), v))
            .collect::<HashSet<_>>();
        let raw = children
            .iter()
            .flat_map(|(_, s)| owned_raw(*s))
            .collect::<Vec<_>>();
        let refs = children
            .iter()
            .flat_map(|(_, s)| id_references(*s))
            .collect::<Vec<_>>();
        self.edit(|e| {
            e.ptr(scene.key, "ed", 0)?;
            for k in owned {
                e.delete(k)?;
            }
            for old in raw {
                e.delete(Key::data(scene.owner(), old))?;
            }
            for id in refs {
                adjust_user(e, id, -1)?;
            }
            Ok(())
        })
    }

    pub fn vse_new_strip(&mut self, parent: Handle, spec: NewStrip<'_>) -> Result<Handle> {
        self.writable(parent)?;
        let doc = self.doc.clone();
        let parent_value = parent.key.value(doc.blend())?;
        if !(parent_value.ty() == "Editing"
            || record_type(parent_value) == "Strip" && parent_value.int("type") == 1)
        {
            return Err(ShimError::value("expected a sequencer or meta strip"));
        }
        let ty = TYPES
            .iter()
            .find(|(k, _)| *k == spec.kind)
            .map(|(_, v)| *v)
            .ok_or_else(|| ShimError::value("unknown strip type"))?;
        if !(1..=MAX_CHANNEL).contains(&spec.channel)
            || !VALID_FRAME.contains(&spec.start)
            || !(1..=2_097_148).contains(&spec.length)
        {
            return Err(ShimError::range("invalid strip range or channel"));
        }
        let scene = doc
            .blend()
            .get(parent.owner())
            .ok_or_else(|| ShimError::removed("missing Scene"))?;
        let ed = scene
            .follow("ed")
            .ok_or_else(|| ShimError::removed("missing sequence editor"))?;
        let scene_fps = fps(scene);
        let rows = tree(ed);
        let used = rows.iter().map(|(_, s)| name(*s)).collect::<HashSet<_>>();
        let title = unique_name(spec.name, &used)?;
        let mut inputs = [None, None];
        for (i, input) in spec.inputs.into_iter().enumerate() {
            if let Some(h) = input {
                if h.owner() != parent.owner()
                    || !parent_value.list("seqbase").any(|s| s.old() == h.old())
                {
                    return Err(ShimError::value("effect inputs must be sibling strips"));
                }
                self.value(h)?;
                inputs[i] = Some(h.key.value(doc.blend())?);
                if inputs[i].is_some_and(|s| s.int("type") == 4) {
                    return Err(ShimError::value(
                        "a sound strip cannot be a video effect input",
                    ));
                }
            }
        }
        let needed = input_count(ty);
        if inputs.iter().flatten().count() < needed
            || needed > 0 && inputs[..needed].iter().any(Option::is_none)
        {
            return Err(ShimError::value("missing effect input strips"));
        }
        let source = spec
            .source
            .map(|h| {
                self.value(h)?;
                h.key.value(doc.blend())
            })
            .transpose()?;
        let len = match ty {
            0 | 28 | 30 | 31 | 41 => 1,
            2 => {
                let s = source
                    .filter(|s| s.ty() == "Scene")
                    .ok_or_else(|| ShimError::value("scene strip source must be a Scene"))?;
                (s.int("r.efra") - s.int("r.sfra") + 1).clamp(1, 2_097_148) as i32
            }
            6 | 7 => {
                let s = source
                    .filter(|s| s.ty() == if ty == 6 { "MovieClip" } else { "Mask" })
                    .ok_or_else(|| ShimError::value("incorrect clip or mask source"))?;
                if ty == 6 {
                    s.int("len")
                } else {
                    s.int("efra") - s.int("sfra")
                }
                .clamp(1, 2_097_148) as i32
            }
            _ if ty >= 8 && inputs[0].is_none() => 1,
            _ => spec.length,
        };
        let [directory, file] = match split_path(spec.path) {
            (dir, file) => [dir, file],
        };
        let fit = match spec.fit {
            "" | "ORIGINAL" => [1.0; 2],
            "FIT" | "FILL" | "STRETCH" if spec.dimensions.iter().all(|&d| d > 0) => {
                let [w, h] = spec.dimensions;
                let x = scene.int("r.xsch") as f32 / w as f32;
                let y = scene.int("r.ysch") as f32 / h as f32;
                match spec.fit {
                    "FIT" => [x.min(y); 2],
                    "FILL" => [x.max(y); 2],
                    _ => [x, y],
                }
            }
            _ => return Err(ShimError::value("invalid strip fit method")),
        };
        let start = spec.start;
        let [left, right] = if let Some(a) = inputs[0] {
            let [l, r] = bounds(a, scene_fps);
            if let Some(b) = inputs[1] {
                let [s, t] = bounds(b, scene_fps);
                let (left,right)=(l.max(s),r.min(t));
                [left.min(right),left.max(right)]
            } else {
                [l, r]
            }
        } else {
            [
                start,
                start
                    + if ty == 2 || ty == 6 || ty == 7 {
                        len
                    } else {
                        spec.length
                    },
            ]
        };
        let mut flags = 1;
        if ty == 4 {
            flags |= (1 << 27) | (1_u32 << 31);
        }
        if ty >= 8 {
            flags |= 1 << 22;
        }
        if ty == 0 || ty >= 8 && inputs[0].is_none() {
            flags |= 1 << 18;
        }
        let key = self.edit(|e| {
            let strip = e.add(parent.owner(), e.file.dna().vse_disk_type("Strip"), 1)?;
            let data = e.add(parent.owner(), e.file.dna().vse_disk_type("StripData"), 1)?;
            e.push(parent.key, "seqbase", strip)?;
            e.ptr(strip, "data", data.old)?;
            e.string(strip, "name", &format!("SQ{title}"))?;
            for (k, v) in [
                ("type", ty),
                ("flag", flags.into()),
                (
                    "len",
                    i64::from(if inputs[0].is_some() {
                        (right - left).max(0)
                    } else {
                        len
                    }),
                ),
                ("channel", spec.channel.into()),
                ("startdisp", left.into()),
                ("enddisp", right.into()),
                (
                    "blend_mode",
                    if ty == 31 {
                        8
                    } else if needed == 1 {
                        inputs[0].map_or(11, |s| s.int("blend_mode"))
                    } else {
                        11
                    },
                ),
                ("color_tag", -1),
                ("streamindex", spec.stream.into()),
            ] {
                e.int(strip, k, v)?;
            }
            for (k, v) in [
                ("start", left as f32),
                (
                    "endofs",
                    if inputs[0].is_some() {
                        0.0
                    } else {
                        (left + len - right) as f32
                    },
                ),
                ("sat", 1.0),
                ("mul", 1.0),
                (
                    "blend_opacity",
                    if needed == 1 {
                        inputs[0].map_or(100.0, |s| s.float("blend_opacity"))
                    } else {
                        100.0
                    },
                ),
                ("volume", 1.0),
                ("effect_fader", 1.0),
                ("speed_factor", 1.0),
                ("strobe", 1.0),
                ("media_playback_rate", spec.source_fps),
            ] {
                e.floats(strip, k, &[v])?;
            }
            if ty != 4 {
                let tr = e.add(parent.owner(), "StripTransform", 1)?;
                e.floats(tr, "scale_x", &[fit[0]])?;
                e.floats(tr, "scale_y", &[fit[1]])?;
                e.floats(tr, "origin", &[0.5; 2])?;
                e.int(tr, "filter", -1)?;
                let crop = e.add(parent.owner(), "StripCrop", 1)?;
                e.ptr(data, "transform", tr.old)?;
                e.ptr(data, "crop", crop.old)?;
            }
            if let Some(a) = inputs[0] {
                e.ptr(strip, "input1", a.old())?;
            }
            if let Some(b) = inputs[1] {
                e.ptr(strip, "input2", b.old())?;
            }
            if let Some(s) = source {
                let field = match ty {
                    2 => "scene",
                    6 => "clip",
                    7 => "mask",
                    _ => return Err(ShimError::value("unexpected strip source")),
                };
                e.ptr(strip, field, s.old())?;
                if ty == 2 {
                    let layer = s
                        .list("view_layers")
                        .next()
                        .map_or("ViewLayer", |l| l.string("name"));
                    let raw = e.raw(parent.owner(), &[layer.as_bytes(), &[0]].concat())?;
                    e.ptr(strip, "scene_view_layer_name", raw.old)?;
                }
                if s.int("id.us") == 0 {
                    adjust_user(e, s.old(), 1)?;
                }
            }
            if matches!(ty, 0 | 3 | 4) {
                let element = e.add(parent.owner(), "StripElem", 1)?;
                e.string(data, "dirpath", directory)?;
                e.string(element, "filename", file)?;
                e.int(element, "orig_width", spec.dimensions[0].into())?;
                e.int(element, "orig_height", spec.dimensions[1].into())?;
                e.floats(element, "orig_fps", &[spec.source_fps])?;
                e.int(data, "stripdata_num", 1)?;
                e.ptr(data, "stripdata", element.old)?;
                if ty == 4 {
                    let sound = e.add_id(
                        Kind::Sound,
                        &unique_name(file, &e.file.ids("SO").map(|s| s.id_name()).collect())?,
                    )?;
                    e.int(sound, "id.us", 1)?;
                    e.string(sound, "filepath", spec.path)?;
                    e.int(sound, "stream_index", spec.stream.into())?;
                    e.ptr(strip, "sound", sound.old)?;
                } else {
                    e.string(data, "colorspace_settings.name", "sRGB")?;
                }
            }
            if ty == 1 {
                channels(e, strip)?;
            }
            if ty >= 8 {
                effect(e, strip, ty)?;
            }
            Ok(strip)
        })?;
        self.handle(key)
    }

    pub fn vse_remove_strip(&mut self, parent: Handle, strip: Handle) -> Result<()> {
        self.writable(parent)?;
        self.writable(strip)?;
        let doc = self.doc.clone();
        let container = parent.key.value(doc.blend())?;
        if parent.owner() != strip.owner()
            || !container.list("seqbase").any(|s| s.old() == strip.old())
        {
            return Err(ShimError::value("strip is not in this collection"));
        }
        let ed = doc
            .blend()
            .get(parent.owner())
            .and_then(|s| s.follow("ed"))
            .ok_or_else(|| ShimError::missing("sequence editor"))?;
        let root = strip.key.value(doc.blend())?;
        let all = tree(ed);
        let mut removed = tree(root)
            .into_iter()
            .map(|(_, s)| s.old())
            .collect::<HashSet<_>>();
        removed.insert(root.old());
        loop {
            let size = removed.len();
            for (_, s) in &all {
                if removed.contains(&s.ptr("input1")) || removed.contains(&s.ptr("input2")) {
                    removed.insert(s.old());
                }
            }
            if size == removed.len() {
                break;
            }
        }
        let doomed = all
            .iter()
            .copied()
            .filter(|(_, s)| removed.contains(&s.old()))
            .collect::<Vec<_>>();
        let owner = parent.owner();
        let prefixes=doomed.iter().map(|(_,s)|animation_strip_path(name(*s))).collect::<HashSet<_>>();
        let scene=Key::id(owner).value(doc.blend())?;
        self.edit(|e| {
            super::super::animation::vse_remove_curves(e,scene,&prefixes)?;
            if removed.contains(&ed.ptr("act_strip")) {
                e.ptr(strip_key(owner, ed), "act_strip", 0)?;
            }
            if removed.contains(&ed.ptr("current_meta_strip")) {
                e.ptr(strip_key(owner, ed), "current_meta_strip", 0)?;
            }
            for (p, s) in &doomed {
                if !removed.contains(&p.old()) {
                    e.unlink(strip_key(owner, *p), "seqbase", strip_key(owner, *s))?;
                }
            }
            for (_, s) in &doomed {
                for md in s.list("modifiers") {
                    curves::drop_aux(e, owner, md)?;
                }
                for aux in owned_aux(*s) {
                    e.delete(strip_key(owner, aux))?;
                }
                for old in owned_raw(*s) {
                    e.delete(Key::data(owner, old))?;
                }
                for id in id_references(*s) {
                    adjust_user(e, id, -1)?;
                }
            }
            for (_, s) in all.iter().filter(|(_, s)| !removed.contains(&s.old())) {
                for c in s.list("connections").filter(|c|removed.contains(&c.ptr("strip_ref"))) {
                    let entry=strip_key(owner,c);
                    e.unlink(strip_key(owner,*s),"connections",entry)?;
                    e.delete(entry)?;
                }
                for md in s.list("modifiers") {
                    let field = if md.field("modifier").is_some() {
                        "modifier.mask_strip"
                    } else {
                        "mask_strip"
                    };
                    if removed.contains(&md.ptr(field)) {
                        e.ptr(strip_key(owner, md), field, 0)?;
                    }
                }
            }
            Ok(())
        })
    }

    pub fn vse_move_to_meta(&mut self, strip: Handle, parent: Handle) -> Result<()> {
        self.writable(strip)?;
        self.writable(parent)?;
        if strip.owner() != parent.owner() || strip == parent {
            return Err(ShimError::value("invalid meta destination"));
        }
        let doc = self.doc.clone();
        let dst = parent.key.value(doc.blend())?;
        if dst.ty() != "Editing" && !(record_type(dst) == "Strip" && dst.int("type") == 1) {
            return Err(ShimError::value("expected a meta strip"));
        }
        let src = strip.key.value(doc.blend())?;
        if tree(src).iter().any(|(_, s)| s.old() == parent.old()) {
            return Err(ShimError::value("cyclic meta membership"));
        }
        let scene = doc
            .blend()
            .get(strip.owner())
            .ok_or_else(|| ShimError::removed("missing Scene"))?;
        let ed = scene
            .follow("ed")
            .ok_or_else(|| ShimError::missing("sequence editor"))?;
        let old = tree(ed)
            .into_iter()
            .find_map(|(p, s)| (s.old() == strip.old()).then_some(p))
            .ok_or_else(|| ShimError::value("unowned strip"))?;
        if old.old() == dst.old() {
            return Ok(());
        }
        let fps = fps(scene);
        let range = dst
            .list("seqbase")
            .chain(std::iter::once(src))
            .map(|s| bounds(s, fps))
            .reduce(|[l, r], [a, b]| [l.min(a), r.max(b)])
            .unwrap();
        self.edit(|e| {
            e.unlink(strip_key(strip.owner(), old), "seqbase", strip.key)?;
            e.push(parent.key, "seqbase", strip.key)?;
            if record_type(dst) == "Strip" {
                e.floats(parent.key, "start", &[range[0] as f32])?;
                e.int(parent.key, "len", i64::from(range[1] - range[0]))?;
            }
            Ok(())
        })
    }

    pub fn vse_set_link(&mut self, from: Handle, prop: &str, to: Option<Handle>) -> Result<bool> {
        self.writable(from)?;
        let doc = self.doc.clone();
        let value = from.key.value(doc.blend())?;
        let (target, field, expected, owned) = match (record_type(value), prop) {
            ("Editing", "active_strip") => (value, "act_strip", "Strip", true),
            ("Strip", "input_1") => (value, "input1", "Strip", true),
            ("Strip", "input_2") => (value, "input2", "Strip", true),
            ("Strip", "scene_camera") => (value, "scene_camera", "Object", false),
            ("Strip", "scene") => (value, "scene", "Scene", false),
            ("Strip", "font") if value.int("type") == 41 => (
                value
                    .follow("effectdata")
                    .ok_or_else(|| ShimError::missing("effect data"))?,
                "text_font",
                "VFont",
                false,
            ),
            ("Strip", "node_group") if value.int("type") == 16 => (
                value
                    .follow("effectdata")
                    .ok_or_else(|| ShimError::missing("effect data"))?,
                "node_group",
                "bNodeTree",
                false,
            ),
            ("SequencerCompositorModifierData", "node_group") => {
                (value, "node_group", "bNodeTree", false)
            }
            (ty, "input_mask_strip") if MODS.iter().any(|x| x.2 == ty) => {
                (value, "modifier.mask_strip", "Strip", true)
            }
            (ty, "input_mask_id") if MODS.iter().any(|x| x.2 == ty) => {
                (value, "modifier.mask_id", "Mask", false)
            }
            _ => return Ok(false),
        };
        let new = if let Some(h) = to {
            let v = self.value(h)?;
            if record_type(v) != expected
                || owned && h.owner() != from.owner()
                || prop == "scene" && h.old() == from.owner()
                || h == from
            {
                return Err(ShimError::value("incompatible strip pointer"));
            }
            if prop.starts_with("input_") && expected == "Strip" && reaches(v, from.old(), 0) {
                return Err(ShimError::value("cyclic effect inputs"));
            }
            h.old()
        } else {
            0
        };
        let old = target.ptr(field);
        if old == new {
            return Ok(true);
        }
        self.edit(|e| {
            e.ptr(strip_key(from.owner(), target), field, new)?;
            if !owned && matches!(prop, "font" | "node_group" | "input_mask_id") {
                if old != 0 {
                    adjust_user(e, old, -1)?;
                }
                if new != 0 {
                    adjust_user(e, new, 1)?;
                }
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn vse_change_effect_type(&mut self, strip: Handle, kind: &str) -> Result<()> {
        self.writable(strip)?;
        let v=self.value(strip)?;
        let ty=TYPES.iter().find(|&&(name,_)|name==kind).map(|&(_,ty)|ty)
            .filter(|&ty|ty>=8).ok_or_else(||ShimError::value(format!("invalid effect 'type'={kind:?}")))?;
        let old=v.int("type");
        if old==ty{return Ok(());}
        let have = if old == 16 { ["input1", "input2"].into_iter().filter(|f| v.ptr(f) != 0).count() } else { input_count(old) };
        if old<8||ty != 16 && have != input_count(ty) {
            return Err(ShimError::unsupported(format!("'type'={kind:?} has a different number of effect inputs")));
        }
        let old_data=v.ptr("effectdata");
        let raw=v.follow("effectdata").map_or(0,|data|data.ptr("text_ptr"));
        let refs=v.follow("effectdata").map(|data|[data.ptr("text_font"),data.ptr("node_group")]).unwrap_or([0;2]);
        let label = name(v);
        let base = label.rsplit_once('.').filter(|(_, n)| !n.is_empty() && n.bytes().all(|x| x.is_ascii_digit()))
            .map_or(label, |(base, _)| base);
        let doc = self.doc.clone();
        let scene = doc.blend().get(strip.owner()).ok_or_else(|| ShimError::missing("strip scene"))?;
        let rename = if default_effect_label(old) == Some(base) {
            let editor = scene.follow("ed").ok_or_else(|| ShimError::missing("sequence editor"))?;
            let used = tree(editor).into_iter().filter(|(_, s)| s.old() != strip.old()).map(|(_, s)| name(s)).collect();
            let label_new = unique_name(default_effect_label(ty).unwrap_or("Effect"), &used)?;
            Some((animation_strip_path(label), label_new))
        } else { None };
        self.edit(|e|{
            e.int(strip.key,"type",ty)?;
            if raw!=0{e.delete(Key::data(strip.owner(),raw))?;}
            for id in refs.into_iter().filter(|&id|id!=0){adjust_user(e,id,-1)?;}
            if old_data!=0{e.ptr(strip.key,"effectdata",0)?;e.delete(Key::data(strip.owner(),old_data))?;}
            effect(e,strip.key,ty)?;
            if let Some((before, after)) = rename {
                e.string(strip.key, "name", &format!("SQ{after}"))?;
                crate::dom::animation::vse_rename_curves(e, scene, &before, &animation_strip_path(&after))?;
            }
            Ok(())
        })?;
        self.vse_refresh_ranges(strip.owner())
    }

    pub fn vse_effect_reassign(&mut self, strip: Handle, selection: &[Handle]) -> Result<bool> {
        let v=self.value(strip)?;
        let needed=input_count(v.int("type"));
        if needed==0||needed!=selection.len(){return Ok(false);}
        let scene=self.document().get(strip.owner()).ok_or_else(||ShimError::missing("no strip scene"))?;
        let editor=scene.follow("ed").ok_or_else(||ShimError::missing("no sequence editor"))?;
        let all=tree(editor);
        let Some((parent,_))=all.into_iter().find(|(_,s)|s.old()==strip.old()) else{return Ok(false);};
        let mut old=[0;2];
        let mut range=[i32::MIN,i32::MAX];
        let rate=fps(scene);
        for (i,&h) in selection.iter().enumerate(){
            let v=self.value(h)?;
            if h.owner()!=strip.owner()||!parent.list("seqbase").any(|s|s.old()==h.old())||v.int("type")==4||reaches(v,strip.old(),0){
                return Err(ShimError::value("selected effect inputs must be acyclic visual siblings"));
            }
            old[i]=h.old();
            let [l,r]=bounds(v,rate);
            range=[range[0].max(l),range[1].min(r)];
        }
        if old==[v.ptr("input1"),v.ptr("input2")]{return Ok(true);}
        range.sort_unstable();
        self.writable(strip)?;
        self.edit(|e|{
            e.ptr(strip.key,"input1",old[0])?;
            e.ptr(strip.key,"input2",old[1])?;
            e.floats(strip.key,"start",&[range[0] as f32])?;
            e.int(strip.key,"startdisp",range[0].into())?;
            e.int(strip.key,"enddisp",range[1].into())?;
            e.int(strip.key,"len",i64::from(range[1]-range[0]))
        })?;
        Ok(true)
    }

    pub fn vse_modifier_new(&mut self, strip: Handle, name: &str, kind: &str) -> Result<Handle> {
        self.writable(strip)?;
        let v = self.value(strip)?;
        if record_type(v) != "Strip" {
            return Err(ShimError::value("expected strip"));
        }
        let (_, ty, sdna) = MODS
            .iter()
            .copied()
            .find(|m| m.0 == kind)
            .ok_or_else(|| ShimError::value("unknown strip modifier"))?;
        if ty != 0 && (v.int("type") == 4) != matches!(ty, 8 | 10 | 11) {
            return Err(ShimError::value("strip modifier incompatible with source"));
        }
        let name = unique_name(
            name,
            &v.list("modifiers")
                .map(|m| m.field("modifier").unwrap_or(m).string("name"))
                .collect(),
        )?;
        let uid = v
            .list("modifiers")
            .map(|m| m.field("modifier").unwrap_or(m).int("persistent_uid"))
            .max()
            .unwrap_or(0)
            + 1;
        let key = self.edit(|e| {
            let key = e.add(strip.owner(), e.file.dna().vse_disk_type(sdna), 1)?;
            e.push(strip.key, "modifiers", key)?;
            let prefix = if ty == 0 { "" } else { "modifier." };
            e.string(key, &format!("{prefix}name"), &name)?;
            e.int(key, &format!("{prefix}type"), ty)?;
            e.int(key, &format!("{prefix}flag"), 2 | 4 | 8)?;
            e.int(key, &format!("{prefix}persistent_uid"), uid)?;
            match ty {
                1 => {
                    for field in [
                        "color_balance.lift",
                        "color_balance.gamma",
                        "color_balance.gain",
                        "color_balance.slope",
                        "color_balance.offset",
                        "color_balance.power",
                    ] {
                        e.floats(key, field, &[1.0; 3])?;
                    }
                    e.floats(key, "color_multiply", &[1.0])?;
                }
                2 | 3 => curves::init_curves(e, key, ty == 3)?,
                6 => e.floats(key, "white_value", &[1.0; 3])?,
                7 => {
                    for (f, n) in [
                        ("key", 0.18),
                        ("offset", 1.0),
                        ("gamma", 1.0),
                        ("adaptation", 1.0),
                    ] {
                        e.floats(key, f, &[n])?;
                    }
                    e.int(key, "type", 1)?;
                }
                8 => {
                    curves::add_eq(e, key, 30., 20_000.)?;
                }
                10 => e.floats(key, "ratio", &[1.0])?,
                11 => {
                    for (f, n) in [("delay", 1.0), ("feedback", 0.5), ("mix", 0.5)] {
                        e.floats(key, f, &[n])?;
                    }
                }
                _ => {}
            }
            Ok(key)
        })?;
        self.handle(key)
    }

    pub fn vse_modifier_remove(&mut self, strip: Handle, modifier: Handle) -> Result<()> {
        self.writable(strip)?;
        let v = self.value(strip)?;
        if modifier.owner() != strip.owner()
            || !v.list("modifiers").any(|v| v.old() == modifier.old())
        {
            return Err(ShimError::value("modifier is not on this strip"));
        }
        self.value(modifier)?;
        let doc = self.doc.clone();
        let md = modifier.key.value(doc.blend())?;
        self.edit(|e| {
            e.unlink(strip.key, "modifiers", modifier.key)?;
            curves::drop_aux(e, strip.owner(), md)?;
            for f in ["node_group", "modifier.mask_id"] {
                let id = md.ptr(f);
                if id != 0 {
                    adjust_user(e, id, -1)?;
                }
            }
            e.delete(modifier.key)
        })
    }
}

fn reaches(strip: Value<'_>, old: u64, depth: usize) -> bool {
    depth > 64
        || strip.old() == old
        || ["input1", "input2"]
            .iter()
            .any(|f| strip.follow(f).is_some_and(|s| reaches(s, old, depth + 1)))
}

pub(crate) fn unique_name(raw: &str, used: &HashSet<&str>) -> Result<String> {
    if raw.contains('\0') {
        return Err(ShimError::value("strip name contains a null byte"));
    }
    let raw = if raw.is_empty() { "Strip" } else { raw };
    let truncate = |s: &str, n: usize| {
        let mut len = s.len().min(n);
        while !s.is_char_boundary(len) {
            len -= 1;
        }
        len
    };
    let raw = &raw[..truncate(raw, 61)];
    if !used.contains(raw) {
        return Ok(raw.into());
    }
    let (stem, first) = raw
        .rsplit_once('.')
        .and_then(|(s, n)| n.parse::<u32>().ok().map(|n| (s, n.saturating_add(1))))
        .unwrap_or((raw, 1));
    for i in first..first.saturating_add(1_000_000) {
        let num = format!(".{i:03}");
        let s = format!("{}{num}", &stem[..truncate(stem, 61 - num.len())]);
        if !used.contains(s.as_str()) {
            return Ok(s);
        }
    }
    Err(ShimError::range("strip name collision"))
}

fn adjust_user(e: &mut Edit<'_>, old: u64, by: i64) -> Result<()> {
    let key = Key::id(old);
    if e.file.get(old).is_some_and(|s| s.ptr("id.lib") == 0) {
        let endian = e.file.header().endian;
        let dst = e.field(key, "id.us")?;
        let count = endian.u32(
            dst.try_into()
                .map_err(|_| ShimError::value("invalid ID user count"))?,
        ) as i64;
        e.int(key, "id.us", (count + by).clamp(0, i64::from(i32::MAX)))?;
    }
    Ok(())
}
fn owned_aux(s: Value<'_>) -> impl Iterator<Item = Value<'_>> {
    let data = s.follow("data");
    let aux = [
        data,
        s.follow("effectdata"),
        s.follow("stereo3d_format"),
        s.follow("retiming_keys"),
        data.and_then(|d| d.follow("stripdata")),
        data.and_then(|d| d.follow("transform")),
        data.and_then(|d| d.follow("crop")),
        data.and_then(|d| d.follow("proxy")),
        data.and_then(|d| d.follow("color_balance_legacy")),
    ];
    std::iter::once(s)
        .chain(aux.into_iter().flatten())
        .chain(s.list("channels"))
        .chain(s.list("modifiers"))
        .chain(s.list("connections"))
}
fn owned_raw(s: Value<'_>) -> impl Iterator<Item = u64> {
    [
        s.ptr("scene_view_layer_name"),
        s.follow("effectdata").map_or(0, |d| d.ptr("text_ptr")),
    ]
    .into_iter()
    .filter(|&p| p != 0)
}
fn id_references(s: Value<'_>) -> impl Iterator<Item = u64> {
    [
        s.ptr("sound"),
        s.follow("effectdata").map_or(0, |d| d.ptr("text_font")),
    ]
    .into_iter()
    .filter(|&p| p != 0)
}

pub(in crate::dom) fn animation_strip_path(label: &str) -> String {
    format!("sequence_editor.strips_all[{}]", serde_json::to_string(label).unwrap())
}

pub(crate) fn animation_path(owner: Value<'_>, child: Value<'_>) -> Option<String> {
    if owner.ty() != "Scene"
        || !matches!(
            record_type(child),
            "Strip"
                | "StripTransform"
                | "StripCrop"
                | "TextVars"
                | "SpeedControlVars"
                | "SolidColorVars"
                | "WipeVars"
                | "GlowVars"
                | "GaussianBlurVars"
                | "ColorMixVars"
        ) && !MODS.iter().any(|m| m.2 == child.ty())
    {
        return None;
    }
    let base = |s| animation_strip_path(name(s));
    if record_type(child) == "Strip" {
        return Some(base(child));
    }
    for (_, s) in tree(owner.follow("ed")?) {
        if s.ptr("effectdata") == child.old() {
            return Some(base(s));
        }
        if let Some(data) = s.follow("data") {
            for f in ["transform", "crop"] {
                if data.ptr(f) == child.old() {
                    return Some(format!("{}.{f}", base(s)));
                }
            }
        }
        if let Some(m) = s.list("modifiers").find(|m| m.old() == child.old()) {
            return Some(format!(
                "{}.modifiers[{}]",
                base(s),
                serde_json::to_string(m.string("modifier.name")).unwrap()
            ));
        }
    }
    None
}

fn copy_data(e: &mut Edit<'_>, owner: u64, value: Value<'_>, list: bool) -> Result<Key> {
    let block = value
        .block(value.old())
        .ok_or_else(|| ShimError::missing("strip record payload"))?;
    let data = value.file().payload(block);
    let count = block.count;
    if count == 0 || count > 16384 || data.len() > 16 * 1024 * 1024 {
        return Err(ShimError::range("oversized strip record"));
    }
    let key = e.add(owner, value.ty(), count)?;
    let width = e.file.header().pointer_size;
    let dst = e.bytes_mut(key)?;
    if dst.len() != data.len() {
        return Err(ShimError::value("invalid strip record length"));
    }
    dst.copy_from_slice(data);
    if list {
        dst[..2 * width].fill(0);
    }
    Ok(key)
}

pub(in crate::dom) fn retiming_start(strip: Value<'_>, fps: f64) -> f64 {
    let sound_offset=strip.follow("sound").filter(|_|strip.int("type")==4).map_or(0.,|sound|{
        let offset=sound.field("offset_time").and_then(|p|p.bytes().try_into().ok()).map(f64::from_le_bytes).unwrap_or(0.);
        ((offset+f64::from(strip.float("sound_offset")))*fps).round()
    });
    f64::from(strip.float("start"))+sound_offset
}

pub(in crate::dom) fn retiming_index(key: Value<'_>) -> f64 {
    key.field("strip_frame_index")
        .and_then(|p| p.bytes().try_into().ok())
        .map(f64::from_le_bytes)
        .unwrap_or(0.0)
}

fn time_key(key:Value<'_>)->ba_edit::vse_time::Key {
    ba_edit::vse_time::Key{
        frame:retiming_index(key),factor:f64::from(key.float("retiming_factor")),flags:key.int("flag"),
    }
}

fn retiming_value(strip:Value<'_>,frame:f64)->Option<f64> {
    let count=strip.int("retiming_keys_num");
    if !(2..=16384).contains(&count){return None;}
    let mut keys=strip.array("retiming_keys").take(count as usize).map(time_key).peekable();
    let mut start=keys.next()?;
    let mut previous=None;
    while let Some(end)=keys.next() {
        let next=keys.peek().copied();
        if end.frame>frame||next.is_none() {
            return Some(ba_edit::vse_time::segment(previous,start,end,next,strip.int("len") as f64,frame));
        }
        previous=Some(start);
        start=end;
    }
    Some(start.factor.min(1.))
}

fn timing(strip:Value<'_>,fps:f64)->ba_edit::vse_time::Timing {
    let reverse=strip.int("flag")&(1<<7)!=0;
    ba_edit::vse_time::Timing{
        start:f64::from(strip.float("start")),length:strip.int("len").max(1) as f64,
        rate:rate(strip,fps),trim:strip.int("anim_startofs") as f64,strobe:f64::from(strip.float("strobe")),
        reverse,playback_length:if reverse{f64::from(content_length(strip,fps))}else{0.},
    }
}

pub fn source_frame(strip:Value<'_>,fps:f64,timeline:f64)->f64 {
    timing(strip,fps).frame(timeline,|frame|retiming_value(strip,frame))
}

impl NativeEngine {
    /// Temporarily switch the render document to a scene strip's camera input.
    /// Its caller owns a checkpoint and restores it regardless of render outcome.
    pub fn vse_activate_scene(&mut self, old: u64, layer: &str, camera: u64) -> Result<()> {
        let file = self.document();
        let scene = file
            .get(old)
            .filter(|s| s.ty() == "Scene")
            .ok_or_else(|| ShimError::missing("source scene"))?;
        let global = file
            .ids("GLOB")
            .next()
            .ok_or_else(|| ShimError::missing("active scene selector"))?
            .old();
        let view = scene
            .list("view_layers")
            .find(|l| l.string("name") == layer)
            .or_else(|| scene.list("view_layers").next())
            .map_or(0, |l| l.old());
        let flag = scene.int("r.scemode") & !1;
        if camera != 0
            && !file
                .get(camera)
                .is_some_and(|ob| ob.ty() == "Object" && ob.int("type") == 11)
        {
            return Err(ShimError::value(
                "scene strip camera is not a camera object",
            ));
        }
        self.edit(|e| {
            e.ptr(Key::id(global), "curscene", old)?;
            e.ptr(Key::id(global), "cur_view_layer", view)?;
            e.int(Key::id(old), "r.scemode", flag)?;
            if camera != 0 {
                e.ptr(Key::id(old), "camera", camera)?;
            }
            Ok(())
        })
    }

    pub(crate) fn vse_refresh_ranges(&mut self, owner: u64) -> Result<()> {
        let doc = self.doc.clone();
        let Some(scene) = doc.blend().get(owner) else {
            return Ok(());
        };
        let Some(ed) = scene.follow("ed") else {
            return Ok(());
        };
        let fps = fps(scene);
        let changes = tree(ed)
            .into_iter()
            .filter_map(|(_, s)| {
                if s.ptr("input1") == 0 && s.ptr("input2") == 0 {
                    return None;
                }
                let [l, r] = bounds(s, fps);
                let n = (r - l).max(0);
                (s.int("startdisp") != i64::from(l) || s.int("enddisp") != i64::from(r))
                    .then_some((Key::data(owner, s.old()), l, r, n))
            })
            .collect::<Vec<_>>();
        if changes.is_empty() {
            return Ok(());
        }
        self.edit(|e| {
            for (key, l, r, n) in changes {
                e.int(key, "startdisp", l.into())?;
                e.int(key, "enddisp", r.into())?;
                e.int(key, "len", n.into())?;
                e.floats(key, "start", &[l as f32])?;
            }
            Ok(())
        })
    }

    pub fn vse_duplicate(&mut self, h: Handle) -> Result<Handle> {
        self.vse_duplicate_inner(&[h], false, true).map(|v|v[0])
    }

    pub fn vse_duplicate_for_split(&mut self, h: Handle) -> Result<Handle> {
        self.vse_duplicate_split_group(&[h]).map(|v|v[0])
    }

    pub fn vse_duplicate_split_group(&mut self, strips: &[Handle]) -> Result<Vec<Handle>> {
        self.vse_duplicate_inner(strips, true, true)
    }

    pub fn vse_duplicate_strips(&mut self, strips: &[Handle], linked: bool) -> Result<Vec<Handle>> {
        self.vse_duplicate_inner(strips, false, linked)
    }

    fn vse_duplicate_inner(&mut self, strips: &[Handle], split: bool, linked: bool) -> Result<Vec<Handle>> {
        let Some(&first) = strips.first() else { return Ok(Vec::new()); };
        let parent = self.vse_parent(first)?;
        for &h in strips {
            self.writable(h)?;
            if self.vse_parent(h)? != parent {return Err(ShimError::value("duplicate strips must share a strip list"));}
        }
        let owner = first.owner();
        let mut datablocks = std::collections::HashMap::new();
        if !linked {
            let old = self.doc.clone();
            let mut pending = strips.iter().filter_map(|h|h.key.value(old.blend()).ok()).collect::<Vec<_>>();
            while let Some(s) = pending.pop() {
                pending.extend(s.list("seqbase"));
                for field in ["scene","clip","mask"] {
                    let id = s.ptr(field);
                    if id == 0 || datablocks.contains_key(&id) { continue; }
                    let source = self.handle(Key::id(id))?;
                    if field == "scene" {
                        let (copy, map) = self.vse_scene_copy_ids(source,true)?;
                        for (a,b) in map { datablocks.entry(a).or_insert(b); }
                        datablocks.insert(id,copy.old());
                    } else {
                        datablocks.insert(id,self.copy_id(source)?.old());
                    }
                }
            }
        }
        let doc = self.doc.clone();
        let scene = doc.blend().get(owner).ok_or_else(|| ShimError::missing("scene"))?;
        let ed = scene.follow("ed").ok_or_else(|| ShimError::missing("sequence editor"))?;
        let mut used = tree(ed)
            .iter()
            .map(|(_, s)| name(*s).to_owned())
            .collect::<HashSet<_>>();
        let dest = self.edit(|e| {
            let mut remap = std::collections::HashMap::new();
            let mut path_map = std::collections::HashMap::new();
            let mut pending = Vec::new();
            fn duplicate(
                e: &mut Edit<'_>,
                s: Value<'_>,
                parent: Key,
                used: &mut HashSet<String>,
                remap: &mut std::collections::HashMap<u64, Key>,
                path_map: &mut std::collections::HashMap<String, String>,
                pending: &mut Vec<(Key, u64, &'static str)>,
                depth: u8,
            ) -> Result<Key> {
                if depth >= 64 {
                    return Err(ShimError::range("meta nesting exceeds 64 levels"));
                }
                let key = copy_data(e, parent.owner, s, true)?;
                remap.insert(s.old(), key);
                let label = unique_name(name(s), &used.iter().map(String::as_str).collect())?;
                path_map.insert(animation_strip_path(name(s)), animation_strip_path(&label));
                used.insert(label.clone());
                e.string(key, "name", &format!("SQ{label}"))?;
                e.ptr(key, "runtime", 0)?;
                for list in ["seqbase", "channels", "connections", "modifiers"] {
                    for tail in ["first", "last"] {
                        e.ptr(key, &format!("{list}.{tail}"), 0)?;
                    }
                }
                e.push(parent, "seqbase", key)?;
                if let Some(data) = s.follow("data") {
                    let d = copy_data(e, key.owner, data, true)?;
                    e.ptr(key, "data", d.old)?;
                    for f in [
                        "stripdata",
                        "crop",
                        "transform",
                        "proxy",
                        "color_balance_legacy",
                    ] {
                        if let Some(v) = data.follow(f) {
                            let v = copy_data(e, key.owner, v, false)?;
                            e.ptr(d, f, v.old)?;
                        }
                    }
                }
                if let Some(data) = s.follow("effectdata") {
                    let d = copy_data(e, key.owner, data, false)?;
                    e.ptr(key, "effectdata", d.old)?;
                    if let Some(text) = data.data("text_ptr") {
                        let p = e.raw(key.owner, text)?;
                        e.ptr(d, "text_ptr", p.old)?;
                    }
                    for (f, ty) in [("runtime", "TextVars"), ("frameMap", "SpeedControlVars")] {
                        if data.ty() == ty {
                            e.ptr(d, f, 0)?;
                        }
                    }
                }
                if let Some(raw) = s.data("scene_view_layer_name") {
                    let p = e.raw(key.owner, raw)?;
                    e.ptr(key, "scene_view_layer_name", p.old)?;
                }
                for f in ["stereo3d_format", "retiming_keys"] {
                    if let Some(v) = s.follow(f) {
                        let v = copy_data(e, key.owner, v, false)?;
                        e.ptr(key, f, v.old)?;
                    }
                }
                for f in ["input1", "input2"] {
                    if s.ptr(f) != 0 {
                        pending.push((key, s.ptr(f), f));
                    }
                }
                for c in s.list("channels") {
                    let c = copy_data(e, key.owner, c, true)?;
                    e.push(key, "channels", c)?;
                }
                for md in s.list("modifiers") {
                    let m = copy_data(e, key.owner, md, true)?;
                    e.ptr(m, "modifier.runtime", 0)?;
                    curves::copy_aux(e, m, md)?;
                    e.push(key, "modifiers", m)?;
                    if md.ptr("modifier.mask_strip") != 0 {
                        pending.push((m, md.ptr("modifier.mask_strip"), "modifier.mask_strip"));
                    }
                    for f in ["modifier.mask_id", "node_group"] {
                        let id = md.ptr(f);
                        if id != 0 {
                            adjust_user(e, id, 1)?;
                        }
                    }
                }
                for id in id_references(s) {
                    adjust_user(e, id, 1)?;
                }
                for child in s.list("seqbase") {
                    duplicate(e, child, key, used, remap, path_map, pending, depth + 1)?;
                }
                Ok(key)
            }
            if split {
                for &h in strips {
                    e.unlink(parent.key, "seqbase", h.key)?;
                    e.push(parent.key, "seqbase", h.key)?;
                }
            }
            let mut roots = Vec::with_capacity(strips.len());
            for &h in strips {
                roots.push(duplicate(e,h.key.value(doc.blend())?,parent.key,&mut used,
                    &mut remap,&mut path_map,&mut pending,0)?);
            }
            for (from, old, field) in pending {
                if let Some(target) = remap.get(&old) {
                    e.ptr(from, field, target.old)?;
                }
            }
            for (&source,&target) in &remap {
                let s = Key::data(owner,source).value(e.file)?;
                if !split {
                    for link in s.list("connections") {
                        if let Some(to) = remap.get(&link.ptr("strip_ref")) {
                            let copy = e.add(owner,e.file.dna().vse_disk_type("StripConnection"),1)?;
                            e.ptr(copy,"strip_ref",to.old)?;
                            e.push(target,"connections",copy)?;
                        }
                    }
                }
                for field in ["scene","scene_camera","clip","mask"] {
                    let old = s.ptr(field);
                    if let Some(&new) = datablocks.get(&old) { e.ptr(target,field,new)?; }
                }
            }
            crate::dom::animation::vse_duplicate_curves(e, scene, &path_map)?;
            Ok(roots)
        })?;
        dest.into_iter().map(|h|self.handle(h)).collect()
    }

    pub fn vse_parent(&self, strip: Handle) -> Result<Handle> {
        self.value(strip)?;
        let ed = self
            .document()
            .get(strip.owner())
            .and_then(|s| s.follow("ed"))
            .ok_or_else(|| ShimError::missing("sequence editor"))?;
        tree(ed)
            .into_iter()
            .find_map(|(p, s)| (s.old() == strip.old()).then_some(p))
            .ok_or_else(|| ShimError::missing("strip parent"))
            .and_then(|v| self.handle(strip_key(strip.owner(), v)))
    }

    pub fn vse_array(&self, strip: Handle, what: &str) -> Result<Vec<serde_json::Value>> {
        use serde_json::json;
        let s = self.value(strip)?;
        Ok(match what {
            "elements"=>s.follow("data").into_iter().flat_map(|d|d.array("stripdata").take(d.int("stripdata_num").clamp(0,16384) as usize)).map(|s|json!({"filename":s.string("filename"),"orig_width":s.int("orig_width"),"orig_height":s.int("orig_height"),"orig_fps":s.float("orig_fps")})).collect(),
            "retiming_keys"=> {
                let fps=s.file().get(strip.owner()).map_or(24.0,fps);
                let rate=rate(s,fps);
                let start=retiming_start(s,fps);
                s.array("retiming_keys").take(s.int("retiming_keys_num").clamp(0,16384) as usize).map(|k|json!({"timeline_frame":(start+retiming_index(k)/rate).round() as i32,"retiming_factor":k.float("retiming_factor"),"flag":k.int("flag")})).collect()
            }
            _=>return Err(ShimError::missing("unknown strip array")),
        })
    }

    pub fn vse_retime(&mut self, h: Handle, action: &str, frame: i32, amount: f64) -> Result<()> {
        self.writable(h)?;
        let s = self.value(h)?;
        if !matches!(s.int("type"), 0 | 2 | 3 | 4 | 6) {
            return Err(ShimError::value("strip cannot be retimed"));
        }
        let fps = s.file().get(h.owner()).map_or(24.0, fps);
        let rate = rate(s, fps);
        let len = s.int("len").max(1) as f64;
        let origin = retiming_start(s,fps);
        let at = (f64::from(frame) - origin) * rate;
        let old = s.ptr("retiming_keys");
        let mut keys = s
            .array("retiming_keys")
            .take(s.int("retiming_keys_num").clamp(0, 16384) as usize)
            .map(|k| {
                (
                    retiming_index(k),
                    k.float("retiming_factor"),
                    k.int("flag"),
                    k.field("original_strip_frame_index")
                        .and_then(|f| f.bytes().try_into().ok())
                        .map(f64::from_le_bytes)
                        .unwrap_or(0.0),
                    k.float("original_retiming_factor"),
                )
            })
            .collect::<Vec<_>>();
        if keys.is_empty() && action != "reset" {
            keys.extend([(0.0, 0.0, 0, 0.0, 0.0), (len, 1.0, 0, 0.0, 0.0)]);
        }
        let index = keys.partition_point(|k| k.0 < at - 0.001);
        let mut start=s.float("start");
        match action {
            "reset" => keys.clear(),
            "realize" => {
                for boundary in bounds(s,fps) {
                    let at=(f64::from(boundary)-origin)*rate;
                    let i=keys.partition_point(|k|k.0<at-0.001);
                    if i>0&&i<keys.len()&&at<keys[i].0-0.001 {
                        let [a,b]=[keys[i-1],keys[i]];
                        if (a.2&1)==0 {
                            let fac=a.1+(b.1-a.1)*((at-a.0)/(b.0-a.0)) as f32;
                            keys.insert(i,(at,fac,0,0.,0.));
                        }
                    }
                }
            }
            "slide_selected" => {
                let [left,right]=bounds(s,fps);
                type Row = (f64, f32, i64, f64, f32);
                let step = |a: Row, b: Row| f64::from(b.1 - a.1) / (b.0 - a.0).max(f64::EPSILON);
                let rebuild = |keys: &mut [Row], first: usize, mid: f64, half: f64| {
                    if first == 0 || first + 2 >= keys.len() || keys[first].2 & 1 == 0 { return; }
                    let prev = keys[first - 1];
                    let next = keys[first + 2];
                    let original = (mid, keys[first].4, 0, 0., 0.);
                    let half = half.min(mid - prev.0 - rate).min(next.0 - mid - rate).max(0.);
                    keys[first].0 = mid - half;
                    keys[first].1 = original.1 - (half * step(prev, original)) as f32;
                    keys[first].3 = mid;
                    keys[first + 1].0 = mid + half;
                    keys[first + 1].1 = original.1 + (half * step(original, next)) as f32;
                };
                let repair_neighbors = |keys: &mut [Row], i: usize| {
                    for first in [i.checked_sub(2), Some(i + 1)].into_iter().flatten() {
                        if first > 0 && first + 2 < keys.len() && keys[first].2 & 1 != 0 {
                            let (start, _, _, mid, _) = keys[first];
                            rebuild(keys, first, mid, mid - start);
                        }
                    }
                };
                let initially=keys.clone();
                for i in 0..keys.len() {
                    if initially[i].2&16==0 {continue;}
                    let old_frame=(origin+initially[i].0/rate).round() as i32;
                    let target=old_frame.saturating_add(frame);
                    let at=f64::from(target)-origin-f64::from(start-s.float("start"));
                    let current = (origin + f64::from(start - s.float("start")) + keys[i].0 / rate).round() as i32;
                    let delta = f64::from(target.saturating_sub(current)) * rate;
                    let flags=keys[i].2;
                    if flags&3!=0 {
                        let first=i-usize::from(flags&2!=0);
                        if first==0||first+2>=keys.len(){continue;}
                        let whole=keys[first].2&keys[first+1].2&16!=0;
                        if whole&&i!=first {continue;}
                        let [prev,a,b,next]=[keys[first-1],keys[first],keys[first+1],keys[first+2]];
                        let prev_step=step(prev,a);
                        let next_step=step(b,next);
                        if whole {
                            let delta = delta.clamp(prev.0 - a.0 + rate, (next.0 - b.0 - rate).max(prev.0 - a.0 + rate));
                            rebuild(&mut keys, first, a.3 + delta, a.3 - a.0);
                        } else {
                            let half=(at*rate-a.3).abs().min(a.3-prev.0-1.).min(next.0-a.3-1.).max(1.);
                            keys[first].0=a.3-half;
                            keys[first+1].0=a.3+half;
                            let dx=keys[first].0-a.0;
                            keys[first].1+=(dx*prev_step) as f32;
                            keys[first+1].1-=(dx*next_step) as f32;
                        }
                    } else if old_frame==right {
                        for key in &mut keys[i..] {
                            key.0+=delta;
                            if key.2&1!=0{key.3+=delta;}
                        }
                    } else if old_frame==left||initially[i].0==0. {
                        start+= (delta/rate) as f32;
                        for key in &mut keys[i+1..] {
                            key.0-=delta;
                            if key.2&1!=0{key.3-=delta;}
                        }
                    } else {
                        keys[i].0+=delta;
                        repair_neighbors(&mut keys, i);
                    }
                }
            }
            "freeze" if index == 0 && at.abs() < 0.001 && keys.len() >= 2 && amount > 0. => {
                let first = keys[0];
                let out = amount * rate;
                if out >= keys[1].0 || first.2 & 15 != 0 {
                    return Err(ShimError::value("freeze does not fit between retiming keys"));
                }
                keys[0].2 = 4;
                keys.insert(1, (out, first.1, 8, 0., 0.));
            }
            // A frame at either end of the content already has its key.
            "add" if (0.0..=len).contains(&at) && (at <= 0.0 || index >= keys.len()) => {}
            "add" | "freeze" | "transition" if at > 0.0 && index > 0 && index < keys.len() => {
                if keys.len() >= 16382 {
                    return Err(ShimError::range("too many retiming keys"));
                }
                let a = keys[index - 1];
                let b = keys[index];
                let fac = a.1 + (b.1 - a.1) * ((at - a.0) / (b.0 - a.0)) as f32;
                if (b.0 - at).abs() > 0.001 {
                    keys.insert(index, (at, fac, 0, 0.0, 0.0));
                }
                if action == "freeze" {
                    let time = amount * rate;
                    let next = keys.get(index + 1).map_or(f64::INFINITY, |k| k.0);
                    if time <= 0. || at + time >= next || keys[index].2 & 15 != 0 {
                        return Err(ShimError::value("freeze does not fit between retiming keys"));
                    }
                    keys[index].2 = 4;
                    let fac = keys[index].1;
                    keys.insert(index + 1, (at + time, fac, 8, 0.0, 0.0));
                } else if action == "transition" {
                    if (a.2 | keys[index].2) & 15 != 0 {
                        return Err(ShimError::value(
                            "speed transition overlaps another transition or freeze",
                        ));
                    }
                    let cap = (at - a.0).min(keys.get(index + 1).map_or(0.0, |k| k.0 - at));
                    let dist = amount.min(cap - 0.001);
                    if dist > 0.0 {
                        let c = keys[index + 1];
                        keys[index] = (
                            at - dist,
                            fac + (a.1 - fac) * (dist / (at - a.0)) as f32,
                            1,
                            at,
                            fac,
                        );
                        keys.insert(
                            index + 1,
                            (
                                at + dist,
                                fac + (c.1 - fac) * (dist / (c.0 - at)) as f32,
                                2,
                                0.0,
                                0.0,
                            ),
                        );
                    }
                }
            }
            "remove"
                if index > 0
                    && index + 1 < keys.len()
                    && (keys[index].0 - at).abs() < 0.51 * rate =>
            {
                let flags = keys[index].2;
                let first = index - usize::from(flags & 2 != 0);
                if keys[first].2 & 1 != 0 && keys.get(first + 1).is_some_and(|k| k.2 & 2 != 0) {
                    let (_, _, _, frame, factor) = keys[first];
                    keys[first] = (frame, factor, 0, 0., 0.);
                    keys.remove(first + 1);
                } else {
                    keys.remove(index);
                }
            }
            "speed" if index > 0 && index < keys.len() && amount.is_finite() && amount > 0.0 => {
                let previous = keys[index - 1];
                let desired =
                    (f64::from(keys[index].1 - previous.1) * len / (amount / 100.0)).max(1.0);
                let delta = previous.0 + desired - keys[index].0;
                for k in &mut keys[index..] {
                    k.0 += delta;
                }
            }
            "move" if index > 0 && index < keys.len() && amount.is_finite() => {
                let next = keys.get(index + 1).map_or(2_097_148.0, |k| k.0 - 1.0);
                keys[index].0 = ((amount - origin) * rate)
                    .clamp(keys[index - 1].0 + 1.0, next.max(keys[index - 1].0 + 1.0));
            }
            _ => {
                return Err(ShimError::value(
                    "retiming action requires an editable key or interior frame",
                ));
            }
        }
        let original_start=s.float("start");
        self.edit(|e| {
            if start!=original_start {e.floats(h.key,"start",&[start])?;}
            if old != 0 {
                e.delete(Key::data(h.owner(), old))?;
            }
            e.int(h.key, "retiming_keys_num", keys.len() as i64)?;
            if keys.is_empty() {
                return e.ptr(h.key, "retiming_keys", 0);
            }
            let ty = e.file.dna().vse_disk_type("SeqRetimingKey");
            let key = e.add(h.owner(), ty, keys.len())?;
            e.ptr(h.key, "retiming_keys", key.old)?;
            let dna = e.file.dna();
            let id = dna
                .find(ty)
                .ok_or_else(|| ShimError::missing("retiming DNA"))?;
            let stride = dna.structure(id).unwrap().size;
            let field = |f| {
                dna.field(id, f)
                    .map(|f| f.offset)
                    .ok_or_else(|| ShimError::missing("retiming key field"))
            };
            let offsets = [
                field("strip_frame_index")?,
                field("retiming_factor")?,
                field("flag")?,
                field("original_strip_frame_index")?,
                field("original_retiming_factor")?,
            ];
            let bytes = e.bytes_mut(key)?;
            for (row, (position, factor, flag, origin, orig_factor)) in
                bytes.chunks_exact_mut(stride).zip(keys)
            {
                for (o, data) in offsets.into_iter().zip([
                    position.to_le_bytes().as_slice(),
                    factor.to_le_bytes().as_slice(),
                    (flag as u32).to_le_bytes().as_slice(),
                    origin.to_le_bytes().as_slice(),
                    orig_factor.to_le_bytes().as_slice(),
                ]) {
                    row[o..o + data.len()].copy_from_slice(data);
                }
            }
            Ok(())
        })?;
        self.vse_refresh_ranges(h.owner())
    }

    /// Change the physical image sequence without losing its content trim or display offsets.
    pub fn vse_edit_elements(
        &mut self,
        h: Handle,
        append: &[&str],
        pop: Option<i32>,
    ) -> Result<()> {
        self.writable(h)?;
        let doc = self.doc.clone();
        let s = h.key.value(doc.blend())?;
        if record_type(s) != "Strip" || s.int("type") != 0 {
            return Err(ShimError::value("expected an image strip"));
        }
        let d = s
            .follow("data")
            .ok_or_else(|| ShimError::missing("strip data"))?;
        let count = d.int("stripdata_num");
        let physical = count + append.len() as i64 - i64::from(pop.is_some());
        if !(1..=16384).contains(&count)
            || !(1..=16384).contains(&physical)
            || append.iter().any(|n| n.len() >= 256 || n.contains('\0'))
        {
            return Err(ShimError::range(
                "invalid image sequence element count or filename",
            ));
        }
        let remove = pop.map(|i| {
            if i < 0 {
                count + i64::from(i)
            } else {
                i64::from(i)
            }
        });
        if remove.is_some_and(|i| !(0..count).contains(&i)) {
            return Err(ShimError::range("image sequence element index"));
        }
        let (mut len, mut start, mut end) =
            (s.int("len"), s.int("anim_startofs"), s.int("anim_endofs"));
        if let Some(i) = remove {
            if i < start {
                start -= 1;
            } else if i < start + len {
                if len <= 1 {
                    return Err(ShimError::range("cannot pop the last visible image"));
                }
                len -= 1;
            } else {
                end -= 1;
            }
        }
        len += append.len() as i64;
        let old = d.ptr("stripdata");
        let bytes = d
            .data("stripdata")
            .ok_or_else(|| ShimError::missing("strip elements"))?;
        let dna = d.file().dna();
        let st = dna
            .find("StripElem")
            .ok_or_else(|| ShimError::missing("StripElem"))?;
        let size = dna
            .structure(st)
            .ok_or_else(|| ShimError::missing("StripElem layout"))?
            .size;
        let filename = dna
            .field(st, "filename")
            .ok_or_else(|| ShimError::missing("StripElem filename"))?;
        if bytes.len() != count as usize * size
            || filename.size < 256
            || filename.offset + filename.size > size
        {
            return Err(ShimError::value("invalid image sequence element layout"));
        }
        self.edit(|e| {
            let elems = e.add(h.owner(), "StripElem", physical as usize)?;
            let target = e.bytes_mut(elems)?;
            let offset = if let Some(i) = remove {
                let offset = i as usize * size;
                target[..offset].copy_from_slice(&bytes[..offset]);
                target[offset..bytes.len() - size].copy_from_slice(&bytes[offset + size..]);
                bytes.len() - size
            } else {
                target[..bytes.len()].copy_from_slice(bytes);
                bytes.len()
            };
            for (slot, name) in target[offset..].chunks_exact_mut(size).zip(append) {
                slot[filename.offset..filename.offset + name.len()]
                    .copy_from_slice(name.as_bytes());
            }
            let data = strip_key(h.owner(), d);
            e.ptr(data, "stripdata", elems.old)?;
            e.int(data, "stripdata_num", physical)?;
            e.int(h.key, "len", len)?;
            e.int(h.key, "anim_startofs", start)?;
            e.int(h.key, "anim_endofs", end)?;
            let flag = if len == 1 {
                s.int("flag") | (1 << 18)
            } else {
                s.int("flag") & !(1 << 18)
            };
            e.int(h.key, "flag", flag)?;
            e.delete(Key::data(h.owner(), old))
        })?;
        self.vse_refresh_ranges(h.owner())
    }

    pub fn vse_element_set(&mut self, h: Handle, index: usize, name: &str) -> Result<()> {
        self.writable(h)?;
        let s = self.value(h)?;
        let d = s
            .follow("data")
            .ok_or_else(|| ShimError::missing("strip data"))?;
        let elem = d
            .array("stripdata")
            .nth(index.min(16384))
            .filter(|_| index < 16384)
            .ok_or_else(|| ShimError::range("strip element"))?;
        let count = d.int("stripdata_num").clamp(0, 16384) as usize;
        if index >= count || name.len() >= 256 || name.contains('\0') {
            return Err(ShimError::value("invalid strip element"));
        }
        let key = Key::data(h.owner(), elem.old());
        self.edit(|e| {
            let dna = e.file.dna();
            let sdna = dna
                .find("StripElem")
                .ok_or_else(|| ShimError::missing("StripElem"))?;
            let off = dna.structure(sdna).unwrap().size * index
                + dna.field(sdna, "filename").unwrap().offset;
            let field = e
                .bytes_mut(key)?
                .get_mut(off..off + 256)
                .ok_or_else(|| ShimError::range("strip element address"))?;
            field.fill(0);
            field[..name.len()].copy_from_slice(name.as_bytes());
            Ok(())
        })
    }
}
