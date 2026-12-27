use super::{Op, Rna, Targets, choice, object_author::flag, object_edit::editable_selection, object_transform::matrix};
use ba_core::dom::{Handle, NativeEngine, ShimError};

pub(super) const OPS: &[Op] = &[
    Op { id: "object.paths_calculate", keys: &["display_type", "range"], poll: active, run: |e, a, t, _| {
        let display = choice(a, "display_type", "RANGE", &["RANGE", "CURRENT_FRAME"])?;
        let range = choice(a, "range", "SCENE", &["SCENE", "MANUAL", "KEYS_ALL", "KEYS_SELECTED"])?;
        let range = match range {
            "KEYS_SELECTED" => 1,
            "KEYS_ALL" => 2,
            "MANUAL" => 3,
            _ => 0,
        };
        let objects = editable_selection(e, t)?;
        calculate(e, objects, Some((i32::from(display == "CURRENT_FRAME"), range)), false)
    } },
    Op { id: "object.paths_update", keys: &[], poll: |e, t, m| active(e, t, m) && t.active(e).is_some_and(|h| e.ptr(h, "motion_path").is_ok_and(|v| v.is_some())), run: |e, _, t, _| {
        let objects = editable_selection(e, t)?;
        calculate(e, objects, None, false)
    } },
    Op { id: "object.paths_update_visible", keys: &[], poll: scene, run: |e, _, _, _| {
        let objects = visible(e)?;
        for &object in &objects {
            if e.ptr(object, "pose")?.is_some_and(|pose| e.value(pose).is_ok_and(|p| p.list("chanbase").any(|b| b.ptr("mpath") != 0))) {
                return Err(ShimError::unsupported("paths_update_visible cannot update pose bone motion paths"));
            }
        }
        calculate(e, objects, None, true)
    } },
    Op { id: "object.paths_clear", keys: &["only_selected"], poll: active, run: |e, a, t, _| {
        let selected = flag(a, "only_selected", false)?;
        let objects = if selected { editable_selection(e, t)? } else { e.collection_items(e.view_layer()?, "objects")? };
        for object in objects {
            if e.value(object)?.ptr("id.lib") == 0 { e.clear_object_motion_path(object)?; }
        }
        Ok("FINISHED")
    } },
];

fn scene(e: &NativeEngine, _: &Targets, _: &str) -> bool { e.active_scene().is_ok() }
fn active(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0))
}

fn visible(e: &mut NativeEngine) -> Rna<Vec<Handle>> {
    let layer = e.view_layer()?;
    let mut objects = e.collection_items(layer, "objects")?;
    let mut len = 0;
    for i in 0..objects.len() {
        if e.value(objects[i])?.ptr("id.lib") == 0 && e.api_object_visibility(objects[i], Some(layer), "visible", None)? {
            objects[len] = objects[i]; len += 1;
        }
    }
    objects.truncate(len);
    Ok(objects)
}

fn calculate(e: &mut NativeEngine, objects: Vec<Handle>, settings: Option<(i32, i32)>, existing: bool) -> Rna<&'static str> {
    let scene = e.value(e.active_scene()?)?;
    let preview = scene.int("r.flag") & 1 != 0;
    let playback = [scene.int(if preview { "r.psfra" } else { "r.sfra" }) as i32, scene.int(if preview { "r.pefra" } else { "r.efra" }) as i32];
    let mut plans = Vec::with_capacity(objects.len());
    for object in objects {
        let ob = e.value(object)?;
        if ob.int("avs.path_bakeflag") & 8 != 0 {
            return Err(ShimError::unsupported("bake_into_camera_space=true: camera-space motion paths are not supported"));
        }
        let (display, range) = settings.unwrap_or((ob.int("avs.path_type") as i32, ob.int("avs.path_range") as i32));
        let (start, end) = if existing {
            let Some(path) = e.ptr(object, "motion_path")? else { continue; };
            let path = e.value(path)?;
            (path.int("start_frame") as i32, path.int("end_frame") as i32)
        } else {
            let [first, last] = match range {
                0 => playback,
                1 | 2 => key_range(e, object, range == 1)?.unwrap_or(playback),
                3 => [ob.int("avs.path_sf") as i32, ob.int("avs.path_ef") as i32],
                _ => return Err(ShimError::unsupported(format!("range={range}: unrecognized motion path range"))),
            };
            e.set_object_motion_path_settings(object, display, range, first, last)?;
            // The frame range is inclusive and a path needs two frames.
            if first >= last { continue; }
            (first, last + 1)
        };
        if start >= end { continue; }
        plans.push((object, start, end, Vec::with_capacity((end - start) as usize)));
    }
    let (Some(start), Some(end)) = (plans.iter().map(|p| p.1).min(), plans.iter().map(|p| p.2).max()) else { return Ok("FINISHED"); };
    let saved_frame = e.frame(); let saved_subframe = e.subframe();
    for frame in start..end {
        if !plans.iter().any(|p| (p.1..p.2).contains(&frame)) { continue; }
        e.frame_set(frame)?;
        for (object, start, end, points) in &mut plans {
            if (*start..*end).contains(&frame) {
                points.push(matrix(e, *object, "matrix_world")?.w_axis.truncate().to_array());
            }
        }
    }
    e.frame_set_subframe(saved_frame, saved_subframe)?;
    for (object, start, _, data) in plans {
        e.store_object_motion_path(object, start, &data)?;
    }
    Ok("FINISHED")
}

/// First and last key of the assigned action. Selected keys count only when two or more frames are selected.
fn key_range(e: &NativeEngine, object: Handle, selected: bool) -> Rna<Option<[i32; 2]>> {
    let mut all: Option<[f32; 2]> = None;
    let mut chosen: Option<[f32; 2]> = None;
    for curve in e.pose_action_curves(object)? {
        for point in e.value(curve)?.array("bezt") {
            let frame = point.floats::<9>("vec")[3];
            let grow = |range: &mut Option<[f32; 2]>| {
                let [low, high] = range.get_or_insert([frame, frame]);
                (*low, *high) = (low.min(frame), high.max(frame));
            };
            grow(&mut all);
            if ["f1", "f2", "f3"].iter().any(|f| point.int(f) & 1 != 0) { grow(&mut chosen); }
        }
    }
    Ok(chosen.filter(|&[low, high]| selected && low < high).or(all).map(|range| range.map(|v| v as i32)))
}
