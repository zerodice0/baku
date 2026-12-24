// SPDX-FileCopyrightText: 2001-2002 NaN Holding BV
// SPDX-FileCopyrightText: 2026 Baku contributors
// SPDX-License-Identifier: GPL-3.0-or-later
//! Legacy Blender Tex Clouds (ORIGINAL_PERLIN, scalar) evaluated on the CPU
//! for the Displace modifier.
//!
//! Faithful port of Blender 5.3:
//! - `source/blender/blenlib/intern/noise_c.cc`: `g_perlin_data_ub`,
//!   `g_perlin_data_v3`, `noise3_perlin`, `orgPerlinNoiseU`,
//!   `BLI_noise_generic_turbulence`.
//! - `source/blender/render/intern/texture_procedural.cc`: `clouds`.
//! - `source/blender/render/intern/texture_common.h`: `BRICONT`.
//! - `source/blender/modifiers/intern/MOD_displace.cc` and
//!   `MOD_util.cc`: local-space texture coordinates and displacement.
//!
//! The permutation and gradient tables are Blender's unmodified original
//! Perlin tables. The displacement still evaluates local-space coordinates
//! and true angle-weighted vertex normals, matching Blender.

use anyhow::ensure;
use ba_blend::{Blend, scene::ModifierSummary};
use ba_geonodes_gpu::{Engine, Mesh, Vec4};

const TEX_CLOUDS: i64 = 1;
const TEX_STDPERLIN: i64 = 1;
const TEX_DEFAULT: i64 = 0;
const TEX_COLORBAND: i64 = 1;
const TEX_NO_CLAMP: i64 = 1 << 10;

#[derive(Clone, Copy, Debug)]
pub(super) enum Direction {
    X,
    Y,
    Z,
    Normal,
}

#[derive(Clone, Debug)]
pub(super) struct Clouds {
    pub(super) direction: Direction,
    pub(super) strength: f32,
    pub(super) midlevel: f32,
    scale: f32,
    pub(super) detail: u32,
    hard: bool,
    contrast: f32,
    bright: f32,
    clamp: bool,
}

pub(super) fn decode(file: &Blend<'_>, m: &ModifierSummary) -> Option<Clouds> {
    let v = file.get(m.old)?;
    if v.ty() != "DisplaceModifierData"
        || v.int("texmapping") != 0
        || v.int("space") != 0
        || !v.string("defgrp_name").is_empty()
    {
        return None;
    }
    let direction = match v.int("direction") {
        0 => Direction::X,
        1 => Direction::Y,
        2 => Direction::Z,
        3 => Direction::Normal,
        _ => return None,
    };
    let strength = v.float("strength");
    let midlevel = v.float("midlevel");
    if !strength.is_finite() || !midlevel.is_finite() || v.ptr("texture") == 0 {
        return None;
    }
    let tex = v.follow("texture")?;
    let flag = tex.int("flag");
    if tex.ty() != "Tex"
        || tex.int("use_nodes") != 0
        || tex.int("type") != TEX_CLOUDS
        || tex.int("stype") != TEX_DEFAULT
        || tex.int("noisebasis") != TEX_STDPERLIN
        || flag & TEX_COLORBAND != 0
    {
        return None;
    }
    let hard = match tex.int("noisetype") {
        0 => false,
        1 => true,
        _ => return None,
    };
    let depth = tex.int("noisedepth");
    if !(0..=30).contains(&depth) {
        return None;
    }
    let noise_size = tex.float("noisesize");
    let contrast = tex.float("contrast");
    let bright = tex.float("bright");
    if !noise_size.is_finite() || noise_size <= 0.0 || !contrast.is_finite() || !bright.is_finite()
    {
        return None;
    }
    let scale = 1.0 / noise_size;
    if !scale.is_finite() {
        return None;
    }
    Some(Clouds {
        direction,
        strength,
        midlevel,
        scale,
        detail: depth as u32,
        hard,
        contrast,
        bright,
        clamp: flag & TEX_NO_CLAMP == 0,
    })
}

impl Clouds {
    fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            self.strength.is_finite()
                && self.midlevel.is_finite()
                && self.scale.is_finite()
                && self.scale > 0.0
                && self.detail <= 30
                && self.contrast.is_finite()
                && self.bright.is_finite(),
            "invalid clouds displacement settings"
        );
        Ok(())
    }

    fn value(&self, p: [f32; 3]) -> f32 {
        let mut tin = turbulence(p, self.scale, self.detail, self.hard);
        tin = (tin - 0.5) * self.contrast + self.bright - 0.5;
        if self.clamp {
            tin = tin.clamp(0., 1.);
        }
        tin
    }
}

