//! Workbench's screen-space, half-resolution depth of field.
//! The circle-of-confusion gather and resolve follow Blender's Workbench DoF pass.
use super::{BLUE_NOISE, Surface};
use exr::prelude::f16;
use glam::{Vec2, Vec3, Vec4};
use rayon::prelude::*;
use std::f32::consts::{FRAC_PI_4, PI, TAU};

const MAX_COC: f32 = 100.;

pub(crate) struct Dof {
    scale: f32,
    focus: f32,
    far: f32,
    taps: [Vec3; 49],
}

impl Dof {
    pub(crate) fn new(camera: ba_scene_graph::Camera, width: u32) -> Option<Self> {
        if camera.fstop <= 0. { return None; }
        let sensor = if camera.fit == 2 { camera.sensor_y_mm } else { camera.sensor_x_mm } * 0.001;
        let lens = camera.lens_mm * 0.001;
        let aperture = 0.5 * lens / camera.fstop;
        let scale = aperture * (lens / (camera.focus_m - lens)).abs() * (width as f32 / sensor);
        let mut taps = [Vec3::ZERO; 49];
        let mut next = taps.iter_mut();
        for ring in 0_i32..=3 {
            for x in -ring..=ring {
                for y in -ring..=ring {
                    if x.abs().max(y.abs()) != ring { continue; }
                    let (x, y) = (x as f32 / 3., y as f32 / 3.);
                    let (r, mut angle) = if x > -y {
                        if x > y { (x, FRAC_PI_4 * y / x) }
                        else { (y, FRAC_PI_4 * (2. - x / y)) }
                    } else if x < y { (-x, FRAC_PI_4 * (4. + y / x)) }
                    else { (-y, if y != 0. { FRAC_PI_4 * (6. - x / y) } else { 0. }) };
                    let mut radius = r;
                    if camera.blades > 1 {
                        let blades = camera.blades as f32;
                        let sector = angle - TAU / blades * ((blades * angle + PI) / TAU).floor();
                        radius *= (PI / blades).cos() / sector.cos();
                    }
                    angle += camera.blade_rotation;
                    let (sin, cos) = angle.sin_cos();
                    *next.next().expect("square kernel") = Vec3::new(radius * cos / camera.aperture_ratio, radius * sin, r);
                }
            }
        }
        Some(Self { scale, focus: camera.focus_m, far: camera.far, taps })
    }

    fn coc(&self, z: f32) -> f32 {
        let z = if z.is_finite() { z } else { self.far };
        self.scale * (self.focus / z - 1.)
    }

