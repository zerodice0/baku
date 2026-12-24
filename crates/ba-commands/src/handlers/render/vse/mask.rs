//! Sequencer masks: sample the shape keys, stroke feathers and composite layers in mask space.
use super::{Arc, Raster, Record};

type V2 = [f32; 2];

/// The image modifier runs before crop, transform and output flip. Sample its
/// screen-space mask at the forward mapping of each source pixel center.
pub(super) fn for_strip(
    raster: Raster,
    [w, h]: [usize; 2],
    scale: V2,
    offset: V2,
    angle: f32,
    origin: V2,
    proxy: f32,
) -> Raster {
    let identity = raster.w == w
        && raster.h == h
        && scale == [1.; 2]
        && offset == [0.; 2]
        && angle == 0.
        && proxy == 1.;
    let float = raster.float;
    let straight = |p| {
        if float {
            return p;
        }
        let ([r, g, b], a) = super::color::straight(p);
        [r, g, b, a]
    };
    if identity {
        return if float {
            raster
        } else {
            raster.map(|p| *p = straight(*p))
        };
    }
    let (sin, cos) = angle.sin_cos();
    let center = [w as f32 / 2., h as f32 / 2.];
    let canvas = [
        center[0] + ((raster.w as i64 - w as i64) / 2) as f32,
        center[1] + ((raster.h as i64 - h as i64) / 2) as f32,
    ];
    let pivot: V2 = std::array::from_fn(|i| (origin[i] - 0.5) * center[i] * 2. * proxy);
    let mut out = Raster::filled(w, h, [0.; 4]);
    out.float = raster.float;
    let height = raster.h as f32;
    for (i, p) in out.pixels_mut().iter_mut().enumerate() {
        let x = ((i % w) as f32 + 0.5 - center[0]) * proxy - pivot[0];
        let y = (h as f32 - (i / w) as f32 - 0.5 - center[1]) * proxy - pivot[1];
        let u = cos * x * scale[0] - sin * y * scale[1] + canvas[0] + offset[0] + pivot[0] - 0.5;
        let v = height
            - (sin * x * scale[0] + cos * y * scale[1] + canvas[1] + offset[1] + pivot[1])
            - 0.5;
        if !(u > -1.0 && u < raster.w as f32 && v > -1.0 && v < height) {
            continue;
        }
        let [a, b] = [u.floor() as i32, v.floor() as i32];
        let [fx, fy] = [u - a as f32, v - b as f32];
        let [p0, p1, p2, p3] = [
            raster.get(a, b),
            raster.get(a + 1, b),
            raster.get(a, b + 1),
            raster.get(a + 1, b + 1),
        ]
        .map(straight);
        *p = std::array::from_fn(|c| mix(mix(p0[c], p1[c], fx), mix(p2[c], p3[c], fx), fy));
        if !raster.float {
            *p = p.map(|d| f32::from(super::color::byte(d)) / 255.);
        }
    }
    out
}
#[derive(Clone, Copy)]
struct Vertex {
    handles: [V2; 3],
    weight: f32,
}
mod feather;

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

struct Shape<'a> {
    a: &'a [u8],
    b: &'a [u8],
    t: f32,
}
impl<'a> Shape<'a> {
    fn new(layer: Record<'a>, frame: f32, count: usize) -> Option<Self> {
        let mut before = None;
        let mut after = None;
        for s in layer.list("splines_shapes") {
            let f = s.int("frame") as f32;
            if s.int("tot_vert") as usize != count {
                continue;
            }
            let Some(b) = s.data("data").filter(|b| b.len() >= 32 * count) else {
                continue;
            };
            if f <= frame && before.is_none_or(|(x, _)| f > x) {
                before = Some((f, b));
            }
            if f >= frame && after.is_none_or(|(x, _)| f < x) {
                after = Some((f, b));
            }
        }
        let (f, a) = before.or(after)?;
        let (end, b) = after.or(before)?;
        Some(Self {
            a,
            b,
            t: if f == end {
                0.
            } else {
                (frame - f) / (end - f)
            },
        })
    }
    fn vertex(&self, i: usize) -> Vertex {
        let n = i * 32;
        let scalar = |j| {
            let o = n + j * 4;
            let scalar = |b: &[u8]| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            mix(scalar(self.a), scalar(self.b), self.t)
        };
        Vertex {
            handles: std::array::from_fn(|j| [scalar(2 * j), scalar(2 * j + 1)]),
            weight: scalar(6),
        }
    }
}

