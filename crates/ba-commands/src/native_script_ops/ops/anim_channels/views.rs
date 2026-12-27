use super::*;

pub(super) fn graph_region(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    graph_area(e, t, mode) && animation_region(e, t, mode)
}

pub(super) fn graph_view_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    graph_area(e, t, mode) && t.region.and_then(|r| e.value(r).ok()).is_some_and(|r| matches!(r.int("regiontype"), 0 | 2))
}

pub(super) fn channel_view_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    graph_area(e, t, mode) || action_area(e, t, mode)
}

pub(super) fn window(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    if let Some(r) = t.region.filter(|&r| e.value(r).is_ok_and(|r| r.int("regiontype") == 0)) { return Ok(r); }
    t.area.map(|a| e.editor_animation_window(a)).transpose()?.flatten().ok_or_else(|| ShimError::missing("no animation window region"))
}

fn rect(raw: ba_blend::Value<'_>) -> [f32; 4] {
    ["v2d.cur.xmin", "v2d.cur.xmax", "v2d.cur.ymin", "v2d.cur.ymax"].map(|f| raw.float(f))
}

fn pad_x(region: ba_blend::Value<'_>, bounds: &mut [f32; 4]) {
    let frames = bounds[1] - bounds[0];
    let pixels = (region.int("v2d.mask.xmax") - region.int("v2d.mask.xmin")) as f32;
    let margin = (40. * frames / pixels.max(1.)).min(frames * 0.125);
    bounds[0] -= margin;
    bounds[1] += margin;
}

pub(super) fn scene_range_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| matches!(ty, SPACE_ACTION | SPACE_GRAPH | SPACE_NLA | 8 | 20))
        && t.region.and_then(|h| e.value(h).ok()).is_some_and(|r| r.int("regiontype") == 0)
}

pub(super) fn scene_range(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let region = window(e, t)?;
    let raw = e.value(region)?;
    let mut bounds = rect(raw);
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let (start, end) = playback_range(e, scene)?;
    bounds[0] = start as f32;
    bounds[1] = end as f32;
    pad_x(raw, &mut bounds);
    e.editor_animation_region_rect(region, bounds)?;
    Ok(FINISHED)
}

pub(super) fn frame(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let region = window(e, t)?;
    let mut bounds = rect(e.value(region)?);
    let half = (bounds[1] - bounds[0]) * 0.5;
    let time = e.value(t.scene(e)?)?.int("r.cfra") as f32;
    bounds[0] = time - half;
    bounds[1] = time + half;
    e.editor_animation_region_rect(region, bounds)?;
    Ok(FINISHED)
}

fn include(bounds: &mut [f32; 4], x: f32, y: f32) {
    bounds[0] = bounds[0].min(x);
    bounds[1] = bounds[1].max(x);
    bounds[2] = bounds[2].min(y);
    bounds[3] = bounds[3].max(y);
}

fn empty() -> [f32; 4] { [f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY] }

pub(super) fn graph_value_mapping(e: &NativeEngine, space: Handle, curve: Handle, scene: Handle) -> Rna<impl Fn(f32) -> f32 + use<>> {
    let (scale, offset) = graph_value_coordinates(e, space, curve, scene)?;
    Ok(move |value| (value + offset) * scale)
}

pub(super) fn graph_value_coordinates(e: &NativeEngine, space: Handle, curve: Handle, scene: Handle) -> Rna<(f32, f32)> {
    let flags = e.value(space)?.int("flag");
    let f = e.value(curve)?;
    let (scale, offset) = if flags & (1 << 14) != 0 {
        if flags & (1 << 15) != 0 {
            let scale = f.float("prev_norm_factor");
            (if scale == 0. { 1. } else { scale }, f.float("prev_offset"))
        } else { e.editor_normalize_curve(curve, scene)? }
    } else {
        let path = e.get_json(curve, "data_path")?;
        let leaf = path.as_str().unwrap_or("").rsplit('.').next().unwrap_or("");
        let units = e.value(scene)?;
        let scale = if matches!(leaf, "rotation_euler" | "delta_rotation_euler" | "angle" | "spot_size") && units.int("unit.system_rotation") != 2 {
            180. / std::f32::consts::PI
        } else { 1. };
        (scale, 0.)
    };
    Ok((scale, offset))
}

