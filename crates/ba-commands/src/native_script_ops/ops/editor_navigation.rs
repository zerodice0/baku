use super::data_blocks::operator_bool;
use super::mesh_edit::object_world_dmat4;
use super::*;
use glam::{DMat4, DVec3};

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const VIEW_3D: i64 = 1;

pub(super) const OPS: &[Op] = &[
    Op { id: "clip.change_frame", keys: &["frame"], poll: clip_editor, run: clip_change_frame },
    Op { id: "screen.frame_jump", keys: &["end"], poll: has_scene, run: frame_jump },
    Op { id: "screen.time_jump", keys: &["backward"], poll: has_scene, run: time_jump },
    Op { id: "screen.marker_jump", keys: &["next"], poll: has_scene, run: marker_jump },
    Op { id: "screen.keyframe_jump", keys: &["next"], poll: has_scene, run: keyframe_jump },
    Op { id: "view3d.object_as_camera", keys: &[], poll: active_view, run: object_as_camera },
    Op { id: "view3d.snap_selected_to_cursor", keys: &["use_offset", "use_rotation"], poll: view, run: snap_to_cursor },
    Op { id: "view3d.snap_selected_to_grid", keys: &[], poll: view, run: snap_to_grid },
];

fn has_scene(e: &NativeEngine, t: &Targets, _: &str) -> bool { t.scene(e).is_ok() }
fn view(e: &NativeEngine, t: &Targets, _: &str) -> bool { t.area_space(e).is_some_and(|(ty, _)| ty == VIEW_3D) }
fn active_view(e: &NativeEngine, t: &Targets, mode: &str) -> bool { view(e, t, mode) && t.active(e).is_some() }

fn clip_editor(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| ty == 20)
}
fn clip_change_frame(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    jump(e, t.scene(e)?, super::data_blocks::operator_int(k, "frame", 0)?)
}

pub(super) fn jump(e: &mut NativeEngine, scene: Handle, frame: i32) -> Rna<&'static str> {
    let frame = frame.clamp(0, 1_048_574);
    if scene == e.active_scene()? { e.frame_set(frame)?; }
    else { e.set_i32(scene, "frame_current", frame)?; }
    e.timeline_marker_switch_camera(scene, frame)?;
    Ok(FINISHED)
}

fn current(e: &NativeEngine, scene: Handle) -> Rna<i32> {
    Ok(e.value(scene)?.int("r.cfra") as i32)
}

fn frame_jump(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let (start, end) = super::animation_editor::playback_range(e, scene)?;
    jump(e, scene, if operator_bool(k, "end", false)? { end } else { start })
}

fn time_jump(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let fps = ba_core::dom::vse::fps(e.value(scene)?).round() as i32;
    let delta = if operator_bool(k, "backward", false)? { -fps } else { fps };
    jump(e, scene, current(e, scene)?.saturating_add(delta))
}

fn nearest(dest: &mut Option<f32>, current: f32, key: f32, next: bool) {
    if (if next { key > current } else { key < current }) && dest.is_none_or(|v| if next { key < v } else { key > v }) {
        *dest = Some(key);
    }
}

fn marker_jump(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let next = operator_bool(k, "next", true)?;
    let at = current(e, scene)? as f32;
    let mut dest = None;
    for marker in e.collection_items(scene, "timeline_markers")? {
        nearest(&mut dest, at, e.value(marker)?.int("frame") as f32, next);
    }
    dest.map_or(Ok(CANCELLED), |frame| jump(e, scene, frame as i32))
}

fn keyframe_jump(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let next = operator_bool(k, "next", true)?;
    let frame = current(e, scene)? as f32;
    let mut nearest_key = None;
    for curve in super::animation_editor::navigation_curves(e, t)? {
        let v = e.value(curve)?;
        for key in v.array("bezt").take(v.int("totvert").max(0) as usize) {
            nearest(&mut nearest_key, frame, key.floats::<9>("vec")[3], next);
        }
    }
    nearest_key.map_or(Ok(CANCELLED), |frame| jump(e, scene, (frame + 0.5).floor() as i32))
}

fn object_as_camera(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let object = t.active(e).ok_or_else(|| ShimError::missing("no active object"))?;
    e.set_ptr(t.scene(e)?, "camera", Some(object))?;
    Ok(FINISHED)
}

