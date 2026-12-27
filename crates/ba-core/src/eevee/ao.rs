//! EEVEE horizon-slice ambient occlusion, using the 32-sector visibility mask.
use super::{Surface, radical_inverse, screen::{self, Depth, HiZ, Ray, ThicknessEstimate}, trace::Projection};
use glam::{Vec2, Vec3, Vec4};
use std::f32::consts::{FRAC_1_PI, FRAC_PI_2, PI};

#[derive(Clone, Copy)]
pub(crate) struct AoOptions {
    slices: u32,
    steps: u32,
    lod_factor: f32,
    angle_bias: f32,
    thickness: f32,
    distance: f32,
}

impl AoOptions {
    pub(crate) fn read(scene: ba_blend::Value<'_>, layer: Option<ba_blend::Value<'_>>) -> Self {
        Self {
            slices: scene.field("eevee.fast_gi_ray_count").map_or(2, |v| v.int("").max(1) as u32),
            steps: scene.field("eevee.fast_gi_step_count").map_or(8, |v| v.int("").max(1) as u32),
            lod_factor: (1. - scene.field("eevee.fast_gi_quality").map_or(0.25, |v| v.float(""))) * 0.2,
            angle_bias: 1. / (1. - scene.field("eevee.fast_gi_bias").map_or(0.05, |v| v.float(""))).max(1e-8),
            thickness: scene.field("eevee.fast_gi_thickness_near").map_or(0.1, |v| v.float("")),
            distance: layer.and_then(|l| l.field("eevee.ambient_occlusion_distance")).map_or(10., |v| v.float("")),
        }
    }
}

pub(super) struct Occlusion<'a> {
    options: AoOptions,
    view: Projection<'a>,
    size: [usize; 2],
    depth: Depth,
    rng: Vec4,
    radius: f32,
}

impl<'a> Occlusion<'a> {
    pub fn new(mut options: AoOptions, view: Projection<'a>, size: [usize; 2], sample: u32) -> Self {
        let pixel = view.raster.pixel_scale().recip();
        let radius = pixel.length() * 4. * (64. / options.steps as f32).sqrt();
        if options.distance <= 0. {
            let half_extent = pixel * Vec2::new(size[0] as f32, size[1] as f32) * 0.5;
            let extent = if view.orthographic { half_extent } else { half_extent * view.clip[1] };
            options.distance = 2. * extent.extend((view.clip[1] - view.clip[0]) * 0.5).length();
        }
        let [x, y, z] = [5, 7, 3].map(|base| radical_inverse(sample + 1, base));
        Self { options, view, size, depth: Depth::new(view), rng: Vec4::new(x,y,z,x), radius }
    }

    pub fn sample(&self, index: usize, surface: &Surface, hiz: &HiZ) -> f32 {
        let [width,height] = self.size;
        let noise = (screen::blue_noise(index % width,height-1-index/width) + self.rng).fract();
        let p = Vec3::from_array(surface.view);
        let v = if self.view.orthographic { Vec3::Z } else { (self.view.shift-p).normalize_or_zero() };
        let n = Vec3::from_array(surface.normal);
        let n = if n.dot(v) < 0. { -n } else { n };
        let o = self.options;
        let span = (2*o.slices) as f32;
        let mut v_dir = screen::circle(noise.x / span);
        let mut total_weight = 0.;
        let mut total_visibility = 0.;
        for slice in 0..o.slices {
            if o.slices > 2 { v_dir = screen::circle((slice as f32 + noise.x) / span); }
            let b = v.cross(v_dir.extend(0.)).normalize_or_zero();
            let t = b.cross(v);
            let projected = n - b*n.dot(b);
            let length = projected.length();
            if length == 0. { continue; }
            let projected = projected / length;
            let n_angle = acos_fast(projected.dot(v))*projected.dot(t).signum()
                + (noise.z - 0.5)*(PI/32.)*o.angle_bias;
            let mut mask = 0_u32;
            for sign in [1.,-1.] {
                let ray = Ray::new(self.view,self.depth,p,p + (v_dir*sign*o.distance).extend(0.),self.size);
                let mut estimator = ThicknessEstimate::new(p.z);
                for j in 0..o.steps {
                    let time = 1. + ((j as f32 + noise.y) / o.steps as f32).powi(2)*ray.max_time;
                    let lod = (time * o.lod_factor).log2();
                    let xy = (ray.origin + ray.direction*time).truncate();
                    let z = hiz.at(xy,(noise.w + lod).floor());
                    if z == 1. { continue; }
                    let min_thickness = self.depth.thickness(self.depth.axial(z),self.radius,o.thickness);
                    let thickness = estimator.sample(z,time,min_thickness);
                    let mut front = (screen::view_position(self.view,self.depth,xy,z + 2.*2.4e-7)-p) / o.distance;
                    let mut back = (screen::view_position(self.view,self.depth,xy,z + thickness)-p) / o.distance;
                    let max_distance = screen::sqrt_fast((1. - front.truncate().length_squared()).clamp(0.,1.));
                    front.z = front.z.clamp(-max_distance,max_distance);
                    back.z = back.z.clamp(-max_distance,max_distance);
                    if front.z == back.z { continue; }
                    let a = acos_fast(front.normalize_or_zero().dot(v));
                    let b = acos_fast(back.normalize_or_zero().dot(v)).max(a);
                    let pair = if sign > 0. { Vec2::new(a,b) } else { Vec2::new(-b,-a) };
                    mask |= angle_mask((pair - n_angle)*o.angle_bias);
                }
            }
            total_visibility += visible(mask) * length;
            total_weight += length;
            v_dir = v_dir.perp();
        }
        if total_weight > 0. { (total_visibility / total_weight).clamp(0.,1.) } else { 0. }
    }
}

fn acos_fast(x: f32) -> f32 {
    let a = x.abs().min(1.);
    let result = (FRAC_PI_2 - 0.156583*a) * screen::sqrt_fast(1. - a);
    if x >= 0. { result } else { PI - result }
}

fn angle_mask(theta: Vec2) -> u32 {
    let ratio = (theta*FRAC_1_PI + 0.5).clamp(Vec2::ZERO,Vec2::ONE);
    let start = (32.*ratio.x) as u32;
    let count = (32.*(ratio.y-ratio.x)).ceil() as u32;
    if start == 32 || count == 0 { 0 }
    else if count >= 32 { u32::MAX }
    else { ((1_u32 << count)-1) << start }
}

fn visible(mask: u32) -> f32 {
    const GROUPS: [u32; 4] = [0xf000000f, 0x0f0000f0, 0x00f00f00, 0x000ff000];
    const WEIGHTS: [f32; 4] = [0.0095061, 0.0270951, 0.0405571, 0.0478421];
    (1. - GROUPS.into_iter().zip(WEIGHTS).map(|(group,w)| (mask & group).count_ones() as f32 * w).sum::<f32>()).clamp(0.,1.)
}
