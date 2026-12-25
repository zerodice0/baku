//! Timeline and action marker commands with animation-editor context.

use super::data_blocks::{operator_bool, operator_int, operator_string};
use super::{Handle, Kind, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice};

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const GRAPH: i64 = 2;
const SEQUENCER: i64 = 8;
const ACTION: i64 = 12;
const NLA: i64 = 13;
const CLIP: i64 = 20;

pub(super) const OPS: &[Op] = &[
    Op { id: "marker.add", keys: &[], poll: editable_marker_region, run: add },
    Op { id: "marker.camera_bind", keys: &[], poll: editable_marker_region, run: bind_camera },
    Op { id: "marker.delete", keys: &["confirm"], poll: selected_unlocked, run: delete },
    Op { id: "marker.duplicate", keys: &["frames"], poll: selected_unlocked, run: move_or_duplicate::<true> },
    Op { id: "marker.make_links_scene", keys: &["scene"], poll: selected, run: link_scene },
    Op { id: "marker.move", keys: &["frames", "tweak"], poll: selected_unlocked, run: move_or_duplicate::<false> },
    Op { id: "marker.rename", keys: &["name"], poll: selected_unlocked, run: rename },
    Op { id: "marker.select_all", keys: &["action"], poll: markers_exist, run: select_all },
    Op { id: "marker.select_leftright", keys: &["mode", "extend"], poll: markers_exist, run: select_side },
    Op { id: "anim.start_frame_set", keys: &[], poll: frame_range_poll, run: set_end_frame::<true> },
    Op { id: "anim.end_frame_set", keys: &[], poll: frame_range_poll, run: set_end_frame::<false> },
    Op { id: "anim.previewrange_clear", keys: &[], poll: frame_range_poll, run: clear_preview_range },
];

fn frame_range_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| matches!(ty, GRAPH | SEQUENCER | ACTION | NLA | CLIP))
}

fn marker_region(e: &NativeEngine, t: &Targets) -> bool {
    if !t.region.and_then(|r| e.value(r).ok()).is_some_and(|r| r.int("regiontype") == 0) {
        return false;
    }
    let Some((ty, space)) = t.area_space(e) else { return false; };
    let Ok(space) = e.value(space) else { return false; };
    let flag = space.int("flag");
    match ty {
        GRAPH => space.int("mode") != 1 && flag & (1 << 16) != 0,
        SEQUENCER => flag & (1 << 11) != 0,
        ACTION => flag & (1 << 14) != 0,
        NLA => flag & (1 << 8) != 0,
        _ => false,
    }
}

fn locked(e: &NativeEngine, scene: Handle) -> Rna<bool> {
    Ok(e.value(scene)?.follow("toolsettings").is_some_and(|t| t.int("lock_markers") != 0))
}

fn editable_marker_region(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    marker_region(e, t) && t.scene(e).and_then(|scene| locked(e, scene)).is_ok_and(|v| !v)
}

fn marker_owner(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    if let Some((ACTION, space)) = t.area_space(e) {
        let record = e.value(space)?;
        if matches!(record.int("mode"), 0 | 1) && record.int("flag") & (1 << 6) != 0
            && let Some(action) = e.ptr(space, "action")?
        {
            return Ok(action);
        }
    }
    t.scene(e)
}

fn list(e: &NativeEngine, owner: Handle) -> Rna<Vec<Handle>> {
    e.collection_items(owner, if e.kind(owner)? == Kind::Scene { "timeline_markers" } else { "pose_markers" })
}

fn is_selected(e: &NativeEngine, m: Handle) -> bool {
    e.value(m).is_ok_and(|m| m.int("flag") & 1 != 0)
}

fn selected(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    marker_region(e, t) && marker_owner(e, t).and_then(|owner| list(e, owner))
        .is_ok_and(|markers| markers.into_iter().any(|m| is_selected(e, m)))
}

fn selected_unlocked(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable_marker_region(e, t, mode) && selected(e, t, mode)
}

fn markers_exist(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable_marker_region(e, t, mode)
        && marker_owner(e, t).and_then(|owner| list(e, owner)).is_ok_and(|items| !items.is_empty())
}

fn scene_frame(e: &NativeEngine, scene: Handle) -> Rna<i32> {
    Ok(e.get_json(scene, "frame_current")?.as_i64().unwrap_or(1) as i32)
}

fn new_marker(e: &mut NativeEngine, owner: Handle, markers: Vec<Handle>, frame: i32) -> Rna<Handle> {
    for m in markers {
        if is_selected(e, m) { e.set_bool(m, "select", false)?; }
    }
    e.timeline_marker_new(owner, &format!("F_{frame:02}"), frame)
}

fn add(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let owner = marker_owner(e, t)?;
    let markers = list(e, owner)?;
    let frame = scene_frame(e, t.scene(e)?)?;
    if markers.iter().any(|&m| e.value(m).is_ok_and(|v| v.int("frame") == i64::from(frame))) {
        return Ok(CANCELLED);
    }
    new_marker(e, owner, markers, frame)?;
    Ok(FINISHED)
}

