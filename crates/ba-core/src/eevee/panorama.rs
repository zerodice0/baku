//! Render panoramic films from square perspective views of the same scene.
//!
//! Projection conventions and cubemap overscan follow Blender 5.3's
//! `eevee_camera.cc` and `eevee_camera_lib.bsl.hh` (Blender Authors, GPL-2.0-or-later).
use super::{Film, Options};
use crate::preview_raster::{Camera, Projection, Surface};
use anyhow::{Result, anyhow};
use glam::{UVec2, Vec2, Vec3, Vec4};
use rayon::prelude::*;
use std::{f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU}, time::Instant};

#[derive(Clone, Copy)]
enum Lens {
    Equirectangular { min: Vec2, max: Vec2 },
    EquiangularCubemap,
    Equidistant,
    Equisolid { sensor: Vec2, focal_length: f32 },
    Polynomial { sensor: Vec2, coefficients: [f32; 5] },
    Cylindrical { min: Vec2, max: Vec2 },
    MirrorBall,
}

pub(crate) struct Panorama {
    lens: Lens,
    half_fov: f32,
    shift: Vec2,
    overscan: f32,
}

impl Panorama {
    pub(crate) fn read(data: ba_blend::Value<'_>, aspect: f32, overscan: f32) -> Self {
        let field = |name, default| data.field(name).map_or(default, |v| v.float(""));
        let fit = data.int("sensor_fit");
        let sensor_size = if fit == 2 { field("sensor_y", 32.) } else { field("sensor_x", 36.) };
        let sensor = if fit == 1 || (fit == 0 && aspect >= 1.0) {
            Vec2::new(sensor_size, sensor_size / aspect)
        } else {
            Vec2::new(sensor_size * aspect, sensor_size)
        };
        let lens = match data.int("panorama_type") {
            1 => Lens::Equidistant,
            2 => Lens::Equisolid { sensor, focal_length: field("fisheye_lens", 10.5) },
            3 => Lens::MirrorBall,
            4 => Lens::Polynomial { sensor, coefficients: [
                data.float("fisheye_polynomial_k0"), data.float("fisheye_polynomial_k1"),
                data.float("fisheye_polynomial_k2"), data.float("fisheye_polynomial_k3"),
                data.float("fisheye_polynomial_k4"),
            ] },
            5 => Lens::EquiangularCubemap,
            6 => {
                let radius = field("central_cylindrical_radius", 1.0);
                Lens::Cylindrical {
                    min: Vec2::new(field("central_cylindrical_range_u_min", -PI), field("central_cylindrical_range_v_min", -1.) / radius),
                    max: Vec2::new(field("central_cylindrical_range_u_max", PI), field("central_cylindrical_range_v_max", 1.) / radius),
                }
            }
            _ => Lens::Equirectangular {
                min: Vec2::new(field("longitude_min", -PI), field("latitude_min", -FRAC_PI_2)),
                max: Vec2::new(field("longitude_max", PI), field("latitude_max", FRAC_PI_2)),
            },
        };
        Self { lens, half_fov: field("fisheye_fov", PI) * 0.5,
            shift: Vec2::new(data.float("shiftx"), data.float("shifty")), overscan: 1.05 + overscan }
    }

    /// Local direction, in Blender camera axes (+X right, +Y up, -Z forward).
    /// UV uses the bottom-left origin of the camera film, not the image buffer.
    fn direction(&self, uv: Vec2) -> Option<Vec3> {
        let uv = uv + self.shift;
        if !matches!(self.lens, Lens::Equirectangular { .. } | Lens::Cylindrical { .. })
            && (uv.min_element() < -0.1 || uv.max_element() > 1.1) {
            return None;
        }
        let xy = uv - 0.5;
        let direction = match self.lens {
            Lens::Equirectangular { min, max } => {
                let angle = min + uv * (max - min);
                let (sin_lon, cos_lon) = angle.x.sin_cos();
                let (sin_lat, cos_lat) = angle.y.sin_cos();
                Vec3::new(sin_lon * cos_lat, sin_lat, -cos_lon * cos_lat)
            }
            Lens::Cylindrical { min, max } => {
                let angle = min + uv * (max - min);
                let (sin_lon, cos_lon) = angle.x.sin_cos();
                Vec3::new(sin_lon, angle.y, -cos_lon)
            }
            Lens::EquiangularCubemap => Vec3::new((xy.x * FRAC_PI_2).tan(), (xy.y * FRAC_PI_2).tan(), -1.),
            Lens::Equidistant => {
                let r = (xy * 2.).length();
                if r > 1. { return None; }
                fisheye(xy, r * self.half_fov)
            }
            Lens::Equisolid { sensor, focal_length } => {
                let xy = xy * sensor;
                let r = xy.length();
                let radius = r / (2. * focal_length);
                if radius > (self.half_fov * 0.5).sin() { return None; }
                fisheye(xy, 2. * radius.asin())
            }
            Lens::Polynomial { sensor, coefficients: [k0, k1, k2, k3, k4] } => {
                let xy = xy * sensor;
                let r = xy.length();
                let theta = -(k0 + r * (k1 + r * (k2 + r * (k3 + r * k4))));
                if theta.abs() > self.half_fov { return None; }
                fisheye(xy, theta)
            }
            Lens::MirrorBall => {
                let xy = xy * 2.;
                let r2 = xy.length_squared();
                if r2 > 1. { return None; }
                (xy * (2. * (1. - r2).sqrt())).extend(2. * r2 - 1.)
            }
        };
        direction.is_finite().then_some(direction)
    }

