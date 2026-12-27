use super::*;

fn markers(e: &NativeEngine, t: &Targets) -> Rna<Vec<Handle>> {
    if let Some(space) = editor(e, t, SPACE_ACTION) {
        if e.value(space)?.int("flag") & (1 << 6) != 0 {
            if let Some(action) = actions::active_action(e, t) { return e.collection_items(action, "pose_markers"); }
        }
    }
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    e.collection_items(scene, "timeline_markers")
}

pub(super) fn poll<const CLICK: bool>(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let Some((ty, _)) = t.area_space(e) else { return false; };
    if !matches!(ty, SPACE_ACTION | SPACE_GRAPH | SPACE_NLA | 8 | 20) { return false; }
    let Some(region) = t.region.and_then(|r| e.value(r).ok()) else { return false; };
    if region.int("regiontype") != 0 || CLICK && region.int("winy") < 40 { return false; }
    t.scene(e).and_then(|s| e.value(s)).is_ok_and(|s| s.follow("toolsettings").is_none_or(|ts| ts.int("lock_markers") == 0))
        && markers(e, t).is_ok_and(|m| !m.is_empty())
}

pub(super) fn box_select(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let axis = view_axis(e.value(views::window(e, t)?)?, true)?;
    let a = axis.view(pixel(k, "xmin", 0)? as f32);
    let b = axis.view(pixel(k, "xmax", 0)? as f32);
    let mode = choice(k, "mode", "SET", &["SET", "ADD", "SUB"])?;
    for marker in markers(e, t)? {
        let in_range = (a..=b).contains(&(e.value(marker)?.int("frame") as f32));
        if in_range || mode == "SET" { e.editor_animation_set_bits(marker, "flag", 1, in_range && mode != "SUB")?; }
    }
    Ok(FINISHED)
}

pub(super) fn click(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let axis = view_axis(e.value(views::window(e, t)?)?, true)?;
    let mouse = select::pointer(k, t)?[0];
    let markers = markers(e, t)?;
    let mut nearest: Option<(i64, f32)> = None;
    for &marker in &markers {
        let frame = e.value(marker)?.int("frame");
        let distance = (mouse - axis.pixel(frame as f32)).abs();
        if distance <= 16. && nearest.is_none_or(|(_, d)| distance < d) { nearest = Some((frame, distance)); }
    }
    let camera = operator_bool(k, "camera", false)?;
    let extend = operator_bool(k, "extend", false)?;
    if camera && nearest.is_none() { return Ok(PASS); }
    let selected_frame = nearest.map(|(f, _)| f);
    let selected = markers.iter().position(|&h| e.value(h).is_ok_and(|v| Some(v.int("frame")) == selected_frame && v.int("flag") & 1 != 0));
    let defer = (selected.is_some() || nearest.is_none()) && operator_bool(k, "wait_to_deselect_others", false)?;
    if defer && (!extend || nearest.is_none()) { return Ok(MODAL_PASS); }
    if !extend || nearest.is_none() {
        for &marker in &markers { e.editor_animation_set_bits(marker, "flag", 1, false)?; }
    }
    if let Some(frame) = selected_frame {
        let start = if extend { selected.map_or(0, |i| i + 1) } else { 0 };
        let candidate = markers.iter().cycle().skip(start).take(markers.len()).copied()
            .find(|&h| e.value(h).is_ok_and(|v| v.int("frame") == frame));
        if let Some(marker) = candidate {
            e.editor_animation_set_bits(marker, "flag", 1, !extend || selected.is_none())?;
        }
        if camera {
            let mut cameras = Vec::new();
            let mut add = false;
            for marker in markers {
                let v = e.value(marker)?;
                if v.int("frame") != frame { continue; }
                if let Some(cam) = e.ptr(marker, "camera")? {
                    if cameras.is_empty() { add = v.int("flag") & 1 != 0; }
                    cameras.push(cam);
                }
            }
            if !cameras.is_empty() {
                if t.active(e).is_some_and(|active| e.value(active).is_ok_and(|v| v.int("mode") != 0)) {
                    reports.push("Automatic selection of the camera bound to this marker is only supported in object mode".into());
                } else if extend {
                    for cam in cameras { e.set_object_selected(cam, add)?; }
                } else { e.select(&cameras, cameras.last().copied())?; }
            }
        }
    }
    Ok(FINISHED_PASS)
}
