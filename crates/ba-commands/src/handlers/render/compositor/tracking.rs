use std::sync::Arc;

use ba_blend::Blend;
use ba_core::{blend_bridge::motion_tracking, dom::TrackingFrame};
use ba_imaging::view::ColorTransform;
use glam::{DMat3, DVec2, Mat3, Vec2};
use rayon::prelude::*;

use super::{Arg, CommandError, Compiler, Data, Kernel, Pixel, Record, Shape, Step, label, node_error, pixels, smaa};
use super::super::mask_raster;

#[derive(Clone)]
pub(super) struct Id {
    doc: Arc<Blend<'static>>,
    old: u64,
}

impl Id {
    fn get(&self) -> Option<Record<'_>> { self.doc.get(self.old) }
}

#[derive(Clone)]
pub(super) enum Op {
    Mask { id: Id, frame: f32, percentage: f32, aspect: f32 },
    Position { markers: Arc<[Marker]>, start: i32, frame: i32, extent: Vec2, output: usize },
    Plane { markers: Arc<[(i32, Quad)]>, extent: [u32; 2], frame: f32, mask: bool },
    Stabilize { id: Id, start: i32 },
    Keying { marks: Arc<[(Vec2, Pixel)]>, shape: Shape },
}

type Quad = [[f64; 2]; 4];
const UNIT_QUAD: Quad = [[0., 0.], [1., 0.], [1., 1.], [0., 1.]];

#[derive(Clone, Copy)]
pub(super) struct Marker {
    frame: i32,
    pos: Vec2,
    enabled: bool,
}

fn point_marker(r: Record<'_>) -> Marker {
    Marker { frame: r.int("framenr") as i32, pos: Vec2::from_array(r.floats("pos")), enabled: r.int("flag") & 1 == 0 }
}

fn tracking_object<'a>(clip: Record<'a>, node: Record<'_>) -> Option<Record<'a>> {
    let name = node.follow("storage")?.string("tracking_object");
    clip.list("tracking.objects").find(|v| v.string("name") == name)
}

fn tracks<'a>(clip: Record<'a>, node: Record<'_>, field: &str, tracks: &str) -> Option<Record<'a>> {
    let name = node.follow("storage")?.string(field);
    tracking_object(clip, node)?.list(tracks).find(|v| v.string("name") == name)
}