fn graph_bounds(e: &NativeEngine, t: &Targets, space: Handle, curves: &[Handle], only_selected: bool, handles: bool, range: Option<[f32; 2]>) -> Rna<[f32; 4]> {
    let mut bounds = empty();
    let mut context = empty();
    let scene = t.scene(e)?;
    let times = curve_times(e, t, space)?;
    for &curve in curves {
        let f = e.value(curve)?;
        let time = times.get(curve);
        let map = graph_value_mapping(e, space, curve, scene)?;
        let count = f.int("totvert").max(0) as usize;
        let mut points = f.array("bezt").take(count).peekable();
        let mut previous = None::<[f32; 2]>;
        while let Some(key) = points.next() {
            let p = key.floats::<9>("vec");
            let [x, y] = [time.scene(p[3]), map(p[4])];
            if (!only_selected || selected_key(key)) && range.is_none_or(|[a, b]| (a..=b).contains(&x)) {
                include(&mut bounds, x, y);
                if handles {
                    include(&mut bounds, time.scene(p[0]), map(p[1]));
                    include(&mut bounds, time.scene(p[6]), map(p[7]));
                }
                if only_selected {
                    let next = points.peek().map(|p| { let a = p.floats::<9>("vec"); [time.scene(a[3]), map(a[4])] });
                    for neighbor in [previous, next].into_iter().flatten() {
                        let delta = (y - neighbor[1]).abs() * 0.5;
                        let mid = (x + neighbor[0]) * 0.5;
                        include(&mut context, mid, y - delta);
                        include(&mut context, mid, y + delta);
                    }
                }
            }
            previous = Some([x, y]);
        }
        for point in f.array("fpt").take(count) {
            let [x, y] = point.floats::<2>("vec");
            let x = time.scene(x);
            if range.is_none_or(|[a, b]| (a..=b).contains(&x)) { include(&mut bounds, x, map(y)); }
        }
    }
    if bounds[0].is_finite() {
        for (axis, threshold) in [(0, 0.01), (2, 0.0001)] {
            if bounds[axis + 1] - bounds[axis] < threshold && context[axis].is_finite() {
                bounds[axis] = bounds[axis].min(context[axis]);
                bounds[axis + 1] = bounds[axis + 1].max(context[axis + 1]);
            }
            if bounds[axis + 1] - bounds[axis] < threshold {
                bounds[axis] -= threshold * 0.5;
                bounds[axis + 1] += threshold * 0.5;
            }
        }
    }
    Ok(bounds)
}

fn pad_graph(raw: ba_blend::Value<'_>, bounds: &mut [f32; 4], markers: bool) {
    pad_x(raw, bounds);
    let y = bounds[3] - bounds[2];
    bounds[3] += y * 0.05;
    bounds[2] -= y * 0.05;
    let height = raw.int("winy") as f32;
    let top = 23.;
    let bottom = if markers { 34. } else { 12. };
    if height > top + bottom {
        let units = (bounds[3] - bounds[2]) / (height - top - bottom);
        bounds[2] -= bottom * units;
        bounds[3] += top * units;
    }
}

