use super::*;
use ba_core::dom::vse::{NewStrip, bounds, fps};
use std::path::Path;

pub(super) const OPS: &[Op] = &[
    add("sequencer.image_strip_add"),
    add("sequencer.movie_strip_add"),
    add("sequencer.sound_strip_add"),
    add("sequencer.scene_strip_add"),
    add("sequencer.effect_strip_add"),
    op(
        "sequencer.split",
        &["frame", "type", "side", "ignore_selection"],
        split,
    ),
    op(
        "sequencer.cut",
        &["frame", "type", "side", "ignore_selection"],
        split,
    ),
    op("sequencer.delete", &["delete_data", "confirm"], delete),
    op("sequencer.duplicate", &[], duplicate),
    op(
        "sequencer.move",
        &["frame_offset", "channel_offset"],
        move_strips,
    ),
    op("sequencer.slip", &["offset", "frame_offset"], slip),
    op("sequencer.trim", &["frame", "side"], trim),
    op("sequencer.meta_make", &[], meta_make),
    op("sequencer.meta_separate", &[], meta_separate),
    op("sequencer.gap_remove", &["all"], gap_remove),
    op("sequencer.swap", &["side"], swap),
    op("sequencer.set_range_to_strips", &["preview"], set_range),
    op(
        "sequencer.retiming_key_add",
        &["timeline_frame"],
        retime_add,
    ),
    op("sequencer.retiming_reset", &[], retime_reset),
    op(
        "sequencer.retiming_key_delete",
        &["timeline_frame"],
        retime_remove,
    ),
    op(
        "sequencer.retiming_freeze_frame_add",
        &["timeline_frame", "duration"],
        retime_freeze,
    ),
    op(
        "sequencer.retiming_transition_add",
        &["timeline_frame", "duration"],
        retime_transition,
    ),
    op(
        "sequencer.retiming_segment_speed_set",
        &["timeline_frame", "speed", "keep_retiming"],
        retime_speed,
    ),
    op(
        "sequencer.export_subtitles",
        &["filepath", "check_existing", "filter_glob"],
        subtitles,
    ),
];

type RunOp =
    fn(&mut NativeEngine, &Map<String, Value>, &Targets, &mut Vec<String>) -> Rna<&'static str>;
const fn op(id: &'static str, keys: &'static [&'static str], run: RunOp) -> Op {
    Op {
        id,
        keys,
        poll: has_editor,
        run,
    }
}
const fn add(id: &'static str) -> Op {
    let (keys, run): (&[&str], RunOp) = match id.as_bytes()[10] {
        b'i' => (MEDIA, image),
        b'm' => (MEDIA, movie),
        b's' if id.as_bytes()[12] == b'u' => (MEDIA, sound),
        b's' => (
            &["scene", "frame_start", "channel", "replace_sel", "overlap"],
            scene,
        ),
        _ => (
            &[
                "type",
                "frame_start",
                "frame_end",
                "length",
                "channel",
                "input1",
                "input2",
                "replace_sel",
                "overlap",
            ],
            effect,
        ),
    };
    Op {
        id,
        keys,
        poll: |e, _, _| e.active_scene().is_ok(),
        run,
    }
}
const MEDIA: &[&str] = &[
    "filepath",
    "directory",
    "files",
    "frame_start",
    "frame_end",
    "channel",
    "relative_path",
    "fit_method",
    "stream_index",
    "sound",
    "use_framerate",
    "replace_sel",
    "overlap",
    "overlap_shuffle_override",
    "set_view_transform",
    "use_multiview",
    "use_performance_mode",
    "use_proxy",
    "filter_glob",
];

fn has_editor(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    e.active_scene()
        .and_then(|s| e.ptr(s, "sequence_editor"))
        .ok()
        .flatten()
        .is_some()
}
fn editor(e: &NativeEngine) -> Rna<Handle> {
    e.ptr(e.active_scene()?, "sequence_editor")?
        .ok_or_else(|| ShimError::missing("no sequence editor"))
}
fn list(e: &NativeEngine, owner: Handle) -> Rna<Vec<Handle>> {
    e.collection_items(owner, "strips")
}
fn selected(e: &NativeEngine, owner: Handle) -> Rna<Vec<Handle>> {
    Ok(list(e, owner)?
        .into_iter()
        .filter(|&s| {
            e.value(s)
                .is_ok_and(|v| v.int("flag") & 1 != 0 && v.int("flag") & (1 << 14) == 0)
        })
        .collect())
}
fn active(e: &NativeEngine) -> Rna<Handle> {
    e.ptr(editor(e)?, "active_strip")?
        .ok_or_else(|| ShimError::missing("no active strip"))
}
fn num(p: &Map<String, Value>, k: &str, default: i32) -> i32 {
    p.get(k)
        .and_then(Value::as_i64)
        .and_then(|n| n.try_into().ok())
        .unwrap_or(default)
}
fn mode<'a>(p: &'a Map<String, Value>, k: &str, default: &'a str) -> &'a str {
    p.get(k).and_then(Value::as_str).unwrap_or(default)
}
fn field(e: &NativeEngine, h: Handle, k: &str) -> Rna<i32> {
    Ok(e.get_json(h, k)?.as_f64().unwrap_or_default() as i32)
}
fn put(e: &mut NativeEngine, h: Handle, k: &str, n: i32) -> Rna<()> {
    e.set_json(h, k, json!(n))
}
fn finished() -> Rna<&'static str> {
    Ok("FINISHED")
}

