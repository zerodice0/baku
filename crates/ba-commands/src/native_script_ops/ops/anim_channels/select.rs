use super::*;

fn axes(e: &NativeEngine, t: &Targets) -> Rna<(ViewAxis, ViewAxis)> {
    let r = e.value(views::window(e, t)?)?;
    Ok((view_axis(r, true)?, view_axis(r, false)?))
}

pub(super) fn pointer(k: &Map<String, Value>, t: &Targets) -> Rna<[f32; 2]> {
    let event = if t.invoked() { event_mouse(t).unwrap_or([0.; 2]) } else { [0.; 2] };
    Ok([pixel(k, "mouse_x", event[0] as i32)? as f32, pixel(k, "mouse_y", event[1] as i32)? as f32])
}

pub(super) fn channel_curve_rows(e: &NativeEngine, t: &Targets, space: Handle, curves: &[Handle], y: &ViewAxis) -> Rna<Vec<(Handle, f32)>> {
    let mut rows = Vec::new();
    let top = -23. * (y.view(1.) - y.view(0.)) - 2.;
    let visible = channels::rows(e, t, SPACE_ACTION, space, true)?;
    let shown: HashSet<_> = curves.iter().copied().collect();
    let mut screen = visible.iter().peekable();
    let mut ancestors = Vec::new();
    let mut summary = None;
    for row in channels::rows(e, t, SPACE_ACTION, space, false)? {
        ancestors.truncate(row.depth);
        let pixel = screen.next_if(|v| v.handle == row.handle && v.parent == row.parent && v.role == row.role)
            .map(|v| y.pixel(top - (v.index as f32 + 0.5) * 18.));
        if row.handle == space { summary = pixel; continue; }
        if let Some(curve) = row.key_curve && shown.contains(&curve) {
            rows.extend(summary.into_iter().chain(ancestors.iter().copied().flatten()).chain(pixel)
                .map(|py| (curve, py)));
        }
        ancestors.push(pixel);
    }
    Ok(rows)
}