impl<'a> Compiler<'a> {
    pub(super) fn tracking(&mut self, scope: usize, node: Record<'a>, output: &str) -> Result<usize, CommandError> {
        let frame = self.scene.int("r.cfra") as i32;
        let document_id = |doc, id: Record<'_>| Id { doc, old: id.old() };
        let clip = node.follow("id").filter(|id| id.ty() == "MovieClip");
        let (op, args): (Op, Vec<_>) = match node.string("idname") {
            "CompositorNodeMask" => {
                let Some(id) = node.follow("id").filter(|id| id.ty() == "Mask") else {
                    return Ok(self.push(Step::Constant(pixels::scalar(0.))));
                };
                let flags = node.int("custom1") as i32;
                let storage = node.follow("storage");
                let extent = |key| storage.map_or(256., |v| v.int(key).max(1) as f32);
                let args = self.tracking_args(scope, node, [
                    Arg::menu("Size Source", flags & 768),
                    Arg::float("Size X", extent("size_x")), Arg::float("Size Y", extent("size_y")),
                    Arg::float("Feather", (flags & 2 == 0) as u8 as f32),
                    Arg::float("Motion Blur", (flags & 4 != 0) as u8 as f32),
                    Arg::float("Motion Blur Samples", if storage.is_some() { node.int("custom2") as f32 } else { 16. }),
                    Arg::float("Motion Blur Shutter", if storage.is_some() { node.float("custom3") } else { 0.5 }),
                ])?;
                let percentage = self.scene.int("r.size") as f32 / 100.;
                let aspect = self.scene.float("r.yasp") / self.scene.float("r.xasp");
                (Op::Mask { id: document_id(self.eng.document_arc(), id), frame: frame as f32, percentage, aspect }, args)
            }
            "CompositorNodeTrackPos" => {
                let index = match output { "X" => 0, "Y" => 1, "Speed" => 2, _ => return Err(node_error(node, "unknown Track Position output")) };
                let Some(clip) = clip else { return Ok(self.push(Step::Constant([0.; 4]))); };
                let Some(track) = tracks(clip, node, "track_name", "tracks") else { return Ok(self.push(Step::Constant([0.; 4]))); };
                let markers = track.array("markers").map(point_marker).collect();
                let args = self.tracking_args(scope, node, [Arg::menu("Mode", node.int("custom1") as i32), Arg::float("Frame", node.int("custom2") as f32)])?;
                let extent = Vec2::from_array(motion_tracking::clip_extent(clip).map(|x| x as f32));
                (Op::Position { markers, start: clip.int("start_frame") as i32, frame, extent, output: index }, args)
            }
            "CompositorNodeStabilize" => {
                let image = self.arg(scope, node, Arg::color("Image", [0.; 4]))?;
                let Some(clip) = clip else { return Ok(image); };
                // Blender declares Scene Frame as the implicit value of this socket.
                let frame_socket = node.list("inputs").find(|s| s.string("identifier") == "Frame");
                let linked = match frame_socket {
                    Some(socket) => self.source(scope, socket)?,
                    None => None,
                };
                let frame_arg = match linked {
                    Some((step, from)) => self.cast(step, from, super::ValueType::Float),
                    None => self.push(Step::Constant(pixels::scalar(frame as f32))),
                };
                let mut args = vec![image, frame_arg];
                args.extend(self.tracking_args(scope, node, [
                    Arg::float("Invert", (node.int("custom2") != 0) as u8 as f32),
                    Arg::menu("Interpolation", node.int("custom1") as i32),
                    Arg::menu("Extension X", 0), Arg::menu("Extension Y", 0),
                ])?);
                (Op::Stabilize { id: document_id(self.eng.document_arc(), clip), start: clip.int("start_frame") as i32 }, args)
            }
            "CompositorNodePlaneTrackDeform" => {
                let image = self.arg(scope, node, Arg::color("Image", [0.; 4]))?;
                let mask = match output { "Plane" => true, "Image" => false, _ => return Err(node_error(node, "unknown Plane Track Deform output")) };
                let Some((clip, track)) = clip.and_then(|c| Some((c, tracks(c, node, "plane_track_name", "plane_tracks")?))) else {
                    return Ok(if mask { self.push(Step::Constant(pixels::scalar(1.))) } else { image });
                };
                let markers = track.array("markers").map(|r| {
                    let xy = r.floats::<8>("corners");
                    (r.int("framenr") as i32, std::array::from_fn(|i| [f64::from(xy[2 * i]), f64::from(xy[2 * i + 1])]))
                }).collect();
                let mut args = vec![image];
                let storage = node.follow("storage");
                args.extend(self.tracking_args(scope, node, [
                    Arg::float("Motion Blur", storage.is_some_and(|v| v.int("flag") != 0) as u8 as f32),
                    Arg::float("Motion Blur Samples", storage.filter(|v| v.field("motion_blur_samples").is_some()).map_or(16., |v| v.int("motion_blur_samples") as f32)),
                    Arg::float("Motion Blur Shutter", storage.filter(|v| v.field("motion_blur_shutter").is_some()).map_or(0.5, |v| v.float("motion_blur_shutter"))),
                ])?);
                (Op::Plane { markers, extent: motion_tracking::clip_extent(clip).map(|x| x as u32), frame: (frame - clip.int("start_frame") as i32 + 1) as f32, mask }, args)
            }
            "CompositorNodeKeyingScreen" => {
                let Some((clip, object)) = clip.and_then(|c| Some((c, tracking_object(c, node)?))) else {
                    return Ok(self.push(Step::Constant([0.; 4])));
                };
                let start = clip.int("start_frame") as i32;
                let clip_frame = frame.saturating_sub(start).saturating_add(1);
                // Keying Screen uses its remapped MovieClipUser for the image, as
                // well as using that user's frame number for marker lookup.
                let image_frame = clip_frame.saturating_sub(start).saturating_add(1);
                let Some(image) = self.read_keying_frame(clip, image_frame)? else {
                    return Ok(self.push(Step::Constant([0.; 4])));
                };
                let [w, h] = match image.as_ref() {
                    TrackingFrame::Movie(p) => [p.width(), p.height()],
                    TrackingFrame::Image(p) => [p.width, p.height],
                };
                let shape = Shape::new(w, h)?;
                let color_space = if matches!(image.as_ref(), TrackingFrame::Image(p) if p.depth > 32) {
                    clip.string("colorspace_settings.name")
                } else { "sRGB" };
                let convert = super::movie::transform(color_space)?;
                let marks = keying_markers(object, clip_frame, shape, &image, convert);
                if marks.is_empty() { return Ok(self.push(Step::Constant([0.; 4]))); }
                let args = self.tracking_args(scope, node, [Arg::float("Smoothness", 0.)])?;
                (Op::Keying { marks, shape }, args)
            }
            _ => return Err(node_error(node, "unknown tracking node")),
        };
        Ok(self.push(Step::Node { label: label(node), offset: Some(node.offset()), kind: Kernel::Tracking(Box::new(op)), args }))
    }

