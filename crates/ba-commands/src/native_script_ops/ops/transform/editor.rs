use super::*;
use crate::native_script_ops::ops::{anim_channels, animation_editor as anim, node_edit, uv_edit};
use ba_core::dom::transform::KeyTransform;
use crate::native_script_ops::ops::sequencer_media::resolve_transformed;
use glam::DVec2;

mod tracking;
mod uv_islands;
mod uv_slide;
pub(super) use uv_slide::{UvSlidePlan, slide_uv};

pub(super) fn transform(e: &mut NativeEngine, t: &Targets, kind: i64, space: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    match kind {
        2 | 12 => keys(e, t, kind, space, options, mode),
        6 if e.value(space)?.int("mode") == 2 => mask(e, t, space, options, mode),
        6 if e.value(space)?.int("mode") != 3 || !edit_poll(e, t, "EDIT") => CANCELLED,
        6 => uv(e, t, space, options, mode),
        8 => strips(e, t, space, options, mode),
        13 => nla(e, t, space, options, mode),
        16 => nodes(e, t, options, mode),
        20 if e.value(space)?.int("mode") == 3 => mask(e, t, space, options, mode),
        20 => tracking::run(e, t, space, options, mode),
        _ => {
            let Some(object) = t.active(e) else { return CANCELLED; };
            if e.value(object)?.int("mode") == 0 { objects(e, t, options, mode) } else { CANCELLED }
        }
    }
}

#[derive(Clone, Copy)]
struct Sample { point: DVec3, selected: bool, center: bool }

impl Sample {
    fn selected(point: DVec3) -> Self { Self { point, selected: true, center: true } }
}

struct Projection<'a> {
    transform: Transform,
    individual: bool,
    sources: Vec<DVec3>,
    proportional: Option<(f64, &'a str)>,
}

impl<'a> Projection<'a> {
    fn new(samples: impl Iterator<Item = Sample> + Clone, options: &Options<'a>, mode: Mode, around: i64, cursor: DVec3) -> Option<Self> {
        let mut centers = Centers::default();
        let mut sources = Vec::new();
        for s in samples.clone().filter(|s| s.selected) {
            if s.center { centers.add(s.point); }
            if options.proportional.is_some() { sources.push(s.point); }
        }
        let pivot = options.center.or_else(|| match around {
            0 => centers.bounds.center(),
            1 => (centers.count != 0).then_some(cursor),
            _ => (centers.count != 0).then(|| centers.sum / centers.count as f64),
        })?;
        if centers.count == 0 { return None; }
        let mode = if let Mode::ToSphere { factor, .. } = mode {
            let (sum, weight) = samples.fold((0., 0.), |(sum, weight), s| {
                let w = influence(s.point, s.selected, &sources, options.proportional);
                (sum + s.point.distance(pivot) * w, weight + w)
            });
            Mode::ToSphere { radius: sum / weight, factor }
        } else { mode };
        Some(Self {
            transform: Transform { mode, pivot, basis: DMat3::IDENTITY },
            individual: options.center.is_none() && around == 2,
            sources,
            proportional: options.proportional,
        })
    }

    fn point(&self, p: DVec3, selected: bool, center: DVec3) -> DVec3 {
        self.point_weighted(p, center, influence(center, selected, &self.sources, self.proportional))
    }

    fn point_weighted(&self, p: DVec3, center: DVec3, w: f64) -> DVec3 {
        let mut transform = self.transform;
        if self.individual { transform.pivot = center; }
        transform.map_point(p, w)
    }
}

fn xy([x, y]: [f64; 2]) -> DVec3 { DVec3::new(x, y, 0.) }

/// To Sphere with the mean distance of `points` from `pivot` as its radius.
fn sphere(factor: f64, pivot: DVec3, points: impl Iterator<Item = DVec3>) -> Mode {
    let (sum, count) = points.fold((0., 0usize), |(sum, count), p| (sum + p.distance(pivot), count + 1));
    Mode::ToSphere { radius: sum / count.max(1) as f64, factor }
}

fn editor_mode(mode: Mode, trackball: bool) -> Mode {
    match mode {
        // 2D editors turn about +Z; a reversed axis reverses the angle. Trackball keeps its
        // in-plane axis, which foreshortens instead of turning.
        Mode::Affine(Change::Rotate(axis, angle)) if !trackball => Mode::Affine(Change::Rotate(DVec3::Z, angle * axis.element_sum().signum())),
        mode => mode,
    }
}

type NodeRow = (Handle, Option<Handle>, bool, DVec3, bool, bool);

fn node_rows(e: &NativeEngine, t: &Targets) -> Rna<Vec<NodeRow>> {
    let tree = if let Some(tree) = t.node_tree { Some(tree) }
    else if let Some(space) = node_edit::space(e, t) {
        if let Some(path) = e.ptr(space, "treepath.last")? { e.ptr(path, "nodetree")? }
        else { e.ptr(space, "edittree")? }
    } else { None };
    let Some(tree) = tree else { return Ok(Vec::new()); };
    let nodes = e.collection_items(tree, "nodes")?;
    nodes.into_iter().map(|id| {
        let raw = e.value(id)?;
        let p = xy(numbers::<2>(&e.get_json(id, "location")?, "node location")?);
        let frame = raw.string("idname") == "NodeFrame";
        let shrink = frame && raw.follow("storage").is_some_and(|s| s.int("flag") & 1 != 0);
        Ok((id, e.ptr(id, "parent")?, raw.int("flag") & 1 != 0, p, frame, shrink))
    }).collect()
}

fn node_indices(rows: &[NodeRow]) -> std::collections::HashMap<Handle, usize> {
    rows.iter().enumerate().map(|(i, row)| (row.0, i)).collect()
}

fn node_transform_selection(rows: &[NodeRow], indices: &std::collections::HashMap<Handle, usize>) -> Vec<bool> {
    let mut has_children = HashSet::new();
    for row in rows { if let Some(parent) = row.1 { has_children.insert(parent); } }
    let mut transformed = vec![false; rows.len()];
    for (i, row) in rows.iter().enumerate() {
        let mut parent = row.1;
        let mut selected = row.2;
        let mut tied = false;
        for _ in 0..rows.len() {
            let Some(i) = parent.and_then(|h| indices.get(&h).copied()) else { break; };
            selected |= rows[i].2;
            tied |= rows[i].2 && !rows[i].5;
            parent = rows[i].1;
        }
        transformed[i] = selected && !tied && !(row.5 && has_children.contains(&row.0));
    }
    transformed
}

