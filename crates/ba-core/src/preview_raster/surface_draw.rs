use super::*;

fn shade(mut n: Vec3, s: &Settings) -> [u8; 4] {
    n = n.normalize_or_zero();
    if n.z < 0. {
        n = -n;
    }
    let light = n.dot(Vec3::new(-0.39, 0.62, 0.68)).max(0.);
    let mut value = 0.43 + 0.51 * light + 0.06 * n.y;
    if s.shading == Shading::Matcap {
        let gloss = n.dot(Vec3::new(-0.21, 0.32, 0.923)).max(0.);
        value += 0.36 * gloss.powi(32) + 0.25 * (1. - n.z).powi(3);
    }
    let [r, g, b] = s.clay.map(|c| (c as f32 * value + 0.5) as u8);
    [r, g, b, 255]
}

pub(super) struct Triangle {
    min: [usize; 2],
    max: [usize; 2],
    pub(super) dx: Vec3,
    pub(super) dy: Vec3,
    pub(super) base: Vec3,
    pub(super) depth: Vec3,
    pub(super) normals: [Vec3; 3],
    pub(super) smooth: bool,
    pub(super) material: u32,
}
impl Triangle {
    pub(super) fn new(
        p: [Vec2; 3],
        z: [f32; 3],
        n: [Vec3; 3],
        smooth: bool,
        material: u32,
    ) -> Option<Self> {
        let area = (p[1] - p[0]).perp_dot(p[2] - p[0]);
        if !area.is_finite() || area.abs() < 1e-8 {
            return None;
        }
        let min = p[0].min(p[1]).min(p[2]).floor().as_usizevec2().to_array();
        let max = p[0].max(p[1]).max(p[2]).ceil().as_usizevec2().to_array();
        let grad = [0, 1, 2].map(|i| (p[(i + 2) % 3] - p[(i + 1) % 3]).perp() / area);
        let dx = Vec3::from_array(grad.map(|g| g.x));
        let dy = Vec3::from_array(grad.map(|g| g.y));
        let base =
            Vec3::from_array([0, 1, 2].map(|i| grad[i].dot(Vec2::splat(0.5) - p[(i + 1) % 3])));
        Some(Self { min, max, dx, dy, base, depth: Vec3::from_array(z), normals: n, smooth, material })
    }

    pub(super) fn bounds(&self) -> ([usize; 2], [usize; 2]) {
        (self.min, self.max)
    }
}

pub(super) struct Shade {
    threshold: Vec3,
    flat: [u8; 4],
}

impl Shade {
    pub(super) fn new(tri: &Triangle, wire: [bool; 3], s: &Settings) -> Self {
        let width = if s.ssaa { 2.5 } else { 1.25 };
        let threshold = Vec3::from_array([0, 1, 2].map(|i| {
            if wire[i] { Vec2::new(tri.dx[i], tri.dy[i]).length() * width } else { -1. }
        }));
        let flat = if tri.smooth { [0; 4] } else { shade(tri.normals[0], s) };
        Self { threshold, flat }
    }
}

struct Band<'a> {
    width: usize,
    y: usize,
    rgba: &'a mut [[u8; 4]],
    z: &'a mut [f32],
}

impl Band<'_> {
    fn paint(&mut self, triangles: &[Triangle], shades: &[Shade], s: &Settings) {
        self.z.fill(f32::NEG_INFINITY);
        let [r, g, b] = s.ink;
        let ink = [r, g, b, 255];
        for (t, style) in triangles.iter().zip(shades) {
            let (min, max) = t.bounds();
            let end = max[1].min(self.y + self.z.len() / self.width);
            for y in min[1].max(self.y)..end {
                let row = (y - self.y) * self.width;
                let start = t.base + t.dy * y as f32;
                for x in min[0]..max[0].min(self.width) {
                    let bary = start + t.dx * x as f32;
                    if bary.min_element() < -0.000001 {
                        continue;
                    }
                    let d = bary.dot(t.depth);
                    let i = row + x;
                    if d <= self.z[i] {
                        continue;
                    }
                    self.z[i] = d;
                    self.rgba[i] = if s.preset == Preset::Wireframe && bary.cmplt(style.threshold).any()
                    {
                        ink
                    } else if t.smooth {
                        let [a, b, c] = t.normals;
                        shade(a * bary.x + b * bary.y + c * bary.z, s)
                    } else {
                        style.flat
                    };
                }
            }
        }
    }
}
pub(super) fn band(
    tris: (&[Triangle], &[Shade]),
    s: &Settings,
    perspective: bool,
    y: usize,
    color: &mut [[u8; 4]],
    depth: &mut [f32],
) {
    let axial = |z: f32| {
        if z == f32::NEG_INFINITY {
            f32::INFINITY
        } else if perspective {
            1. / z
        } else {
            -z
        }
    };
    if !s.ssaa {
        Band {
            width: s.width,
            y,
            rgba: color,
            z: depth,
        }
        .paint(tris.0, tris.1, s);
        depth.iter_mut().for_each(|d| *d = axial(*d));
        return;
    }
    let mut samples = vec![s.background; color.len() * 4];
    let mut z = vec![0.; samples.len()];
    let w = s.width * 2;
    Band {
        width: w,
        y: y * 2,
        rgba: &mut samples,
        z: &mut z,
    }
    .paint(tris.0, tris.1, s);
    for (i, p) in color.iter_mut().enumerate() {
        let k = (i / s.width) * 2 * w + (i % s.width) * 2;
        let ids = [k, k + 1, k + w, k + w + 1];
        let mut alpha = 0u32;
        let mut rgb = [0u32; 3];
        let mut best = f32::NEG_INFINITY;
        for j in ids {
            best = best.max(z[j]);
            let a = samples[j][3] as u32;
            alpha += a;
            for (v, c) in rgb.iter_mut().zip(samples[j]) {
                *v += a * c as u32;
            }
        }
        depth[i] = axial(best);
        if alpha > 0 {
            let [r, g, b] = rgb.map(|v| ((v + alpha / 2) / alpha) as u8);
            *p = [r, g, b, ((alpha + 2) / 4) as u8];
        }
    }
}