fn spline(
    s: Record<'_>,
    shape: Option<&Shape<'_>>,
    base: usize,
    [w, h]: [usize; 2],
) -> Option<Spline> {
    let count = usize::try_from(s.int("tot_point")).ok()?;
    if !(2..=4096).contains(&count) {
        return None;
    }
    let cyclic = s.int("flag") & 2 != 0;
    let fill = s.int("flag") & 4 == 0;
    let points = s.array("points").take(count).collect::<Vec<_>>();
    if points.len() != count {
        return None;
    }
    let points = points
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let v = if let Some(shape) = shape {
                shape.vertex(base + i)
            } else {
                let [ax, ay, _, bx, by, _, cx, cy, _] = p.floats::<9>("bezt.vec");
                Vertex {
                    handles: [[ax, ay], [bx, by], [cx, cy]],
                    weight: p.float("bezt.weight"),
                }
            };
            (v, p)
        })
        .collect::<Vec<_>>();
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
        for uw in points[i].1.array("uw").take(256) {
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
        let smooth_curve = smooth.then(|| smooth_offset(a, b));
        let records = rec
            .array("uw")
            .take(256)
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
                add(p, crease(before, p, after), weight)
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

fn body_fill(coverage: &mut [f32], [w, h]: [usize; 2], curves: &[Spline], discrete: bool) {
    let mut lines: Vec<Vec<(f32, i32)>> = (0..h).map(|_| Vec::new()).collect();
    for curve in curves.iter().filter(|s| s.fill) {
        let sign = if discrete
            && edges(&curve.body, true)
                .map(|(i, j)| det(curve.body[i], curve.body[j]))
                .sum::<f32>()
                < 0.
        {
            -1
        } else {
            1
        };
        for (i, j) in edges(&curve.body, true) {
            let [x1, y1] = curve.body[i];
            let [x2, y2] = curve.body[j];
            if y1 == y2 {
                continue;
            }
            let lo = bound(y1.min(y2), h);
            let hi = bound(y1.max(y2), h);
            let dir = if y2 > y1 { sign } else { -sign };
            for (i, row) in lines[lo..hi].iter_mut().enumerate() {
                let y = (lo + i) as f32 + 0.5;
                row.push((mix(x1, x2, (y - y1) / (y2 - y1)), dir));
            }
        }
    }
    for (y, line) in lines.iter_mut().enumerate() {
        let mut winding = 0;
        let mut last = 0;
        line.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        for &(x, step) in line.iter() {
            let next = bound(x, w);
            if winding != 0 {
                coverage[y * w + last..y * w + next].fill(1.);
            }
            winding += step;
            last = next;
        }
    }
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
fn composite(dst: f32, raw: f32, layer: Record<'_>, alpha: f32) -> f32 {
    let raw = raw.clamp(0., 1.);
    let m = match layer.int("falloff") {
        0 => raw * raw * (3. - 2. * raw),
        1 => (raw * (2. - raw)).sqrt(),
        2 => raw.sqrt(),
        3 => raw * raw,
        7 => raw * (2. - raw),
        _ => raw,
    };
    let op = layer.int("blend");
    let m = if op != 5 { m * alpha } else { m };
    let m = if layer.int("blend_flag") & 1 != 0 {
        1. - m
    } else {
        m
    };
    (match op {
        1 => dst - m,
        2 => dst.max(m),
        3 => dst.min(m),
        4 => dst * m,
        5 => mix(dst, m, alpha),
        6 => (dst - m).abs(),
        7 => dst + m * (1. - dst),
        8 => dst * (1. - m),
        _ => dst + m,
    })
    .clamp(0., 1.)
}

#[derive(Default)]
pub(super) struct Omissions {
    tracking: bool,
    sweep_line: bool,
}
impl Omissions {
    pub(super) fn names(self) -> impl Iterator<Item = &'static str> {
        [
            ("motion-tracking parents", self.tracking),
            ("sweep-line fill solver", self.sweep_line),
        ]
        .into_iter()
        .filter_map(|(name, enabled)| enabled.then_some(name))
    }
}

pub(super) fn render(
    mask: Record<'_>,
    w: usize,
    h: usize,
    frame: f32,
    float: bool,
) -> (Raster, Omissions) {
    let mut values = vec![0.; w * h];
    let mut coverage = vec![0.; w * h];
    let mut omissions = Omissions::default();
    let frame = frame + mask.int("sfra") as f32;
    for layer in mask
        .list("masklayers")
        .filter(|l| l.int("visibility_flag") & 4 == 0)
    {
        let count = layer
            .list("splines")
            .map(|s| s.int("tot_point").clamp(0, 4096) as usize)
            .sum();
        omissions.sweep_line |= layer.int("fill_solver") == 0;
        let shape = Shape::new(layer, frame, count);
        let mut base = 0;
        let curves = layer
            .list("splines")
            .filter_map(|s| {
                omissions.tracking |= s.ptr("parent.id") != 0
                    || s.array("points")
                        .take(4096)
                        .any(|p| p.ptr("parent.id") != 0);
                let curve = spline(s, shape.as_ref(), base, [w, h]);
                base += s.int("tot_point").clamp(0, 4096) as usize;
                curve
            })
            .collect::<Vec<_>>();
        let alpha = layer.float("alpha").clamp(0., 1.);
        coverage.fill(0.);
        if alpha != 0. {
            body_fill(&mut coverage, [w, h], &curves, layer.int("flag") & 64 != 0);
            for curve in &curves {
                stroke(&mut coverage, [w, h], curve);
            }
        }
        for (dst, &m) in values.iter_mut().zip(&coverage) {
            *dst = composite(*dst, m, layer, alpha);
        }
    }
    let pixels = values
        .chunks_exact(w)
        .rev()
        .flat_map(|row| {
            row.iter().map(|&v| {
                let m = if float { v } else { (v * 255.).floor() / 255. };
                [m, m, m, 1.]
            })
        })
        .collect();
    (
        Raster {
            w,
            h,
            pixels: Arc::new(pixels),
            float,
        },
        omissions,
    )
}
