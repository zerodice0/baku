//! Screen-depth sampling shared by horizon and screen ray passes.
use super::{Surface, trace::Projection};
use glam::{Vec2, Vec3, Vec4};

pub(super) fn blue_noise(x: usize, y: usize) -> Vec4 {
    const NOISE: &[u8; 64 * 64 * 4] = include_bytes!("blue_noise.bin");
    let index = ((y & 63) * 64 + (x & 63)) * 4;
    Vec4::from_array(std::array::from_fn(|i| f32::from(NOISE[index + i]) / 256.))
}

pub(super) fn sqrt_fast(x: f32) -> f32 {
    f32::from_bits(0x1fbd1df5 + (x.max(0.).to_bits() >> 1))
}

pub(super) fn circle(random: f32) -> Vec2 {
    let phi = (random - 0.5) * std::f32::consts::TAU;
    let x = phi.cos();
    Vec2::new(x, (1. - x * x).max(0.).sqrt() * phi.signum())
}

#[derive(Clone, Copy)]
pub(super) struct Depth {
    near: f32,
    far: f32,
    orthographic: bool,
}

impl Depth {
    pub fn new(view: Projection<'_>) -> Self {
        Self { near: view.clip[0], far: view.clip[1], orthographic: view.orthographic }
    }

    pub fn device(self, axial: f32) -> f32 {
        if !axial.is_finite() { return 1.; }
        if self.orthographic { (axial - self.near) / (self.far - self.near) }
        else { self.far / (self.far - self.near) * (1. - self.near / axial) }
    }

    pub fn axial(self, z: f32) -> f32 {
        if self.orthographic { self.near + z * (self.far - self.near) }
        else { self.near * self.far / (self.far - z * (self.far - self.near)) }
    }

    pub fn thickness(self, axial: f32, radius: f32, constant: f32) -> f32 {
        if self.orthographic { (radius + constant) / (self.far - self.near) }
        else {
            let thickness = axial * radius + constant;
            (self.near * self.far / (self.far - self.near)) * thickness / (axial * (axial + thickness))
        }
    }
}

#[derive(Default)]
pub(super) struct HiZ {
    depth: Vec<f32>,
    levels: Vec<([usize; 2], usize)>,
}

impl HiZ {
    pub fn sync(&mut self, surfaces: &[Surface], size: [usize; 2], depth: Depth) {
        self.levels.clear();
        self.depth.clear();
        self.depth.extend(surfaces.iter().map(|s| depth.device(s.axial_depth())));
        let (mut size, mut start) = (size, 0);
        self.levels.push((size, start));
        while size != [1; 2] {
            let [w, h] = size;
            let reduced = [w.div_ceil(2), h.div_ceil(2)];
            let next = self.depth.len();
            for y in 0..reduced[1] {
                let top = start + 2*y*w;
                let bottom = start + (2*y+1).min(h-1)*w;
                for x in 0..reduced[0] {
                    let a = 2*x;
                    let b = (a+1).min(w-1);
                    self.depth.push(self.depth[top+a].max(self.depth[top+b])
                        .max(self.depth[bottom+a]).max(self.depth[bottom+b]));
                }
            }
            size = reduced;
            start = next;
            self.levels.push((size, start));
        }
    }

    pub fn at(&self, pixel: Vec2, level: f32) -> f32 {
        let i = (level as usize).min(self.levels.len()-1);
        let ([w, h], start) = self.levels[i];
        let s = 1. / ((1_u64 << i) as f32);
        let x = ((pixel.x*s) as usize).min(w-1);
        let y = ((pixel.y*s) as usize).min(h-1);
        self.depth[start+y*w+x]
    }
}

/// Estimate occluder thickness from the preceding depth gradients.
pub(super) struct ThicknessEstimate {
    slope: Vec2,
    depth: f32,
    time: f32,
}

impl ThicknessEstimate {
    pub fn new(depth: f32) -> Self { Self { slope: Vec2::ZERO, depth, time: 0. } }

    pub fn sample(&mut self, depth: f32, time: f32, minimum: f32) -> f32 {
        let change = depth - self.depth;
        let slope = change / (time - self.time);
        let old = self.slope;
        let connected = (old - slope).abs().cmple(Vec2::splat(old.x.abs())).all();
        self.slope = Vec2::new(slope, old.x);
        self.depth = depth;
        self.time = time;
        if connected { change.abs().max(minimum) } else { minimum }
    }
}

pub(super) struct Ray {
    pub origin: Vec3,
    pub direction: Vec3,
    pub max_time: f32,
}

impl Ray {
    /// X and Y are in pixels and Z is device depth, as in ScreenSpaceRay.
    pub fn new(view: Projection<'_>, depth: Depth, p: Vec3, end: Vec3, size: [usize; 2]) -> Self {
        let project = |v: Vec3| {
            let p = view.raster.project_view_point(v - view.shift);
            let clip_w = if view.orthographic { 1. } else { p.z };
            (p.truncate() - view.jitter).extend(depth.device(p.z) - (2.4e-7 * 3.5) / clip_w)
        };
        let origin = project(p);
        let mut delta = project(end) - origin;
        let extent = Vec2::new(size[0] as f32, size[1] as f32);
        if (delta.truncate() * 2. / extent).length_squared() < 0.00001 {
            delta.x = 0.;
            delta.y = -0.000005 * extent.y;
        }
        let span = delta.truncate().abs().max_element();
        let direction = delta / span;
        let cut = |start: f32, speed: f32, max: f32| {
            if speed > 0. { (max - start) / speed }
            else if speed < 0. { -start / speed }
            else { f32::INFINITY }
        };
        let max_time = span.min(cut(origin.x, direction.x, extent.x))
            .min(cut(origin.y, direction.y, extent.y)).min(cut(origin.z, direction.z, 1.)).max(0.);
        Self { origin, direction, max_time }
    }
}

pub(super) fn view_position(view: Projection<'_>, depth: Depth, p: Vec2, z: f32) -> Vec3 {
    let (origin, direction) = view.raster.view_ray(0, 0, p + view.jitter - Vec2::splat(0.5));
    origin + direction * depth.axial(z) + view.shift
}