    fn tracking_args<const N: usize>(&mut self, scope: usize, node: Record<'a>, args: [Arg; N]) -> Result<Vec<usize>, CommandError> {
        args.into_iter().map(|arg| self.arg(scope, node, arg)).collect()
    }
}

fn motion_samples(frame: f32, enabled: f32, samples: f32, shutter: f32) -> impl ExactSizeIterator<Item = f32> {
    let count = if enabled != 0. { (samples as usize).clamp(1, 64) } else { 1 };
    let shutter = if count == 1 { 0. } else { shutter.clamp(0., 1.) };
    let step = 2. * shutter / count as f32;
    (0..count).map(move |i| frame - shutter + step * i as f32)
}

impl Op {
    pub(super) fn apply<'a>(&self, args: &[Data<'a>], domain: Shape) -> Result<Data<'a>, String> {
        let scalar = |i: usize, label| args[i].scalar(label);
        match self {
            Self::Mask { id, frame, percentage, aspect } => {
                let Some(mask) = id.get() else { return Ok(Data::Constant(pixels::scalar(0.))); };
                let mode = scalar(0, "Size Source")? as i32;
                let (size, aspect) = if mode & 768 == 0 { (domain, *aspect) } else {
                    let scale = if mode & 256 != 0 { 1. } else { *percentage };
                    let w = ((scalar(1, "Size X")? as u32).max(1) as f32 * scale) as u32;
                    let h = ((scalar(2, "Size Y")? as u32).max(1) as f32 * scale) as u32;
                    (Shape::new(w.max(1), h.max(1)).map_err(|e| e.message)?, 1.)
                };
                let feather = scalar(3, "Feather")? != 0.;
                let samples = motion_samples(*frame, scalar(4, "Motion Blur")?, scalar(5, "Motion Blur Samples")?, scalar(6, "Motion Blur Shutter")?);
                let count = samples.len() as f32;
                let mut values = vec![0.; size.len()];
                let mask = mask_raster::Mask::new(mask, *frame);
                let mut rasterizer = mask_raster::Rasterizer::new([size.w, size.h]);
                for sample in samples {
                    rasterizer.accumulate(&mask, sample, feather, aspect, &mut values);
                }
                Ok(Data::owned(size, values.into_iter().map(|v| pixels::scalar(v / count)).collect()))
            }
            Self::Position { markers, start, frame, extent, output } => {
                let mode = scalar(0, "Mode")? as i32;
                let reference_frame = scalar(1, "Frame")? as i32;
                let clip_time = |f: i32| f.saturating_sub(*start).saturating_add(1);
                let f = clip_time(if mode == 3 { reference_frame } else { *frame });
                let marker_at = |f| markers.get(markers.partition_point(|m| m.frame <= f).saturating_sub(1));
                let Some(marker) = marker_at(f) else { return Ok(Data::Constant([0.; 4])); };
                let pos = marker.pos;
                if *output == 2 {
                    let neighbor = |f| marker_at(f).filter(|m| m.enabled && m.frame == f).map_or(pos, |m| m.pos);
                    let previous = (neighbor(f.saturating_sub(1)) - pos) * *extent;
                    let next = (pos - neighbor(f.saturating_add(1))) * *extent;
                    return Ok(Data::Constant([previous.x, previous.y, next.x, next.y]));
                }
                let reference = match mode {
                    1 => markers.iter().find(|m| m.enabled).map_or(Vec2::ZERO, |m| m.pos),
                    // Blender's evaluator uses the Frame socket as an absolute
                    // scene frame here, despite calling the mode Relative Frame.
                    2 => marker_at(clip_time(reference_frame)).map_or(Vec2::ZERO, |m| m.pos),
                    _ => Vec2::ZERO,
                };
                let position = (pos - reference) * *extent;
                Ok(Data::Constant(pixels::scalar(position[*output])))
            }
            Self::Stabilize { id, start } => {
                let input = &args[0];
                let Some((shape, clip)) = input.shape().zip(id.get()) else { return Ok(input.clone()); };
                let f = (scalar(1, "Frame")? as i32).saturating_sub(*start).saturating_add(1);
                let [x, y, scale, angle] = motion_tracking::stabilization(clip, f, [shape.w as f32, shape.h as f32]);
                let transform = Mat3::from_scale_angle_translation(Vec2::splat(scale), angle, Vec2::new(x, y));
                if !transform.is_finite() || scale == 0. { return Ok(input.clone()); }
                let inverse = transform.inverse();
                let (forward, inverse) = if scalar(2, "Invert")? != 0. { (inverse, transform) } else { (transform, inverse) };
                let rows = |m: Mat3| [m.row(0).to_array(), m.row(1).to_array()];
                let interpolation = scalar(3, "Interpolation")? as i32;
                let extension = [scalar(4, "Extension X")? as i32, scalar(5, "Extension Y")? as i32];
                Ok(input.transformed(shape, pixels::Sampling { forward: rows(forward), inverse: rows(inverse), interpolation, extension, gpu_filter: None }))
            }
            Self::Plane { markers, extent, frame, mask } => {
                let times = motion_samples(*frame, scalar(1, "Motion Blur")?, scalar(2, "Motion Blur Samples")?, scalar(3, "Motion Blur Shutter")?);
                plane(&args[0], markers, *extent, times, *mask)
            }
            Self::Keying { marks, shape } => Ok(keying(*shape, marks, scalar(0, "Smoothness")?)),
        }
    }
}