fn draw_handles(flags: i64, key: ba_blend::Value<'_>) -> bool { flags & 4 == 0 && (flags & (1 << 9) == 0 || selected_key(key)) }

#[derive(Clone, Copy)]
struct KeyHit {
    curve: Handle,
    index: usize,
    part: usize,
    time: f32,
    selected: bool,
    distance: f32,
}

fn graph_hit(
    e: &NativeEngine, space: Handle, scene: Handle, times: &CurveTimes, curves: &[Handle],
    (x, y): (&ViewAxis, &ViewAxis), [mx, my]: [f32; 2], only_selected: bool, radius: f32,
) -> Rna<Option<KeyHit>> {
    const BEZIER: i64 = 2;
    let flags = e.value(space)?.int("flag");
    let mut hits = Vec::<(KeyHit, i64)>::new();
    for &curve in curves {
        let raw = e.value(curve)?;
        let curve_flags = raw.int("flag");
        if only_selected && curve_flags & 2 == 0 { continue; }
        let map = views::graph_value_mapping(e, space, curve, scene)?;
        let time = times.get(curve);
        let mut previous = None;
        for (index, key) in raw.array("bezt").take(raw.int("totvert").max(0) as usize).enumerate() {
            let interpolation = key.int("ipo");
            let left = previous.unwrap_or(interpolation) == BEZIER;
            previous = Some(interpolation);
            let point = key.floats::<9>("vec");
            let handles = draw_handles(flags, key);
            for part in [1, 0, 2] {
                if part != 1 && !(handles && if part == 0 { left } else { interpolation == BEZIER }) {
                    continue;
                }
                let px = time.scene(point[part * 3]);
                let py = map(point[part * 3 + 1]);
                if !(x.start..=x.start+x.span).contains(&px) || !(y.start..=y.start+y.span).contains(&py) {
                    continue;
                }
                let distance = (mx - x.pixel(px).trunc()).hypot(my - y.pixel(py).trunc()).trunc();
                if distance > radius { continue; }
                let selected = key.int(["f1", "f2", "f3"][part]) & 1 != 0;
                let next = (KeyHit { curve, index, part, time: time.scene(point[3]), selected, distance }, curve_flags);
                if let Some((last, _)) = hits.last_mut()
                    && last.curve == curve && (distance < last.distance || !last.selected && selected_key(key))
                {
                    *last = next.0;
                } else {
                    hits.push(next);
                }
            }
        }
    }
    if hits.len() <= 1 { return Ok(hits.pop().map(|hit| hit.0)); }
    // Start immediately after the first selected vertex, wrapping around and
    // omitting that original vertex from the active and selected curve search.
    let (suffix, prefix) = if let Some(first) = hits.iter().position(|(hit, _)| hit.selected) {
        (&hits[first+1..], &hits[..first])
    } else {
        (&hits[..], &hits[..0])
    };
    let mut selected = None;
    for &(hit, flags) in suffix.iter().chain(prefix) {
        if flags & 4 != 0 { return Ok(Some(hit)); }
        if flags & 2 != 0 && selected.is_none() { selected = Some(hit); }
    }
    Ok(selected.or_else(|| suffix.first().or_else(|| prefix.first()).map(|&(hit, _)| hit)))
}

pub(super) fn click<const SPACE: i64>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE>(e, t)?;
    let times = curve_times(e, t, space)?;
    let curves = editor_curves(e, t, space, SPACE, false)?;
    let scene = t.scene(e)?;
    let (x, y) = axes(e, t)?;
    let [mx, my] = pointer(k, t)?;
    if t.invoked() && k.contains_key("use_select_on_click") { return Ok(MODAL_PASS); }
    let extend = operator_bool(k, "extend", false)?;
    let channel = operator_bool(k, if SPACE == SPACE_GRAPH { "curves" } else { "channel" }, false)?;
    let column = operator_bool(k, "column", false)?;
    let mut hit = None::<KeyHit>;
    let mut action_rows = Vec::new();
    let mut graph_only_selected = false;
    if SPACE == SPACE_GRAPH {
        let (only_selected, dpi) = e.with_user_preferences(|u| Ok((
            u.int(u.root(), "animation_flag").unwrap_or(0) & 2 != 0,
            u.float(u.root(), "pixelsize").unwrap_or(1.).max(1.),
        )))?;
        graph_only_selected = only_selected;
        hit = graph_hit(e, space, scene, &times, &curves, (&x, &y), [mx, my], only_selected, 10. * dpi)?;
    } else {
        action_rows = channel_curve_rows(e, t, space, &curves, &y)?;
        for &(curve, py) in &action_rows {
            if (my - py).abs() > (y.pixel(18.) - y.pixel(0.)).abs() * 0.5 { continue; }
            let raw = e.value(curve)?;
            for (index, key) in raw.array("bezt").take(raw.int("totvert").max(0) as usize).enumerate() {
                let time = times.get(curve).scene(key.floats::<9>("vec")[3]);
                let distance = (mx - x.pixel(time)).abs();
                if distance <= 10. && hit.is_none_or(|h| distance < h.distance) {
                    hit = Some(KeyHit { curve, index, part: 1, time, selected: selected_key(key), distance });
                }
            }
        }
    }
    let deselect = operator_bool(k, "deselect_all", false)?;
    let draw_rows = if SPACE == SPACE_ACTION { discrete::row_pixels(e, t, space, &y)? } else { std::collections::HashMap::new() };
    let radius = (y.pixel(18.) - y.pixel(0.)).abs() * 0.5;
    let mut draw_hit = None::<(Handle, i32, bool, f32, f32)>;
    for (&layer, rows) in &draw_rows {
        let Some(py) = rows.iter().copied().filter(|py| (my - py).abs() <= radius)
            .min_by(|a, b| (my - a).abs().total_cmp(&(my - b).abs())) else { continue; };
        discrete::for_frames(e.value(layer)?, |frame, selected, _| {
            let d = (mx - x.pixel(frame as f32)).abs();
            if d <= 10. && hit.is_none_or(|h| d < h.distance)
                && draw_hit.is_none_or(|(_, tick, _, old_y, old)| (d, (my - py).abs(), frame) < (old, (my - old_y).abs(), tick))
            { draw_hit = Some((layer, frame, selected, py, d)); }
        });
    }
    if let Some((layer, frame, selected, py, _)) = draw_hit {
        if !extend && selected && operator_bool(k, "wait_to_deselect_others", false)? { return Ok(MODAL_PASS); }
        return e.transaction(|e| {
            for (h, rows) in draw_rows {
                let selected_row = rows.contains(&py);
                e.editor_discrete_select(h, |tick, old, _| {
                    let matched = if column { tick == frame }
                        else if channel { selected_row } else { h == layer && tick == frame };
                    if matched { Some(if extend { if channel { !selected } else { !old } } else { true }) }
                    else { (!extend).then_some(false) }
                })?;
            }
            for curve in curves {
                if !extend { e.fcurve_select_keys(curve, Some(false))?; }
                if column {
                    e.fcurve_select_columns(curve, |x| (times.get(curve).scene(x) - frame as f32).abs() <= 0.0001)?;
                } else if channel && action_rows.contains(&(curve, py)) {
                    e.fcurve_select_keys(curve, Some(!extend || !selected))?;
                }
            }
            Ok(FINISHED_PASS)
        });
    }
    let clear = hit.is_some() && !extend || hit.is_none() && deselect && !(SPACE == SPACE_GRAPH && column);
    if SPACE == SPACE_GRAPH && hit.is_none() && !clear { return Ok(CANCELLED_PASS); }
    if clear && operator_bool(k, "wait_to_deselect_others", false)?
        && hit.map_or(SPACE != SPACE_GRAPH, |h| h.selected) { return Ok(MODAL_PASS); }
    if clear {
        for &layer in draw_rows.keys() { e.editor_discrete_select(layer, |_, _, _| Some(false))?; }
        for &curve in &curves {
            e.fcurve_select_keys(curve, Some(false))?;
            if SPACE == SPACE_GRAPH && !column {
                e.editor_animation_set_bits(curve, "flag", if graph_only_selected { 4 } else { 6 }, false)?;
            }
        }
    }
    if let Some(KeyHit { curve: target, index, part, time, selected, .. }) = hit {
        let chosen = !extend || !selected;
        if column {
            for &layer in draw_rows.keys() {
                e.editor_discrete_select(layer, |frame, old, _| {
                    ((frame as f32 - time).abs() <= 0.0001).then_some(!extend || !old)
                })?;
            }
            for curve in curves {
                let raw = e.value(curve)?;
                let map = times.get(curve);
                let mut matches = raw.array("bezt").take(raw.int("totvert").max(0) as usize)
                    .enumerate().filter_map(|(i, key)| ((map.scene(key.floats::<9>("vec")[3]) - time).abs() <= 0.0001).then_some(i))
                    .collect::<Vec<_>>().into_iter().peekable();
                e.fcurve_change_selection(curve, |index, flags| {
                    if matches.peek() != Some(&index) { return None; }
                    matches.next();
                    Some([Some(!extend || !flags[1]); 3])
                })?;
            }
        } else if SPACE == SPACE_GRAPH {
            let curve_flags = e.value(target)?.int("flag");
            if channel || curve_flags & 8 != 0 {
                e.fcurve_select_keys(target, (!extend).then_some(true))?;
                if !graph_only_selected {
                    e.editor_animation_set_bits(target, "flag", 2, !extend || curve_flags & 2 == 0)?;
                }
            } else {
                let mut flags = [None; 3];
                flags[part] = Some(chosen);
                e.fcurve_change_selection(target, |at, _| (at == index).then_some(flags))?;
                let raw = e.value(target)?;
                let count = raw.int("totvert").max(0) as usize;
                let any_selected = raw.array("bezt").take(count).nth(index).is_some_and(selected_key);
                let has_active = || {
                    let active = raw.int("active_keyframe_index");
                    active >= 0 && raw.array("bezt").take(count).nth(active as usize).is_some_and(selected_key)
                };
                if any_selected && (!selected || !has_active()) {
                    e.editor_animation_set_key_active(target, index)?;
                }
                if !graph_only_selected {
                    e.editor_animation_set_bits(target, "flag", 2, any_selected)?;
                }
                if chosen && (any_selected || graph_only_selected) {
                    for curve in curves { e.editor_animation_set_bits(curve, "flag", 4, target == curve)?; }
                }
            }
        } else if channel {
            let radius = (y.pixel(18.) - y.pixel(0.)).abs() * 0.5;
            let nearest = action_rows.iter().filter(|row| row.0 == target).map(|row| row.1).min_by(|a, b| (a - my).abs().total_cmp(&(b - my).abs()));
            if let Some(row_y) = nearest.filter(|py| (py - my).abs() <= radius) {
                for (curve, _) in action_rows.into_iter().filter(|row| row.1 == row_y) {
                    e.fcurve_select_keys(curve, Some(chosen))?;
                }
            }
        } else {
            e.fcurve_change_selection(target, |at, _| (at == index).then_some([Some(chosen); 3]))?;
        }
    }
    Ok(FINISHED_PASS)
}

