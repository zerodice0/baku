use super::{Point, Stroke};
use ba_blend::Value;
use glam::{Vec3, Vec4};

#[derive(Clone, Copy)]
pub(super) enum Placement {
    Points,
    Count(f32),
    Density(f32),
    Radius(f32),
}
impl Placement {
    pub(super) fn read(mat: Option<Value<'_>>) -> Self {
        let Some(mat) = mat else { return Self::Points };
        match mat.int("placement_mode") {
            1 => Self::Radius(50. / mat.float("placement_radius_spacing").max(1e-5)),
            2 => Self::Density(mat.float("placement_density").max(0.)),
            _ => match mat.int("placement_count") {
                0 | 1 => Self::Points,
                n => Self::Count(n.max(0) as f32),
            },
        }
    }
}

/// Uniform radii reduce to linear arc length. For a taper, Blender uses the
/// ratio between adjacent tangent circles and distributes radii geometrically.
fn radius_spacing(length: f32, r0: f32, r1: f32) -> (f32, Option<(f32, f32)>) {
    if r0 <= 0. || length <= 0. {
        return (0., None);
    }
    let step = r1 - r0;
    if step.abs() < length * 0.001 {
        return (length / r0, None);
    }
    let ratio = (length + step) / (length - step);
    if ratio <= 0. || r1 <= 0. || length == step {
        return (0., None);
    }
    let count = 2. * (r1 / r0).ln() / ratio.ln();
    (count, Some((r0 / step, ratio)))
}

pub(super) fn generate(stroke: &mut Stroke, available: usize) -> Option<usize> {
    let n = stroke.points.len();
    if n < 2 || matches!(stroke.placement, Placement::Points) {
        for (i, p) in stroke.points.iter_mut().enumerate() {
            p.u = i as f32 * stroke.u_scale + stroke.u_translation;
        }
        return Some(0);
    }
    let mut points = Vec::new();
    let mut start = stroke.u_translation;
    for i in 0..n - 1 + usize::from(stroke.cyclic && n > 2) {
        let a = &stroke.points[i];
        let b = &stroke.points[(i + 1) % n];
        let length = a.xyz.distance(b.xyz);
        let (len, curve, density) = match stroke.placement {
            Placement::Count(density) => (stroke.u_scale, None, density),
            Placement::Density(density) => (length * stroke.u_scale, None, density),
            Placement::Radius(density) => {
                let (l, c) = radius_spacing(length, a.radius, b.radius);
                (l, c, density)
            }
            Placement::Points => unreachable!(),
        };
        let end = start + len;
        let (lo, hi) = (start * density, end * density);
        if !lo.is_finite()
            || !hi.is_finite()
            || lo.abs() > i32::MAX as f32
            || hi.abs() > i32::MAX as f32
        {
            return None;
        }
        if hi > lo {
            let (first, last) = (lo.ceil() as i32, hi.ceil() as i32);
            let count = (i64::from(last) - i64::from(first)) as usize;
            if count > available - points.len() {
                return None;
            }
            for index in first..last {
                let offset = index as f32 / density - start;
                let t = curve.map_or(offset / len, |(factor, ratio)| {
                    factor * (ratio.powf(offset * 0.5) - 1.)
                });
                let mut p: Point = a.mix(b, t.clamp(0., 1.));
                // Blender uses the first vertex color and rotation for dots in
                // this segment; positions and radii interpolate between endpoints.
                p.color = a.color;
                p.opacity = a.opacity;
                p.rotation = a.rotation;
                p.u = index as f32;
                points.push(p);
            }
        }
        start = end;
    }
    stroke.overlap = true;
    stroke.points = points;
    Some(stroke.points.len())
}

#[derive(Clone, Copy, Default)]
pub(super) struct Random {
    amount: [f32; 6],
    rate: f32,
}
impl Random {
    pub(super) fn read(mat: Option<Value<'_>>) -> Self {
        let Some(m) = mat.filter(|m| m.int("flag") & 32768 != 0) else {
            return Self::default();
        };
        Self {
            amount: ["size", "strength", "rotation", "hue", "saturation", "value"].map(|n| {
                let value = m.float(&format!("random_{n}_factor")).clamp(0., 1.);
                (value * 65535.).round() / 65535.
            }),
            rate: m.float("random_noise_scale"),
        }
    }
    pub(super) fn at(self, i: f32) -> Variation {
        let [size, strength, rotation, hue, saturation, value] = self.amount;
        let x = i.trunc() * self.rate;
        let n = |offset, factor| {
            if factor > 0. {
                noise(x + offset) * factor
            } else {
                0.
            }
        };
        Variation {
            scale: 1. - n(18559.853, size),
            rotation: (2. * n(69637.532, rotation) - rotation) * std::f32::consts::PI,
            hue: n(97715.184, hue) - hue * 0.5,
            saturation: 1. + 2. * n(16430.953, saturation) - saturation,
            value: 1. + 2. * n(86191.195, value) - value,
            alpha: 1. + n(68916.135, strength) - strength,
            hsv: hue > 0. || saturation > 0. || value > 0.,
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct Variation {
    pub scale: f32,
    pub rotation: f32,
    hue: f32,
    saturation: f32,
    value: f32,
    alpha: f32,
    hsv: bool,
}
impl Variation {
    pub(super) fn shade(self, c: Vec4) -> Vec4 {
        let rgb = if self.hsv {
            let rgb = c.truncate();
            let high = rgb.max_element();
            let low = rgb.min_element();
            let range = high - low;
            let h = if range == 0. {
                0.
            } else if high == rgb.x {
                (rgb.y - rgb.z) / range
            } else if high == rgb.y {
                2. + (rgb.z - rgb.x) / range
            } else {
                4. + (rgb.x - rgb.y) / range
            };
            let h = (h / 6. + self.hue).rem_euclid(1.) * 6.;
            let v = (high * self.value).clamp(0., 1.);
            let s = if high == 0. {
                0.
            } else {
                (range / high * self.saturation).clamp(0., 1.)
            };
            let a = v * (1. - s);
            let b = v * (1. - s * h.fract());
            let d = v * (1. - s * (1. - h.fract()));
            Vec3::from_array(match h as u32 {
                0 => [v, d, a],
                1 => [b, v, a],
                2 => [a, v, d],
                3 => [a, b, v],
                4 => [d, a, v],
                _ => [v, a, b],
            })
        } else {
            c.truncate()
        };
        rgb.extend(c.w * self.alpha)
    }
}
fn noise(x: f32) -> f32 {
    fn hash(n: i32) -> f32 {
        let mut a = 0xdeadbf00u32.wrapping_add(n as u32);
        let mut b = 0xdeadbf00u32;
        let mut c = 0xdeadbf00u32;
        c = (c ^ b).wrapping_sub(b.rotate_left(14));
        a = (a ^ c).wrapping_sub(c.rotate_left(11));
        b = (b ^ a).wrapping_sub(a.rotate_left(25));
        c = (c ^ b).wrapping_sub(b.rotate_left(16));
        a = (a ^ c).wrapping_sub(c.rotate_left(4));
        b = (b ^ a).wrapping_sub(a.rotate_left(14));
        c = (c ^ b).wrapping_sub(b.rotate_left(24));
        c as f32 / u32::MAX as f32
    }
    let sample = |x: f32| {
        let i = x as i32;
        let f = x - x.floor();
        let w = f * f * (3. - 2. * f);
        hash(i) * (1. - w) + hash(i.wrapping_add(1)) * w
    };
    (sample(x) + sample(x * 0.353953)) * 0.5
}
