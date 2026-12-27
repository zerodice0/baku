//! Evaluate and rasterize authored mask geometry for compositing and sequencing.
use ba_anim::action::{self, Values};
use ba_blend::Value as Record;
use ba_core::blend_bridge::mask_pose::{MaskShape, MaskVertex as Vertex};
use rayon::prelude::*;

type V2 = [f32; 2];

mod feather;
mod scanfill;

struct Spline {
    body: Vec<V2>,
    feather: Vec<V2>,
    reflected: Option<Vec<V2>>,
    cyclic: bool,
    fill: bool,
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
fn delta(a: V2, b: V2) -> V2 {
    [a[0] - b[0], a[1] - b[1]]
}
fn len(v: V2) -> f32 {
    v[0].hypot(v[1])
}
fn unit(v: V2) -> V2 {
    let d = len(v);
    if d > 1e-8 { v.map(|x| x / d) } else { [0.; 2] }
}
fn det(a: V2, b: V2) -> f32 {
    a[0] * b[1] - a[1] * b[0]
}
fn cubic(a: Vertex, b: Vertex, t: f32) -> V2 {
    let u = 1. - t;
    std::array::from_fn(|i| {
        u.powi(3) * a.handles[1][i]
            + 3. * u * u * t * a.handles[2][i]
            + 3. * u * t * t * b.handles[0][i]
            + t.powi(3) * b.handles[1][i]
    })
}
fn crease(before: V2, at: V2, after: V2) -> V2 {
    let a = unit(delta(at, before));
    let b = unit(delta(after, at));
    unit([-a[1] - b[1], a[0] + b[0]])
}

fn spline(
    s: Record<'_>,
    shape: Option<&MaskShape<'_>>,
    base: usize,
    [w, h]: [usize; 2],
    frame: f32,
    use_feather: bool,
) -> Option<Spline> {
    let count = usize::try_from(s.int("tot_point")).ok()?;
    if count < 2 {
        return None;
    }
    let cyclic = s.int("flag") & 2 != 0;
    let fill = s.int("flag") & 4 == 0;
    let points = MaskShape::spline(shape, base, s, frame);
    if points.len() != count { return None; }
    if points.iter().any(|(p, _)| {
        !p.weight.is_finite() || p.handles.into_iter().flatten().any(|v| !v.is_finite())
    }) {
        return None;
    }
    let edges = count - usize::from(!cyclic);
    let mut resolution = 1_f32;
    let mut jump = 0_f32;
    for i in 0..edges {
        let [_, a, ar] = points[i].0.handles;
        let [bl, b, _] = points[(i + 1) % count].0.handles;
        let distance = len(delta(a, ar)) + len(delta(ar, bl)) + len(delta(bl, b));
        resolution = resolution.max(distance * w.max(h) as f32);
        let mut prev = [0., points[i].0.weight];
        for uw in points[i].1.array("uw") {
            let now = [uw.float("u"), uw.float("w")];
            let dt = now[0] - prev[0];
            if dt > f32::EPSILON {
                jump = jump.max((now[1] - prev[1]).abs() / dt);
            }
            prev = now;
        }
    }
    let resolution =
        (((resolution as usize) + (jump / 0.005).min(128.) as usize).min(128) / 4).max(4);
    let mut body = Vec::with_capacity(edges * resolution + 1);
    let mut feather = Vec::with_capacity(body.capacity());
    let smooth = s.int("offset_mode") == 1;
    let ease = s.int("weight_interp") == 2;
    let aspect = |[x, y]: V2| {
        let dim = w.max(h) as f32;
        [
            (x - 0.5) * dim + w as f32 / 2.,
            (y - 0.5) * dim + h as f32 / 2.,
        ]
    };
    for i in 0..edges {
        let (a, rec) = points[i];
        let b = points[(i + 1) % count].0;
        let smooth_curve = (use_feather && smooth).then(|| smooth_offset(a, b));
        let records = rec
            .array("uw")
            .map(|v| [v.float("u"), v.float("w")]);
        let mut weights = records.chain(std::iter::once([1., 1.])).peekable();
        let mut last = [0., 1.];
        let end = resolution + usize::from(!cyclic && i + 1 == edges);
        for j in 0..end {
            let u = j as f32 / resolution as f32;
            while weights.peek().is_some_and(|a| a[0] < u) {
                last = weights.next().unwrap();
            }
            let right = weights.peek().copied().unwrap_or([1., 1.]);
            let t = ((u - last[0]) / (right[0] - last[0]).max(1e-8)).clamp(0., 1.);
            let t = if ease { t * t * (3. - 2. * t) } else { t };
            let weight = mix(
                mix(a.weight, b.weight, last[0]) * last[1],
                mix(a.weight, b.weight, right[0]) * right[1],
                t,
            );
            let p = cubic(a, b, u);
            let offset = if let Some((sa, sb)) = smooth_curve {
                let q = cubic(sa, sb, u);
                let scalar = mix(a.weight, b.weight, u);
                if rec.int("tot_uw") != 0 && scalar != 0. && u != 1. {
                    add(p, delta(q, p), weight / scalar)
                } else {
                    q
                }
            } else {
                let (before, after) = if u == 1. && !cyclic {
                    // The final open point has no outgoing segment.
                    (cubic(a, b, 0.95), p)
                } else {
                    let before = if u >= 0.05 {
                        cubic(a, b, u - 0.05)
                    } else if cyclic || i != 0 {
                        cubic(points[(i + count - 1) % count].0, a, 0.95 + u)
                    } else {
                        a.handles[1]
                    };
                    let after = if u <= 0.95 {
                        cubic(a, b, u + 0.05)
                    } else if cyclic || i + 1 < edges {
                        cubic(b, points[(i + 2) % count].0, u - 0.95)
                    } else {
                        b.handles[1]
                    };
                    (before, after)
                };
                add(p, crease(before, p, after), if use_feather { weight } else { 0. })
            };
            body.push(aspect(p));
            feather.push(aspect(offset));
        }
    }
    let n = body.len();
    if n < 4 {
        return None;
    }
    let min_px = 1. / w.min(h) as f32;
    let pixel_size = [w as f32, h as f32];
    let metric = |[x, y]: V2| [x / pixel_size[0], y / pixel_size[1]];
    for (i, q) in feather.iter_mut().enumerate() {
        let p = body[i];
        if len(metric(delta(*q, p))) < min_px {
            let norm = crease(
                metric(body[(i + n - 1) % n]),
                metric(p),
                metric(body[(i + 1) % n]),
            );
            *q = add(
                p,
                [norm[0] * pixel_size[0], norm[1] * pixel_size[1]],
                min_px,
            );
        }
    }
    let mut reflected = None;
    if s.int("flag") & 8 != 0 {
        if !fill {
            let mut other = body
                .iter()
                .zip(&feather)
                .map(|(&p, &q)| add(p, delta(p, q), 1.))
                .collect::<Vec<_>>();
            feather::collapse(&mut other, cyclic);
            reflected = Some(other);
        }
        feather::collapse(&mut feather, cyclic);
    }
    Some(Spline {
        body,
        feather,
        reflected,
        cyclic,
        fill,
    })
}

fn add(p: V2, d: V2, scale: f32) -> V2 {
    [p[0] + scale * d[0], p[1] + scale * d[1]]
}

fn smooth_offset(mut a: Vertex, mut b: Vertex) -> (Vertex, Vertex) {
    let [al, ap, ar] = a.handles;
    let [bl, bp, _] = b.handles;
    let normal = |p, q| {
        let [x, y] = unit(delta(p, q));
        [-y, x]
    };
    let a_center = add(ap, normal(ap, al), a.weight);
    let b_center = add(bp, normal(bp, bl), b.weight);
    let base = len(delta(ap, bp));
    let s = if base > 0. {
        len(delta(a_center, b_center)) / base
    } else {
        1.
    };
    a.handles[1] = a_center;
    a.handles[2] = add(a_center, delta(ar, ap), s);
    b.handles[1] = b_center;
    b.handles[0] = add(b_center, delta(bl, bp), s);
    (a, b)
}

fn edges(p: &[V2], cyclic: bool) -> impl Iterator<Item = (usize, usize)> {
    (0..p.len() - usize::from(!cyclic)).map(move |i| (i, (i + 1) % p.len()))
}
fn bound(x: f32, cap: usize) -> usize {
    (x - 0.5).ceil().clamp(0., cap as f32) as usize
}

fn stroke(coverage: &mut [f32], size: [usize; 2], curve: &Spline) {
    for (i, j) in edges(&curve.body, curve.cyclic || curve.fill) {
        let a = curve.body[i];
        let b = curve.body[j];
        let c = curve.feather[i];
        let d = curve.feather[j];
        if curve.fill {
            feather::quad(coverage, size, [a, b, d, c]);
        } else {
            feather::quad(coverage, size, [b, a, c, d]);
            let (c, d) = curve.reflected.as_ref().map_or_else(
                || (add(a, delta(a, c), 1.), add(b, delta(b, d), 1.)),
                |v| (v[i], v[j]),
            );
            feather::quad(coverage, size, [a, b, d, c]);
        }
    }
    if !curve.fill && !curve.cyclic {
        for (i, side) in [(0, 1.), (curve.body.len() - 1, -1.)] {
            let p = curve.body[i];
            let d = delta(curve.feather[i], p);
            let mut last = curve.feather[i];
            // In normalized raster coordinates the cap's rotation aspect
            // compensation cancels the conversion to pixels.
            let [w, h] = size.map(|x| x as f32);
            let resolution = ((len([d[0] / w, d[1] / h]) * w.min(h) / 2.) as usize).clamp(8, 64);
            for j in 1..=resolution {
                let (sin, cos) =
                    (side * std::f32::consts::PI * j as f32 / resolution as f32).sin_cos();
                let next = if j == resolution {
                    curve
                        .reflected
                        .as_ref()
                        .map_or_else(|| add(p, d, -1.), |v| v[i])
                } else {
                    [
                        p[0] + cos * d[0] - sin * d[1],
                        p[1] + sin * d[0] + cos * d[1],
                    ]
                };
                feather::quad(coverage, size, [p, p, last, next]);
                last = next;
            }
        }
    }
}
struct Blend { falloff: i64, op: i64, invert: bool, alpha: f32 }

impl Blend {
    fn new(layer: Record<'_>, alpha: f32) -> Self {
        Self { falloff: layer.int("falloff"), op: layer.int("blend"), invert: layer.int("blend_flag") & 1 != 0, alpha }
    }

