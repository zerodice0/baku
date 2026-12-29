use ba_blend::{Endian, Value as Record};
use ba_protocol::CommandError;

use super::{hsl_to_rgb, hsv_to_rgb, rgb_to_hsl, rgb_to_hsv};
use crate::handlers::render::compositor::{
    node_error,
    pixels::{Pixel, lerp, lerp4},
};

#[derive(Clone)]
pub(in crate::handlers::render::compositor) struct Ramp {
    stops: Vec<(f32, Pixel)>,
    mode: i64,
    interp: i64,
    hue: i64,
}

impl Ramp {
    pub(super) fn read(node: Record<'_>) -> Result<Self, CommandError> {
        let s = node
            .follow("storage")
            .ok_or_else(|| node_error(node, "missing Color Ramp data"))?;
        let count = s.int("tot");
        let data = s
            .field("data")
            .ok_or_else(|| node_error(node, "missing Color Ramp stops"))?;
        let stops: Vec<_> = (0..count.clamp(0, 32) as usize)
            .filter_map(|i| data.at(i))
            .map(|d| {
                (
                    d.float("pos"),
                    [d.float("r"), d.float("g"), d.float("b"), d.float("a")],
                )
            })
            .collect();
        let (mode, interp, hue) = (s.int("color_mode"), s.int("ipotype"), s.int("ipotype_hue"));
        if stops.is_empty()
            || stops.len() as i64 != count
            || !(0..=2).contains(&mode)
            || !(0..=4).contains(&interp)
            || !(0..=3).contains(&hue)
            || stops.windows(2).any(|s| s[0].0 > s[1].0)
        {
            return Err(node_error(node, "invalid Color Ramp storage"));
        }
        Ok(Self {
            stops,
            mode,
            interp,
            hue,
        })
    }

    pub(super) fn eval(&self, x: f32) -> Pixel {
        let stops = &self.stops;
        let n = stops.len();
        if n == 1 {
            return stops[0].1;
        }
        let i = stops.partition_point(|&(pos, _)| pos <= x);
        let (a, b) = (stops[i.saturating_sub(1)], stops[i.min(n - 1)]);
        let k = if self.mode == 0 { self.interp } else { 0 };
        let lo = if i == 0 { 0. } else { a.0 };
        let hi = if i == n { 1. } else { b.0 };
        let t = if lo == hi {
            f32::from((i != n) as u8)
        } else {
            (x - lo) / (hi - lo)
        };
        if matches!(k, 2 | 3) {
            let t = t.clamp(0., 1.);
            let t2 = t * t;
            let t3 = t2 * t;
            let w = if k == 2 {
                [
                    (1. - t).powi(3) / 6.,
                    (4. - 6. * t2 + 3. * t3) / 6.,
                    (1. + 3. * t + 3. * t2 - 3. * t3) / 6.,
                    t3 / 6.,
                ]
            } else {
                let s = 0.71;
                [
                    -s * t3 + 2. * s * t2 - s * t,
                    (2. - s) * t3 + (s - 3.) * t2 + 1.,
                    (s - 2.) * t3 + (3. - 2. * s) * t2 + s * t,
                    s * t3 - s * t2,
                ]
            };
            let p = [
                stops[i.saturating_sub(2)].1,
                a.1,
                b.1,
                stops[(i + 1).min(n - 1)].1,
            ];
            return std::array::from_fn(|ch| {
                (0..4).map(|j| p[j][ch] * w[j]).sum::<f32>().clamp(0., 1.)
            });
        }
        if i == 0 || i == n || k == 4 {
            return a.1;
        }
        let t = if k == 1 { t * t * (3. - 2. * t) } else { t };
        if self.mode == 0 {
            return lerp4(a.1, b.1, t);
        }
        let cvt = if self.mode == 1 {
            rgb_to_hsv
        } else {
            rgb_to_hsl
        };
        let (a, b) = (cvt(a.1), cvt(b.1));
        let d = b[0] - a[0];
        let d = match self.hue {
            0 if d > 0.5 => d - 1.,
            0 if d < -0.5 => d + 1.,
            1 if (0. ..0.5).contains(&d) => d - 1.,
            1 if (-0.5..0.).contains(&d) => d + 1.,
            2 if d > 0. => d - 1.,
            3 if d < 0. => d + 1.,
            _ => d,
        };
        let mut p = lerp4(a, b, t);
        p[0] = (a[0] + t * d).rem_euclid(1.);
        if self.mode == 1 {
            hsv_to_rgb(p)
        } else {
            hsl_to_rgb(p)
        }
    }
}