    fn film_uv(&self, d: Vec3) -> Vec2 {
        let d = d.normalize_or_zero();
        let radial = d.truncate().normalize_or_zero();
        let angle = d.truncate().length().atan2(-d.z);
        let uv = match self.lens {
            Lens::Equirectangular { min, max } =>
                (Vec2::new(d.x.atan2(-d.z), d.y.clamp(-1.,1.).asin()) - min) / (max - min),
            Lens::Cylindrical { min, max } =>
                (Vec2::new(d.x.atan2(-d.z), d.y / d.x.hypot(d.z)) - min) / (max - min),
            Lens::EquiangularCubemap =>
                Vec2::new(d.x.atan2(-d.z), d.y.atan2(-d.z)) / FRAC_PI_2 + 0.5,
            Lens::Equidistant => radial * (angle / (2. * self.half_fov)) + 0.5,
            Lens::Equisolid { sensor, focal_length } => radial * (2. * focal_length * (angle * 0.5).sin()) / sensor + 0.5,
            Lens::Polynomial { sensor, coefficients: [k0, k1, k2, k3, k4] } => {
                let mut r = (-angle - k0) / k1;
                let sign = if r < 0. { -1. } else { 1. };
                let (mut min, mut max) = (0_f32, f32::MAX);
                // Blender bounds Newton steps to the monotonic side of the fit.
                for _ in 0..20 {
                    let derivative = k1 + r * (2.*k2 + r * (3.*k3 + r * 4.*k4));
                    let step = (-angle - (k0 + r * (k1 + r * (k2 + r * (k3 + r*k4))))) / derivative;
                    let folded = derivative*k1 <= 0.;
                    if folded || step*sign < 0. { max = max.min(r*sign); } else { min = min.max(r*sign); }
                    let next = r + step;
                    let next = if folded || next*sign < min || next*sign > max { sign*0.5*(min+max) } else { next };
                    let change = (next-r).abs();
                    r = next;
                    if change < 1e-6 { break; }
                }
                radial * r / sensor + 0.5
            }
            Lens::MirrorBall => radial * (0.5 * (0.5 * (1.+d.z)).sqrt()) + 0.5,
        };
        uv - self.shift
    }

    fn active_faces(&self) -> u8 {
        match self.lens {
            Lens::Equidistant | Lens::Equisolid { .. } | Lens::Polynomial { .. } => {
                let mut mask = 1 << 5;
                // Match Blender's cone/face intersection, allowing the shared edge.
                if self.half_fov >= FRAC_PI_4 - 1e-4 { mask |= 0b1111; }
                if self.half_fov >= PI - std::f32::consts::SQRT_2.atan() - 1e-4 { mask |= 1 << 4; }
                mask
            }
            Lens::EquiangularCubemap => {
                let reaches_side = |bias: f32| {
                    let lo = (bias - 0.5)*FRAC_PI_2;
                    let hi = (bias + 0.5)*FRAC_PI_2;
                    ((lo-FRAC_PI_2)/PI).ceil() <= ((hi-FRAC_PI_4)/PI).floor()
                };
                (1<<5) | u8::from(reaches_side(self.shift.x)) | (u8::from(reaches_side(-self.shift.x))<<1)
                    | (u8::from(reaches_side(self.shift.y))<<2) | (u8::from(reaches_side(-self.shift.y))<<3)
            }
            _ => 0b11_1111,
        }
    }