    fn apply(&self, dst: f32, raw: f32) -> f32 {
        let raw = raw.clamp(0., 1.);
        let m = match self.falloff {
            0 => raw * raw * (3. - 2. * raw),
            1 => (raw * (2. - raw)).sqrt(),
            2 => raw.sqrt(),
            3 => raw * raw,
            7 => raw * (2. - raw),
            _ => raw,
        };
        let m = if self.op != 5 { m * self.alpha } else { m };
        let m = if self.invert { 1. - m } else { m };
        (match self.op {
            1 => dst - m,
            2 => dst.max(m),
            3 => dst.min(m),
            4 => dst * m,
            5 => mix(dst, m, self.alpha),
            6 => (dst - m).abs(),
            7 => dst + m * (1. - dst),
            8 => dst * (1. - m),
            _ => dst + m,
        }).clamp(0., 1.)
    }
}

pub(super) struct Mask<'a> {
    id: Record<'a>,
    channels: Values,
}

impl<'a> Mask<'a> {
    pub(super) fn new(id: Record<'a>, frame: f32) -> Self {
        let mut channels = Values::new();
        if let Some(data) = action::anim_data(id) {
            if data.action != 0 || !data.tracks.is_empty() {
                let actions = id.file().actions().collect::<Vec<_>>();
                if let Ok(values) = action::evaluate(&data, &actions, frame, &channels) { channels = values; }
            }
            if id.follow("adt").is_some_and(|v| v.ptr("drivers.first") != 0)
                && let Ok(drivers) = ba_anim::driver::Drivers::read_at(id, frame)
            {
                let _ = drivers.evaluate(frame, &mut channels);
            }
        }
        Self { id, channels }
    }

