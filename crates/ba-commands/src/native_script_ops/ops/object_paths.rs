use super::{Op, Rna, Targets, choice, object_author::flag, object_edit::editable_selection, object_transform::matrix};
use ba_core::dom::{Handle, NativeEngine, ShimError};

pub(super) const OPS: &[Op] = &[
    Op { id: "object.paths_calculate", keys: &["display_type", "range"], poll: active, run: |e, a, t, _| {
        let display = choice(a, "display_type", "RANGE", &["RANGE", "CURRENT_FRAME"])?;
        let range = choice(a, "range", "SCENE", &["SCENE", "MANUAL", "KEYS_ALL", "KEYS_SELECTED"])?;
        let range = match range {
            "SCENE" => 0,
            "MANUAL" => 3,
            _ => return Err(ShimError::unsupported(format!("range={range}: keyframe-based motion path ranges are not supported"))),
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
    let scene_start = scene.int("r.sfra") as i32;
    let scene_end = scene.int("r.efra") as i32;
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
        } else if range == 0 {
            (scene_start, scene_end + 1)
        } else if range == 3 {
            ((ob.int("avs.path_sf") as i32).max(1), (ob.int("avs.path_ef") as i32).max(1) + 1)
        } else {
            return Err(ShimError::unsupported(format!("range={}: keyframe-based motion path ranges are not supported", if range == 1 { "KEYS_SELECTED" } else { "KEYS_ALL" })));
        };
        if start >= end { continue; }
        plans.push((object, display, range, start, end, Vec::with_capacity((end - start) as usize)));
    }
    let (Some(start), Some(end)) = (plans.iter().map(|p| p.3).min(), plans.iter().map(|p| p.4).max()) else { return Ok("FINISHED"); };
    let saved_frame = e.frame(); let saved_subframe = e.subframe();
    for frame in start..end {
        if !plans.iter().any(|p| (p.3..p.4).contains(&frame)) { continue; }
        e.frame_set(frame)?;
        for (object, _, _, start, end, points) in &mut plans {
            if (*start..*end).contains(&frame) {
                points.push(matrix(e, *object, "matrix_world")?.w_axis.truncate().to_array());
            }
        }
    }
    e.frame_set_subframe(saved_frame, saved_subframe)?;
    for (object, display, range, start, _, data) in plans {
        e.store_object_motion_path(object, start, &data, (!existing).then_some((display, range)))?;
    }
    Ok("FINISHED")
}