pub(super) fn apply(engine: &Engine, cage: &Mesh, settings: &Clouds) -> anyhow::Result<Mesh> {
    settings.validate()?;
    cage.validate()?;
    if cage.vertex_count() == 0 || settings.strength == 0.0 {
        return Ok(cage.clone());
    }
    let positions = cage.positions.cpu()?;
    let normals = cage.normals.cpu()?;
    let mut displaced = Vec::with_capacity(positions.len());
    for (position, normal) in positions.iter().zip(normals) {
        let p = position.truncate();
        let value = settings.value(p.to_array());
        let delta = ((value - settings.midlevel) * settings.strength).clamp(-10_000., 10_000.);
        let mut moved = p.to_array();
        match settings.direction {
            Direction::X => moved[0] += delta,
            Direction::Y => moved[1] += delta,
            Direction::Z => moved[2] += delta,
            Direction::Normal => {
                let direction = normal.truncate().to_array();
                moved[0] += direction[0] * delta;
                moved[1] += direction[1] * delta;
                moved[2] += direction[2] * delta;
            }
        }
        displaced.push(Vec4::new(moved[0], moved[1], moved[2], 1.0));
    }
    let positions = engine.upload(&displaced)?;
    cage.with_positions(engine, positions)
}

// Transcribed from Blender's `BLI_noise_generic_turbulence` with
// `orgPerlinNoiseU`: octaves reuse one reciprocal noise size and are scaled
// by powers of two before each sample.
pub(in crate::blend_bridge) fn turbulence(p: [f32; 3], scale: f32, detail: u32, hard: bool) -> f32 {
    let x = p[0] * scale;
    let y = p[1] * scale;
    let z = p[2] * scale;
    let mut sum = 0.0;
    let mut amp = 1.0;
    let mut fscale = 1.0;
    for _ in 0..=detail {
        let mut t = 0.5 + 0.5 * ba_blend::noise::perlin_original([fscale * x, fscale * y, fscale * z]);
        if hard {
            t = (2.0 * t - 1.0).abs();
        }
        sum += t * amp;
        amp *= 0.5;
        fscale *= 2.0;
    }
    let normalization = (1u64 << detail) as f32 / ((1u64 << (detail + 1)) - 1) as f32;
    sum *= normalization;
    sum
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_geonodes_gpu::{Topology, Vec2, Vec3};

    fn stock_clouds(noise_size: f32, depth: u32, hard: bool) -> Clouds {
        Clouds {
            direction: Direction::Normal,
            strength: 1.0,
            midlevel: 0.0,
            scale: 1.0 / noise_size,
            detail: depth,
            hard,
            contrast: 1.0,
            bright: 1.0,
            clamp: false,
        }
    }

    // Scalar texture evaluations captured from stock Blender 5.3
    // (Texture.evaluate, CLOUDS, ORIGINAL_PERLIN, default contrast/brightness
    // and use_clamp=False). Points cover negative coordinates and all octaves.
    const STOCK_POINTS: [[f32; 3]; 13] = [
        [0.0, 0.0, 0.0],
        [0.29, 0.0, 0.625],
        [-0.29, 0.0, 0.625],
        [0.17, -0.65, 0.05],
        [0.123456, -0.234567, 0.345678],
        [-1.0, -0.9354838, 0.0],
        [314159. / 100000., -271828. / 100000., 141421. / 100000.],
        [10.25, 20.5, -7.125],
        [-9999.25, 10000.75, -10001.5],
        [0.5, 0.5, 0.5],
        [1.0, 1.0, 1.0],
        [-0.0001, 0.0001, 0.0002],
        [100.3, -200.7, 300.1],
    ];

    fn check_stock(noise_size: f32, depth: u32, hard: bool, expected: [u32; 13]) {
        let settings = stock_clouds(noise_size, depth, hard);
        for (index, point) in STOCK_POINTS.iter().enumerate() {
            let got = settings.value(*point).to_bits();
            assert_eq!(
                got, expected[index],
                "stock sample {index} differs: got 0x{got:08x}, expected 0x{:08x}",
                expected[index]
            );
        }
    }

    #[test]
    fn matches_stock_blender_clouds_samples() {
        check_stock(
            0.32,
            2,
            false,
            [
                0x3f000000, 0x3f0faf2c, 0x3eeeb85c, 0x3e7cb748, 0x3f00074a, 0x3f13ac52, 0x3f026aa2,
                0x3f05491c, 0x3f01a24c, 0x3f04dd0c, 0x3f13a478, 0x3f000d90, 0x3f0f5c34,
            ],
        );
        check_stock(
            1.0,
            0,
            false,
            [
                0x3f000000, 0x3ec9e6be, 0x3eff0ea0, 0x3ed7cf02, 0x3ed279d0, 0x3efe776a, 0x3ee3cca8,
                0x3ea781dc, 0x3f16f7cc, 0x3ef1ac22, 0x3f000000, 0x3f000000, 0x3ef26d00,
            ],
        );
        check_stock(
            1.0,
            3,
            false,
            [
                0x3f000000, 0x3ee55348, 0x3f118a1c, 0x3ee4250e, 0x3ed02262, 0x3eecb8b0, 0x3ee84ea0,
                0x3ed9b160, 0x3f0c0cf0, 0x3ef85bd0, 0x3f000000, 0x3f000304, 0x3ee48cf0,
            ],
        );
        check_stock(
            0.5,
            22,
            false,
            [
                0x3f000000, 0x3f017230, 0x3f239996, 0x3efa4f60, 0x3edaef9e, 0x3edd5c02, 0x3eeaf46a,
                0x3f08555c, 0x3eff40ee, 0x3f000000, 0x3f000000, 0x3f000996, 0x3ed2e528,
            ],
        );
        check_stock(
            2.5,
            4,
            true,
            [
                0x00000000, 0x3df182f8, 0x3ded9fc0, 0x3e1e8648, 0x3db77bd0, 0x3ec22454, 0x3ea8b6c8,
                0x3e681de8, 0x3eb678ac, 0x3e417ae0, 0x3e02701c, 0x38030000, 0x3e0e9210,
            ],
        );
    }

    fn angle_weighted_normals(positions: &[Vec4], topology: &Topology) -> Vec<[f32; 3]> {
        fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
            [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
        }
        fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        }
        fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
            a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
        }
        fn normalize(v: [f64; 3]) -> [f64; 3] {
            let length = dot(v, v).sqrt();
            [v[0] / length, v[1] / length, v[2] / length]
        }
        let point = |index: u32| {
            let p = positions[index as usize].truncate();
            [p.x as f64, p.y as f64, p.z as f64]
        };
        let mut sums = vec![[0.0; 3]; positions.len()];
        for face in topology.faces() {
            let origin = point(face[0]);
            let mut normal = [0.0; 3];
            for pair in face[1..].windows(2) {
                let a = sub(point(pair[0]), origin);
                let b = sub(point(pair[1]), origin);
                let n = cross(a, b);
                for k in 0..3 {
                    normal[k] += n[k];
                }
            }
            let normal = normalize(normal);
            for (corner, &vertex) in face.iter().enumerate() {
                let previous = face[(corner + face.len() - 1) % face.len()];
                let next = face[(corner + 1) % face.len()];
                let center = point(vertex);
                let u = normalize(sub(point(previous), center));
                let v = normalize(sub(point(next), center));
                let angle = dot(u, v).clamp(-1.0, 1.0).acos();
                for k in 0..3 {
                    sums[vertex as usize][k] += normal[k] * angle;
                }
            }
        }
        sums.into_iter()
            .map(|sum| {
                let n = normalize(sum);
                [n[0] as f32, n[1] as f32, n[2] as f32]
            })
            .collect()
    }

    #[test]
    fn apply_preserves_uvs_and_recomputes_angle_weighted_normals() -> anyhow::Result<()> {
        let engine = Engine::cpu();
        let positions = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.2, 0.0, 0.0),
            Vec3::new(0.15, 0.8, 0.05),
            Vec3::new(0.2, 0.1, 0.9),
        ];
        let mut topology = Topology::default();
        for face in [&[0u32, 2, 1][..], &[0, 1, 3], &[1, 2, 3], &[2, 0, 3]] {
            topology.push(face);
        }
        let uvs = vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(1.0, 0.25),
            Vec2::new(0.5, 1.0),
            Vec2::new(-0.25, 0.75),
        ];
        let before = Mesh::new(&engine, &positions, topology, &uvs)?;
        let settings = super::Clouds {
            direction: Direction::Normal,
            strength: 0.05,
            midlevel: 0.5,
            scale: 1.0 / 0.32,
            detail: 2,
            hard: false,
            contrast: 1.0,
            bright: 1.0,
            clamp: false,
        };
        let after = apply(&engine, &before, &settings)?;
        assert_eq!(engine.download(&before.uvs)?, engine.download(&after.uvs)?);
        assert_eq!(after.topology.indices, before.topology.indices);
        assert_eq!(after.topology.face_offsets, before.topology.face_offsets);

        let before_positions = engine.download(&before.positions)?;
        let before_normals = engine.download(&before.normals)?;
        let after_positions = engine.download(&after.positions)?;
        let after_normals = engine.download(&after.normals)?;
        let mut changed = false;
        for i in 0..before.vertex_count() {
            let p = before_positions[i].truncate();
            let n = before_normals[i].truncate();
            let delta = (settings.value(p.to_array()) - settings.midlevel) * settings.strength;
            let moved = p.to_array();
            let direction = n.to_array();
            let expected = [
                moved[0] + direction[0] * delta,
                moved[1] + direction[1] * delta,
                moved[2] + direction[2] * delta,
            ];
            let got = after_positions[i].truncate().to_array();
            for k in 0..3 {
                assert!((got[k] - expected[k]).abs() < 1e-6, "vertex {i}");
            }
            changed |= (after_normals[i].truncate() - n).length() > 1e-4;
        }
        assert!(changed, "displacement must update normals");

        let weighted = angle_weighted_normals(&after_positions, &after.topology);
        for i in 0..before.vertex_count() {
            let got = after_normals[i].truncate().to_array();
            let expected = weighted[i];
            let alignment = (0..3).map(|k| got[k] * expected[k]).sum::<f32>();
            assert!(alignment > 0.99999, "normal {i} is not angle weighted");
        }
        Ok(())
    }
}