    fn extent(&self, face: usize) -> f32 {
        let front = face == 5 && matches!(self.lens, Lens::Equidistant | Lens::Equisolid { .. } | Lens::Polynomial { .. });
        self.overscan * if front && self.half_fov < FRAC_PI_4 { self.half_fov.tan() } else { 1. }
    }

    pub(crate) fn render<'a>(
        &self, camera: Camera, options: Options<'a>,
        mut render_face: impl FnMut(Camera, Options<'a>, Option<&mut FaceSampler<'_>>) -> Result<Film>,
    ) -> Result<Film> {
        let started = Instant::now();
        let [width, height] = options.size;
        let count = width.checked_mul(height).ok_or_else(|| anyhow!("frame dimensions overflow"))?;
        let resolution = (count as f64).sqrt().ceil() as usize;
        let size = resolution as f32;
        let single_sample = options.samples <= 1 && options.shutter.is_none();
        // The first stock panoramic shading view uses the Halton sample (0, 0)
        // shifted by half a pixel in each axis, even with a disabled film filter.
        let raster_offset = if single_sample { Vec2::new(-0.5, 0.5) } else { Vec2::ZERO };
        let mut faces: [_; 6] = std::array::from_fn(|_| Vec::new());
        for i in 0..count {
            let uv = Vec2::new((i % width) as f32 + 0.5, height as f32 - (i / width) as f32 - 0.5)
                / Vec2::new(width as f32, height as f32);
            let Some(direction) = self.direction(uv) else { continue; };
            let face = face_index(direction);
            let (forward, up) = FACES[face];
            let axial = direction.dot(forward);
            let xy = Vec2::new(direction.dot(forward.cross(up)), -direction.dot(up)) / (axial * self.extent(face));
            faces[face].push((i, (xy * 0.5 + 0.5) * size - 0.5 + raster_offset));
        }
        let mut film = Film { pixels: vec![[0., 0., 0., if options.transparent { 0. } else { 1. }]; count],
            depth: vec![f32::INFINITY; count], milliseconds: 0., samples: options.samples.max(1), used_gpu: false, passes: Vec::new() };
        let total = options.shutter.map_or(options.samples, |(_,_,total)| total);
        let radius = if total <= 1 { 0.0001 } else { options.filter_radius.clamp(0.0001, 100.) };
        let mask = self.active_faces();
        let first_face = mask.trailing_zeros() as usize;
        let mut accumulated = if single_sample { Vec::new() } else { vec![Accumulated::default(); count] };
        for (face, pixels) in faces.into_iter().enumerate() {
            if mask & (1<<face) == 0 || (single_sample && pixels.is_empty()) { continue; }
            let extent = self.extent(face);
            let motion = options.motion.map(|(snapshots, views)| (snapshots, views.map(|view| face_camera(view, face, extent))));
            let mut view = face_camera(camera, face, extent);
            view.shift = Vec2::new(-raster_offset.x, raster_offset.y) / size;
            let mut samples = FaceSampler { panorama: self, resolution, size: [width,height], face, extent,
                outside_projection: face == first_face, radius, exposure: options.exposure, accumulated: &mut accumulated };
            let result = render_face(view, Options {
                size: [resolution; 2], motion,
                // Blender's panoramic views do not use screen-space ray tracing or lens blur.
                trace: None, aperture: None, ..options
            }, (!single_sample).then_some(&mut samples))?;
            film.samples = result.samples;
            film.used_gpu |= result.used_gpu;
            if single_sample {
                for &(i, xy) in &pixels {
                    let nearest = nearest(xy, size);
                    let index = nearest.y as usize * resolution + nearest.x as usize;
                    let ray = (2. * (nearest.as_vec2() + 0.5 - raster_offset) / size - 1.) * extent;
                    film.depth[i] = result.depth[index] * (1. + ray.length_squared()).sqrt();
                    film.pixels[i] = result.pixels[index];
                }
            }
            for (index, plane) in result.passes {
                let nearest_only = single_sample || matches!(options.passes[index].0, "normal" | "position" | "uv" | "vector" | "crypto_object" | "crypto_material" | "crypto_asset");
                let out = match film.passes.iter().position(|(id, _)| *id == index) {
                    Some(i) => &mut film.passes[i].1,
                    None => {
                        film.passes.push((index, vec![[0.; 4]; count]));
                        &mut film.passes.last_mut().unwrap().1
                    }
                };
                for &(i, xy) in &pixels {
                    out[i] = if nearest_only {
                        let p = nearest(xy, size);
                        plane[p.y as usize * resolution + p.x as usize]
                    } else { filter(&plane, xy, resolution) };
                }
            }
        }
        for ((color, depth), sample) in film.pixels.iter_mut().zip(&mut film.depth).zip(accumulated) {
            if sample.weight > 0. {
                *color = (sample.color / sample.weight).to_array();
                if !options.transparent { color[3] = 1.; }
            }
            if sample.closest > 0. { *depth = sample.depth; }
        }
        film.milliseconds = started.elapsed().as_secs_f64() * 1000.;
        Ok(film)
    }
}