const TABLE_SIZE: usize = 256;

#[derive(Clone)]
pub(in crate::handlers::render::compositor) struct Curves {
    channels: [Curve; 4],
    film: bool,
}

impl Curves {
    pub(super) fn read(node: Record<'_>) -> Result<Self, CommandError> {
        let m = node
            .follow("storage")
            .ok_or_else(|| node_error(node, "missing RGB Curves mapping"))?;
        if m.int("flag") & (1 << 5) != 0 {
            return Err(node_error(node, "wrapped RGB curves are unsupported"));
        }
        let extrapolate = m.int("flag") & (1 << 4) != 0;
        let film = m.int("tone") == 1;
        let size = node
            .file()
            .dna()
            .find("CurveMapPoint")
            .and_then(|s| node.file().dna().structure(s))
            .map(|s| s.size)
            .ok_or_else(|| node_error(node, "missing CurveMapPoint schema"))?;
        let mut channels = Vec::with_capacity(4);
        let maps = m
            .field("cm")
            .ok_or_else(|| node_error(node, "missing RGB curves"))?;
        for cm in (0..4).filter_map(|i| maps.at(i)) {
            let count = cm.int("totpoint");
            let raw = cm
                .data("curve")
                .ok_or_else(|| node_error(node, "missing curve points"))?;
            if !(2..=2048).contains(&count) || size < 10 || raw.len() < count as usize * size {
                return Err(node_error(node, "invalid curve points"));
            }
            let points: Vec<_> = raw
                .chunks_exact(size)
                .take(count as usize)
                .map(|p| {
                    let f = |i| {
                        let b = p[i..i + 4].try_into().unwrap();
                        match node.header().endian {
                            Endian::Little => f32::from_le_bytes(b),
                            Endian::Big => f32::from_be_bytes(b),
                        }
                    };
                    let flag = match node.header().endian {
                        Endian::Little => i16::from_le_bytes([p[8], p[9]]),
                        Endian::Big => i16::from_be_bytes([p[8], p[9]]),
                    };
                    ([f(0), f(4)], flag)
                })
                .collect();
            if points.windows(2).any(|w| w[0].0[0] >= w[1].0[0])
                || points.iter().any(|p| !p.0.into_iter().all(f32::is_finite))
            {
                return Err(node_error(node, "invalid curve control points"));
            }
            channels.push(Curve::new(
                &points,
                m.float("clipr.xmin"),
                m.float("clipr.xmax"),
                extrapolate,
                false,
            ));
        }
        let mut channels: [Curve; 4] = channels
            .try_into()
            .map_err(|_| node_error(node, "missing RGB curves"))?;
        if !film {
            let (rgb, combined) = channels.split_at_mut(3);
            let combined = &combined[0];
            for c in rgb {
                for v in &mut c.table {
                    *v = combined.eval(*v);
                }
                c.slopes[0] *= combined.slopes[0];
                c.slopes[1] *= combined.slopes[1];
            }
        }
        Ok(Self { channels, film })
    }

    pub(super) fn eval(&self, p: Pixel, fac: f32, black: Pixel, white: Pixel) -> Pixel {
        let mut color = p;
        for i in 0..3 {
            color[i] = (p[i] - black[i]) / (white[i] - black[i]).max(1e-5);
        }
        let mut result = p;
        let f = fac.clamp(0., 1.);
        if self.film {
            let min = color[0].min(color[1]).min(color[2]);
            let max = color[0].max(color[1]).max(color[2]);
            let a = self.channels[3].eval(min);
            let b = self.channels[3].eval(max);
            for i in 0..3 {
                result[i] = lerp(
                    p[i],
                    if min == max {
                        a
                    } else {
                        lerp(a, b, (color[i] - min) / (max - min))
                    },
                    f,
                );
            }
        } else {
            for i in 0..3 {
                result[i] = lerp(p[i], self.channels[i].eval(color[i]), f);
            }
        }
        result
    }
}

