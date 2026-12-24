use super::*;

pub(super) fn trs(loc: Vec3, rot: Vec3, scale: Vec3) -> Mat4 {
    Mat4::from_scale_rotation_translation(
        scale,
        Quat::from_euler(EulerRot::XYZ, rot.x, rot.y, rot.z),
        loc,
    )
}
pub(super) fn rand_components(m: Value<'_>, name: &str, index: usize, uniform: bool) -> [Vec3; 3] {
    let seed = (m.int("seed") as u32)
        .wrapping_add(deform::hash_name(name))
        .wrapping_add(deform::hash_name(m.string("modifier.name")));
    let offset = deform::mix_seed(seed, 0) as f32 / u32::MAX as f32;
    let halton = |base| {
        let mut n = index;
        let mut factor = 1.;
        let mut result = 0.;
        while n > 0 {
            factor /= base as f64;
            result += (n % base) as f64 * factor;
            n /= base;
        }
        result
    };
    let u = [2, 3, 7].map(halton);
    [0, 1, 2].map(|channel| {
        let mut r = u.map(|x| {
            let q = ((2. * x - 1. + f64::from(offset)) % 1.) as f32;
            ((q * 12.9898 + channel as f32 * 78.233).sin() * 43758.5453) % 1.
        });
        if uniform && channel == 2 {
            r = [r[0]; 3];
        }
        Vec3::from_array(r)
    })
}
pub(super) fn offset(
    m: Value<'_>,
    name: &str,
    s: &mut Stroke,
    index: usize,
    curves: usize,
    layer: usize,
    layers: usize,
    materials: usize,
    weight: impl Fn(&Point) -> f32,
) {
    let v = |field| Vec3::from_array(m.floats(field));
    let a = [v("stroke_loc"), v("stroke_rot"), v("stroke_scale")];
    let b = [v("loc"), v("rot"), v("scale")];
    let has_a = a != [Vec3::ZERO; 3];
    let has_b = b != [Vec3::ZERO; 3];
    if !has_a && !has_b {
        return;
    }
    let factors = if has_a {
        let mode = m.int("offset_mode");
        if mode == 0 {
            rand_components(m, name, index, m.int("flag") & 1 != 0)
        } else {
            let (size, i) = match mode {
                1 => (layers, layer as i64),
                2 => (materials, i64::from(s.material_index)),
                _ => (curves, index as i64),
            };
            let size = size as i64;
            let step = m.int("stroke_step").max(1);
            let f = if size > 0 {
                (size - ((i / step + m.int("stroke_start_offset") % size) % size) * step % size - 1)
                    as f32
                    / size as f32
            } else {
                0.
            };
            [Vec3::splat(f); 3]
        }
    } else {
        [Vec3::ZERO; 3]
    };
    for p in &mut s.points {
        let w = weight(p);
        if has_a {
            p.xyz = trs(
                a[0] * factors[0] * w,
                a[1] * factors[1] * w,
                Vec3::ONE + a[2] * factors[2] * w,
            )
            .transform_point3(p.xyz);
        }
        if has_b {
            let scale = Vec3::ONE + b[2] * w;
            p.xyz = trs(b[0] * w, b[1] * w, scale).transform_point3(p.xyz);
            p.radius *= scale.abs().element_sum() / 3.;
        }
    }
}