fn corners_at(markers: &[(i32, Quad)], at: f32) -> Option<Quad> {
    let whole = at as i32;
    let index = markers.partition_point(|m| m.0 <= whole).saturating_sub(1);
    let &(frame, left) = markers.get(index)?;
    if let Some((next, right)) = markers.get(index + 1) && *next == frame + 1 {
        let fraction = f64::from(at.fract());
        return Some(std::array::from_fn(|i| std::array::from_fn(|j| left[i][j] + (right[i][j] - left[i][j]) * fraction)));
    }
    Some(left)
}

fn projective(from: &Quad, to: &Quad) -> Option<DMat3> {
    ba_track::homography(from, to).map(|h| DMat3::from_cols_array_2d(&h).transpose())
}

fn plane<'a>(input: &Data<'a>, markers: &[(i32, Quad)], extent: [u32; 2], times: impl ExactSizeIterator<Item = f32>, mask: bool) -> Result<Data<'a>, String> {
    let Some(input_shape) = input.shape() else { return Ok(if mask { Data::Constant(pixels::scalar(1.)) } else { input.clone() }); };
    if markers.is_empty() { return Ok(if mask { Data::Constant(pixels::scalar(1.)) } else { input.clone() }); }
    let size = if extent.contains(&0) { input_shape } else { Shape::new(extent[0], extent[1]).map_err(|e| e.message)? };
    let count = times.len() as f32;
    let maps: Vec<_> = times.filter_map(|t| projective(&corners_at(markers, t)?, &UNIT_QUAD)).collect();
    let dim = DVec2::new(size.w as f64, size.h as f64);
    let coords = |x, y| DVec2::new(x as f64 + 0.5, size.h as f64 - y as f64 - 0.5) / dim;
    let values = pixels::frame_pixels(size, |x, y| {
        let coord = coords(x, y).extend(1.);
        let n = maps.iter().filter(|m| {
            let q = **m * coord;
            let projected = q.truncate() / q.z;
            projected.cmpge(DVec2::ZERO).all() && projected.cmple(DVec2::ONE).all()
        }).count();
        let v = n as f32 / count;
        [v; 4]
    });
    let aa = smaa::apply(Data::owned(size, values), [1., 0., 0.], 0.1, 2., 25.);
    if mask { return Ok(aa.map_domain(|p| pixels::scalar(p[0]))); }
    let image = input.realized();
    let (src, plane) = image.plane().expect("image plane");
    let values = pixels::frame_pixels(size, |x, y| {
        let alpha = aa.pixel(size, x, y)[0];
        if alpha <= 0. { return [0.; 4]; }
        let coord = coords(x, y).extend(1.);
        let mut result = [0.; 4];
        for m in &maps {
            let q = *m * coord;
            if q.z == 0. { continue; }
            let uv = q.truncate() / q.z;
            let derivative = |column: glam::DVec3, step| (column.truncate() - uv * column.z) * (step / q.z);
            let dx = derivative(m.x_axis, dim.x.recip());
            let dy = derivative(m.y_axis, dim.y.recip());
            let sample = sample_projective(plane, src, uv, dx, dy);
            pixels::accum(&mut result, sample, alpha / count);
        }
        result
    });
    Ok(Data::owned(size, values))
}