#[derive(Clone, Copy, Default)]
struct Accumulated {
    color: Vec4,
    weight: f32,
    closest: f32,
    depth: f32,
}

pub(crate) struct FaceSampler<'a> {
    panorama: &'a Panorama,
    resolution: usize,
    size: [usize; 2],
    face: usize,
    extent: f32,
    outside_projection: bool,
    radius: f32,
    exposure: f32,
    accumulated: &'a mut [Accumulated],
}

pub(super) fn face_offset(step: u32) -> Vec2 {
    let face_halton = |base, bias: f32| {
        let value = super::radical_inverse(step+1,base) + bias;
        value.fract() - 0.5
    };
    Vec2::new(face_halton(2,0.5), -face_halton(3,2./3.))
}

impl FaceSampler<'_> {
    pub(super) fn add(&mut self, step: u32, offset: Vec2, colors: &[[f32;4]], surfaces: &[Surface]) {
        let [width,height] = self.size;
        let size = self.resolution as f32;
        let film_size = Vec2::new(width as f32,height as f32);
        let (forward,up) = FACES[self.face];
        let right = forward.cross(up);
        let noise = Vec2::new(super::radical_inverse(step*4+1,5),super::radical_inverse(step*4+1,7));
        let fit = -0.5 / (0.284_f32 * 0.284) / (self.radius * self.radius);
        let add = |(i,out): (usize,&mut Accumulated)| {
            let pixel = Vec2::new((i%width) as f32,(height-1-i/width) as f32);
            let random = |seed: f32, bias: f32| {
                let p = pixel + seed * (Vec2::new(47.,17.) * 0.695);
                (bias + 52.9829189 * (0.06711056*p.x + 0.00583715*p.y).fract()).fract()
            };
            for tap in 0..4 {
                let seed = (tap*2) as f32;
                let (sin,cos) = (random(seed+1.,noise.y)*TAU).sin_cos();
                let jitter = Vec2::new(cos,sin) * (random(seed,noise.x).sqrt()*self.radius);
                let uv = (pixel + 0.5 + jitter) / film_size;
                let Some(direction) = self.panorama.direction(uv) else {
                    if self.outside_projection {
                        let weight = (fit*jitter.length_squared()).exp();
                        out.weight += weight * 0.25;
                        if weight > out.closest { out.closest = weight; out.depth = f32::INFINITY; }
                    }
                    continue;
                };
                if face_index(direction) != self.face { continue; }
                let xy = Vec2::new(direction.dot(right), -direction.dot(up)) / (direction.dot(forward) * self.extent);
                let texel = nearest((xy*0.5+0.5)*size - 0.5 + offset,size);
                let index = texel.y as usize*self.resolution + texel.x as usize;
                let ray = ((texel.as_vec2()+0.5-offset)/size*2.-1.) * self.extent;
                let direction_at_texel = forward + right*ray.x - up*ray.y;
                let delta = (self.panorama.film_uv(direction_at_texel)-self.panorama.film_uv(direction))*film_size;
                let weight = (fit*(jitter+delta).length_squared()).exp().max(1e-8);
                let [r,g,b,a] = colors[index];
                let karis = weight / (4. + (r+2.*g+b)*self.exposure);
                out.color += Vec4::new(r,g,b,a)*karis;
                out.weight += karis;
                if weight > out.closest {
                    out.closest = weight;
                    out.depth = surfaces[index].axial_depth() * (1.+ray.length_squared()).sqrt();
                }
            }
        };
        if width*height >= 128*1024 { self.accumulated.par_iter_mut().enumerate().for_each(add); }
        else { self.accumulated.iter_mut().enumerate().for_each(add); }
    }
}

fn fisheye(xy: Vec2, theta: f32) -> Vec3 {
    let (sin, cos) = theta.sin_cos();
    (xy.try_normalize().unwrap_or(Vec2::X) * sin).extend(-cos)
}

