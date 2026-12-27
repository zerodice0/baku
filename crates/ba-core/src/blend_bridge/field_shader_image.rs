use crate::dom::media::ImagePixels;
use ba_blend::Value;
use glam::{EulerRot, Mat4, Quat, Vec2, Vec3, Vec4};

pub(crate) struct ShaderImage {
    pixels: Option<ImagePixels>,
    interpolation: i64,
    extension: i64,
    projection: i64,
    axes: [i64; 3],
    transform: Mat4,
    mapping: i64,
    unassociate: bool,
}

impl ShaderImage {
    pub(crate) fn new(mut pixels: Option<ImagePixels>, image: Option<Value<'_>>, storage: Option<Value<'_>>, alpha_linked: bool) -> Self {
        let color = image.map_or("", |v| v.string("colorspace_settings.name"));
        let alpha = image.map_or(0, |v| v.int("alpha_mode"));
        let data = matches!(color, "Non-Color" | "Raw");
        let srgb = matches!(color, "sRGB" | "sRGB - Display");
        if let Some(pixels) = &mut pixels {
            for p in pixels.rgba.as_chunks_mut::<4>().0 {
                if alpha == 3 { p[3] = 1.; }
                let a = p[3];
                for v in &mut p[..3] {
                    if srgb { *v = if *v <= 0.04045 { *v / 12.92 } else { ((*v + 0.055) / 1.055).powf(2.4) }; }
                    if alpha == 0 && !data { *v *= a; }
                }
            }
        }
        let mapping = storage.and_then(|v| v.field("base.tex_mapping"));
        let v3 = |name, default| mapping.map_or(default, |m| Vec3::from_array(m.floats(name)));
        let [x, y, z] = v3("rot", Vec3::ZERO).to_array();
        let rotation = Quat::from_euler(EulerRot::ZYX, z, y, x);
        let scale = v3("size", Vec3::ONE);
        let loc = v3("loc", Vec3::ZERO);
        let kind = mapping.map_or(0, |m| m.int("type"));
        let transform = match kind {
            1 => Mat4::from_scale_rotation_translation(scale, rotation, loc).inverse(),
            2 => Mat4::from_scale_rotation_translation(scale, rotation, Vec3::ZERO),
            3 => Mat4::from_scale_rotation_translation(scale, rotation, Vec3::ZERO).inverse().transpose(),
            _ => Mat4::from_scale_rotation_translation(scale, rotation, loc),
        };
        Self { pixels, interpolation: storage.map_or(0, |v| v.int("interpolation")),
            extension: storage.map_or(0, |v| v.int("extension")), projection: storage.map_or(0, |v| v.int("projection")),
            axes: mapping.map_or([1, 2, 3], |m| [m.int("projx"), m.int("projy"), m.int("projz")]),
            transform, mapping: kind, unassociate: alpha_linked && !data && matches!(alpha, 0 | 1) }
    }

    pub(super) fn sample(&self, p: [f32; 3]) -> [f32; 4] {
        let Some(pixels) = &self.pixels else { return [1., 0., 1., 1.]; };
        let [x, y, z] = self.axes.map(|axis| if (1..=3).contains(&axis) { p[axis as usize - 1] } else { 0. });
        let mut co = self.transform.transform_point3(Vec3::new(x, y, z));
        if self.mapping == 3 { co = co.normalize_or_zero(); }
        let uv = match self.projection {
            1 => Vec2::new(1. - co.y, co.x), // Freestyle's stroke faces lie in the output XY plane.
            2 | 3 => {
                let p = 2. * co - Vec3::ONE;
                let planar = p.xy().length_squared();
                let u = if planar > 0. { 0.5 - p.x.atan2(p.y) / std::f32::consts::TAU } else { 0. };
                let v = if self.projection == 2 {
                    let l = p.length();
                    if l > 0. { 1. - (p.z / l).clamp(-1., 1.).acos() / std::f32::consts::PI } else { 0. }
                } else if planar > 0. { co.z } else { 0. };
                Vec2::new(u, v)
            }
            _ => co.xy(),
        };
        if !uv.is_finite() { return [0.; 4]; }
        let address = |index: i32, size: i32| match self.extension {
            1 => Some(index.clamp(0, size - 1)),
            2 => (0..size).contains(&index).then_some(index),
            3 => {
                let i = index.rem_euclid(size * 2);
                Some(if i < size { i } else { size * 2 - i - 1 })
            }
            _ => Some(index.rem_euclid(size)),
        };
        let sample = |x: i32, y: i32| {
            let Some(x) = address(x, pixels.width as i32) else { return Vec4::ZERO; };
            let Some(y) = address(y, pixels.height as i32) else { return Vec4::ZERO; };
            Vec4::from_slice(&pixels.rgba[((y as usize * pixels.width as usize + x as usize) * 4)..])
        };
        let size = Vec2::new(pixels.width as f32, pixels.height as f32);
        let xy = uv * size;
        let mut texel = if self.interpolation == 1 {
            let index = |x: f32| (x as i32).saturating_sub(i32::from(x < 0.));
            sample(index(xy.x), index(xy.y))
        } else {
            let xy = xy - Vec2::splat(0.5);
            let floor = xy.floor();
            let f = xy - floor;
            let i = floor.as_ivec2();
            if self.interpolation == 0 {
                let [x, y] = f.to_array();
                (1. - y) * ((1. - x) * sample(i.x, i.y) + x * sample(i.x + 1, i.y))
                    + y * ((1. - x) * sample(i.x, i.y + 1) + x * sample(i.x + 1, i.y + 1))
            } else {
                let cubic = |t: f32| [(((-t / 6. + 0.5) * t - 0.5) * t + 1. / 6.),
                    ((0.5 * t - 1.) * t) * t + 2. / 3., ((-0.5 * t + 0.5) * t + 0.5) * t + 1. / 6., t * t * t / 6.];
                let x = cubic(f.x);
                let y = cubic(f.y);
                y.into_iter().enumerate().fold(Vec4::ZERO, |sum, (j, weight)| {
                    sum + weight * x.into_iter().enumerate().fold(Vec4::ZERO, |row, (k, wx)| {
                        row + wx * sample(i.x + k as i32 - 1, i.y + j as i32 - 1)
                    })
                })
            }
        };
        if self.unassociate && texel.w > 0. && texel.w != 1. {
            texel = (texel.truncate() / texel.w).extend(texel.w);
        }
        texel.to_array()
    }
}

use glam::Vec3Swizzles;