fn media(e: &mut NativeEngine, p: &Map<String, Value>, kind: &str) -> Rna<&'static str> {
    let scene = e.active_scene()?;
    let fps = fps(e.value(scene)?);
    let start = num(p, "frame_start", e.frame());
    let channel = num(p, "channel", 1);
    let fit = if kind == "SOUND" {
        "ORIGINAL"
    } else {
        mode(p, "fit_method", "FIT")
    };
    let stream = num(p, "stream_index", 0);
    if !(0..=i32::from(i16::MAX)).contains(&stream) {
        return Err(ShimError::range("strip media stream index"));
    }
    let raw = mode(p, "filepath", "");
    let files = p.get("files").and_then(Value::as_array);
    let paths = if !raw.is_empty() {
        vec![raw.to_owned()]
    } else if let Some(files) = files {
        if files.len() > 16384 {
            return Err(ShimError::range("too many strip sources"));
        }
        let dir = mode(p, "directory", "");
        files
            .iter()
            .filter_map(|f| f.get("name").and_then(Value::as_str))
            .map(|f| Path::new(dir).join(f).to_string_lossy().into_owned())
            .collect()
    } else {
        return Err(ShimError::value("provide filepath or directory and files"));
    };
    if paths.is_empty() {
        return Err(ShimError::value("no strip source"));
    }
    let ed = e.vse_editor_create(scene)?;
    if p.get("replace_sel") != Some(&Value::Bool(false)) {
        for s in selected(e, ed)? {
            e.set_json(s, "select", json!(false))?;
        }
    }
    if kind == "IMAGE" && paths.len() > 1 {
        let mut resolved = paths
            .iter()
            .map(|raw| super::super::rna::resolve_operator_media_path(e, raw, "sequencer media"));
        let first = resolved.next().expect("non-empty sequence")?;
        let directory = first.parent();
        let mut files = Vec::with_capacity(paths.len() - 1);
        for file in resolved {
            let file = file?;
            if file.parent() != directory {
                return Err(ShimError::value(
                    "image sequence requires a shared directory",
                ));
            }
            files.push(
                file.file_name()
                    .and_then(|s| s.to_str())
                    .ok_or_else(|| ShimError::value("image filename is not UTF-8"))?
                    .to_owned(),
            );
        }
        let (_, dimensions, _) = super::super::rna::vse::media_metadata(&first, kind, fps)?;
        let name = first
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| ShimError::value("image filename is not UTF-8"))?;
        let stored = if paths[0].starts_with("//") {
            &paths[0]
        } else {
            first
                .to_str()
                .ok_or_else(|| ShimError::value("image path is not UTF-8"))?
        };
        let strip = e.vse_new_strip(
            ed,
            NewStrip {
                name,
                kind,
                channel,
                start,
                length: 1,
                path: stored,
                dimensions,
                fit,
                ..Default::default()
            },
        )?;
        e.vse_edit_elements(
            strip,
            &files.iter().map(String::as_str).collect::<Vec<_>>(),
            None,
        )?;
        if p.contains_key("frame_end") {
            put(
                e,
                strip,
                "right_handle",
                num(p, "frame_end", start.saturating_add(paths.len() as i32)),
            )?;
        }
        e.set_ptr(ed, "active_strip", Some(strip))?;
        return finished();
    }
    let mut start = start;
    for raw in paths {
        let path = super::super::rna::resolve_operator_media_path(e, &raw, "sequencer media")?;
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("Strip");
        let (length, dimensions, source_fps) =
            super::super::rna::vse::media_metadata(&path, kind, fps)?;
        let stored = if raw.starts_with("//") {
            raw.as_str()
        } else {
            path.to_str()
                .ok_or_else(|| ShimError::value("media path is not UTF-8"))?
        };
        let duration = if kind == "IMAGE" {
            num(p, "frame_end", start + 1).saturating_sub(start).max(1)
        } else {
            length
        };
        let h = e.vse_new_strip(
            ed,
            NewStrip {
                name,
                kind,
                channel,
                start,
                length: duration,
                path: stored,
                dimensions,
                source_fps,
                stream,
                fit,
                ..Default::default()
            },
        )?;
        if kind == "MOVIE" && p.get("sound") == Some(&Value::Bool(true)) {
            if let Ok((length, _, _)) = super::super::rna::vse::media_metadata(&path, "SOUND", fps)
            {
                e.vse_new_strip(
                    ed,
                    NewStrip {
                        name,
                        kind: "SOUND",
                        channel: if channel > 1 { channel - 1 } else { 2 },
                        start,
                        length,
                        path: stored,
                        ..Default::default()
                    },
                )?;
            }
        }
        e.set_ptr(ed, "active_strip", Some(h))?;
        start = start.saturating_add(duration);
    }
    finished()
}
fn image(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    media(e, p, "IMAGE")
}
fn movie(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    media(e, p, "MOVIE")
}
fn sound(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    media(e, p, "SOUND")
}
fn scene(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let scene = e.active_scene()?;
    let other = e.find(Kind::Scene, mode(p, "scene", ""))?;
    let name = e.value(other)?.id_name().to_owned();
    let ed = e.vse_editor_create(scene)?;
    let strip = e.vse_new_strip(
        ed,
        NewStrip {
            name: &name,
            kind: "SCENE",
            channel: num(p, "channel", 1),
            start: num(p, "frame_start", e.frame()),
            length: 1,
            source: Some(other),
            ..Default::default()
        },
    )?;
    e.set_ptr(ed, "active_strip", Some(strip))?;
    finished()
}
fn effect(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let kind = mode(p, "type", "COLOR");
    let scene = e.active_scene()?;
    let ed = e.vse_editor_create(scene)?;
    let selection = selected(e, ed)?;
    let act = e.ptr(ed, "active_strip")?;
    let find = |key| {
        p.get(key).and_then(Value::as_str).and_then(|name| {
            list(e, ed).ok()?.into_iter().find(|&h| {
                e.get_json(h, "name")
                    .ok()
                    .and_then(|v| v.as_str().map(|s| s == name))
                    .unwrap_or(false)
            })
        })
    };
    let count = match kind {
        "CROSS" | "GAMMA_CROSS" | "ADD" | "SUBTRACT" | "MULTIPLY" | "ALPHA_OVER"
        | "ALPHA_UNDER" | "OVER_DROP" | "WIPE" | "COLORMIX" => 2,
        "GLOW" | "SPEED" | "GAUSSIAN_BLUR" | "TRANSFORM" => 1,
        _ => 0,
    };
    let first = find("input1").or_else(|| {
        if count > 0 {
            act.or_else(|| selection.first().copied())
        } else {
            None
        }
    });
    let second = find("input2").or_else(|| {
        if count == 2 {
            selection.iter().copied().find(|h| Some(*h) != first)
        } else {
            None
        }
    });
    let start = num(p, "frame_start", e.frame());
    let auto_channel = selection
        .iter()
        .filter_map(|&s| field(e, s, "channel").ok())
        .max()
        .unwrap_or(0)
        + 1;
    let strip = e.vse_new_strip(
        ed,
        NewStrip {
            name: kind,
            kind,
            channel: num(p, "channel", auto_channel).clamp(1, 128),
            start,
            length: num(
                p,
                "length",
                num(p, "frame_end", start.saturating_add(25)).saturating_sub(start),
            )
            .max(1),
            inputs: [first, second],
            ..Default::default()
        },
    )?;
    e.set_ptr(ed, "active_strip", Some(strip))?;
    finished()
}

