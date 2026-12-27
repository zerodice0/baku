use super::*;
use crate::native_script_ops::ops::clip_mask;
use ba_core::dom::{PlaneMarker, TrackingMarker};

struct Track {
    handle: Handle,
    markers: Vec<TrackingMarker>,
    marker: TrackingMarker,
    point: bool,
    pattern: bool,
    search: bool,
}

struct MarkerRows {
    tracks: Vec<Track>,
    planes: Vec<(Handle, Vec<PlaneMarker>, PlaneMarker)>,
    frame: i32,
    aspect: DVec2,
}

impl MarkerRows {
    fn points(&self) -> impl Iterator<Item = DVec3> + Clone + '_ {
        let point = |xy: [f32; 2]| DVec2::from_array(xy.map(f64::from)).extend(0.);
        self.tracks.iter().flat_map(move |row| {
            std::iter::repeat_n(point(row.marker.position),
                1 + usize::from(row.point) + 4 * usize::from(row.pattern) + 2 * usize::from(row.search))
        }).chain(self.planes.iter().flat_map(move |(_, _, marker)| marker.corners.map(point)))
    }
}

fn marker_rows(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<Option<MarkerRows>> {
    let v = e.value(space)?;
    if v.int("mode") != 0 || v.int("view") == 2 { return Ok(None); }
    let Ok(clip) = clip_mask::clip(e, t) else { return Ok(None); };
    let Some(object) = e.tracking_active(clip)? else { return Ok(None); };
    let frame = clip_mask::frame(e, t, clip)?;
    let [width, height] = clip_mask::view::clip_size(e, clip)?.map(f64::from);
    if width <= 0. || height <= 0. { return Ok(None); }
    let cv = e.value(clip)?;
    let ax = f64::from(cv.float("aspx"));
    let ay = f64::from(cv.float("aspy"));
    let dimensions = DVec2::new(width, height) * if ax > 0. && ay > 0. { DVec2::new(ax, ay) } else { DVec2::ONE };
    let aspect = dimensions / dimensions.min_element();
    let show = v.int("flag");
    let mut tracks = Vec::new();
    for handle in e.collection_items(object, "tracks")? {
        let tr = e.value(handle)?;
        let flag = tr.int("flag");
        let selected_point = flag & 1 != 0;
        let pattern = tr.int("pat_flag") & 1 != 0;
        let search = tr.int("search_flag") & 1 != 0;
        if flag & (32 | 64) != 0 || !(selected_point || show & 1 != 0 && pattern || show & 2 != 0 && search) { continue; }
        let markers = tr.array("markers").take(tr.int("markersnr").max(0) as usize).map(TrackingMarker::read).collect::<Vec<_>>();
        if let Some(marker) = TrackingMarker::at(&markers, frame) { tracks.push(Track { handle, markers, marker, point: selected_point, pattern, search }); }
    }
    let mut planes = Vec::new();
    for handle in e.collection_items(object, "plane_tracks")? {
        let p = e.value(handle)?;
        if p.int("flag") & 3 != 1 { continue; }
        let values = p.array("markers").take(p.int("markersnr").max(0) as usize).map(PlaneMarker::read).collect::<Vec<_>>();
        let i = values.partition_point(|p| p.frame <= frame).saturating_sub(1);
        if let Some(m) = values.get(i).copied() { planes.push((handle, values, m)); }
    }
    Ok(Some(MarkerRows { tracks, planes, frame, aspect }))
}

fn is_speed_graph(e: &NativeEngine, t: &Targets, space: ba_blend::Value<'_>) -> bool {
    space.int("view") == 1 && t.region.is_some_and(|h| e.value(h).is_ok_and(|r| r.int("regiontype") == 7))
}

pub(super) fn interactive_samples(e: &NativeEngine, t: &Targets, space: Handle, centers: &mut Centers) -> Rna<DVec3> {
    if is_speed_graph(e, t, e.value(space)?) {
        for (_, _, rows) in speed_rows(e, t, space)? {
            for (_, _, point, _) in rows { centers.add(point); }
        }
        return Ok(DVec3::ONE);
    }
    let Some(rows) = marker_rows(e, t, space)? else { return Ok(DVec3::ONE); };
    for point in rows.points() { centers.add(point); }
    Ok(rows.aspect.extend(1.))
}

pub(super) fn run(e: &mut NativeEngine, t: &Targets, space: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let v = e.value(space)?;
    if is_speed_graph(e, t, v) { return transform_speed(e, t, space, options, mode); }
    let Some(rows) = marker_rows(e, t, space)? else { return CANCELLED; };
    let aspect = rows.aspect;
    let point = |xy: [f32; 2]| (DVec2::from_array(xy.map(f64::from)) * aspect).extend(0.);
    let cursor = point(v.floats::<2>("cursor"));
    let samples = rows.points().map(|p| Sample::selected(p * aspect.extend(1.)));
    let Some(tx) = Projection::new(samples, options, editor_mode(mode, options.trackball), v.int("around"), cursor) else { return CANCELLED; };
    let MarkerRows { tracks, planes, frame, .. } = rows;
    let convert = |p: DVec3| (p.truncate() / aspect).as_vec2().to_array();
    let resize = matches!(mode, Mode::Affine(Change::Scale(..)));
    let rotate = !options.trackball && matches!(mode, Mode::Affine(Change::Rotate(..)));
    e.transaction(|e| {
        for row in tracks {
            let mut marker = row.marker;
            let origin = point(marker.position);
            // Pattern and search regions resize about their own marker, while
            // planar-track corners use the shared transform pivot.
            let map = |p| if resize {
                Transform { pivot: origin, ..tx.transform }.map_point(p, 1.)
            } else {
                tx.point(p, true, origin)
            };
            let p = if row.point { map(origin) } else { origin };
            let relative = |offset| convert(map(origin + point(offset)) - p);
            if row.pattern { marker.corners = marker.corners.map(relative); }
            if row.search && !rotate {
                let a = relative(marker.search_min);
                let b = relative(marker.search_max);
                if options.trackball {
                    marker.search_min = a;
                    marker.search_max = b;
                } else {
                    marker.search_min = std::array::from_fn(|i| a[i].min(b[i]));
                    marker.search_max = std::array::from_fn(|i| a[i].max(b[i]));
                }
            }
            marker.position = convert(p);
            marker.flags &= !3;
            marker.frame = frame;
            if marker != row.marker {
                let mut markers = row.markers;
                TrackingMarker::insert(&mut markers, marker);
                e.tracking_markers_set(row.handle, &markers)?;
            }
        }
        for (handle, mut values, mut marker) in planes {
            let original = marker;
            marker.corners = marker.corners.map(|x| { let p = point(x); convert(tx.point(p, true, p)) });
            marker.flags &= !2;
            marker.frame = frame;
            if marker.corners != original.corners || marker.flags != original.flags || marker.frame != original.frame {
                let i = values.partition_point(|m| m.frame < frame);
                if values.get(i).is_some_and(|m| m.frame == frame) { values[i] = marker; }
                else { values.insert(i, marker); }
                e.tracking_plane_set(handle, &values)?;
            }
        }
        FINISHED
    })
}

type SpeedSample = (usize, usize, DVec3, f32);

fn speed_rows(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<Vec<(Handle, Vec<TrackingMarker>, Vec<SpeedSample>)>> {
    let v = e.value(space)?;
    let show = v.int("flag");
    if v.int("mode") != 0 || show & (1 << 15) == 0 { return Ok(Vec::new()); }
    let Ok(clip) = clip_mask::clip(e, t) else { return Ok(Vec::new()); };
    let Some(object) = e.tracking_active(clip)? else { return Ok(Vec::new()); };
    let size = clip_mask::view::clip_size(e, clip)?;
    if size.into_iter().any(|v| v <= 0.) { return Ok(Vec::new()); }
    let mut tracks = Vec::new();
    for id in e.collection_items(object, "tracks")? {
        let track = e.value(id)?;
        let flags = track.int("flag");
        if flags & (1 << 6) != 0 || !(flags & 1 != 0 || show & 1 != 0 && track.int("pat_flag") & 1 != 0
            || show & 2 != 0 && track.int("search_flag") & 1 != 0) { continue; }
        let markers = track.array("markers").take(track.int("markersnr").max(0) as usize).map(TrackingMarker::read).collect::<Vec<_>>();
        let mut samples = Vec::new();
        for (i, w) in markers.windows(2).enumerate() {
            let [from, to] = [w[0], w[1]];
            if (from.flags | to.flags) & 1 != 0 || from.frame == to.frame { continue; }
            let frames = (to.frame - from.frame) as f32;
            for (axis, size) in size.into_iter().enumerate() {
                if to.flags & (1 << (axis + 2)) == 0 { continue; }
                let speed = (to.position[axis] - from.position[axis]) * size / frames;
                samples.push((i + 1, axis, DVec3::new(f64::from(to.frame), f64::from(speed), 0.), frames / size));
            }
        }
        if !samples.is_empty() { tracks.push((id, markers, samples)); }
    }
    Ok(tracks)
}

fn transform_speed(e: &mut NativeEngine, t: &Targets, space: Handle, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let tracks = speed_rows(e, t, space)?;
    let samples = tracks.iter().flat_map(|(_, _, rows)| rows.iter().map(|r| Sample::selected(r.2)));
    let options = Options { proportional: None, ..*options };
    let raw = e.value(space)?;
    let Some(tx) = Projection::new(samples, &options, editor_mode(mode, options.trackball), raw.int("around"),
        xy(raw.floats::<2>("cursor").map(f64::from))) else { return CANCELLED; };
    e.transaction(|e| {
        for (track, mut markers, rows) in tracks {
            for (i, axis, point, scale) in rows {
                let speed = tx.point(point, true, point).y as f32;
                markers[i].position[axis] = markers[i - 1].position[axis] + speed * scale;
                markers[i].flags &= !2;
            }
            e.tracking_markers_set(track, &markers)?;
        }
        FINISHED
    })
}