pub(super) fn sample_projective(image: &[Pixel], size: Shape, uv: DVec2, du: DVec2, dv: DVec2) -> Pixel {
    sample_projective_extended(image, size, uv, du, dv, [1; 2])
}

pub(super) fn sample_projective_extended(
    image: &[Pixel], size: Shape, uv: DVec2, du: DVec2, dv: DVec2, extension: [i32; 2],
) -> Pixel {
    let (w, h) = (size.w as f32, size.h as f32);
    // Use Blender's intermediate scale to keep the determinant numerically stable.
    let root = w.sqrt();
    let y_scale = h / root;
    let (ux, vx) = (du.x as f32 * root, du.y as f32 * y_scale);
    let (uy, vy) = (dv.x as f32 * root, dv.y as f32 * y_scale);
    let mut a = vx * vx + vy * vy;
    let mut b = -2. * (ux * vx + uy * vy);
    let mut c = ux * ux + uy * uy;
    let mut det = a * c - b * b * 0.25;
    let (delta, sum) = (a - c, a + c);
    let discriminant = (delta * delta + b * b).sqrt();
    let major = if det <= 1e-5 || sum - discriminant <= 0. { a.max(c) }
        else { ((2. * det) / (sum - discriminant)).sqrt().powi(2) };
    let minor = if det <= 1e-5 || sum + discriminant <= 0. { 0. }
        else { ((2. * det) / (sum + discriminant)).sqrt().powi(2) };
    let min = 0.765625 / w;
    if minor < min {
        if major < min {
            (a, b, c, det) = (min, 0., min, min * min);
        } else {
            let angle = 0.5 * (b.atan2(delta) + std::f32::consts::PI);
            let cos2 = angle.cos().powi(2);
            let sin2 = 1. - cos2;
            (a, b, c, det) = (
                major * sin2 + min * cos2, (min - major) * (2. * angle).sin(),
                major * cos2 + min * sin2, major * min,
            );
        }
    }
    if !uv.is_finite() || !det.is_finite() || det <= 0. { return [0.; 4]; }
    let (u, v) = (uv.x as f32 * w, uv.y as f32 * h);
    let bounds = |center: f32, variance: f32| {
        let extent = root * variance.sqrt();
        let lo = (center - extent).floor();
        let hi = (center + extent).ceil();
        let mid = center as i64;
        (if center - lo > 255. { mid.saturating_sub(255) } else { lo as i64 },
         if hi - center > 255. { mid.saturating_add(255) } else { hi as i64 })
    };
    let (x0, x1) = bounds(u, c);
    let (y0, y1) = bounds(v, a);
    if extension == [0; 2] && (x1 < 0 || y1 < 0 || x0 >= size.w as i64 || y0 >= size.h as i64) {
        return [0.; 4];
    }
    let inv = 256. / (det * w);
    (a, b, c) = (a * inv, b * inv, c * inv);
    let (u, v) = (u - 0.5, v - 0.5);
    let dx = x0 as f32 - u;
    let (ac1, ac2, bu) = (a * (2. * dx + 1.), a * dx * dx, b * dx);
    let mut output = [0.; 4];
    let mut total = 0.;
    for y in y0..=y1 {
        let dy = y as f32 - v;
        let row = pixels::extended_index(y, size.h, extension[1]).map(|y| (size.h - 1 - y) * size.w);
        let mut dq = ac1 + b * dy;
        let mut q = (c * dy + bu) * dy + ac2;
        for x in x0..=x1 {
            if q < 256. {
                let weight = EWA_WEIGHTS[q as usize];
                if let Some((r, x)) = row.zip(pixels::extended_index(x, size.w, extension[0])) {
                    pixels::accum(&mut output, image[r + x], weight);
                }
                total += weight;
            }
            q += dq;
            dq += 2. * a;
        }
    }
    if total != 0. { output.map(|c| c * total.recip()) } else {
        pixels::sample(image, size, u, h - 1. - v, 1, extension)
    }
}