fn nodes(e: &mut NativeEngine, t: &Targets, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let rows = node_rows(e, t)?;
    let indices = node_indices(&rows);
    let transformed = node_transform_selection(&rows, &indices);
    let samples = rows.iter().zip(&transformed).filter(|(_, on)| **on).map(|(row, _)| Sample::selected(row.3));
    let Some(tx) = Projection::new(samples, options, editor_mode(mode, options.trackball), 0, DVec3::ZERO) else { return CANCELLED; };
    let delta: Vec<_> = rows.iter().zip(&transformed).map(|(row, on)| if *on { tx.point(row.3, true, row.3) - row.3 } else { DVec3::ZERO }).collect();
    e.transaction(|e| {
        for (i, row) in rows.iter().enumerate() {
            let mut offset = delta[i];
            let mut parent = row.1;
            for _ in 0..rows.len() {
                let Some(i) = parent.and_then(|h| indices.get(&h).copied()) else { break; };
                if rows[i].4 { offset += delta[i]; }
                parent = rows[i].1;
            }
            if offset != DVec3::ZERO {
                let next = row.3 + offset;
                e.set_json(row.0, "location", json!([next.x, next.y]))?;
            }
        }
        FINISHED
    })
}

fn uv_aspect(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<DVec2> {
    Ok(if let Some(image) = e.ptr(space, "image")? {
        let raw = e.value(image)?;
        let source = raw.int("source");
        let tile = raw.follow("tiles.first");
        let slot = match source { 2 | 3 => raw.int("lastframe").max(1), 6 => tile.map_or(1001, |t| t.int("tile_number")), _ => 0 };
        let pixels = e.apidata_cached_pixels(image, slot, None);
        let dims = if let Some(pixels) = pixels {
            [f64::from(pixels.width), f64::from(pixels.height)]
        } else if source == 4 || source == 6 && tile.is_some_and(|t| t.int("gen_flag") & 2 != 0) {
            ["gen_x", "gen_y"].map(|f| tile.map_or_else(|| raw.int(f), |t| t.int(f)) as f64)
        } else if raw.int("type") == 4 {
            let scene = e.value(t.scene(e)?)?;
            ["r.xsch", "r.ysch"].map(|f| scene.int(f) as f64)
        } else { [1.; 2] };
        let pixel_aspect = DVec2::new(raw.float("aspx").into(), raw.float("aspy").into());
        let pixel_aspect = if pixel_aspect.min_element() > 0. { pixel_aspect } else { DVec2::ONE };
        let a = DVec2::from_array(dims) * pixel_aspect;
        if a.min_element() > 0. { a / a.min_element() } else { DVec2::ONE }
    } else { DVec2::ONE })
}

fn uv_connected(mesh: &uv_edit::Uv, rows: &[(usize, bool)], aspect: DVec2) -> Vec<f64> {
    let (offsets, vertices) = mesh.transform_topology();
    let mut groups = std::collections::HashMap::<_, Vec<usize>>::new();
    let mut keys = vec![None; vertices.len()];
    let mut queue = Vec::new();
    let mut next = Vec::new();
    let mut distances = vec![f32::MAX; vertices.len()];
    let mut faces = vec![0; vertices.len()];
    for (f, pair) in offsets.windows(2).enumerate() {
        faces[pair[0] as usize..pair[1] as usize].fill(f);
    }
    let bits = |x: f64| if x == 0. { 0 } else { x.to_bits() };
    for &(corner, selected) in rows {
        let p = mesh.coords[corner];
        let key = (vertices[corner], bits(p.x), bits(p.y), selected);
        groups.entry(key).or_default().push(corner);
        keys[corner] = Some(key);
        if selected {
            queue.push(corner);
            distances[corner] = 0.;
        }
    }
    let mut queued = vec![false; vertices.len()];
    let mut previous = distances.clone();
    let aspect = aspect.as_vec2();
    while !queue.is_empty() {
        while let Some(corner) = queue.pop() {
            let f = faces[corner];
            let point = mesh.coords[corner].as_vec2() * aspect;
            for other in offsets[f] as usize..offsets[f + 1] as usize {
                if corner == other { continue; }
                let target = mesh.coords[other].as_vec2() * aspect;
                let distance = previous[corner] + point.distance(target);
                if distance >= distances[other] { continue; }
                distances[other] = distance;
                for &partner in &groups[&keys[other].unwrap()] {
                    if partner == other { continue; }
                    distances[partner] = distance;
                    if !queued[partner] { next.push(partner); queued[partner] = true; }
                }
            }
        }
        for &corner in &next {
            previous[corner] = distances[corner];
            queued[corner] = false;
        }
        std::mem::swap(&mut queue, &mut next);
    }
    distances.into_iter().map(f64::from).collect()
}

fn uv(e: &mut NativeEngine, t: &Targets, space: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let settings = uv_edit::Settings::read(e)?;
    let meshes = uv_edit::load(e, t, settings)?;
    let value = e.value(space)?;
    let around = value.int("around");
    let live_unwrap = value.int("flag") & (1 << 11) != 0;
    let aspect = uv_aspect(e, t, space)?;
    let cursor = (DVec2::from_array(value.floats::<2>("cursor").map(f64::from)) * aspect).extend(0.);
    let connected = options.proportional.filter(|_| options.connected);
    let rows: Vec<_> = meshes.iter().map(|m| m.transform_loops(settings, options.proportional.is_some()).collect::<Vec<_>>()).collect();
    let samples = meshes.iter().zip(&rows).flat_map(|(m, ids)| ids.iter().map(move |&(id, selected)| {
        Sample { point: (m.coords[id] * aspect).extend(0.), selected, center: true }
    }));
    let projection_options = Options { proportional: options.proportional.filter(|_| connected.is_none()), ..*options };
    let Some(mut tx) = Projection::new(samples.clone(), &projection_options, editor_mode(mode, options.trackball), around, cursor) else { return CANCELLED; };
    let distances: Vec<_> = if connected.is_some() {
        meshes.iter().zip(&rows).map(|(mesh, ids)| uv_connected(mesh, ids, aspect)).collect()
    } else { Vec::new() };
    let weight = |mesh: usize, i: usize, selected: bool| {
        connected.map(|(radius, falloff)| {
            if selected { 1. } else { proportional_weight(distances[mesh][i].powi(2), radius, falloff) }
        })
    };
    if let Mode::ToSphere { factor, .. } = mode && connected.is_some() {
        let (mut sum, mut count) = (0., 0.);
        for (m, mesh) in meshes.iter().enumerate() {
            for &(i, selected) in &rows[m] {
                let point = (mesh.coords[i] * aspect).extend(0.);
                let w = weight(m, i, selected).unwrap();
                sum += point.distance(tx.transform.pivot) * w;
                count += w;
            }
        }
        tx.transform.mode = Mode::ToSphere { radius: sum / count, factor };
    }
    e.transaction(|e| {
        let mut changed = Vec::new();
        for (m, (mesh, ids)) in meshes.iter().zip(rows).enumerate() {
            let island = if tx.individual { uv_islands::centers(e, mesh, settings, aspect)? } else { Vec::new() };
            for (i, selected) in ids {
                let original = (mesh.coords[i] * aspect).extend(0.);
                let center = island.get(i).copied().flatten().unwrap_or(original);
                let w = weight(m, i, selected).unwrap_or_else(|| influence(original, selected, &tx.sources, tx.proportional));
                let p = (tx.point_weighted(original, center, w).truncate() / aspect).as_vec2();
                if p != mesh.coords[i].as_vec2() { changed.push((i, p.to_array())); }
            }
            if !changed.is_empty() {
                if live_unwrap { mesh.live_transform(e, t, settings, &mut changed)?; }
                let (handle, layer) = mesh.transform_uv_target();
                e.mesh_patch_uvs(handle, layer, &changed)?;
                changed.clear();
            }
        }
        FINISHED
    })
}

struct Curve {
    handle: Handle,
    time: ba_core::dom::NlaEditTime,
    scale: f32,
    offset: f32,
    keys: Vec<Key>,
}

struct Key {
    positions: [DVec3; 3],
    eligible: bool,
    selected: [bool; 3],
    handle_types: [u8; 2],
    integer: bool,
}

fn graph_tweak_handle(t: &Targets) -> Option<usize> {
    match t.member_value("event")?.get("graph_tweak_handle")?.as_str()? {
        "LEFT" => Some(0),
        "RIGHT" => Some(2),
        _ => None,
    }
}

fn graph_key_selection(key: ba_blend::Value<'_>, handles: bool, tweak: Option<usize>) -> [bool; 3] {
    let center = key.int("f2") & 1 != 0;
    if handles && let Some(side) = tweak {
        let mut selection = [false; 3];
        selection[side] = key.int(if side == 0 { "f1" } else { "f3" }) & 1 != 0;
        return selection;
    }
    [
        center || handles && key.int("f1") & 1 != 0,
        center,
        center || handles && key.int("f3") & 1 != 0,
    ]
}

fn graph_view_scale(e: &NativeEngine, t: &Targets) -> DVec3 {
    let region = t.region.and_then(|r| e.value(r).ok()).or_else(|| {
        e.value(t.area?).ok()?.list("regionbase").find(|r| r.int("regiontype") == 0)
    });
    region.map_or(DVec3::ONE, |r| {
        let axis = |imin, imax, fmin, fmax| {
            let delta = f64::from(r.float(fmax) - r.float(fmin));
            let pixels = (r.int(imax) - r.int(imin)) as f64;
            if delta > 0. && pixels > 0. { pixels / delta } else { 1. }
        };
        DVec3::new(
            axis("v2d.mask.xmin", "v2d.mask.xmax", "v2d.cur.xmin", "v2d.cur.xmax"),
            axis("v2d.mask.ymin", "v2d.mask.ymax", "v2d.cur.ymin", "v2d.cur.ymax"),
            1.,
        )
    })
}

pub(super) fn interactive_transform_space(e: &NativeEngine, t: &Targets, kind: i64, space: Handle, options: &Options<'_>, op: Kind) -> Rna<Option<(DVec3, DVec3)>> {
    let mut centers = Centers::default();
    let raw = e.value(space)?;
    let scene = t.scene(e)?;
    let mut cursor = DVec3::ZERO;
    let mut around = 0;
    let mut scale = DVec3::ONE;
    match kind {
        2 | 12 => {
            if kind == 12 && matches!(op, Kind::Rotate | Kind::Trackball) { return Ok(None); }
            let times = anim::curve_times(e, t, space)?;
            let shown = kind == 2 && raw.int("flag") & 4 == 0;
            let tweak = graph_tweak_handle(t);
            for curve in anim::editor_curves(e, t, space, kind, true)? {
                let v = e.value(curve)?;
                let (y_scale, y_offset) = if kind == 2 { anim_channels::graph_value_coordinates(e, space, curve, scene)? } else { (0., 0.) };
                for k in v.array("bezt").take(v.int("totvert").max(0) as usize) {
                    let selected = if kind == 2 {
                        graph_key_selection(k, shown, tweak).contains(&true)
                    } else { (k.int("f1") | k.int("f2") | k.int("f3")) & 1 != 0 };
                    if selected {
                        let [_,_,_,x,y,_,_,_,_] = k.floats::<9>("vec");
                        centers.add(DVec3::new(f64::from(times.get(curve).scene(x)), f64::from((y + y_offset) * y_scale), 0.));
                    }
                }
            }
            if kind == 12 {
                anim::action_non_curve_frames(e, t, space, false, true, |f| centers.add(DVec3::X * f64::from(f)))?;
            } else {
                around = raw.int("around");
                cursor = DVec3::new(if raw.int("mode") == 1 { raw.float("cursorTime").into() } else { e.value(scene)?.int("r.cfra") as f64 },
                    raw.float("cursorVal").into(), 0.);
                if matches!(op, Kind::Rotate | Kind::Resize) { scale = graph_view_scale(e, t); }
            }
        }
        6 if raw.int("mode") != 2 => {
            if !edit_poll(e, t, "EDIT") { return Ok(None); }
            let settings = uv_edit::Settings::read(e)?;
            for mesh in uv_edit::load(e, t, settings)? {
                for i in mesh.selected_loops(settings) { centers.add(mesh.coords[i].extend(0.)); }
            }
            around = raw.int("around");
            cursor = xy(raw.floats::<2>("cursor").map(f64::from));
            scale = uv_aspect(e, t, space)?.extend(1.);
        }
        6 | 20 if kind == 6 || raw.int("mode") == 3 => {
            let Some(mask) = t.member("edit_mask").or(e.ptr(space, "mask_info.mask")?) else { return Ok(None); };
            let frame = e.value(scene)?.int("r.cfra") as f32;
            for (_, rows) in mask_splines(e, mask, frame)? {
                for row in rows.iter().filter(|r| r.selected.contains(&true)) { centers.add(row.world[1]); }
            }
            around = raw.int("around");
            cursor = xy(raw.floats::<2>("cursor").map(f64::from));
            scale = mask_aspect(raw).extend(1.);
        }
        8 => {
            let Some(ed) = e.ptr(scene, "sequence_editor")? else { return Ok(None); };
            if t.region.is_some_and(|h| e.value(h).is_ok_and(|v| v.int("regiontype") == 7)) {
                if raw.int("mainb") != 1 || raw.int("view") == 3 { return Ok(None); }
                let scene = e.value(scene)?;
                around = scene.follow("toolsettings").and_then(|s| s.follow("sequencer_tool_settings")).map_or(3, |s| s.int("pivot_point"));
                cursor = xy(raw.floats::<2>("cursor").map(f64::from)) * DVec3::new(scene.int("r.xsch") as f64, scene.int("r.ysch") as f64, 1.);
                let active = e.ptr(ed, "active_strip")?;
                for (id, p) in super::super::sequencer_media::selected_preview_origins(e, t, None)? {
                    let p = xy(p);
                    centers.add(p);
                    if Some(id) == active && around == 4 { cursor = p; }
                }
                if around == 4 { around = 1; }
            } else {
                for (_, _, p) in strip_selection(e, scene, ed)? { centers.add(p); }
            }
        }
        13 => {
            for (_, track) in anim::nla_edit_tracks(e, t)? {
                for strip in e.collection_items(track, "strips")? {
                    let v = e.value(strip)?;
                    if v.int("flag") & 2 != 0 {
                        for field in ["start", "end"] { centers.add(DVec3::X * f64::from(v.float(field))); }
                    }
                }
            }
        }
        20 => {
            scale = tracking::interactive_samples(e, t, space, &mut centers)?;
            around = raw.int("around");
            cursor = xy(raw.floats::<2>("cursor").map(f64::from));
        }
        16 => {
            let rows = node_rows(e, t)?;
            let indices = node_indices(&rows);
            for (r, selected) in rows.iter().zip(node_transform_selection(&rows, &indices)) {
                if selected { centers.add(r.3); }
            }
        }
        _ => return Err(ShimError::unsupported("interactive transform for this editor")),
    }
    let Some(bounds) = centers.bounds.center() else { return Ok(None); };
    let pivot = options.center.unwrap_or_else(|| match around {
        0 => bounds,
        1 => cursor,
        _ => centers.sum / centers.count as f64,
    });
    Ok(Some((pivot, scale)))
}

/// The scene-time range of the selected keys, or the playback range when they share one frame.
pub(super) fn selected_time_range(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<(f64, f64)> {
    let times = anim::curve_times(e, t, space)?;
    let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
    for curve in anim::editor_curves(e, t, space, 12, true)? {
        let v = e.value(curve)?;
        for k in v.array("bezt").take(v.int("totvert").max(0) as usize) {
            if (k.int("f1") | k.int("f2") | k.int("f3")) & 1 == 0 { continue; }
            let x = f64::from(times.get(curve).scene(k.floats::<9>("vec")[3]));
            low = low.min(x);
            high = high.max(x);
        }
    }
    anim::action_non_curve_frames(e, t, space, false, true, |f| {
        low = low.min(f64::from(f));
        high = high.max(f64::from(f));
    })?;
    if low >= high {
        let range = anim::playback_range(e, t.scene(e)?)?;
        (low, high) = (f64::from(range.0), f64::from(range.1));
    }
    Ok((low, high))
}

pub(super) fn time_slide(e: &mut NativeEngine, t: &Targets, space: Handle, options: &Options<'_>) -> Rna<&'static str> {
    let view=t.region.and_then(|r|anim::view_axis(e.value(r).ok()?,true).ok());
    let event=t.member_value("event");
    // A gesture preview passes view-space frames; callers pass region pixels.
    let to_frame=|name: &str, fallback| {
        let view_name = name.replace("region", "view");
        if let Some(frame) = event.and_then(|event|event.get(&view_name)).and_then(Value::as_f64) { return frame; }
        let x=event.and_then(|event|event.get(name)).and_then(Value::as_f64).unwrap_or(fallback);
        view.as_ref().map_or(x,|axis|f64::from(axis.view(x as f32)))
    };
    let start=to_frame("mouse_region_x",0.);
    let end=to_frame("end_mouse_region_x",event.and_then(|v|v["mouse_region_x"].as_f64()).unwrap_or(0.));
    keys_inner(e, t, 12, space, options, Mode::Affine(Change::Move(DVec3::ZERO)), Some((start, end)))
}

fn keys(e: &mut NativeEngine, t: &Targets, kind: i64, space: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    keys_inner(e, t, kind, space, options, mode, None)
}

fn keys_inner(e: &mut NativeEngine, t: &Targets, kind: i64, space: Handle, options: &Options<'_>, mode: Mode, slide: Option<(f64, f64)>) -> Rna<&'static str> {
    let graph = kind == 2;
    if !graph && matches!(mode, Mode::Affine(Change::Rotate(..))) { return CANCELLED; }
    let v = e.value(space)?;
    let flags = v.int("flag");
    let handles = graph && flags & 4 == 0;
    let tweak = graph_tweak_handle(t).filter(|_| handles);
    let around = if graph { v.int("around") } else { 0 };
    let scene = t.scene(e)?;
    let cursor = DVec3::new(if v.int("mode") == 1 { v.float("cursorTime") } else { e.value(scene)?.int("r.cfra") as f32 }.into(), v.float("cursorVal").into(), 0.);
    // Trackball turns in unscaled frame/value space.
    let view_scale = if graph && !options.trackball && matches!(mode, Mode::Affine(Change::Rotate(..) | Change::Scale(..))) {
        graph_view_scale(e, t)
    } else { DVec3::ONE };
    let times = anim::curve_times(e, t, space)?;
    let eligible = |frame| options.time_side.is_none_or(|(cfra, right)| if right { frame >= cfra } else { frame <= cfra });
    let mut curves = Vec::new();
    let mut untouched = Vec::new();
    for handle in anim::editor_curves(e, t, space, kind, true)? {
        let v = e.value(handle)?;
        let integer = v.int("flag") & (1 << 11) != 0;
        let (scale, offset) = if graph { anim_channels::graph_value_coordinates(e, space, handle, scene)? } else { (1., 0.) };
        let time = times.get(handle);
        let points: Vec<_> = v.array("bezt").take(v.int("totvert").max(0) as usize).map(|b| {
            let raw = b.floats::<9>("vec");
            let selected = if graph {
                let selected = graph_key_selection(b, handles, tweak);
                if tweak.is_none() && options.proportional.is_some() {
                    [selected.contains(&true); 3]
                } else {
                    selected
                }
            } else { [(b.int("f1") | b.int("f2") | b.int("f3")) & 1 != 0; 3] };
            let positions = [0, 3, 6].map(|i| {
                DVec3::new(time.scene(raw[i]).into(), if graph { f64::from((raw[i + 1] + offset) * scale) } else { f64::from(raw[i + 1]) }, 0.)
            });
            let handle_types = [b.int("h1") as u8, b.int("h2") as u8];
            let eligible = eligible(positions[1].x);
            Key { positions, eligible, selected: if eligible { selected } else { [false; 3] }, handle_types, integer }
        }).collect();
        if points.iter().any(|key| key.selected.contains(&true)) {
            curves.push(Curve { handle, time, scale, offset, keys: points });
        } else if graph {
            untouched.push((handle, points.len()));
        }
    }
    let mut discrete = Vec::new();
    let mut discrete_frames = Vec::new();
    if !graph {
        for layer in anim_channels::discrete::layers(e, t, space, true)? {
            let raw = e.value(layer)?;
            // Modern Grease Pencil duplicates are only moved by the duplicate operator's buffer.
            if options.duplicated_keys && raw.ty() == "GreasePencilLayer" { continue; }
            anim_channels::discrete::for_frames(raw, |f, selected, _| {
                if selected && eligible(f64::from(f)) { discrete_frames.push(f); }
            });
            discrete.push(layer);
        }
    }
    let samples = curves.iter().flat_map(|curve| curve.keys.iter().map(|key| {
        let point = key.positions[1];
        Sample { point: if graph { point * view_scale } else { DVec3::X * point.x }, center: true, selected: key.selected.contains(&true) }
    })).chain(discrete_frames.iter().map(|&f| Sample::selected(DVec3::X * f64::from(f))));
    let slide = if let Some((initial, target)) = slide {
        let (mut low, mut high) = samples.clone().filter(|p| p.selected || options.proportional.is_some())
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p.point.x), hi.max(p.point.x)));
        if low == high {
            let range = anim::playback_range(e, scene)?;
            (low, high) = (f64::from(range.0), f64::from(range.1));
        }
        Some((initial, target, low, high))
    } else { None };
    let scaled_options = Options { center: options.center.map(|p| p * view_scale), ..*options };
    let Some(mut tx) = Projection::new(samples, &scaled_options, editor_mode(mode, options.trackball), around, cursor * view_scale) else { return CANCELLED; };
    // Every selected knot and handle counts in the sphere's radius.
    if graph && let Mode::ToSphere { factor, .. } = tx.transform.mode {
        let points = curves.iter().flat_map(|curve| &curve.keys)
            .flat_map(|key| (0..3).filter(move |&i| key.selected[i]).map(move |i| key.positions[i] * view_scale));
        tx.transform.mode = sphere(factor, tx.transform.pivot, points);
    }
    let map_time = |point: DVec3, selected: bool| {
        let Some((initial, target, low, high)) = slide else { return tx.point(point, selected, point); };
        if initial <= low || initial >= high || initial == target || !selected && options.proportional.is_none() { return point; }
        let target = target.clamp(low, high);
        let x = if point.x < initial { low + (point.x - low) * (target - low) / (initial - low) }
            else { high + (point.x - high) * (high - target) / (high - initial) };
        DVec3::new(x, point.y, point.z)
    };
    let frames = snapping::FrameSnap::read(e, scene, kind, graph && e.value(space)?.int("mode") == 1,
        options.snap, options.snap_elements)?;
    e.transaction(|e| {
        if let Some((_, target, _, _)) = slide { e.transform_time_slide_frame(space, target as f32)?; }
        for curve in curves {
            let mut selected_times = if graph && options.proportional.is_some() {
                curve.keys.iter().filter(|k| k.selected.contains(&true)).map(|k| k.positions[1].x).collect::<Vec<_>>()
            } else { Vec::new() };
            if !selected_times.windows(2).all(|w| w[0] <= w[1]) { selected_times.sort_by(f64::total_cmp); }
            let updates = curve.keys.into_iter().map(|key| {
                if !key.eligible { return None; }
                let base = key.positions[1];
                let original = if graph { base } else { DVec3::X * base.x };
                let mut center = map_time(original, key.selected[1]);
                // Only transformed keys snap; the dope sheet moves the handles by the same amount.
                if !graph && key.selected[1] && let Some(frames) = &frames {
                    center.x = frames.apply(original.x, center.x);
                }
                let mut handle_types = key.handle_types;
                if graph && handles {
                    // Moving part of a triple releases automatic handles, and a vector handle
                    // that moves apart from its key becomes free.
                    if key.selected.contains(&true) && key.selected.contains(&false) {
                        for (side, kind) in handle_types.iter_mut().enumerate() {
                            if matches!(*kind, 1 | 4) { *kind = 3; }
                            if *kind == 2 && key.selected[2 * side] != key.selected[1] { *kind = 0; }
                        }
                    }
                    if options.graph_align_auto && options.proportional.is_none() && key.selected[0] && key.selected[2]
                        && handle_types.iter().all(|&kind| matches!(kind, 1 | 4))
                    {
                        handle_types = [3; 2];
                    }
                }
                let weight = if let Some((radius, falloff)) = options.proportional.filter(|_| graph) {
                    let index = selected_times.partition_point(|&t| t < base.x);
                    let left = if index > 0 { base.x - selected_times[index - 1] } else { f64::INFINITY };
                    let right = selected_times.get(index).map_or(f64::INFINITY, |&t| t - base.x);
                    let d = left.min(right);
                    proportional_weight(d * d, radius, falloff)
                } else { 0. };
                let mut changed = handle_types != key.handle_types;
                let mut result = [[0.; 2]; 3];
                let mut xs = [0.; 3];
                for i in 0..3 {
                    let p = key.positions[i];
                    let next = if !graph {
                        p + DVec3::X * (center.x - original.x)
                    } else {
                        let w = if key.selected[i] { 1. } else if tweak.is_none_or(|side| side == i) { weight } else { 0. };
                        let mut transform = tx.transform;
                        if tx.individual { transform.pivot = base * view_scale; }
                        // Push/pull reads each element's center, which for a handle is its key.
                        if matches!(transform.mode, Mode::PushPull { .. }) {
                            p + (transform.map_point(base * view_scale, w) / view_scale - base)
                        } else {
                            transform.map_point(p * view_scale, w) / view_scale
                        }
                    };
                    changed |= next.truncate() != p.truncate();
                    let value = next.y as f32 / curve.scale - curve.offset;
                    result[i] = [curve.time.action(next.x as f32), if graph && key.integer && i == 1 { (value + 0.5).floor() } else { value }];
                    xs[i] = next.x;
                }
                // Graph keys snap after the transform; their handles keep their offsets.
                if graph && (key.selected[1] || weight != 0.) && let Some(frames) = &frames {
                    let offset = frames.apply(base.x, xs[1]) - xs[1];
                    if offset != 0. {
                        for i in 0..3 { result[i][0] = curve.time.action((xs[i] + offset) as f32); }
                        changed = true;
                    }
                }
                changed.then_some(KeyTransform { coordinates: result, handle_types })
            }).collect::<Vec<_>>();
            e.write_key_transform(curve.handle, &updates, if graph { flags & 2 == 0 } else { flags & 16 == 0 })?;
        }
        // The graph editor refreshes the handles of every visible curve.
        for (curve, keys) in untouched {
            e.write_key_transform(curve, &vec![None; keys], false)?;
        }
        for layer in discrete {
            let legacy = matches!(e.value(layer)?.ty(), "MaskLayer" | "bGPDlayer");
            e.editor_discrete_retime(layer, |frame| {
                if !eligible(f64::from(frame)) { return frame; }
                let p = DVec3::X * f64::from(frame);
                let moved = map_time(p, true).x;
                let f = frames.as_ref().map_or(moved, |frames| frames.apply(p.x, moved));
                if legacy { f as i32 } else { (f + 0.5).floor() as i32 }
            })?;
        }
        if !graph && slide.is_none() && flags & (1 << 11) != 0 && e.value(scene)?.follow("toolsettings").is_none_or(|s| s.int("lock_markers") == 0) {
            let markers = if flags & (1 << 6) != 0 {
                let action = e.ptr(space, "action")?.or_else(|| {
                    let ad = e.ptr(t.active(e)?, "adt").ok().flatten()?;
                    e.action_binding_get(ad, false).ok().flatten()
                });
                action.map(|h| e.collection_items(h, "pose_markers")).transpose()?.unwrap_or_default()
            } else { e.collection_items(scene, "timeline_markers")? };
            let cfra = e.value(scene)?.int("r.cfra") as f64;
            for marker in markers {
                let v = e.value(marker)?;
                let old = v.int("frame");
                if v.int("flag") & 1 == 0 || !eligible(old as f64)
                    || options.time_side.is_some_and(|(_, right)| !right && old as f64 == cfra) { continue; }
                let frame = match mode {
                    Mode::Affine(Change::Move(delta)) => old + (delta.x + 0.5).floor() as i64,
                    Mode::Affine(Change::Scale(scale, _)) => (cfra + ((old as f64 - cfra) * scale.x + 0.5).floor()) as i64,
                    _ => continue,
                };
                if frame != old { e.set_json(marker, "frame", json!(frame))?; }
            }
        }
        FINISHED
    })
}

fn preview(e: &mut NativeEngine, t: &Targets, space: Handle, scene: Handle, editor: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let view = e.value(space)?;
    if view.int("mainb") != 1 || view.int("view") == 3 { return CANCELLED; }
    let raw = e.value(scene)?;
    let pivot = raw.follow("toolsettings").and_then(|s| s.follow("sequencer_tool_settings")).map_or(3, |s| s.int("pivot_point"));
    let cursor = DVec2::from_array(view.floats::<2>("cursor").map(f64::from))
        * DVec2::new(raw.int("r.xsch") as f64, raw.int("r.ysch") as f64);
    let aspect = DVec2::new(f64::from(raw.float("r.yasp")) / f64::from(raw.float("r.xasp")).max(1e-12), 1.);
    let active = e.ptr(editor, "active_strip")?;
    let active_rotation = active.and_then(|s| e.value(s).ok()?.follow("data")?.follow("transform")).map(|tr| f64::from(tr.float("rotation")));
    let rows = super::super::sequencer_media::selected_preview_shapes(e, t, None)?;
    let mut local = None;
    if options.orientation == "LOCAL" {
        let rotation = active_rotation.unwrap_or(0.);
        let (sin, cos) = rotation.sin_cos();
        local = Some(DMat3::from_cols(DVec3::new(cos, sin, 0.), DVec3::new(-sin, cos, 0.), DVec3::Z));
    }
    let samples = rows.iter().map(|(_, shape)| Sample::selected(xy(shape.origin)));
    let preview_options = Options {
        proportional: None,
        center: options.center.or_else(|| {
            if pivot != 4 { return None; }
            rows.iter().find(|r| Some(r.0) == active).map(|(_, shape)| xy(shape.origin))
        }),
        ..*options
    };
    let Some(mut tx) = Projection::new(samples, &preview_options, editor_mode(mode, options.trackball), pivot, cursor.extend(0.)) else { return CANCELLED; };
    tx.transform.basis = options.explicit_frame.or(local).unwrap_or(DMat3::IDENTITY);
    e.transaction(|e| {
        for (strip, shape) in rows {
            let Some(handle) = e.ptr(strip, "transform")? else { continue; };
            let current = e.value(handle)?;
            let angle = f64::from(current.float("rotation"));
            let offset = DVec2::new(f64::from(current.float("xofs")), f64::from(current.float("yofs")));
            let scale = DVec2::new(f64::from(current.float("scale_x")), f64::from(current.float("scale_y")));
            let flags = e.value(strip)?.int("flag");
            let flip = DVec2::new(if flags & (1 << 11) != 0 { -1. } else { 1. }, if flags & (1 << 12) != 0 { -1. } else { 1. });
            let p = xy(shape.origin);
            let center = tx.point(p, true, p);
            let (sin, cos) = angle.sin_cos();
            if options.translate_origin {
                let size = DVec2::from_array(shape.size);
                let delta = (center - p).truncate() * flip * aspect;
                if delta == DVec2::ZERO || size.min_element() == 0. || scale.x == 0. || scale.y == 0. { continue; }
                let origin_delta = DVec2::new(cos * delta.x + sin * delta.y, -sin * delta.x + cos * delta.y) / scale;
                let origin = DVec2::from_array(current.floats::<2>("origin").map(f64::from)) + origin_delta / size;
                let offset = offset + delta - origin_delta;
                e.set_json(handle, "origin", json!(origin.to_array()))?;
                e.set_json(handle, "offset_x", json!(offset.x))?;
                e.set_json(handle, "offset_y", json!(offset.y))?;
                continue;
            }
            let axis = [DVec3::new(cos,sin,0.), DVec3::new(-sin,cos,0.)];
            let lengths = axis.map(|v| (tx.point(p + v, true, p) - center).truncate().length());
            let mut offset = (offset + (center - p).truncate() * flip * aspect).round();
            let mut rotation = match mode {
                Mode::Affine(Change::Rotate(_, delta)) => angle + delta * flip.x * flip.y,
                _ => angle,
            };
            if let Mode::Affine(Change::Scale(s, true)) = mode {
                offset *= s.truncate();
                if local.is_some() && Some(strip) != active { rotation += 2. * active_rotation.unwrap_or(0.); }
                for (i, flag) in ["use_flip_x", "use_flip_y"].into_iter().enumerate() {
                    if s[i] == -1. { e.set_json(strip, flag, json!(flip[i] > 0.))?; }
                }
            }
            let scale = scale * DVec2::from_array(lengths);
            for (key, value) in [("offset_x",offset.x),("offset_y",offset.y),("scale_x",scale.x),("scale_y",scale.y),("rotation",rotation)] {
                e.set_json(handle, key, json!(value))?;
            }
        }
        FINISHED
    })
}

pub(super) fn seq_slide(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let op = crate::native_script_ops::ops::sequencer_media::OPS.iter().find(|op| op.id == "transform.seq_slide")
        .ok_or_else(|| ShimError::missing("sequencer slide operator"))?;
    if !t.area_space(e).is_some_and(|(kind, _)| kind == 8) { return CANCELLED; }
    (op.run)(e, k, t, &mut Vec::new())
}

fn strips(e: &mut NativeEngine, t: &Targets, space: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let Some(editor) = e.ptr(scene, "sequence_editor")? else { return CANCELLED; };
    if t.region.is_some_and(|h| e.value(h).is_ok_and(|v| v.int("regiontype") == 7)) {
        return preview(e, t, space, scene, editor, options, mode);
    }
    if let Mode::Affine(Change::Move(value)) = mode {
        if let Some((frame, right)) = options.time_side {
            let fps = ba_core::dom::vse::fps(e.value(scene)?);
            let mut moves = Vec::new();
            for strip in e.collection_items(editor, "strips")? {
                let raw = e.value(strip)?;
                if raw.int("flag") & (1 | (1 << 14)) != 1 { continue; }
                let [left, end] = ba_core::dom::vse::bounds(raw, fps).map(f64::from);
                let handle = if right {
                    if end <= frame { continue; }
                    if left > frame { 0 } else { 4 }
                } else {
                    if left >= frame { continue; }
                    if end < frame { 0 } else { 2 }
                };
                moves.push((strip, value.x.round() as i32, 0, handle));
            }
            if moves.is_empty() { return CANCELLED; }
            return e.transaction(|e| {
                e.vse_slide_batch(&moves)?;
                let moved: Vec<_> = moves.iter().map(|&(strip, ..)| strip).collect();
                resolve_transformed(e, t, &moved)?;
                if e.value(space)?.int("flag") & 2 != 0 {
                    for marker in e.collection_items(scene, "timeline_markers")? {
                        let raw = e.value(marker)?;
                        let old = raw.int("frame");
                        let on_side = if right { old as f64 >= frame } else { (old as f64) < frame };
                        if raw.int("flag") & 1 != 0 && on_side {
                            let next = old + (value.x + 0.5).floor() as i64;
                            if next != old { e.set_json(marker, "frame", json!(next))?; }
                        }
                    }
                }
                FINISHED
            });
        }
        let args = Kw::from_iter([("value".into(), json!([value.x, value.y]))]);
        return seq_slide(e, &args, t);
    }
    let selected = strip_selection(e, scene, editor)?;
    let Some(tx) = Projection::new(selected.iter().map(|&(_, _, p)| Sample::selected(p)), options, editor_mode(mode, options.trackball), 0, DVec3::ZERO) else { return CANCELLED; };
    let moved: Vec<_> = selected.iter().map(|s| s.0).collect();
    // Blender clamps one channel offset for all whole strips, so none leaves the channel range.
    let channels = selected.iter().filter(|s| s.1 == 0).map(|s| s.2.y);
    let (low, high) = channels.fold((f64::NEG_INFINITY, f64::INFINITY), |(low, high), y| (low.max(1. - y), high.min(128. - y)));
    let moves: Vec<_> = selected.into_iter().filter_map(|(strip, handles, p)| {
        let q = tx.point(p, true, p);
        let dx = (q.x.round() as i32).saturating_sub(p.x as i32);
        let dy = if low.is_finite() { (p.y + (q.y - p.y).clamp(low, high)).round() as i32 - p.y as i32 } else { 0 };
        (dx != 0 || handles == 0 && dy != 0).then_some((strip, dx, dy, handles))
    }).collect();
    e.transaction(|e| {
        e.vse_slide_batch(&moves)?;
        resolve_transformed(e, t, &moved)?;
        FINISHED
    })
}

/// Value modes reach the sequencer through each strip's start frame, its `td->val`.
pub(super) fn strip_frames(e: &mut NativeEngine, t: &Targets, map: impl Fn(f64) -> f64) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let Some(editor) = e.ptr(scene, "sequence_editor")? else { return CANCELLED; };
    let selected = strip_selection(e, scene, editor)?;
    if selected.is_empty() { return CANCELLED; }
    let moved: Vec<_> = selected.iter().map(|s| s.0).collect();
    let moves: Vec<_> = selected.into_iter().filter_map(|(strip, handles, p)| {
        let dx = (map(p.x).round() as i32).saturating_sub(p.x as i32);
        (dx != 0).then_some((strip, dx, 0, handles))
    }).collect();
    e.transaction(|e| {
        e.vse_slide_batch(&moves)?;
        resolve_transformed(e, t, &moved)?;
        FINISHED
    })
}