fn matrices(e: &NativeEngine, t: &Targets) -> Rna<Vec<(Handle, DMat4)>> {
    let objects = t.selected(e)?;
    let mut out = Vec::with_capacity(objects.len());
    for &object in &objects {
        let record = e.value(object)?;
        if record.int("mode") != 0 {
            return Err(ShimError::unsupported("snapping edit-mode components requires their transform selection"));
        }
        if record.ptr("id.lib") != 0 { continue; }
        if record.list("constraints").next().is_some() || record.int("protectflag") & 7 != 0 || objects.iter().any(|h| h.old() == record.ptr("parent")) {
            return Err(ShimError::unsupported(format!("snapping constrained or locked object '{}' or an object with a selected parent", record.id_name())));
        }
        out.push((object, object_world_dmat4(e, object)?));
    }
    Ok(out)
}

fn snapped_location(e: &NativeEngine, object: Handle, world: DMat4, at: DVec3) -> Rna<DVec3> {
    let record = e.evaluated_value(object)?;
    if record.ptr("parent") == 0 {
        return Ok(at - DVec3::from_array(record.floats::<3>("dloc").map(f64::from)));
    }
    let basis = e.get_json(object, "matrix_basis")?;
    let basis: [f64; 16] = serde_json::from_value(basis).map_err(|_| ShimError::value("invalid object basis matrix"))?;
    if world.determinant().abs() <= 1e-30 {
        return Err(ShimError::unsupported("cannot snap with a singular parent transform"));
    }
    let local_delta = (DMat4::from_cols_array(&basis) * world.inverse()).transform_vector3(at - world.w_axis.truncate());
    Ok(DVec3::from_array(record.floats::<3>("loc").map(f64::from)) + local_delta)
}

fn snap_to_grid(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (_, space) = t.area_space(e).ok_or_else(|| ShimError::missing("no 3D view"))?;
    let scale = f64::from(e.value(space)?.float("grid"));
    if !scale.is_finite() || scale <= 0. { return Err(ShimError::value("3D view has no positive grid scale")); }
    let objects = matrices(e, t)?;
    if objects.is_empty() { return Ok(CANCELLED); }
    for (object, mat) in objects {
        let at = mat.w_axis.truncate().map(|n| ((n / scale) + 0.5).floor() * scale);
        let loc = snapped_location(e, object, mat, at)?;
        e.set_json(object, "location", json!(loc.to_array()))?;
    }
    Ok(FINISHED)
}

fn snap_to_cursor(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let use_offset = operator_bool(k, "use_offset", true)?;
    let use_rotation = operator_bool(k, "use_rotation", false)?;
    let objects = matrices(e, t)?;
    if objects.is_empty() { return Ok(CANCELLED); }
    let scene = t.scene(e)?;
    let cursor = e.get_json(scene, "cursor.matrix")?;
    let values: [f64; 16] = serde_json::from_value(cursor).map_err(|_| ShimError::value("invalid 3D cursor matrix"))?;
    let cursor = DMat4::from_cols_array(&values);
    let loc = cursor.w_axis.truncate();
    let center = if use_offset {
        let pivot = e.ptr(scene, "tool_settings")?.map(|s| e.get_json(s, "transform_pivot_point")).transpose()?.unwrap_or(json!("MEDIAN_POINT"));
        match pivot.as_str() {
            Some("ACTIVE_ELEMENT") => objects.iter().find(|(h, _)| Some(*h) == t.active(e)).map_or(objects[0].1.w_axis.truncate(), |(_, m)| m.w_axis.truncate()),
            Some("BOUNDING_BOX_CENTER") => {
                let (lo, hi) = objects.iter().fold((DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)), |(lo, hi), (_, m)| {
                    let p = m.w_axis.truncate(); (lo.min(p), hi.max(p))
                });
                (lo + hi) * 0.5
            }
            _ => objects.iter().map(|(_, m)| m.w_axis.truncate()).sum::<DVec3>() / objects.len() as f64,
        }
    } else { loc };
    let delta = loc - center;
    let rotation = use_rotation.then(|| cursor.to_scale_rotation_translation().1);
    for (object, mat) in objects {
        let at = if use_offset { mat.w_axis.truncate() + delta } else { loc };
        let local = snapped_location(e, object, mat, at)?;
        if let Some(rot) = rotation {
            let record = e.value(object)?;
            if record.int("protectflag") & 56 != 0 {
                return Err(ShimError::unsupported("'use_rotation'=true with locked rotation"));
            }
            let (scale, _, _) = mat.to_scale_rotation_translation();
            let target = DMat4::from_scale_rotation_translation(scale, rot, at);
            e.set_json(object, "matrix_world", json!(target.to_cols_array()))?;
        }
        e.set_json(object, "location", json!(local.to_array()))?;
    }
    Ok(FINISHED)
}