static EWA_WEIGHTS: std::sync::LazyLock<[f32; 256]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|i| (-2. * i as f32 / 255.).exp() - (-2.0_f32).exp())
});

static KEYING_SRGB: std::sync::LazyLock<[f32; 256]> = std::sync::LazyLock::new(|| {
    let convert = ColorTransform::new("sRGB", "Linear Rec.709").unwrap();
    std::array::from_fn(|i| convert.apply([i as f32 / 255.; 3])[0])
});

fn keying_markers(object: Record<'_>, at: i32, shape: Shape, image: &TrackingFrame, convert: ColorTransform) -> Arc<[(Vec2, Pixel)]> {
    let byte = !matches!(image, TrackingFrame::Image(p) if p.depth > 32);
    let frame = Vec2::new(shape.w as f32, shape.h as f32);
    object.list("tracks").filter_map(|track| {
        let mut markers = track.array("markers");
        let mut chosen = markers.next()?;
        for marker in markers {
            if marker.int("framenr") > i64::from(at) { break; }
            chosen = marker;
        }
        let marker = point_marker(chosen);
        if !marker.enabled { return None; }
        let offset = Vec2::from_array(track.floats("offset"));
        let pos = marker.pos + offset;
        if !pos.cmpge(Vec2::ZERO).all() || !pos.cmple(Vec2::ONE).all() { return None; }
        let pattern = chosen.floats::<8>("pattern_corners");
        let corners = std::array::from_fn::<_, 4, _>(|i| Vec2::new(pattern[2*i], pattern[2*i + 1]));
        let min = corners.into_iter().reduce(Vec2::min)?;
        let max = corners.into_iter().reduce(Vec2::max)?;
        let samples = (max - min) * frame;
        let sample_size = Shape::new(samples.x as u32, samples.y as u32).ok()?;
        if samples.x < 1. || samples.y < 1. { return None; }

        let lo = Vec2::from_array(chosen.floats("search_min"));
        let hi = Vec2::from_array(chosen.floats("search_max"));
        let [sw, sh] = ((hi - lo) * frame).to_array().map(|v| v as i32);
        if sw <= 0 || sh <= 0 { return None; }
        let origin = ((marker.pos + lo) * frame).to_array().map(|v| v.trunc());
        let offset_px = offset * frame;
        let anchored = (Vec2::from_array(origin) + offset_px).to_array().map(|v| v as i32);
        // The extracted search buffer has integer coordinates. Libmv warps in
        // its local pixel-center coordinates after restoring the subpixel offset.
        let frac = offset_px.to_array().map(f32::fract);
        let correction = Vec2::new(
            frac[0] + if offset.x < 0. { 1. } else { 0. },
            frac[1] + if offset.y < 0. { 1. } else { 0. },
        );
        let points = corners.map(|p| {
            let q = (marker.pos + p) * frame - Vec2::from_array(origin) - 0.5 + correction;
            q.to_array().map(f64::from)
        });
        if points.iter().any(|&[x, y]| !(0. <= x && x < f64::from(sw) && 0. <= y && y < f64::from(sh))) {
            return Some((pos, [0.; 4]));
        }
        let map = projective(&UNIT_QUAD, &points)?;
        let read = |x: i32, y: i32| -> Pixel {
            let x = i64::from(x) + i64::from(anchored[0]);
            let y = i64::from(y) + i64::from(anchored[1]);
            if x < 0 || y < 0 || x >= shape.w as i64 || y >= shape.h as i64 { return [0.; 4]; }
            let (x, y) = (x as usize, y as usize);
            match image {
                TrackingFrame::Movie(img) => {
                    let p = img.get_pixel(x as u32, (shape.h - 1 - y) as u32).0.map(|v| f32::from(v) / 255.);
                    [p[0], p[1], p[2], 1.]
                }
                TrackingFrame::Image(img) => {
                    let [r, g, b, a] = img.rgba.as_chunks::<4>().0[y * shape.w + x];
                    if byte { [r, g, b, a] } else {
                        let [r, g, b] = convert.apply([r, g, b]);
                        [r * a, g * a, b * a, a]
                    }
                }
            }
        };
        let axis = |v: f32, size: i32| {
            let i = v as i32;
            if i < 0 { (0, 0, 1.) }
            else if i >= size - 1 { (size - 1, size - 1, 1.) }
            else { (i, i + 1, (i + 1) as f32 - v) }
        };
        let [w, h] = [sample_size.w, sample_size.h];
        let mut color = [0.; 4];
        for y in 0..h {
            for x in 0..w {
                let q = map * glam::DVec3::new(x as f64 / w as f64, y as f64 / h as f64, 1.);
                if q.z == 0. { continue; }
                let (x0, x1, wx) = axis((q.x / q.z) as f32, sw);
                let (y0, y1, wy) = axis((q.y / q.z) as f32, sh);
                let [a, b, c, d] = [read(x0, y0), read(x1, y0), read(x0, y1), read(x1, y1)];
                let blend = |a: f32, b: f32| f64::from(wx * a) + (1. - f64::from(wx)) * f64::from(b);
                let mut p: Pixel = std::array::from_fn(|i| (f64::from(wy) * blend(a[i], b[i])
                    + f64::from(1. - wy) * blend(c[i], d[i])) as f32);
                if byte {
                    let [r, g, b, a] = p.map(|v| (v * 255.) as u8);
                    let table = &*KEYING_SRGB;
                    p = [table[r as usize], table[g as usize], table[b as usize], f32::from(a) / 255.];
                }
                pixels::accum(&mut color, p, 1.);
            }
        }
        Some((pos, color.map(|c| c / sample_size.len() as f32)))
    }).collect()
}