const FACES: [(Vec3, Vec3); 6] = [
    (Vec3::X, Vec3::NEG_Y), (Vec3::NEG_X, Vec3::NEG_Y),
    (Vec3::Y, Vec3::Z), (Vec3::NEG_Y, Vec3::NEG_Z),
    (Vec3::Z, Vec3::NEG_Y), (Vec3::NEG_Z, Vec3::Y),
];

fn face_index(d: Vec3) -> usize {
    let a = d.abs();
    if a.x >= a.y && a.x >= a.z { usize::from(d.x < 0.) }
    else if a.y >= a.z { 2 + usize::from(d.y < 0.) }
    else { 4 + usize::from(d.z < 0.) }
}

fn face_camera(camera: Camera, face: usize, extent: f32) -> Camera {
    let forward = (camera.target - camera.eye).normalize();
    let right = forward.cross(camera.up).normalize();
    let up = right.cross(forward);
    let to_world = |d: Vec3| d.x * right + d.y * up - d.z * forward;
    let (face_forward, face_up) = FACES[face];
    Camera { target: camera.eye + to_world(face_forward), up: to_world(face_up),
        projection: Projection::Perspective { vertical_fov: 2. * extent.atan() },
        shift: Vec2::ZERO, pixel_aspect: 1., ..camera }
}

fn nearest(p: Vec2, size: f32) -> UVec2 {
    p.round().clamp(Vec2::ZERO, Vec2::splat(size - 1.)).as_uvec2()
}

fn filter(pixels: &[[f32; 4]], p: Vec2, size: usize) -> [f32; 4] {
    let p = p.clamp(Vec2::ZERO, Vec2::splat(size as f32 - 1.));
    let lo = p.as_uvec2();
    let hi = (lo + UVec2::ONE).min(UVec2::splat(size as u32 - 1));
    let t = p - lo.as_vec2();
    let texel = |x: u32, y: u32| Vec4::from_array(pixels[y as usize * size + x as usize]);
    texel(lo.x, lo.y).lerp(texel(hi.x, lo.y), t.x)
        .lerp(texel(lo.x, hi.y).lerp(texel(hi.x, hi.y), t.x), t.y).to_array()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cropped_longitude_and_latitude_keep_blender_film_orientation() {
        let lens = Lens::Equirectangular { min: Vec2::new(0., -FRAC_PI_4), max: Vec2::new(PI, FRAC_PI_4) };
        let pano = Panorama { lens, half_fov: FRAC_PI_2, shift: Vec2::ZERO, overscan: 1.05 };
        let direction = pano.direction(Vec2::splat(0.5)).unwrap();
        assert!(direction.abs_diff_eq(Vec3::X, 1e-6));
        assert!(pano.direction(Vec2::new(0.25, 0.75)).unwrap().y > 0.);
        assert_eq!(face_index(pano.direction(Vec2::new(0.99, 0.5)).unwrap()), 4);
    }

    #[test]
    fn mirror_ball_reaches_back_face_but_excludes_square_corners() {
        let pano = Panorama { lens: Lens::MirrorBall, half_fov: FRAC_PI_2, shift: Vec2::ZERO, overscan: 1.05 };
        assert!(pano.direction(Vec2::ONE).is_none());
        assert_eq!(pano.direction(Vec2::splat(0.5)), Some(Vec3::NEG_Z));
        assert_eq!(face_index(pano.direction(Vec2::new(0.99, 0.5)).unwrap()), 4);
    }

    #[test]
    fn panoramic_film_keeps_subpixel_coverage_and_radial_depth() {
        let lens = Lens::Equidistant;
        let pano = Panorama { lens, half_fov: 0.5, shift: Vec2::ZERO, overscan: 1.05 };
        let mut output = vec![Accumulated::default(); 64];
        let mut sampler = FaceSampler { panorama: &pano, resolution: 8, size: [8,8], face: 5, extent: pano.extent(5),
            outside_projection: true, radius: 1.5, exposure: 1., accumulated: &mut output };
        let samples = [Surface::shader_input([0.,0.,-2.],[0.,0.,1.]); 64];
        let colors = [[1.,0.,0.,1.]; 64];
        for step in 0..16 { sampler.add(step,face_offset(step),&colors,&samples); }
        let corner = output[0];
        assert!(corner.color.x > 0. && corner.color.x < corner.weight);
        let center = output[4*8+4];
        assert!((center.color.x/center.weight-1.).abs() < 1e-6);
        assert!(center.depth > 2. && center.depth < 2.1);
    }
}