fn inside(path: &[[f32; 2]], point: [f32; 2]) -> bool {
    let mut result = false;
    let [x, y] = point;
    let [mut ax, mut ay] = path[path.len() - 1];
    for &[bx, by] in path {
        if (ay > y) != (by > y) && x <= ax + (bx - ax) * (y - ay) / (by - ay) { result = !result; }
        (ax, ay) = (bx, by);
    }
    result
}

pub(super) fn lasso<const SPACE: i64>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(path) = k.get("path").and_then(Value::as_array) else { return Ok(CANCELLED); };
    let polygon: Vec<[f32; 2]> = path.iter().map(|step| {
        let xy = step.get("loc").ok_or_else(|| ShimError::value("path item has no loc"))?;
        serde_json::from_value(xy.clone()).map_err(|_| ShimError::value("path loc expects two numbers"))
    }).collect::<Rna<_>>()?;
    if polygon.is_empty() { return Ok(CANCELLED); }
    let mut bounds = [f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY];
    for &[x, y] in &polygon {
        bounds = [bounds[0].min(x), bounds[1].max(x), bounds[2].min(y), bounds[3].max(y)];
    }
    let hit = |p: [f32; 2]| (bounds[0]..=bounds[1]).contains(&p[0]) && (bounds[2]..=bounds[3]).contains(&p[1]) && inside(&polygon, p);
    let mode = choice(k, "mode", "SET", &["SET", "ADD", "SUB"])?;
    let space = require_space::<SPACE>(e, t)?;
    let times = curve_times(e, t, space)?;
    let scene = t.scene(e)?;
    let (x, y) = axes(e, t)?;
    let curves = editor_curves(e, t, space, SPACE, false)?;
    let flags = e.value(space)?.int("flag");
    let include = SPACE == SPACE_GRAPH && operator_bool(k, "include_handles", true)?;
    if SPACE == SPACE_ACTION {
        discrete::region_select(e, t, space, &y, mode, |frame, py| hit([x.pixel(frame as f32), py]))?;
    }
    let rows = if SPACE == SPACE_ACTION { channel_curve_rows(e, t, space, &curves, &y)? } else { Vec::new() };
    let mut found = false;
    for &curve in &curves {
        let raw = e.value(curve)?;
        let time = times.get(curve);
        let map = if SPACE == SPACE_GRAPH { Some(views::graph_value_mapping(e, space, curve, scene)?) } else { None };
        let ys: Vec<_> = rows.iter().filter(|&&(h, py)| h == curve && (bounds[2]..=bounds[3]).contains(&py)).map(|row| row.1).collect();
        let mut changes = Vec::new();
        let mut hit_key = false;
        for (i, key) in raw.array("bezt").take(raw.int("totvert").max(0) as usize).enumerate() {
            let points = key.floats::<9>("vec");
            let center_x = x.pixel(time.scene(points[3]));
            let mut parts = if let Some(map) = &map {
                let center = hit([center_x, y.pixel(map(points[4]))]);
                if include && draw_handles(flags, key) {
                    [hit([x.pixel(time.scene(points[0])), y.pixel(map(points[1]))]), center, hit([x.pixel(time.scene(points[6])), y.pixel(map(points[7]))])]
                } else if include { [false, center, false] } else { [center; 3] }
            } else { [ys.iter().any(|&py| hit([center_x, py])); 3] };
            let old = ["f1", "f2", "f3"].map(|f| key.int(f) & 1 != 0);
            hit_key |= parts.iter().any(|&part| part);
            if mode == "SUB" { for j in 0..3 { parts[j] = old[j] && !parts[j]; } }
            if mode == "ADD" { for j in 0..3 { parts[j] |= old[j]; } }
            if parts != old { changes.push((i, parts.map(Some))); }
        }
        let mut changes = changes.into_iter().peekable();
        e.fcurve_change_selection(curve, |index, _| {
            (changes.peek().is_some_and(|change| change.0 == index)).then(|| changes.next().unwrap().1)
        })?;
        found |= hit_key;
        if SPACE == SPACE_GRAPH {
            if mode == "SET" {
                e.editor_animation_set_bits(curve, "flag", 6, false)?;
            }
            if hit_key && mode != "SUB" {
                e.editor_animation_set_bits(curve, "flag", 2, true)?;
            }
        }
    }
    if SPACE == SPACE_GRAPH && !found && operator_bool(k, "use_curve_selection", true)? {
        let mut active = None;
        let [xmin, xmax, ymin, ymax] = [x.view(bounds[0]), x.view(bounds[1]), y.view(bounds[2]), y.view(bounds[3])];
        let step = (xmax - xmin) / 30.;
        for &curve in &curves {
            let map = views::graph_value_mapping(e, space, curve, scene)?;
            let mut previous = None;
            // As in box select, Blender tests the lasso's bounding box for the curve itself.
            let time = times.get(curve);
            let samples = std::iter::successors(Some(xmin), |x| Some(x + step)).take(31).map(|x| time.action(x));
            let intersects = e.editor_fcurve_any_sample(curve, samples, |_, value| {
                let value = map(value);
                let zone = if value < ymin { -1 } else if value <= ymax { 0 } else { 1 };
                zone == 0 || previous.replace(zone).is_some_and(|prev| prev != zone)
            })?;
            if intersects {
                let select = mode != "SUB";
                e.fcurve_select_keys(curve, Some(select))?;
                e.editor_animation_set_bits(curve, "flag", 2, select)?;
                if select { active = Some(curve); }
            }
        }
        if let Some(active) = active {
            for curve in curves { e.editor_animation_set_bits(curve, "flag", 4, curve == active)?; }
        }
    }
    Ok(FINISHED)
}
