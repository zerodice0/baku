use super::super::super::node_noise::{hash_float_to_float3, hash4, uint_to_float_01};
use glam::{Vec2, Vec3};
use std::f32::consts::{PI, SQRT_2, TAU};

#[derive(Clone, Copy)]
pub(in crate::blend_bridge::eval) enum Output { Value, Phase, Intensity }

impl Output {
    fn from_phasor(self, phasor: Vec2, normalization: f32) -> f32 {
        match self {
            Self::Value => (phasor.y / normalization) * 0.5 + 0.5,
            Self::Phase => (phasor.y.atan2(phasor.x) + PI) / TAU,
            Self::Intensity => phasor.length() / normalization,
        }
    }
}

#[inline]
fn hash4f([x, y, z, w]: [f32; 4]) -> f32 {
    uint_to_float_01(hash4(x.to_bits(), y.to_bits(), z.to_bits(), w.to_bits()))
}

#[inline]
fn polarized(distance_squared: f32, projected: f32, random_weight: f32) -> Vec2 {
    let hann = 0.5 + 0.5 * (PI * distance_squared).cos();
    let envelope = (-PI * distance_squared).exp() * hann;
    let sign = if random_weight < 0.5 { -1. } else { 1. };
    let (s, c) = (TAU * projected).sin_cos();
    Vec2::new(c, s) * envelope * sign
}

pub(super) fn noise_2d(position: Vec2, frequency: f32, anisotropy: f32, angle: f32, output: Output) -> f32 {
    let isotropy = 1. - anisotropy.clamp(0., 1.);
    let frequency = frequency.max(0.001);
    let cell = position.floor();
    let position = position - cell;
    let mut sum = Vec2::ZERO;
    for y in -1..=1 {
        for x in -1..=1 {
            let offset = Vec2::new(x as f32, y as f32);
            let local = position - offset;
            let Vec2 { x, y } = cell + offset;
            let mut contribution = Vec2::ZERO;
            for i in 0..8 {
                let seed = (3 * i) as f32;
                let center_seed = seed + 1.;
                let center = Vec2::new(hash_float_to_float3([x, y, center_seed]), hash_float_to_float3([center_seed, x, y]));
                let d = local - center;
                let r2 = d.length_squared();
                if r2 >= 1. { continue; }
                let jitter = (hash_float_to_float3([x, y, seed]) - 0.5) * PI * isotropy;
                let (s, c) = (angle + jitter).sin_cos();
                let projected = d.dot(frequency * Vec2::new(c, s));
                contribution += polarized(r2, projected, hash_float_to_float3([x, y, seed + 2.]));
            }
            sum += contribution;
        }
    }
    output.from_phasor(sum, 6.)
}

pub(super) fn noise_3d(position: Vec3, frequency: f32, anisotropy: f32, base_direction: Vec3, output: Output) -> f32 {
    let isotropy = 1. - anisotropy.clamp(0., 1.);
    let frequency = frequency.max(0.001);
    let unit = base_direction.normalize_or_zero();
    let elevation = unit.z.clamp(-1., 1.).acos();
    let azimuth = if unit.y == 0. {
        0.
    } else {
        unit.y.signum() * (unit.x / Vec2::new(unit.x, unit.y).length()).clamp(-1., 1.).acos()
    };
    let cell = position.floor();
    let position = position - cell;
    let mut sum = Vec2::ZERO;
    for z in -1..=1 {
        for y in -1..=1 {
            for x in -1..=1 {
                let offset = Vec3::new(x as f32, y as f32, z as f32);
                let local = position - offset;
                let Vec3 { x, y, z } = cell + offset;
                let mut contribution = Vec2::ZERO;
                for i in 0..8 {
                    let seed = (3 * i) as f32;
                    let w = seed + 1.;
                    let center = Vec3::new(hash4f([x, y, z, w]), hash4f([z, x, w, y]), hash4f([w, z, y, x]));
                    let d = local - center;
                    let r2 = d.length_squared();
                    if r2 >= 1. { continue; }
                    let direction = if isotropy == 0. { unit } else {
                        let (sin_elevation, cos_elevation) = (elevation + hash4f([x, y, z, seed]) * PI * isotropy).sin_cos();
                        let (sin_azimuth, cos_azimuth) = (azimuth + hash4f([z, x, seed, y]) * PI * isotropy).sin_cos();
                        Vec3::new(sin_elevation * cos_azimuth, sin_elevation * sin_azimuth, cos_elevation)
                    };
                    contribution += polarized(r2, d.dot(frequency * direction), hash4f([x, y, z, seed + 2.]));
                }
                sum += contribution;
            }
        }
    }
    output.from_phasor(sum, 6. * SQRT_2.recip().sqrt())
}
