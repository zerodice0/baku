use super::*;
use ba_core::dom::KeyValueEdit;

pub(super) fn values<const EDIT: u8>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE_GRAPH>(e, t)?;
    let edit = match EDIT {
        0 => KeyValueEdit::Smooth,
        1 => KeyValueEdit::MatchSlope(number(k, "factor", 0.)?),
        2 => KeyValueEdit::TimeOffset(number(k, "frame_offset", 0.)?),
        3 => KeyValueEdit::ScaleAverage(number(k, "factor", 1.)?),
        _ => KeyValueEdit::PushPull(number(k, "factor", 1.)?),
    };
    let mut valid = true;
    for curve in editor_curves(e, t, space, SPACE_GRAPH, true)? {
        if EDIT != 0 && !curve_selected(e, curve)? { continue; }
        if let Some(result) = e.fcurve_edit_selected_values(curve, edit)? { valid = result; }
    }
    if !valid && let KeyValueEdit::MatchSlope(factor) = edit {
        let side = if factor < 0. { "left" } else { "right" };
        reports.push(format!("You need at least 2 keys to the {side} side of the selection"));
    }
    Ok(FINISHED)
}

pub(super) fn bake_keys<const SPACE: i64>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE>(e, t)?;
    for curve in editor_curves(e, t, space, SPACE, true)? {
        e.fcurve_editor_bake_selection(curve)?;
    }
    Ok(FINISHED)
}

pub(super) fn bake_channels(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let before = run.engine.checkpoint();
    let e = &mut *run.engine;
    let mut actions = HashSet::new();
    let (ty, space) = t.area_space(e).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let mut range = if operator_bool(k, "use_scene_range", true)? {
        let (start, end) = playback_range(e, t.scene(e)?)?;
        [start, end]
    } else if let Some(value) = k.get("range") {
        serde_json::from_value::<[i32; 2]>(value.clone()).map_err(|_| ShimError::value("range expects two integral frames"))?
    } else { [0, 0] };
    range[1] = range[1].max(range[0]);
    let step = number(k, "step", 1.)?.max(0.01);
    let remove_outside = operator_bool(k, "remove_outside_range", false)?;
    let bake_modifiers = operator_bool(k, "bake_modifiers", true)?;
    let ipo = match choice(k, "interpolation_type", "BEZIER", &["BEZIER", "LIN", "CONST"])? {
        "CONST" => 0, "LIN" => 1, _ => 2,
    };
    let times = curve_times(e, t, space)?;
    let mut found = false;
    for curve in editor_curve_channels(e, t, space, ty, false, false)? {
        if !channels::curve_channel_selected(e, ty, curve)? { continue; }
        found = true;
        let range = times.get(curve).action_range(range.map(|x| x as f32)).map(|x| x as i32);
        e.fcurve_editor_bake_range(curve, range, step, remove_outside, ipo, bake_modifiers)?;
        actions.insert(curve.owner());
    }
    // Animated values keep what the last evaluation left until the next one.
    for action in actions {
        run.pending_actions.entry(action).or_insert_with(|| (before.clone(), false));
    }
    if !found { reports.push("No channels to operate on".into()); }
    Ok(if found { FINISHED } else { CANCELLED })
}

pub(super) fn samples_to_keys(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE_GRAPH>(e, t)?;
    let (start, end) = playback_range(e, t.scene(e)?)?;
    for curve in editor_curves(e, t, space, SPACE_GRAPH, true)? {
        if curve_selected(e, curve)? { e.fcurve_editor_samples_to_keys(curve, start, end)?; }
    }
    Ok(FINISHED)
}

pub(super) fn select_handles(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let action = |key, default| -> Rna<_> {
        Ok(match choice(k, key, default, &["SELECT", "DESELECT", "KEEP"])? {
            "SELECT" => Some(true), "DESELECT" => Some(false), _ => None,
        })
    };
    let actions = [action("left_handle_action", "SELECT")?, action("key_action", "KEEP")?, action("right_handle_action", "SELECT")?];
    let space = require_space::<SPACE_GRAPH>(e, t)?;
    for curve in editor_curves(e, t, space, SPACE_GRAPH, false)? {
        e.fcurve_change_selected_parts(curve, actions)?;
    }
    Ok(FINISHED)
}

pub(super) fn columns(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = choice(k, "mode", "KEYS", &["KEYS", "CFRA", "MARKERS_COLUMN", "MARKERS_BETWEEN"])?;
    select_columns(e, t, mode, None)
}