pub(crate) struct Curve {
    /// Samples from Blender's per-segment Bezier polyline lookup (32 per side).
    points: Vec<Vec2>,
    extend: bool,
}
impl Curve {
    pub(crate) fn read(v: Value<'_>) -> Option<Self> {
        let map = v.field("cm")?.at(0)?;
        let n = map.int("totpoint").clamp(0, 4096) as usize;
        let raw = map
            .array("curve")
            .take(n)
            .map(|p| (Vec2::new(p.float("x"), p.float("y")), p.int("flag")))
            .collect::<Vec<_>>();
        if raw.len() < 2 || raw.iter().any(|(p, _)| !p.is_finite()) {
            return None;
        }
        let n = raw.len();
        let wrap = v.int("flag") & 32 != 0;
        let width = (raw[n - 1].0.x.max(v.float("clipr.xmax"))
            - raw[0].0.x.min(v.float("clipr.xmin")))
        .max(f32::EPSILON);
        let shift = Vec2::new(width, 0.);
        let mut handles = Vec::with_capacity(n);
        for i in 0..n {
            let (p, flag) = raw[i];
            let prev = if i > 0 {
                raw[i - 1].0
            } else if wrap {
                raw[n - 1].0 - shift
            } else {
                2. * p - raw[1].0
            };
            let next = if i + 1 < n {
                raw[i + 1].0
            } else if wrap {
                raw[0].0 + shift
            } else {
                2. * p - raw[n - 2].0
            };
            let a = p - prev;
            let b = next - p;
            let (mut l, mut r) = if flag & 2 != 0 {
                (p - a / 3., p + b / 3.)
            } else {
                let t =
                    (a.normalize_or_zero() + b.normalize_or_zero()).normalize_or_zero() / 2.5614;
                (p - t * a.length(), p + t * b.length())
            };
            if flag & 4 != 0 && i > 0 && i + 1 < n {
                if a.y * b.y <= 0. {
                    l.y = p.y;
                    r.y = p.y;
                } else {
                    l.y = l.y.clamp(prev.y.min(p.y), prev.y.max(p.y));
                    r.y = r.y.clamp(p.y.min(next.y), p.y.max(next.y));
                }
            }
            handles.push([l, p, r]);
        }
        if n > 2 && !wrap {
            for (i, j, near, far) in [(0, 1, 2, 0), (n - 1, n - 2, 0, 2)] {
                if raw[i].1 & 6 != 0 {
                    continue;
                }
                let p = raw[i].0;
                let mut aim = handles[j][far];
                aim.x = if i == 0 {
                    aim.x.max(p.x)
                } else {
                    aim.x.min(p.x)
                };
                let d = (aim - p).normalize_or_zero() * (handles[i][near] - p).length();
                if d != Vec2::ZERO {
                    handles[i][near] = p + d;
                    handles[i][far] = p - d;
                }
            }
        }
        let mut points = Vec::with_capacity((n + usize::from(wrap) * 2 - 1) * 32);
        let range = if wrap { 0..n + 1 } else { 1..n };
        for i in range {
            let [_, a, mut p] =
                handles[(i + n - 1) % n].map(|v| if i == 0 { v - shift } else { v });
            let [mut q, b, _] = handles[i % n].map(|v| if i == n { v + shift } else { v });
            let span = b.x - a.x;
            let l = (p.x - a.x).abs() + (b.x - q.x).abs();
            if l > span && l > 0. {
                let scale = (span / l).max(0.);
                p = a + (p - a) * scale;
                q = b + (q - b) * scale;
            }
            for j in 0..32 {
                let t = j as f32 / 31.;
                let u = 1. - t;
                points.push(
                    a * (u * u * u) + p * (3. * u * u * t) + q * (3. * u * t * t) + b * (t * t * t),
                );
            }
        }
        Some(Self {
            points,
            extend: v.int("flag") & 16 != 0,
        })
    }
    pub(crate) fn at(&self, x: f32) -> f32 {
        let i = self.points.partition_point(|p| p.x <= x);
        let a = self.points[i.saturating_sub(1)];
        let b = self.points[i.min(self.points.len() - 1)];
        if a.x == b.x {
            if !self.extend {
                return a.y;
            }
            let other = if i == 0 {
                self.points[1]
            } else {
                self.points[self.points.len() - 2]
            };
            if other.x == a.x {
                return a.y;
            }
            return a.y + (other.y - a.y) * (x - a.x) / (other.x - a.x);
        }
        a.y + (b.y - a.y) * (x - a.x) / (b.x - a.x)
    }
}