pub(super) fn view<const SPACE: i64, const SELECTED: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE>(e, t)?;
    let region = window(e, t)?;
    let raw = e.value(region)?;
    let scene = e.value(t.scene(e)?)?;
    let mut bounds = rect(raw);
    if SPACE == SPACE_GRAPH {
        let curves = editor_curves(e, t, space, SPACE, true)?;
        bounds = graph_bounds(e, t, space, &curves, SELECTED, operator_bool(k, "include_handles", true)?, None)?;
        if !bounds[0].is_finite() {
            let (start, end) = playback_range(e, t.scene(e)?)?;
            bounds = [start as f32, (end as f32).max(start as f32 + 1.), -5., 5.];
        }
        pad_graph(raw, &mut bounds, scene.ptr("markers.first") != 0);
    } else {
        let mut extents = [f32::INFINITY, f32::NEG_INFINITY];
        let mut has_selected_channel = false;
        if SPACE == SPACE_NLA {
            for (_, ad) in nla_data(e, t)? {
                for track in e.value(ad)?.list("nla_tracks") {
                    has_selected_channel |= track.int("flag") & 2 != 0;
                    for strip in track.list("strips") {
                        if !SELECTED || strip.int("flag") & 2 != 0 {
                            extents[0] = extents[0].min(strip.float("start"));
                            extents[1] = extents[1].max(strip.float("end"));
                        }
                    }
                }
            }
        } else {
            action_non_curve_frames(e, t, space, false, SELECTED, |frame| {
                extents[0] = extents[0].min(frame);
                extents[1] = extents[1].max(frame);
            })?;
            let times = curve_times(e, t, space)?;
            let curves = if matches!(e.value(space)?.int("mode"), 2 | 4) { Vec::new() }
                else { editor_curves(e, t, space, SPACE, false)? };
            for curve in curves {
                let time = times.get(curve);
                let f = e.value(curve)?;
                has_selected_channel |= f.int("flag") & 2 != 0;
                let count = f.int("totvert").max(0) as usize;
                let keys = f.array("bezt").take(count).filter(|p| !SELECTED || selected_key(*p)).map(|p| p.floats::<9>("vec")[3]);
                for x in keys.chain(f.array("fpt").take(count).map(|p| p.floats::<2>("vec")[0])) {
                    let x = time.scene(x);
                    extents[0] = extents[0].min(x);
                    extents[1] = extents[1].max(x);
                }
            }
        }
        if !extents[0].is_finite() {
            if SPACE == SPACE_ACTION && SELECTED { return Ok(CANCELLED); }
            extents = [scene.int("r.sfra") as f32, scene.int("r.efra") as f32];
        }
        let half_width = (bounds[1] - bounds[0]) * 0.5;
        bounds[..2].copy_from_slice(&extents);
        if SPACE == SPACE_NLA {
            let margin = (bounds[1] - bounds[0]) * 0.1;
            bounds[0] -= margin;
            bounds[1] += margin;
        } else if bounds[1] - bounds[0] < 1. {
            if bounds[1] - bounds[0] < 0.001 { bounds[0] -= 0.0005; bounds[1] += 0.0005; }
            bounds[0] -= half_width;
            bounds[1] += half_width;
        } else { pad_x(raw, &mut bounds); }
        if !SELECTED {
            bounds[2] = (raw.int("v2d.mask.ymin") - raw.int("v2d.mask.ymax")) as f32;
            bounds[3] = 0.;
        } else if has_selected_channel {
            let half = (bounds[3] - bounds[2]) * 0.5;
            bounds[2] = -half;
            bounds[3] = half;
        }
    }
    e.editor_animation_region_rect(region, bounds)?;
    Ok(FINISHED)
}

pub(super) fn frame_channels<const PICK: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    if PICK && (!t.invoked() || event_mouse(t).is_none()) { return Ok(PASS); }
    let Some((ty, space)) = t.area_space(e) else { return Ok(CANCELLED); };
    let region = window(e, t)?;
    let (start, end) = if operator_bool(k, "use_preview_range", true)? { playback_range(e, t.scene(e)?)? }
        else { let s = e.value(t.scene(e)?)?; (s.int("r.sfra") as i32, s.int("r.efra") as i32) };
    let mut picked = HashSet::new();
    for row in channels::rows(e, t, ty, space, true)? {
        if PICK {
            if !channels::event_row_hit(e, t, row.index)? { continue; }
        } else if !channels::selected(e, row)? { continue; }
        picked.insert(row.key_curve.unwrap_or(row.handle));
    }
    if picked.is_empty() { reports.push("No channels to operate on".into()); return Ok(CANCELLED); }
    let mut curves = Vec::new();
    for curve in editor_curve_channels(e, t, space, ty, false, false)? {
        let group = e.ptr(curve, "grp")?;
        if picked.contains(&curve) || group.is_some_and(|g| picked.contains(&g)) { curves.push(curve); }
    }
    let handles = operator_bool(k, "include_handles", true)?;
    let mut bounds = graph_bounds(e, t, space, &curves, false, handles, Some([start as f32, end as f32]))?;
    if !bounds[0].is_finite() { reports.push("No keyframes to focus on".into()); return Ok(CANCELLED); }
    let raw = e.value(region)?;
    pad_graph(raw, &mut bounds, e.value(t.scene(e)?)?.ptr("markers.first") != 0);
    if ty == SPACE_ACTION { bounds[2..].copy_from_slice(&rect(raw)[2..]); }
    e.editor_animation_region_rect(region, bounds)?;
    Ok(FINISHED)
}