pub(super) fn select_columns(e: &mut NativeEngine, t: &Targets, mode: &str, column: Option<f32>) -> Rna<&'static str> {
    let space = require_space::<SPACE_GRAPH>(e, t)?;
    let times = curve_times(e, t, space)?;
    let curves = editor_curves(e, t, space, SPACE_GRAPH, false)?;
    let scene = e.value(t.scene(e)?)?;
    let mut frames = Vec::new();
    if let Some(frame) = column { frames.push(frame); }
    else if mode == "CFRA" { frames.push(scene.int("r.cfra") as f32); }
    else if mode == "KEYS" {
        for &curve in &curves {
            let f = e.value(curve)?;
            let time = times.get(curve);
            frames.extend(f.array("bezt").take(f.int("totvert").max(0) as usize).filter(|p| p.int("f2") & 1 != 0).map(|p| time.scene(p.floats::<9>("vec")[3])));
        }
    } else {
        frames.extend(scene.list("markers").filter(|p| p.int("flag") & 1 != 0).map(|p| p.int("frame") as f32));
    }
    if frames.is_empty() { return Ok(FINISHED); }
    frames.sort_by(f32::total_cmp);
    frames.dedup();
    let hit = |frame: f32| {
        if mode == "MARKERS_BETWEEN" { return (frames[0] - 0.5..=frames[frames.len() - 1] + 0.5).contains(&frame); }
        let i = frames.partition_point(|&f| f < frame - 0.0001);
        frames.get(i).is_some_and(|&f| f <= frame + 0.0001)
    };
    for curve in curves {
        let time = times.get(curve);
        e.fcurve_select_columns(curve, |x| hit(time.scene(x)))?;
    }
    Ok(FINISHED)
}

pub(super) fn cursor_value(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE_GRAPH>(e, t)?;
    let mut sum = 0.;
    let mut count = 0;
    for curve in editor_curves(e, t, space, SPACE_GRAPH, false)? {
        let mapping = views::graph_value_mapping(e, space, curve, t.scene(e)?)?;
        let f = e.value(curve)?;
        for p in f.array("bezt").take(f.int("totvert").max(0) as usize) {
            if p.int("f2") & 1 != 0 {
                sum += mapping(p.floats::<9>("vec")[4]);
                count += 1;
            }
        }
    }
    if count != 0 { e.graph_editor_set_cursor(space, None, sum / count as f32)?; }
    Ok(FINISHED)
}

pub(super) fn duplicate_move<const SPACE: i64>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let section = if SPACE == SPACE_GRAPH { "TRANSFORM_OT_translate" } else { "TRANSFORM_OT_transform" };
    let mut offset = [0.; 2];
    if let Some(args) = k.get(section) {
        let args = args.as_object().ok_or_else(|| ShimError::value(format!("{section} must be an operator property mapping")))?;
        if let Some(value) = args.get("value") {
            let values = value.as_array().ok_or_else(|| ShimError::value("transform value must be an array"))?;
            if values.len() != if SPACE == SPACE_GRAPH { 3 } else { 4 } { return Err(ShimError::value("incorrect transform value length")); }
            for i in 0..if SPACE == SPACE_GRAPH { 2 } else { 1 } {
                offset[i] = values[i].as_f64().map(|n| n as f32).filter(|n| n.is_finite()).ok_or_else(|| ShimError::value("expected a finite transform value"))?;
            }
        }
        if let Some(axis) = args.get("constraint_axis").and_then(Value::as_array) {
            let axes = [0, 1].map(|i| axis.get(i).and_then(Value::as_bool).unwrap_or(false));
            if axes.iter().any(|&v| v) { for i in 0..2 { if !axes[i] { offset[i] = 0.; } } }
        }
    }
    let space = require_space::<SPACE>(e, t)?;
    let times = curve_times(e, t, space)?;
    let graph_flags = if SPACE == SPACE_GRAPH { e.value(space)?.int("flag") } else { 0 };
    let move_handles = SPACE == SPACE_GRAPH && graph_flags & 4 == 0;
    let cull_coincident = graph_flags & 2 == 0;
    let scene = t.scene(e)?;
    let curves = editor_curves(e, t, space, SPACE, true)?;
    e.transaction(|e| {
        let mut changed = false;
        if SPACE == SPACE_ACTION {
            let shift = (offset[0] + 0.5).floor() as i32;
            for layer in super::discrete::layers(e, t, space, true)? {
                changed |= e.editor_discrete_duplicate(layer, Some(shift))?;
            }
        }
        for curve in curves {
            let scale = if SPACE == SPACE_GRAPH && offset[1] != 0. {
                graph_value_coordinates(e, space, curve, scene)?.0
            } else { 1. };
            changed |= e.fcurve_editor_duplicate_translate(
                curve, [times.get(curve).delta(offset[0]), offset[1] / scale], move_handles, cull_coincident,
            )?;
        }
        Ok(if changed { FINISHED } else { CANCELLED })
    })
}

pub(super) fn delete_invalid_drivers(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE_GRAPH>(e, t)?;
    let mut count = 0;
    for curve in editor_curves(e, t, space, SPACE_GRAPH, false)? {
        if e.value(curve)?.ptr("driver") != 0 && !e.driver_is_valid(curve)? {
            e.fcurve_remove_disposable(curve)?;
            count += 1;
        }
    }
    reports.push(if count == 0 { "No drivers deleted".into() } else { format!("Deleted {count} drivers") });
    Ok(if count == 0 { CANCELLED } else { FINISHED })
}