/// Forward differences reproduce Blender's sampled Bezier polyline, including its endpoints.
fn bezier_samples(a: [f32; 2], b: [f32; 2], c: [f32; 2], d: [f32; 2]) -> [[f32; 2]; 32] {
    const STEPS: f32 = 31.;
    let t1: [f32; 2] = std::array::from_fn(|i| 3. * (b[i] - a[i]) / STEPS);
    let t2: [f32; 2] = std::array::from_fn(|i| 3. * (a[i] - 2. * b[i] + c[i]) / (STEPS * STEPS));
    let t3: [f32; 2] = std::array::from_fn(|i| (d[i] - a[i] + 3. * (b[i] - c[i])) / (STEPS * STEPS * STEPS));
    let mut position = a;
    let mut speed = std::array::from_fn::<_, 2, _>(|i| t1[i] + t2[i] + t3[i]);
    let mut accel = std::array::from_fn::<_, 2, _>(|i| 2. * t2[i] + 6. * t3[i]);
    std::array::from_fn(|_| {
        let point = position;
        for i in 0..2 {
            position[i] += speed[i];
            speed[i] += accel[i];
            accel[i] += 6. * t3[i];
        }
        point
    })
}

#[derive(Clone)]
pub(in crate::handlers::render) struct Curve {
    table: Vec<f32>,
    min: f32,
    max: f32,
    scale: f32,
    slopes: [f32; 2],
}