    pub(in crate::eevee) fn apply(&self, scratch: &mut Scratch, size: [usize; 2], surfaces: &[Surface],
        film: &mut [[f32; 4]], iteration: u32, samples: u32,
    ) {
        let [width, height] = size;
        let half = size.map(|side| (side / 2).max(1));
        let [levels0, levels1, levels2] = &mut scratch.levels;
        levels0.resize(half);
        levels0.fill(|x, y| {
            let at = |dx: usize, dy: usize| {
                let x = (2 * x + dx).min(width - 1);
                let y = height - 1 - (2 * y + dy).min(height - 1);
                let i = y * width + x;
                let coc = self.coc(surfaces[i].axial_depth());
                (half_color(Vec4::from_array(film[i])), Vec2::new(coc, -coc))
            };
            let (color, coc) = bilateral([at(0, 0), at(1, 1), at(1, 0), at(0, 1)]);
            (half_color(color.clamp(Vec4::ZERO, Vec4::splat(3.))), coc)
        });
        levels1.downsample(levels0);
        levels2.downsample(levels1);
        let [w, h] = half;
        let inv = Vec2::new(width as f32, height as f32).recip();
        let noise_offset = iteration as f32 / samples as f32;
        let gather = |i: usize| {
            let (x, y) = (i % w, i / w);
            let position = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
            let uv = position * inv * 2.;
            let texel = (uv * Vec2::new(w as f32, h as f32)).as_usizevec2();
            let radius = levels0.coc[texel.y.min(h - 1) * w + texel.x.min(w - 1)].max_element();
            let noise = if radius > 20. {
                let intensity = (noise_offset + 52.9829189 * (position.dot(Vec2::new(0.06711056, 0.00583715))).fract()).fract().sqrt();
                let noise = BLUE_NOISE[(y % 64) * 64 + x % 64][1] as f32 / 255.;
                let theta = TAU * (half_value(noise) + noise_offset).fract();
                Vec2::from_angle(theta) * (intensity * 0.2 * (radius * 0.2 - 4.).clamp(0., 1.))
            } else { Vec2::ZERO };
            let mut value = Vec4::ZERO;
            let mut weight = 0.;
            if radius > 0. {
                for tap in &self.taps {
                    let uv = uv + (noise + tap.truncate()) * inv * radius;
                    let r = bilinear(&levels0.coc, half, uv, Vec2::lerp).max_element();
                    let w = r * smoothstep(tap.z * radius - 0.5, tap.z * radius + 0.5, r);
                    if w == 0. { continue; }
                    let lod = (((r + r.min(radius)) * 0.5 - 21.) * 0.25).min(4.);
                    let sample = if lod <= 1. { levels0.sample(uv) } else {
                        let lod = lod.log2();
                        if lod < 1. { levels0.sample(uv).lerp(levels1.sample(uv), lod) }
                        else { levels1.sample(uv).lerp(levels2.sample(uv), lod - 1.) }
                    };
                    value += sample * w;
                    weight += w;
                }
            }
            half_color(if weight > 0. { value / weight } else { levels0.sample(uv) })
        };
        scratch.blur.resize(w * h, Vec4::ZERO);
        map(&mut scratch.blur, gather);
        scratch.median.resize(w * h, Vec4::ZERO);
        map(&mut scratch.median, |i| {
            let radius = (levels0.coc[i].max_element() - 9.).clamp(0., 1.);
            if radius == 0. { return scratch.blur[i]; }
            let position = Vec2::new((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
            let inv = Vec2::new(w as f32, h as f32).recip();
            let colors: [Vec4; 9] = std::array::from_fn(|i| bilinear(&scratch.blur, half,
                (position + Vec2::new((i / 3) as f32 - 1., (i % 3) as f32 - 1.) * radius) * inv, Vec4::lerp));
            let median = |channel| {
                let mut values = colors.map(|color| color[channel]);
                *values.select_nth_unstable_by(4, f32::total_cmp).1
            };
            half_color(Vec4::from_array(std::array::from_fn(median)))
        });
        let resolve = |i: usize, dst: &mut [f32; 4]| {
            let coc = self.coc(surfaces[i].axial_depth());
            let factor = smoothstep(1., 3., coc.abs());
            if factor == 0. { return; }
            let pos = Vec2::new((i % width) as f32 + 0.5, (height - 1 - i / width) as f32 + 0.5);
            let uv = pos * 0.5 / Vec2::new(w as f32, h as f32);
            let sample = bilinear(&scratch.median, half, uv, Vec4::lerp);
            *dst = half_color(Vec4::from_array(*dst).lerp(sample, factor)).to_array();
        };
        if film.len() >= 128 * 1024 { film.par_iter_mut().enumerate().for_each(|(i, dst)| resolve(i, dst)); }
        else { film.iter_mut().enumerate().for_each(|(i, dst)| resolve(i, dst)); }
    }
}

#[derive(Default)]
pub(in crate::eevee) struct Scratch {
    levels: [Level; 3],
    blur: Vec<Vec4>,
    median: Vec<Vec4>,
}

#[derive(Default)]
struct Level {
    size: [usize; 2],
    colors: Vec<Vec4>,
    coc: Vec<Vec2>,
}

impl Level {
    fn resize(&mut self, size: [usize; 2]) {
        self.size = size;
        let [w, h] = size;
        self.colors.resize(w * h, Vec4::ZERO);
        self.coc.resize(w * h, Vec2::ZERO);
    }

    fn fill(&mut self, value: impl Fn(usize, usize) -> (Vec4, Vec2) + Sync) {
        let [w, _] = self.size;
        let update = |(i, (color, coc)): (usize, (&mut Vec4, &mut Vec2))| {
            (*color, *coc) = value(i % w, i / w);
        };
        if self.colors.len() >= 32 * 1024 {
            self.colors.par_iter_mut().zip(&mut self.coc).enumerate().for_each(update);
        } else { self.colors.iter_mut().zip(&mut self.coc).enumerate().for_each(update); }
    }

    fn downsample(&mut self, from: &Self) {
        let [w, h] = from.size;
        self.resize([(w / 2).max(1), (h / 2).max(1)]);
        self.fill(|x, y| {
            let at = |dx: usize, dy: usize| {
                let i = (2 * y + dy).min(h - 1) * w + (2 * x + dx).min(w - 1);
                (from.colors[i], from.coc[i])
            };
            let (color, coc) = bilateral([at(0, 0), at(1, 1), at(1, 0), at(0, 1)]);
            (half_color(color), coc)
        });
    }

    fn sample(&self, uv: Vec2) -> Vec4 { bilinear(&self.colors, self.size, uv, Vec4::lerp) }
}

fn half_value(value: f32) -> f32 { f16::from_f32(value).to_f32() }
fn half_color(color: Vec4) -> Vec4 { Vec4::from_array(color.to_array().map(half_value)) }

fn bilateral(samples: [(Vec4, Vec2); 4]) -> (Vec4, Vec2) {
    let maximum = samples.iter().fold(Vec2::ZERO, |max, &(_, coc)| max.max(coc));
    let mut color = [Vec4::ZERO; 2];
    let mut weight = Vec2::ZERO;
    for (rgb, coc) in samples {
        let w = Vec2::select(coc.cmpge(Vec2::ZERO),
            (Vec2::ONE - (maximum - coc).abs()).clamp(Vec2::ZERO, Vec2::ONE), Vec2::ZERO);
        color[0] += rgb * w.x;
        color[1] += rgb * w.y;
        weight += w;
    }
    let rgba = if weight.y > 0. { color[1] / weight.y } else if weight.x > 0. { color[0] / weight.x } else { Vec4::ZERO };
    let coc = (maximum * (255. / MAX_COC)).clamp(Vec2::ZERO, Vec2::splat(255.)).round() * (MAX_COC / 255.);
    (rgba, coc)
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn map<T: Send>(slice: &mut [T], f: impl Fn(usize) -> T + Sync) {
    if slice.len() >= 32 * 1024 { slice.par_iter_mut().enumerate().for_each(|(i, dst)| *dst = f(i)); }
    else { slice.iter_mut().enumerate().for_each(|(i, dst)| *dst = f(i)); }
}

fn bilinear<T: Copy>(plane: &[T], [w, h]: [usize; 2], uv: Vec2, lerp: impl Fn(T, T, f32) -> T) -> T {
    let p = (uv * Vec2::new(w as f32, h as f32) - Vec2::splat(0.5))
        .clamp(Vec2::ZERO, Vec2::new((w - 1) as f32, (h - 1) as f32));
    let a = p.as_usizevec2();
    let b = (a + 1).min(glam::USizeVec2::new(w - 1, h - 1));
    let f = p.fract();
    lerp(lerp(plane[a.y * w + a.x], plane[a.y * w + b.x], f.x),
        lerp(plane[b.y * w + a.x], plane[b.y * w + b.x], f.x), f.y)
}