pub(super) fn view_button(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let Some((pointer, prop, index)) = property::button(t) else { return Ok(CANCELLED_PASS); };
    let area = e.editor_find_graph_area(t.member("screen"))?
        .or_else(|| editor(e, t, SPACE_GRAPH).and(t.area));
    let Some(area) = area else { reports.push("No open Graph Editor window found".into()); return Ok(CANCELLED); };
    let Some(region) = e.editor_animation_window(area)? else { return Ok(CANCELLED); };
    let scene = t.scene(e)?;
    let graph = Targets { area: Some(area), region: Some(region), scene: Some(scene),
        selected: t.selected.clone(), explicit_selected: t.explicit_selected, override_active: t.override_active, ..Default::default() };
    let space = require_space::<SPACE_GRAPH>(e, &graph)?;
    let index = if operator_bool(k, "all", false)? { -1 } else { index };
    let isolate = operator_bool(k, "isolate", false)?;
    let (owner, path) = e.editor_button_path(pointer, prop)?;
    let mut targets = vec![owner];
    if e.value(owner)?.ty() == "Object" {
        targets.extend(t.selected(e)?.into_iter().filter(|h| *h != owner && e.get_json(*h, &path).is_ok()));
    }
    let mut curves = Vec::new();
    let mut seen = HashSet::new();
    for target in targets {
        let mut found = property::matches_button(e, target, &path, index)?;
        if found.is_empty() {
            let count = if index >= 0 { 0 } else { e.get_json(target, &path).ok().and_then(|p| p.as_array().map(Vec::len)).unwrap_or(1) };
            let range = if index >= 0 { index..index.saturating_add(1) } else { 0..count as i32 };
            for channel in range { found.extend(property::driver_curve(e, target, &path, channel)?); }
        }
        curves.extend(found.into_iter().filter(|&curve| seen.insert(curve)));
    }
    let (start, end) = playback_range(e, scene)?;
    let mut bounds = graph_bounds(e, &graph, space, &curves, false, false, Some([start as f32, end as f32]))?;
    if !bounds[0].is_finite() { reports.push("F-Curves have no valid size".into()); return Ok(CANCELLED); }
    let channels = editor_curve_channels(e, &graph, space, SPACE_GRAPH, false, false)?;
    if curves.iter().any(|c| !channels.contains(c)) { reports.push("One or more F-Curves are not visible due to filter settings".into()); }
    for curve in channels {
        if e.value(curve)?.int("flag") & 1 != 0 {
            e.editor_animation_set_bits(curve, "flag", if isolate { 7 } else { 6 }, false)?;
        }
    }
    for curve in curves { e.editor_animation_set_bits(curve, "flag", 3, true)?; }
    pad_graph(e.value(region)?, &mut bounds, e.value(scene)?.ptr("markers.first") != 0);
    e.editor_animation_region_rect(region, bounds)?;
    Ok(FINISHED)
}

pub(super) fn local_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_GRAPH).and_then(|h| e.value(h).ok()).is_some_and(|r| r.int("mode") != 1)
}

pub(super) fn local(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE_GRAPH>(e, t)?;
    let region = window(e, t)?;
    let frame = operator_bool(k, "frame_selected", true)?;
    let entering = e.value(space)?.int("local_view_bit") == 0;
    let curves = editor_curve_channels(e, t, space, SPACE_GRAPH, false, false)?;
    if !e.editor_graph_local_view(space, region, &curves, frame)? { return Ok(CANCELLED); }
    if frame && entering { view::<SPACE_GRAPH, false>(e, &Map::new(), t, reports)?; }
    Ok(FINISHED)
}