impl Curve {
    pub(in crate::handlers::render) fn mapping(mapping: Record<'_>, index: usize) -> Option<Self> {
        let map = mapping.field("cm")?.at(index)?;
        let points = map
            .array("curve")
            .take(map.int("totpoint").clamp(0, 2048) as usize)
            .map(|p| ([p.float("x"), p.float("y")], p.int("flag") as i16))
            .collect::<Vec<_>>();
        if points.len() < 2
            || points.windows(2).any(|w| w[0].0[0] >= w[1].0[0])
            || points
                .iter()
                .any(|p| !p.0[0].is_finite() || !p.0[1].is_finite())
        {
            return None;
        }
        let [min, max] = [mapping.float("clipr.xmin"), mapping.float("clipr.xmax")];
        Some(Self::new(
            &points,
            min,
            max,
            mapping.int("flag") & (1 << 4) != 0,
            mapping.int("flag") & (1 << 5) != 0,
        ))
    }
    fn new(points: &[([f32; 2], i16)], min: f32, max: f32, extend: bool, wrap: bool) -> Self {
        let end = points.len() - 1;
        let min = min.min(points[0].0[0]);
        let max = max.max(points[end].0[0]);
        let span = max - min;
        let shift = |[x, y]: [f32; 2], offset| [x + offset, y];
        let mut handles = Vec::with_capacity(points.len());
        let diff = |a: [f32; 2], b: [f32; 2]| [a[0] - b[0], a[1] - b[1]];
        let add = |a: [f32; 2], b: [f32; 2], s| [a[0] + s * b[0], a[1] + s * b[1]];
        let len = |[x, y]: [f32; 2]| (x * x + y * y).sqrt();
        for i in 0..=end {
            let (p, flags) = points[i];
            let prev = i.checked_sub(1).map(|j| points[j].0)
                .or_else(|| wrap.then(|| shift(points[end].0, -span)));
            let next = points.get(i + 1).map(|p| p.0)
                .or_else(|| wrap.then(|| shift(points[0].0, span)));
            let reflected = |q: [f32; 2]| [2. * p[0] - q[0], 2. * p[1] - q[1]];
            let d0 = diff(p, prev.unwrap_or_else(|| reflected(points[1].0)));
            let d1 = diff(next.unwrap_or_else(|| reflected(points[end - 1].0)), p);
            let nonzero_len = |v| { let l = len(v); if l == 0. { 1. } else { l } };
            let (l0, l1) = (nonzero_len(d0), nonzero_len(d1));
            let t = std::array::from_fn(|j| d1[j] / l1 + d0[j] / l0);
            let l = len(t) * 2.5614;
            let mut h = if flags & 2 != 0 {
                [add(p, d0, -1. / 3.), add(p, d1, 1. / 3.)]
            } else if l > 0. {
                [add(p, t, -l0 / l), add(p, t, l1 / l)]
            } else {
                [p; 2]
            };
            if flags & 4 != 0 && let (Some(prev), Some(next)) = (prev, next) {
                if d0[1] * d1[1] <= 0. {
                    h[0][1] = p[1];
                    h[1][1] = p[1];
                } else if d0[1] > 0. {
                    h[0][1] = h[0][1].max(prev[1]);
                    h[1][1] = h[1][1].min(next[1]);
                } else {
                    h[0][1] = h[0][1].min(prev[1]);
                    h[1][1] = h[1][1].max(next[1]);
                }
            }
            handles.push(h);
        }
        if end > 1 && !wrap {
            for (i, neighbor, hi, side) in [(0, 1, 1, 1.), (end, end - 1, 0, -1.)] {
                if points[i].1 & 6 != 0 {
                    continue;
                }
                let p = points[i].0;
                let mut delta = diff(handles[neighbor][1 - hi], p);
                delta[0] = side * (side * delta[0]).max(0.);
                if len(delta) > f32::EPSILON {
                    let ratio = len(diff(handles[i][hi], p)) / len(delta);
                    handles[i][hi] = add(p, delta, ratio);
                    handles[i][1 - hi] = add(p, delta, -ratio);
                }
            }
        }
        let slopes = if extend {
            [(0, 0), (end, 1)].map(|(i, j)| {
                let d = diff(handles[i][j], points[i].0);
                if d[0] != 0. { d[1] / d[0] } else { 0. }
            })
        } else {
            [0.; 2]
        };
        let segments = usize::from(wrap);
        let mut samples = (0..end + 2 * segments).flat_map(|i| {
            let (a, b, mut ah, mut bh) = if wrap && i == 0 {
                (shift(points[end].0, -span), points[0].0, shift(handles[end][1], -span), handles[0][0])
            } else if wrap && i == end + 1 {
                (points[end].0, shift(points[0].0, span), handles[end][1], shift(handles[0][0], span))
            } else {
                let i = i - segments;
                (points[i].0, points[i + 1].0, handles[i][1], handles[i + 1][0])
            };
            let w = (ah[0] - a[0]).abs() + (b[0] - bh[0]).abs();
            if w > b[0] - a[0] {
                let f = (b[0] - a[0]) / w;
                ah = add(a, diff(ah, a), f);
                bh = add(b, diff(bh, b), f);
            }
            bezier_samples(a, ah, bh, b)
        });
        let first = samples.next().expect("curve has a segment");
        let (mut left, mut right) = (first, samples.next().expect("segment is sampled"));
        let step = span / TABLE_SIZE as f32;
        let table = (0..=TABLE_SIZE).map(|i| {
            let x = min + step * i as f32;
            while x >= right[0] {
                let Some(next) = samples.next() else { break };
                (left, right) = (right, next);
            }
            if !wrap && (x <= first[0] || x >= right[0]) {
                let (edge, slope) = if x <= first[0] { (first, slopes[0]) } else { (right, slopes[1]) };
                if (x - edge[0]).abs() <= 1e-6 { edge[1] } else { edge[1] + (x - edge[0]) * slope }
            } else {
                let span = right[0] - left[0];
                let f = if span > f32::EPSILON { (right[0] - x) / span } else { 0. };
                f * left[1] + (1. - f) * right[1]
            }
        }).collect();
        Self { table, min, max: min + step * TABLE_SIZE as f32, scale: step.recip(), slopes }
    }

    pub(in crate::handlers::render) fn eval(&self, x: f32) -> f32 {
        if x < self.min {
            return self.table[0] + (x - self.min) * self.slopes[0];
        }
        if x >= self.max {
            return self.table[TABLE_SIZE] + (x - self.max) * self.slopes[1];
        }
        let x = (x - self.min) * self.scale;
        let i = (x as usize).min(TABLE_SIZE - 1);
        lerp(self.table[i], self.table[i + 1], x - i as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_render_gauge_curve_keeps_stock_sampled_endpoint() {
        let points = [
            ([0., 25.], 0), ([0.1, 11.5], 2), ([0.8, 4.], 2), ([1.6, 1.9000001], 0),
            ([3.5, 0.7368421], 2), ([7., 0.4642857], 2),
        ];
        // Blender 5.3.1: CurveMapping.evaluate for the 70 mm Film Grain gauge.
        assert_eq!(Curve::new(&points, 0., 1., true, false).eval(7.), 0.46428505);
    }
}