fn split(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let at = num(p, "frame", e.frame());
    let strips = if p.get("ignore_selection") == Some(&Value::Bool(true)) {
        list(e, ed)?
    } else {
        selected(e, ed)?
    };
    let mut changed = false;
    for h in strips {
        let Some(new) = split_strip(e, h, at, mode(p, "type", "SOFT") == "HARD")? else {
            continue;
        };
        let side = mode(p, "side", "BOTH");
        e.set_json(h, "select", json!(side != "RIGHT"))?;
        e.set_json(new, "select", json!(side != "LEFT"))?;
        if side != "LEFT" {
            e.set_ptr(ed, "active_strip", Some(new))?;
        }
        changed = true;
    }
    Ok(if changed { "FINISHED" } else { "CANCELLED" })
}

pub(in crate::native_script_ops) fn split_strip(
    e: &mut NativeEngine, h: Handle, at: i32, hard: bool,
) -> Rna<Option<Handle>> {
    let s = e.value(h)?;
    let scene = e.document().get(h.owner()).ok_or_else(|| ShimError::missing("strip scene"))?;
    let [left, right] = bounds(s, fps(scene));
    if at <= left || at >= right || s.ptr("input1") != 0 || s.ptr("input2") != 0 {
        return Ok(None);
    }
    let new = e.vse_duplicate_for_split(h)?;
    if hard {
        let original = field(e, h, "content_start")?;
        let a = field(e, h, "content_trim_start").unwrap_or_default();
        let b = field(e, h, "content_trim_end").unwrap_or_default();
        put(e, new, "content_trim_start", a.saturating_add(at.saturating_sub(original)).max(0))?;
        put(e, h, "content_trim_end", b.saturating_add(right - at))?;
        put(e, new, "content_start", at)?;
    }
    put(e, h, "right_handle", at)?;
    put(e, new, "left_handle", at)?;
    put(e, new, "right_handle", right)?;
    Ok(Some(new))
}