    fn layer_value(&self, layer: Record<'_>, property: &str) -> Option<f32> {
        if self.channels.is_empty() { return None; }
        let name = serde_json::to_string(layer.string("name")).ok()?;
        let path = format!("layers[{name}].{property}");
        self.channels.get(&(path.clone(), 0)).or_else(|| self.channels.get(&(path, -1))).copied()
    }
}

pub(super) struct Rasterizer {
    size: [usize; 2],
    values: Vec<f32>,
    coverage: Vec<f32>,
}

impl Rasterizer {
    pub(super) fn new([w, h]: [usize; 2]) -> Self {
        Self { size: [w, h], values: vec![0.; w * h], coverage: vec![0.; w * h] }
    }

    /// Accumulate one top-down grayscale sample. The layer buffers are reused
    /// across shutter samples, rather than retaining an image for each sample.
    pub(super) fn accumulate(&mut self, mask: &Mask<'_>, frame: f32, feather: bool, aspect: f32, accumulate: &mut [f32]) {
        let Self { size: [w, h], values, coverage } = self;
        let (w, h) = (*w, *h);
        values.fill(0.);
        let aspect = if aspect.is_finite() && aspect > 0. { aspect } else { 1. };
        let center_y = h as f32 * 0.5;
        let clip_rows = [
            bound(center_y - center_y / aspect, h),
            bound(center_y + center_y / aspect, h),
        ];
        for layer in mask.id.list("masklayers") {
            let hidden = mask.layer_value(layer, "hide_render").map_or(layer.int("visibility_flag") & 4 != 0, |v| v != 0.);
            if hidden { continue; }
            let alpha = mask.layer_value(layer, "alpha").unwrap_or_else(|| layer.float("alpha")).clamp(0., 1.);
            coverage.fill(0.);
            if alpha != 0. {
                let count = layer.list("splines").map(|s| s.int("tot_point").max(0) as usize).sum();
                let shape = MaskShape::evaluate(layer, frame, count);
                let mut base = 0;
                let mut curves = layer.list("splines").filter_map(|s| {
                    let curve = spline(s, shape.as_ref(), base, [w, h], frame, feather);
                    base += s.int("tot_point").max(0) as usize;
                    curve
                }).collect::<Vec<_>>();
                if aspect != 1. {
                    for curve in &mut curves {
                        for xy in curve.body.iter_mut().chain(&mut curve.feather).chain(curve.reflected.iter_mut().flatten()) {
                            xy[1] = (xy[1] - center_y) / aspect + center_y;
                        }
                    }
                }
                let flags = layer.int("flag");
                let discrete = flags & 64 != 0;
                if layer.int("fill_solver") == 0 {
                    scanfill::fill(&curves, !discrete, flags & 128 != 0, |tri| {
                        scanfill::raster(coverage, [w, h], tri);
                    });
                } else {
                    let contours = curves.iter().filter(|s| s.fill).map(|s| s.body.as_slice());
                    ba_core::blend_bridge::motion_tracking::mask_cdt(contours, !discrete, |tri| {
                        scanfill::raster(coverage, [w, h], tri);
                    });
                }
                for curve in &curves {
                    stroke(coverage, [w, h], curve);
                }
                coverage[..clip_rows[0] * w].fill(0.);
                coverage[clip_rows[1] * w..].fill(0.);
            }
            let mut blend = Blend::new(layer, alpha);
            if let Some(v) = mask.layer_value(layer, "blend") { blend.op = v as i64; }
            if let Some(v) = mask.layer_value(layer, "invert") { blend.invert = v != 0.; }
            if let Some(v) = mask.layer_value(layer, "falloff") { blend.falloff = v as i64; }
            if coverage.len() >= 65_536 {
                values.par_iter_mut().zip(coverage.par_iter()).for_each(|(dst, &m)| *dst = blend.apply(*dst, m));
            } else {
                values.iter_mut().zip(coverage.iter()).for_each(|(dst, &m)| *dst = blend.apply(*dst, m));
            }
        }
        for (dst, source) in accumulate.chunks_exact_mut(w).zip(values.chunks_exact(w).rev()) {
            for (dst, &v) in dst.iter_mut().zip(source) { *dst += v; }
        }
    }
}

