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

pub(super) type Bounds = ([usize; 2], [usize; 2]);

pub(super) struct Edges {
    pub(super) bounds: Bounds,
    pub(super) dx: Vec3,
    pub(super) dy: Vec3,
    pub(super) base: Vec3,
}

impl Edges {
    pub(super) fn new([a,b,c]: [Vec2; 3], area: f32, padding: usize) -> Option<Self> {
        if !area.is_finite() || area.abs() < 1e-8 {
            return None;
        }
        let min = a.min(b).min(c).floor().as_usizevec2().to_array().map(|n| n.saturating_sub(padding));
        let max = a.max(b).max(c).ceil().as_usizevec2().to_array().map(|n| n.saturating_add(padding));
        let (ga,gb,gc) = ((c-b).perp()/area, (a-c).perp()/area, (b-a).perp()/area);
        let half = Vec2::splat(0.5);
        Some(Self {
            bounds:(min,max),
            dx:Vec3::new(ga.x,gb.x,gc.x),
            dy:Vec3::new(ga.y,gb.y,gc.y),
            base:Vec3::new(ga.dot(half-b),gb.dot(half-c),gc.dot(half-a)),
        })
    }

    pub(super) fn row(&self, y: usize, offset: Vec2) -> Vec3 {
        self.base + self.dy * (y as f32 + offset.y) + self.dx * offset.x
    }
}

pub(super) struct Triangle {
    pub(super) edges: Edges,
    pub(super) depth: Vec3,
    pub(super) normals: [Vec3; 3],
    pub(super) smooth: bool,
    pub(super) covered_samples: u8,
    pub(super) solid_samples: u8,
    pub(super) material: u32,
}

pub(super) struct Shade {
    threshold: Vec3,
    flat: [u8; 4],
}

impl Shade {
    pub(super) fn new(tri: &Triangle, wire: [bool; 3], s: &Settings) -> Self {
        let width = if s.ssaa { 2.5 } else { 1.25 };
        let threshold = Vec3::from_array([0, 1, 2].map(|i| {
            if wire[i] { Vec2::new(tri.edges.dx[i], tri.edges.dy[i]).length() * width } else { -1. }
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
            let (min, max) = t.edges.bounds;
            let end = max[1].min(self.y + self.z.len() / self.width);
            for y in min[1].max(self.y)..end {
                let row = (y - self.y) * self.width;
                let start = t.edges.base + t.edges.dy * y as f32;
                for x in min[0]..max[0].min(self.width) {
                    let bary = start + t.edges.dx * x as f32;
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
