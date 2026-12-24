// SPDX-FileCopyrightText: 2001-2002 NaN Holding BV
// SPDX-FileCopyrightText: 2026 Baku contributors
// SPDX-License-Identifier: GPL-3.0-or-later
//! Legacy Blender Original turbulence in the RGB-to-XYZ Displace path.
//! The texture uses global or local coordinates independently of the
//! displacement direction. Grayscale Tex values populate all RGB channels.

use super::{Blend, Cage, Engine, Object, Result, Vec3, ensure};
use glam::Mat4;
use ba_anim::fmodifier::legacy_noise as noise;
pub(super) use ba_anim::fmodifier::LEGACY_NOISE_HASH as HASH;

pub(super) struct Displacement {
    coordinates: Mat4,
    scale: f32,
    strength: f32,
    midlevel: f32,
    contrast: f32,
    bright: f32,
    clamp: bool,
    hard: bool,
    pub(super) depth: usize,
}

pub(super) fn decode(file: &Blend<'_>, object: &Object, old: u64) -> Option<Displacement> {
    let m = file.get(old)?;
    let tex = m.follow("texture")?;
    if m.ty() != "DisplaceModifierData"
        || m.int("direction") != 4
        || m.int("space") != 0
        || !m.string("defgrp_name").is_empty()
        || tex.ty() != "Tex"
        || tex.int("use_nodes") != 0
        || tex.int("type") != 1
        || tex.int("noisebasis") != 0
        || tex.int("stype") != 0
        || tex.int("flag") & 1 != 0
        || !matches!(tex.int("noisetype"), 0 | 1)
        || !(0..=30).contains(&tex.int("noisedepth"))
    {
        return None;
    }
    let coordinates = match m.int("texmapping") {
        0 => Mat4::IDENTITY,
        1 => Mat4::from_cols_array_2d(&object.matrix_world),
        _ => return None,
    };
    let scale = tex.float("noisesize").recip();
    if !coordinates.is_finite() || !scale.is_finite() || scale <= 0. {
        return None;
    }
    Some(Displacement {
        coordinates,
        scale,
        strength: m.float("strength"),
        midlevel: m.float("midlevel"),
        contrast: tex.float("contrast"),
        bright: tex.float("bright"),
        clamp: tex.int("flag") & (1 << 10) == 0,
        hard: tex.int("noisetype") == 1,
        depth: tex.int("noisedepth") as usize,
    })
}

impl Displacement {
    pub(super) fn apply(&self, engine: &Engine, mesh: &Cage) -> Result<Cage> {
        let positions = mesh.positions.cpu()?;
        let mut output = Vec::with_capacity(positions.len());
        let norm = (1 << self.depth) as f32 / ((2 << self.depth) - 1) as f32;
        for &p in positions {
            let mut co = ((self.coordinates * p).truncate() + Vec3::ONE) * self.scale;
            let mut value = 0.;
            let mut amp = 1.;
            for _ in 0..=self.depth {
                ensure!(co.is_finite(), "invalid texture coordinate");
                let sample = noise(co);
                value += amp
                    * if self.hard {
                        (2. * sample - 1.).abs()
                    } else {
                        sample
                    };
                amp *= 0.5;
                co *= 2.;
            }
            value = (value * norm - 0.5) * self.contrast + self.bright - 0.5;
            if self.clamp {
                value = value.clamp(0., 1.);
            }
            let q = p.truncate() + Vec3::splat((value - self.midlevel) * self.strength);
            ensure!(q.is_finite(), "invalid displacement");
            output.push(q.extend(1.));
        }
        mesh.with_positions(engine, engine.upload_owned(output)?)
    }
}