fn bind_camera(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let camera = t.active(e).ok_or_else(|| ShimError::missing("select a camera to bind to a marker on this frame"))?;
    let scene = t.scene(e)?;
    let owner = marker_owner(e, t)?;
    let frame = scene_frame(e, scene)?;
    let markers = list(e, owner)?;
    let existing = markers.iter().copied().find(|&m| e.value(m).is_ok_and(|v| v.int("frame") == i64::from(frame)));
    let marker = match existing {
        Some(m) => m,
        None => new_marker(e, owner, markers, frame)?,
    };
    e.set_ptr(marker, "camera", Some(camera))?;
    e.timeline_marker_switch_camera(scene, frame)?;
    Ok(FINISHED)
}

fn delete(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    operator_bool(kw, "confirm", true)?; // Only used by Blender's invoke path.
    let owner = marker_owner(e, t)?;
    for marker in list(e, owner)? {
        if is_selected(e, marker) { e.timeline_marker_remove(owner, marker)?; }
    }
    Ok(FINISHED)
}

fn move_or_duplicate<const DUPLICATE: bool>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let delta = operator_int(kw, "frames", 0)?;
    if !DUPLICATE { operator_bool(kw, "tweak", false)?; }
    let owner = marker_owner(e, t)?;
    for marker in list(e, owner)? {
        if !is_selected(e, marker) { continue; }
        if DUPLICATE {
            let frame = (e.value(marker)?.int("frame") as i32).checked_add(delta)
                .ok_or_else(|| ShimError::range("marker frame overflow"))?;
            e.timeline_marker_copy(owner, marker, frame, true)?;
            e.set_bool(marker, "select", false)?;
        } else if delta != 0 {
            e.timeline_marker_offset(marker, delta)?;
        }
    }
    let scene = t.scene(e)?;
    e.timeline_marker_switch_camera(scene, scene_frame(e, scene)?)?;
    Ok(FINISHED)
}

fn rename(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let name = operator_string(kw, "name", "RenamedMarker")?;
    if let Some(marker) = list(e, marker_owner(e, t)?)?.into_iter().find(|&m| is_selected(e, m)) {
        e.set_str(marker, "name", &name[..name.floor_char_boundary(name.len().min(63))])?;
        return Ok(FINISHED);
    }
    Ok(CANCELLED)
}

fn link_scene(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let from = t.scene(e)?;
    let to = if kw.contains_key("scene") {
        e.find(Kind::Scene, operator_string(kw, "scene", "")?)?
    } else {
        e.items(Kind::Scene).into_iter().min_by(|a, b| {
            let name = |h| e.value(h).ok().map(|v| v.id_name()).unwrap_or("");
            name(*a).cmp(name(*b))
        }).ok_or_else(|| ShimError::missing("scene not found"))?
    };
    if from == to { return Err(ShimError::value("cannot re-link markers into the same scene")); }
    if locked(e, to)? { return Err(ShimError::value("target scene has locked markers")); }
    for marker in list(e, marker_owner(e, t)?)? {
        if is_selected(e, marker) {
            e.timeline_marker_copy(to, marker, e.value(marker)?.int("frame") as i32, false)?;
        }
    }
    Ok(FINISHED)
}

fn select_all(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let action = choice(kw, "action", "TOGGLE", &["TOGGLE", "SELECT", "DESELECT", "INVERT"])?;
    let markers = list(e, marker_owner(e, t)?)?;
    let all = action == "SELECT" || action == "TOGGLE" && !markers.iter().any(|&m| is_selected(e, m));
    for marker in markers {
        let old = is_selected(e, marker);
        let new = if action == "INVERT" { !old } else { all };
        if old != new { e.set_bool(marker, "select", new)?; }
    }
    Ok(FINISHED)
}

fn select_side(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let side = choice(kw, "mode", "LEFT", &["LEFT", "RIGHT", "CLICK_SIDE"])?;
    let extend = operator_bool(kw, "extend", false)?;
    let scene = t.scene(e)?;
    let frame = f64::from(scene_frame(e, scene)?) + f64::from(e.value(scene)?.float("r.subframe"));
    for m in list(e, marker_owner(e, t)?)? {
        let pos = e.value(m)?.int("frame") as f64;
        let old = is_selected(e, m);
        let new = extend && old || side == "LEFT" && pos <= frame || side == "RIGHT" && pos >= frame;
        if old != new { e.set_bool(m, "select", new)?; }
    }
    Ok(FINISHED)
}

fn set_end_frame<const START: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let mut frame = scene_frame(e, scene)?;
    if e.get_json(scene, "use_preview_range")?.as_bool() == Some(true) {
        e.set_i32(scene, if START { "frame_preview_start" } else { "frame_preview_end" }, frame)?;
    } else {
        let clamped = frame.clamp(0, 1_048_574);
        if clamped != frame {
            let name = if START { "Start" } else { "End" };
            warnings.push(format!("{name} frame clamped to valid rendering range"));
            frame = clamped;
        }
        let (this, other) = if START { ("frame_start", "frame_end") } else { ("frame_end", "frame_start") };
        let opposite = e.get_json(scene, other)?.as_i64().unwrap_or_default() as i32;
        if (START && frame > opposite) || (!START && frame < opposite) { e.set_i32(scene, other, frame)?; }
        e.set_i32(scene, this, frame)?;
    }
    Ok(FINISHED)
}

fn clear_preview_range(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.clear_preview_range(t.scene(e)?)?;
    Ok(FINISHED)
}