fn keying(shape: Shape, marks: &[(Vec2, Pixel)], smoothness: f32) -> Data<'static> {
    let width = 0.15 + 0.85 * smoothness.clamp(0., 1.);
    let k = -1. / (width * width);
    let x_weights: Vec<_> = (0..shape.w).flat_map(|x| {
        let at = (x as f32 + 0.5) / shape.w as f32;
        marks.iter().map(move |(pos, _)| (k * (at - pos.x).powi(2)).exp())
    }).collect();
    let mut values = vec![[0.; 4]; shape.len()];
    values.par_chunks_exact_mut(shape.w).enumerate().for_each_init(|| vec![0.; marks.len()], |y_weights, (row, pixels)| {
        let y = 1. - (row as f32 + 0.5) / shape.h as f32;
        for (weight, (pos, _)) in y_weights.iter_mut().zip(marks) { *weight = (k * (y - pos.y).powi(2)).exp(); }
        for (p, x_weights) in pixels.iter_mut().zip(x_weights.chunks_exact(marks.len())) {
            let mut total = 0.;
            for ((wx, wy), (_, color)) in x_weights.iter().zip(y_weights.iter()).zip(marks) {
                let weight = wx * wy;
                total += weight;
                super::pixels::accum(p, *color, weight);
            }
            if total > 0. { for c in p { *c /= total; } }
        }
    });
    Data::owned(shape, values)
}