fn strip_selection(e: &NativeEngine, scene: Handle, editor: Handle) -> Rna<Vec<(Handle, i64, DVec3)>> {
    let fps = ba_core::dom::vse::fps(e.value(scene)?);
    let mut selected = Vec::new();
    for id in e.collection_items(editor, "strips")? {
        let s = e.value(id)?;
        let flag = s.int("flag");
        if flag & 1 == 0 || flag & (1 << 14) != 0 { continue; }
        let [left, right] = ba_core::dom::vse::bounds(s, fps);
        let channel = s.int("channel") as f64;
        if flag & 6 == 0 { selected.push((id, 0, DVec3::new(left.into(), channel, 0.))); }
        else {
            if flag & 2 != 0 { selected.push((id, 2, DVec3::new(left.into(), channel, 0.))); }
            if flag & 4 != 0 { selected.push((id, 4, DVec3::new(right.into(), channel, 0.))); }
        }
    }
    Ok(selected)
}

pub(super) fn mask_feather(e: &mut NativeEngine, t: &Targets, ratio: f64, options: &Options<'_>) -> Rna<&'static str> {
    let Some((kind, space)) = t.area_space(e) else { return CANCELLED; };
    if !matches!((kind, e.value(space)?.int("mode")), (6, 2) | (20, 3)) { return CANCELLED; }
    let Some(mask) = t.member("edit_mask").or(e.ptr(space, "mask_info.mask")?) else { return CANCELLED; };
    let mut splines = Vec::new();
    let mut sources = Vec::new();
    let mut any = false;
    let mut max = 0_f32;
    for layer in e.collection_items(mask, "layers")? {
        let raw = e.value(layer)?;
        if raw.int("restrictflag") & 5 != 0 || raw.int("flag") & 16 != 0 { continue; }
        for spline in e.collection_items(layer, "splines")? {
            let raw = e.value(spline)?;
            let mut rows = Vec::new();
            for (i, p) in raw.array("points").take(raw.int("tot_point").max(0) as usize).enumerate() {
                let selected = (p.int("bezt.f1") | p.int("bezt.f2") | p.int("bezt.f3")) & 1 != 0;
                let knot = p.int("bezt.f2") & 1 != 0;
                any |= selected;
                if !knot && options.proportional.is_none() { continue; }
                let xyz = p.floats::<9>("bezt.vec");
                let position = DVec3::new(xyz[3].into(), xyz[4].into(), 0.);
                let before = p.float("bezt.weight");
                max = max.max(before);
                if selected && options.proportional.is_some() { sources.push(position); }
                rows.push((i, position, selected, before));
            }
            if !rows.is_empty() { splines.push((spline, rows)); }
        }
    }
    if !any { return CANCELLED; }
    let feather = if ratio > 1. && max < 0.001 { (ratio - 1.) * 0.01 } else { 0. };
    e.transaction(|e| {
        for (spline, rows) in splines {
            let updates = rows.into_iter().filter_map(|(i, p, selected, before)| {
                let w = influence(p, selected, &sources, options.proportional);
                if w == 0. { return None; }
                let value = f64::from(before);
                let target = if feather > 0. { value + feather } else { value * ratio };
                let mapped = value + (target - value) * w;
                let next = if mapped <= 0. { 0.001 } else { mapped as f32 };
                (next != before).then_some((i, next))
            }).collect::<Vec<_>>();
            e.transform_mask_feather(spline, &updates)?;
        }
        FINISHED
    })
}

struct MaskRow {
    local: [DVec3; 3],
    world: [DVec3; 3],
    selected: [bool; 3],
    parent: DMat3,
}

fn mask_aspect(space: ba_blend::Value<'_>) -> DVec2 {
    let image = space.follow("image").or_else(|| space.follow("clip"));
    let a = image.map_or(DVec2::ONE, |v| DVec2::new(v.float("aspx").into(), v.float("aspy").into()));
    if a.min_element() > 0. { a / a.min_element() } else { DVec2::ONE }
}

fn project_mask(parent: DMat3, p: DVec3) -> DVec3 {
    let p = parent * p.truncate().extend(1.);
    if p.is_finite() && p.z != 0. { (p.truncate() / p.z).extend(0.) } else { DVec3::ZERO }
}

fn mask_splines(e: &NativeEngine, mask: Handle, frame: f32) -> Rna<Vec<(Handle, Vec<MaskRow>)>> {
    let mut splines = Vec::new();
    for layer in e.collection_items(mask, "layers")? {
        let layer_raw = e.value(layer)?;
        if layer_raw.int("restrictflag") & 5 != 0 || layer_raw.int("flag") & 16 != 0 { continue; }
        for spline in e.collection_items(layer, "splines")? {
            let raw = e.value(spline)?;
            let points = raw.array("points").take(raw.int("tot_point").max(0) as usize).map(|p| {
                let xyz = p.floats::<9>("bezt.vec");
                let parent = ba_core::blend_bridge::motion_tracking::mask_parent_transform(p, frame)
                    .filter(|m| m.determinant().abs() > 1e-20).unwrap_or(DMat3::IDENTITY);
                let center = p.int("bezt.f2") & 1 != 0;
                let local = [0, 3, 6].map(|i| DVec3::new(xyz[i].into(), xyz[i + 1].into(), 0.));
                MaskRow { local, parent, world: local.map(|p| project_mask(parent, p)),
                    selected: [center || p.int("bezt.f1") & 1 != 0, center, center || p.int("bezt.f3") & 1 != 0] }
            }).collect::<Vec<_>>();
            splines.push((spline, points));
        }
    }
    Ok(splines)
}

fn mask(e: &mut NativeEngine, t: &Targets, space: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let raw = e.value(space)?;
    let Some(mask) = t.member("edit_mask").or(e.ptr(space, "mask_info.mask")?) else { return CANCELLED; };
    let scene = e.value(t.scene(e)?)?;
    let frame = scene.int("r.cfra") as i32;
    let auto_key = scene.follow("toolsettings").is_some_and(|s| s.int("autokey_mode") & 1 != 0);
    let around = raw.int("around");
    let aspect = mask_aspect(raw).extend(1.);
    let cursor = xy(raw.floats::<2>("cursor").map(f64::from)) * aspect;
    let splines = mask_splines(e, mask, frame as f32)?;
    let samples = splines.iter().flat_map(|(_, points)| points.iter().map(|r| Sample {
        point: r.world[1] * aspect, selected: r.selected.contains(&true), center: true,
    }));
    let Some(mut tx) = Projection::new(samples, options, editor_mode(mode, options.trackball), around, cursor) else { return CANCELLED; };
    if let Mode::ToSphere { factor, .. } = tx.transform.mode {
        let points = splines.iter().flat_map(|(_, rows)| rows.iter())
            .flat_map(|row| (0..3).filter(move |&i| row.selected[i]).map(move |i| row.world[i] * aspect));
        tx.transform.mode = sphere(factor, tx.transform.pivot, points);
    }
    e.transaction(|e| {
        for (spline, points) in splines {
            for (i, row) in points.into_iter().enumerate() {
                let p = row.local;
                let inverse = row.parent.inverse();
                let knot = row.world[1] * aspect;
                let next = [0, 1, 2].map(|i| {
                    let start = row.world[i] * aspect;
                    // Push/pull reads each element's center, which for a handle is its knot.
                    let moved = if matches!(tx.transform.mode, Mode::PushPull { .. }) {
                        start + (tx.point(knot, row.selected[i], knot) - knot)
                    } else {
                        tx.point(start, row.selected[i], knot)
                    };
                    if moved == start { p[i] } else { project_mask(inverse, moved / aspect) }
                });
                let delta = next[1] - p[1];
                if delta != DVec3::ZERO { e.vse_mask_point_set(spline, i, "co", &json!([next[1].x, next[1].y]))?; }
                for (j, field) in [(0, "handle_left"), (2, "handle_right")] {
                    if next[j] != p[j] + delta { e.vse_mask_point_set(spline, i, field, &json!([next[j].x, next[j].y]))?; }
                }
            }
        }
        if auto_key { e.mask_shape_edit(mask, frame, 0, true, true)?; }
        FINISHED
    })
}

fn nla(e: &mut NativeEngine, t: &Targets, space: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    use ba_core::dom::transform::NlaTransform;
    let tracks = anim::nla_edit_tracks(e, t)?;
    let track_step = if e.value(space)?.int("flag") & 32 != 0 { 18. } else { 26. };
    let change = match mode {
        Mode::Affine(Change::Move(v)) => NlaTransform::Move { frames: v.x as f32, vertical: v.y as f32, track_step, side: options.time_side.map(|(frame, right)| (frame as f32, right)) },
        Mode::Affine(Change::Scale(v, _)) if options.time_scale => NlaTransform::Scale { factor: v.x as f32, pivot: options.center.unwrap_or(DVec3::ZERO).x as f32 },
        _ => NlaTransform::Unchanged,
    };
    if e.transform_nla_tracks(&tracks, change)? { FINISHED } else { CANCELLED }
}