fn delete(
    e: &mut NativeEngine,
    _: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let selected = selected(e, ed)?;
    if selected.is_empty() {
        return Ok("CANCELLED");
    }
    for h in selected {
        if e.value(h).is_ok() {
            e.vse_remove_strip(ed, h)?;
        }
    }
    finished()
}
fn duplicate(
    e: &mut NativeEngine,
    _: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let selected = selected(e, ed)?;
    if selected.is_empty() {
        return Ok("CANCELLED");
    }
    for h in selected {
        let copy = e.vse_duplicate(h)?;
        e.set_json(h, "select", json!(false))?;
        e.set_ptr(ed, "active_strip", Some(copy))?;
    }
    finished()
}
fn move_strips(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let strips = selected(e, editor(e)?)?;
    for s in strips {
        if e.value(s)?.ptr("input1") == 0 {
            let start = field(e, s, "content_start")?;
            put(
                e,
                s,
                "content_start",
                start.saturating_add(num(p, "frame_offset", 0)),
            )?;
        }
        let ch = field(e, s, "channel")?;
        put(
            e,
            s,
            "channel",
            ch.saturating_add(num(p, "channel_offset", 0)).clamp(1, 128),
        )?;
    }
    finished()
}
fn slip(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let delta = num(p, "offset", num(p, "frame_offset", 0));
    for s in selected(e, editor(e)?)? {
        if e.value(s)?.ptr("input1") != 0 {
            continue;
        }
        let [l, r] = [field(e, s, "left_handle")?, field(e, s, "right_handle")?];
        let at = field(e, s, "content_start")?;
        put(e, s, "content_start", at.saturating_add(delta))?;
        if delta > 0 {
            put(e, s, "left_handle", l)?;
            put(e, s, "right_handle", r)?;
        } else {
            put(e, s, "right_handle", r)?;
            put(e, s, "left_handle", l)?;
        }
    }
    finished()
}
fn trim(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let at = num(p, "frame", e.frame());
    for s in selected(e, editor(e)?)? {
        if e.value(s)?.ptr("input1") == 0 {
            put(
                e,
                s,
                if mode(p, "side", "RIGHT") == "LEFT" {
                    "left_handle"
                } else {
                    "right_handle"
                },
                at,
            )?;
        }
    }
    finished()
}
fn meta_make(
    e: &mut NativeEngine,
    _: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let selection = selected(e, ed)?;
    if selection.is_empty() {
        return Ok("CANCELLED");
    }
    let channel = selection
        .iter()
        .filter_map(|&h| field(e, h, "channel").ok())
        .min()
        .unwrap_or(1);
    let start = selection
        .iter()
        .filter_map(|&h| field(e, h, "left_handle").ok())
        .min()
        .unwrap_or(e.frame());
    let meta = e.vse_new_strip(
        ed,
        NewStrip {
            name: "Meta",
            kind: "META",
            channel,
            start,
            length: 1,
            ..Default::default()
        },
    )?;
    for h in selection {
        e.vse_move_to_meta(h, meta)?;
    }
    e.set_ptr(ed, "active_strip", Some(meta))?;
    finished()
}
fn meta_separate(
    e: &mut NativeEngine,
    _: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let mut changed = false;
    for h in selected(e, ed)? {
        if e.value(h)?.int("type") == 1 {
            for child in list(e, h)? {
                e.vse_move_to_meta(child, ed)?;
            }
            e.vse_remove_strip(ed, h)?;
            changed = true;
        }
    }
    Ok(if changed { "FINISHED" } else { "CANCELLED" })
}
fn gap_remove(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let fps = fps(e.value(e.active_scene()?)?);
    let mut rows = list(e, editor(e)?)?
        .into_iter()
        .map(|h| {
            e.value(h)
                .map(|v| (h, bounds(v, fps), v.float("start"), v.ptr("input1") == 0))
        })
        .collect::<Rna<Vec<_>>>()?;
    rows.sort_unstable_by_key(|r| r.1[0]);
    let mut end = e.frame();
    let mut delta = 0;
    for (h, [l, r], s, moveable) in rows {
        if l > end && (delta == 0 || p.get("all") == Some(&Value::Bool(true))) {
            delta += l - end;
        }
        if delta != 0 && moveable {
            e.set_json(h, "content_start", json!(s - f64::from(delta) as f32))?;
        }
        end = end.max(r);
    }
    Ok(if delta != 0 { "FINISHED" } else { "CANCELLED" })
}
fn swap(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let anchor = active(e)?;
    let channel = field(e, anchor, "channel")?;
    let l = field(e, anchor, "left_handle")?;
    let left = mode(p, "side", "RIGHT") == "LEFT";
    let other = list(e, editor(e)?)?
        .into_iter()
        .filter(|&h| h != anchor && field(e, h, "channel").ok() == Some(channel))
        .filter_map(|h| {
            field(e, h, "left_handle")
                .ok()
                .filter(|&x| if left { x < l } else { x > l })
                .map(|x| (h, x))
        })
        .min_by_key(|&(_, x)| x.abs_diff(l));
    let Some((other, o)) = other else {
        return Ok("CANCELLED");
    };
    let a = field(e, anchor, "content_start")?;
    let b = field(e, other, "content_start")?;
    let [ad, bd] = [field(e, anchor, "duration")?, field(e, other, "duration")?];
    let (ns, no) = if left {
        (o, l + ad - bd)
    } else {
        (o + bd - ad, l)
    };
    put(e, anchor, "content_start", a + ns - l)?;
    put(e, other, "content_start", b + no - o)?;
    finished()
}
fn set_range(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let fps = fps(e.value(e.active_scene()?)?);
    let sel = selected(e, ed)?;
    let rows = if sel.is_empty() { list(e, ed)? } else { sel };
    let Some([l, r]) = rows
        .into_iter()
        .filter_map(|h| e.value(h).ok())
        .map(|s| bounds(s, fps))
        .reduce(|[a, b], [l, r]| [a.min(l), b.max(r)])
    else {
        return Ok("CANCELLED");
    };
    let scene = e.active_scene()?;
    let (a, b) = if p.get("preview") == Some(&Value::Bool(true)) {
        e.set_json(scene, "use_preview_range", json!(true))?;
        ("frame_preview_start", "frame_preview_end")
    } else {
        ("frame_start", "frame_end")
    };
    put(e, scene, b, r.saturating_sub(1))?;
    put(e, scene, a, l)?;
    finished()
}
fn retime(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    kind: &str,
    amount: f64,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let frame = num(p, "timeline_frame", e.frame());
    let strips = if kind == "reset" {
        selected(e, ed)?
    } else {
        vec![active(e)?]
    };
    for h in strips {
        e.vse_retime(h, kind, frame, amount)?;
    }
    finished()
}
fn retime_add(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    retime(e, p, "add", 0.0)
}
fn retime_reset(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    retime(e, p, "reset", 0.0)
}
fn retime_remove(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    retime(e, p, "remove", 0.0)
}
fn retime_freeze(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    retime(e, p, "freeze", f64::from(num(p, "duration", 12)))
}
fn retime_transition(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    retime(e, p, "transition", f64::from(num(p, "duration", 12)))
}
fn retime_speed(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    retime(
        e,
        p,
        "speed",
        p.get("speed").and_then(Value::as_f64).unwrap_or(100.0),
    )
}
fn subtitles(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let raw = mode(p, "filepath", "");
    if raw.is_empty() {
        return Err(ShimError::value("subtitle filepath is empty"));
    }
    let path =
        super::super::rna::resolve_operator_media_path(e, raw, "sequencer.export_subtitles")?;
    let scene = e.value(e.active_scene()?)?;
    let rate = fps(scene);
    let start = scene.int("r.sfra") as i32;
    let mut strips = e
        .collection_items(editor(e)?, "strips_all")?
        .into_iter()
        .filter_map(|h| e.value(h).ok())
        .filter(|v| v.int("type") == 41 && (v.int("flag") & 32) == 0)
        .collect::<Vec<_>>();
    strips.sort_by_key(|&s| (bounds(s, rate)[0], s.int("channel")));
    let mut out = String::new();
    let stamp = |f: i32| {
        let ms = (1000.0 * f64::from((f - start).max(0)) / rate).round() as i64;
        format!(
            "{:02}:{:02}:{:02},{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    for (i, s) in strips.into_iter().enumerate() {
        use std::fmt::Write;
        let [l, r] = bounds(s, rate);
        let text = s.follow("effectdata").map_or("", |d| d.string("text_ptr"));
        writeln!(
            &mut out,
            "{}\n{} --> {}\n{}\n",
            i + 1,
            stamp(l),
            stamp(r),
            text
        )
        .unwrap();
    }
    std::fs::write(&path, out)
        .map_err(|err| ShimError::value(format!("{}: {err}", path.display())))?;
    finished()
}
