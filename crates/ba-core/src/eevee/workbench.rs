use super::{Light, rgb};
use crate::preview_raster::Surface;
use anyhow::{Context, Result, ensure};
use ba_blend::Value;
use glam::{Mat4, Vec2, Vec3, Vec4};
use std::{path::{Component, Path, PathBuf}, sync::Arc};

pub(crate) mod dof;

pub(super) fn half_float(value: f32) -> f32 { exr::prelude::f16::from_f32(value).to_f32() }

pub(super) fn gbuffer_normal(n: Vec3) -> Vec3 {
    let p = (n.z * 8. + 8.).sqrt();
    if p == 0. { return n; }
    let encode = |v: f32| half_float((v / p + 0.5).clamp(0., 1.)) * 4. - 2.;
    let f = Vec2::new(encode(n.x), encode(n.y));
    let d = f.length_squared();
    (f * (1. - d * 0.25).max(0.).sqrt()).extend(1. - d * 0.5)
}

#[derive(Default)]
pub(crate) struct Look {
    pub flat: bool,
    pub xray: Option<f32>,
    pub specular: bool,
    pub matcap: Option<Arc<Matcap>>,
    pub flipped: bool,
    pub(crate) dof: Option<dof::Dof>,
    pub(super) studio: Option<([Light; 4], Vec3)>,
    pub(super) rotation: Option<f32>,
    pub(super) outline: Option<Vec3>,
    pub(super) curvature: Option<[f32; 2]>,
    pub(super) cavity: Option<Cavity>,
    pub(super) shadow: Option<Shadow>,
}

pub(super) struct Shadow {
    pub direction: Vec3,
    intensity: f32,
    shift: f32,
    focus: f32,
}

impl Shadow {
    pub fn apply(&self, samples: &[Surface], shadow: &[u32], pixels: &mut [[f32;4]], direction: Vec3, orthographic: bool) {
        for (i, (s, pixel)) in samples.iter().zip(pixels).enumerate() {
            let mut normal = Vec3::from_array(s.normal);
            if normal == Vec3::ZERO { continue; }
            if normal.dot(if orthographic { Vec3::Z } else { -Vec3::from_array(s.view) }) < 0. { normal = -normal; }
            let lit = if shadow.get(i).is_some_and(|&mask| mask != 0) { 0. } else {
                let t = ((normal.dot(direction)-self.shift)/(self.focus-self.shift).max(1e-6)).clamp(0.,1.);
                t*t*(3.-2.*t)
            };
            let gain = 1. - self.intensity*(1.-lit);
            for channel in &mut pixel[..3] { *channel *= gain; }
        }
    }
}

pub(super) struct Cavity {
    distance: f32,
    attenuation: f32,
    ridge: f32,
    valley: f32,
    samples: u32,
}

// First two quantized channels of Blender's eevee_lut.cc blue_noise.
// SPDX-FileCopyrightText: 2023 Blender Authors
// SPDX-License-Identifier: GPL-2.0-or-later
const BLUE_NOISE: &[[u8;2]] = include_bytes!("workbench_blue_noise.bin").as_chunks::<2>().0;

fn cavity_taps(taps: &mut [Vec3;512], per_sample: u32, samples: u32, iteration: u32) -> (&[Vec3],f32) {
    let count = (samples*per_sample).min(512);
    let phase = iteration % (count/per_sample).max(1);
    let add = phase as f32*0.499;
    let taps = &mut taps[..per_sample as usize];
    for (offset,tap) in taps.iter_mut().enumerate() {
        let i = phase*per_sample+offset as u32;
        let r = ((i as f32+0.5+add)/per_sample as f32).fract();
        let phi = (i.reverse_bits() as f32)*(std::f32::consts::TAU/4_294_967_296.)+add;
        let (sin,cos) = phi.sin_cos();
        *tap = Vec3::new(cos,sin,r);
    }
    (taps,1./count as f32)
}

impl Look {
    pub fn read(shade: Value<'_>, scene: Value<'_>) -> Result<Self> {
        let flag = shade.int("flag");
        let mode = shade.int("light");
        let mut look = Self {
            flat: mode == 0,
            xray:(flag & (1<<1) != 0 && shade.float("xray_alpha") < 1.).then(|| shade.float("xray_alpha").clamp(0.,1.)),
            specular: flag & (1 << 4) != 0,
            flipped: flag & (1 << 6) != 0,
            rotation: (flag & (1 << 9) != 0).then(|| shade.float("studiolight_rot_z")),
            outline: (flag & 1 != 0).then(|| Vec3::from_array(shade.floats("object_outline_color"))),
            ..Self::default()
        };
        if flag & (1<<2) != 0 && mode != 0 && look.xray.is_none() {
            let [x,y,z] = scene.floats("display.light_direction");
            let shift = scene.float("display.shadow_shift");
            look.shadow = Some(Shadow { direction: Vec3::new(x,-z,y).normalize_or_zero(),
                intensity: shade.float("shadow_intensity").clamp(0.,1.), shift,
                focus: 1. - scene.float("display.shadow_focus").clamp(0.0001,0.99999)*(1.-shift) });
        }
        if flag & (1<<5) != 0 && look.xray.is_none() {
            let cavity_type = shade.int("cavity_type");
            if cavity_type != 0 {
                look.curvature = Some([
                    0.5 / shade.float("curvature_ridge_factor").powi(2).max(1e-4),
                    0.7 / shade.float("curvature_valley_factor").powi(2).max(1e-4),
                ]);
            }
            if cavity_type != 1 {
                let samples = scene.int("display.matcap_ssao_samples").clamp(1,512) as u32;
                look.cavity = Some(Cavity {
                    distance: scene.float("display.matcap_ssao_distance"),
                    attenuation: scene.float("display.matcap_ssao_attenuation"),
                    ridge: shade.float("cavity_ridge_factor"),
                    valley: shade.float("cavity_valley_factor"),
                    samples,
                });
            }
        }
        if mode == 2 {
            let name = shade.string("matcap");
            let name = if name.is_empty() { "basic_bright.exr" } else { name };
            look.matcap = Some(Matcap::load(&resource("matcap", name)?)?);
        } else if mode == 1 {
            let name = shade.string("studio_light");
            if !matches!(name, "" | "Default") {
                look.studio = Some(studio_file(&resource("studio", name)?)?);
            }
        }
        Ok(look)
    }

    pub fn needs_groups(&self) -> bool {
        self.outline.is_some() || self.curvature.is_some() || self.cavity.is_some()
    }

    pub(super) fn rotate(&self, lights: &mut [Light], view: Mat4) {
        let Some(angle) = self.rotation else { return; };
        let transform = view * Mat4::from_rotation_z(-angle);
        for light in lights {
            let Vec3 { x, y, z } = rgb(light.direction);
            light.direction = transform.transform_vector3(Vec3::new(x, z, y))
                .extend(light.direction[3]).to_array();
        }
    }

    pub(super) fn effects(&self, surfaces: &[Surface], film: &mut [[f32; 4]],
        groups: &[u32], [w, h]: [usize; 2], half_scale: Vec2, perspective: bool,
        jitter: u32, samples: u32, region: super::taa::Region,
    ) {
        if !self.needs_groups() { return; }
        let mut taps = [Vec3::ZERO;512];
        let kernel = if let Some(cavity) = self.cavity.as_ref().filter(|c| c.distance > 0.) {
            let (taps,noise_scale) = cavity_taps(&mut taps,cavity.samples,samples,jitter);
            Some((cavity,taps,noise_scale))
        } else { None };
        let index = |x: usize, y: usize| y * w + x;
        let object = |i: usize| {
            let surface = &surfaces[i];
            if surface.normal == [0.; 3] { 0 } else { groups[surface.material as usize] }
        };
        let rows = film[region.min[1]*w..region.max[1]*w].chunks_mut(w).enumerate();
        for (x,y,color) in rows.flat_map(|(y,row)| {
            row[region.min[0]..region.max[0]].iter_mut().enumerate()
                .map(move |(x,color)| (x+region.min[0],y+region.min[1],color))
        }) {
            let i = index(x,y);
            let s = &surfaces[i];
            let [up, down, right, left] = [index(x, y.saturating_sub(1)), index(x, (y + 1).min(h - 1)),
                index((x + 1).min(w - 1), y), index(x.saturating_sub(1), y)];
            let ids = [up, down, right, left].map(object);
            let mut factor = 1.;
            if let Some([ridge, valley]) = self.curvature
                && ids[0] == ids[1] && ids[2] == ids[3] && (ids[0] != 0 || ids[2] != 0)
            {
                let d = surfaces[up].normal[1] - surfaces[down].normal[1]
                    + surfaces[right].normal[0] - surfaces[left].normal[0];
                let c = if d < 0. { valley } else { ridge };
                let v = d.abs().min(0.5 / c);
                factor += 2. * d.signum() * v * (1. - v * c);
            }
            if s.normal != [0.;3] && let Some((cavity,taps,noise_scale)) = kernel {
                let pos = Vec3::from_array(s.view);
                let mut norm = Vec3::from_array(s.normal);
                if norm.dot(if perspective { -pos } else { Vec3::Z }) < 0. { norm = -norm; }
                let extent = half_scale * cavity.distance / if perspective { -pos.z } else { 1. };
                let [angle,radius] = BLUE_NOISE[((h-1-y)&63)*64+(x&63)];
                let (sin,cos) = (angle as f32*(std::f32::consts::TAU/256.)).sin_cos();
                let radius = (radius as f32/256.-0.5).clamp(-0.499,0.499)*noise_scale;
                let center = Vec2::new(x as f32+0.5,y as f32+0.5);
                let (mut cavities,mut edges) = (0.,0.);
                for tap in taps {
                    let delta = Vec2::new(tap.x*cos+tap.y*sin,tap.x*sin-tap.y*cos)*(tap.z+radius)*extent;
                    let p = center + delta;
                    if p.x < 0. || p.y < 0. || p.x >= w as f32 || p.y >= h as f32 { continue; }
                    let neighbor = &surfaces[index(p.x as usize,p.y as usize)];
                    let dir = if neighbor.normal == [0.;3] {
                        let xy = delta / extent * cavity.distance;
                        Vec3::new(xy.x,-xy.y,-cavity.distance)
                    } else {
                        let np = Vec3::from_array(neighbor.view);
                        let subpixel = p.fract() - Vec2::splat(0.5);
                        let xy = subpixel/half_scale * if perspective { -np.z } else { 1. };
                        np-pos+Vec3::new(xy.x,-xy.y,0.)
                    };
                    let len = dir.length();
                    if len == 0. { continue; }
                    let d = dir.dot(norm);
                    let bias = 0.05 * len + 0.0001;
                    let attenuation = (len * (1. + len * len * cavity.attenuation)).recip();
                    if d > -bias { cavities += d * attenuation; }
                    if -d > bias { edges -= d * attenuation; }
                }
                let inv = (taps.len() as f32).recip();
                factor *= (1. - (cavity.valley * cavities * inv).clamp(0., 1.)) * (1. + cavity.ridge * edges * inv);
            }
            let factor = factor.clamp(0., 4.);
            color[0] *= factor;
            color[1] *= factor;
            color[2] *= factor;
            if let Some(outline) = self.outline {
                let id = object(i);
                let alpha = ids.into_iter().filter(|&other| other != id).count() as f32 * 0.25;
                *color = (Vec4::from_array(*color) * (1. - alpha) + outline.extend(1.) * alpha).to_array();
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct TextureBindings {
    slots: Vec<Option<usize>>,
    maps: Vec<(super::program::TextureSet,i64)>,
    ids: rustc_hash::FxHashMap<(u64,usize,bool),usize>,
}

impl TextureBindings {
    pub(crate) fn bind(
        &mut self, slot: usize, image: Value<'_>, extension: usize, nearest: bool,
        load: impl Fn(Option<u32>) -> Result<crate::dom::media::ImagePixels>,
    ) -> Result<()> {
        let key = (image.old(),extension,nearest);
        let index = if let Some(&i) = self.ids.get(&key) { i } else {
            use super::program::{Texture,TextureSet};
            let texture = |tile,extension| -> Result<Texture> {
                let pixels = load(tile)?;
                let space = match image.string("colorspace_settings.name") {
                    "" if pixels.depth <= 32 => "sRGB",
                    "" => "Linear Rec.709",
                    space => space,
                };
                let color = ba_imaging::view::ColorTransform::new(space,"Linear Rec.709")
                    .with_context(|| format!("unsupported Workbench image color space {space}"))?;
                Ok(Texture::workbench(pixels,color,extension,nearest))
            };
            let map = if image.int("source") == 6 {
                let mut tiles = rustc_hash::FxHashMap::default();
                for tile in image.list("tiles") {
                    let number = u32::try_from(tile.int("tile_number"))?;
                    ensure!(number >= 1001,"invalid UDIM tile {number}");
                    tiles.insert(number,texture(Some(number),1)?);
                }
                TextureSet::Tiles(tiles)
            } else { TextureSet::Image(texture(None,extension)?) };
            let index = self.maps.len();
            self.maps.push((map,image.int("alpha_mode")));
            self.ids.insert(key,index);
            index
        };
        if self.slots.len() <= slot { self.slots.resize(slot+1,None); }
        self.slots[slot] = Some(index);
        Ok(())
    }

    pub(super) fn enabled(&self) -> bool { !self.maps.is_empty() }
    pub(super) fn sample(&self, material: u32, uv: Vec4) -> Option<Vec4> {
        let Some(i) = self.slots.get(material as usize).copied().flatten() else { return Some(Vec4::ZERO); };
        let (texture,alpha) = &self.maps[i];
        let color = texture.sample(Vec2::new(uv.x,uv.y),Vec4::new(1.,0.,1.,1.));
        if *alpha < 2 && color.w < 0.1 { return None; }
        let rgb = if *alpha == 1 && color.w > 0. { color.truncate()/color.w } else { color.truncate() };
        Some(rgb.extend(1.))
    }
}

pub(super) fn resource(kind: &str, name: &str) -> Result<PathBuf> {
    ensure!(matches!(Path::new(name).components().next(), Some(Component::Normal(part)) if part == name), "invalid studio-light resource name");
    let bundled = std::env::var_os("BAKU_DATAFILES").map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok()?.parent()?.parent().map(|root| root.join("share/baku")));
    let user_resource = if cfg!(target_os = "macos") { "Library/Application Support/Blender" }
        else if cfg!(windows) { "Blender Foundation/Blender" } else { ".config/blender" };
    let user_home = if cfg!(windows) { "APPDATA" } else { "HOME" };
    let custom = std::env::var_os("BLENDER_USER_DATAFILES").map(PathBuf::from)
        .or_else(|| std::env::var_os(user_home).map(|home| PathBuf::from(home).join(user_resource).join("5.3/datafiles")));
    let system = std::env::var_os("BLENDER_SYSTEM_DATAFILES").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(if cfg!(target_os = "macos") {
            "/Applications/Blender.app/Contents/Resources/5.3/datafiles"
        } else {
            "/usr/share/blender/5.3/datafiles"
        }));
    custom.into_iter().chain(bundled).chain(std::iter::once(system))
        .map(|root| root.join("studiolights").join(kind).join(name))
        .find(|path| path.is_file()).with_context(|| format!("missing studio-light {kind} {name:?}"))
}

pub(crate) fn random_color(name: &str, library: Option<&str>) -> [f32; 3] {
    fn hash(name: &str) -> u32 {
        const M: u32 = 0x5bd1e995;
        let (full, tail) = name.as_bytes().as_chunks::<4>();
        let mut hash = name.len() as u32 + 1;
        for &bytes in full {
            let k = u32::from_le_bytes(bytes).wrapping_mul(M);
            hash = hash.wrapping_mul(M) ^ (k ^ (k >> 24)).wrapping_mul(M);
        }
        let padded = std::array::from_fn(|i| tail.get(i).copied().unwrap_or(0));
        if tail.len() == 3 {
            let k = u32::from_le_bytes(padded).wrapping_mul(M);
            hash = hash.wrapping_mul(M) ^ (k ^ (k >> 24)).wrapping_mul(M);
        } else {
            hash = (hash ^ u32::from_le_bytes(padded)).wrapping_mul(M);
        }
        let h = (hash ^ (hash >> 13)).wrapping_mul(M);
        h ^ (h >> 15)
    }
    let mut seed = hash(name);
    if let Some(library) = library { seed = seed.wrapping_mul(13) ^ hash(library); }
    let h = crate::blend_bridge::eval::node_noise::hash_to_float2(seed,0) * 6.;
    // Blender converts from linear Rec.709 primaries, not the video transfer
    // function. Workbench's working RGB here already uses those primaries.
    [5.,3.,1.].map(|x: f32| 0.8 * (1. - 0.5 * (x+h).rem_euclid(6.).min(4. - (x+h).rem_euclid(6.)).clamp(0.,1.)))
}

fn studio_file(path: &Path) -> Result<([Light; 4], Vec3)> {
    let text = std::fs::read_to_string(path)?;
    let values: std::collections::HashMap<_, _> = text.lines().filter_map(|line| {
        let (key, value) = line.trim().split_once(char::is_whitespace)?;
        Some((key, value.trim().parse::<f32>().ok()?))
    }).collect();
    ensure!(values.get("version") == Some(&1.), "unrecognized studio light format: {}", path.display());
    let vec = |prefix: &str| Vec3::from_array(['x', 'y', 'z'].map(|c| values.get(format!("{prefix}.{c}").as_str()).copied().unwrap_or(0.)));
    let lights = std::array::from_fn(|index| {
        let key = |name| format!("light[{index}].{name}");
        let at = |name| values.get(key(name).as_str()).copied().unwrap_or(0.);
        let enabled = at("flag") != 0.;
        let wrap = if enabled { at("smooth") } else { 0. };
        let vector = |name| if enabled { vec(&key(name)) } else { Vec3::ZERO };
        Light { position: [0.; 4], direction: vector("vec").extend(wrap).to_array(),
            power: vector("col").extend(0.).to_array(), auxiliary: vector("spec").extend(0.).to_array() }
    });
    Ok((lights, vec("light_ambient")))
}

pub(crate) struct Matcap {
    pub(super) size: [u32; 2],
    pub(super) pixels: Vec<[[f32; 4]; 2]>,
}

impl Matcap {
    fn load(path: &Path) -> Result<Arc<Self>> {
        use exr::prelude::*;
        let image = read_all_flat_layers_from_file(path)?;
        let part = image.layer_data.first().context("empty matcap EXR")?;
        let [width, height] = [part.size.width(), part.size.height()];
        let mut pixels = vec![[[0.; 4]; 2]; width * height];
        for (layer, prefix) in ["diffuse", "specular"].into_iter().enumerate() {
            for (channel, suffix) in ['R', 'G', 'B'].into_iter().enumerate() {
                let name = format!("{prefix}.{suffix}");
                let plain = suffix.to_string();
                let Some(data) = image.layer_data.iter().find_map(|part| part.channel_data.list.iter().find(|c| {
                    c.name.eq(name.as_str()) || (layer == 0 && c.name.eq(plain.as_str()))
                })) else {
                    ensure!(layer != 0, "missing {name} in {}", path.display());
                    continue;
                };
                ensure!(data.sample_data.len() == pixels.len(), "matcap passes differ in size");
                for (pixel, value) in pixels.iter_mut().zip(data.sample_data.values_as_f32()) {
                    pixel[layer][channel] = value;
                }
            }
        }
        Ok(Arc::new(Self { size: [width as u32, height as u32], pixels }))
    }

    pub(super) fn sample(&self, n: Vec3, v: Vec3, flipped: bool, specular: bool, base: Vec3) -> Vec3 {
        let inv = (1. + v.z).recip();
        let cross = -v.x * v.y * inv;
        let u = n.dot(Vec3::new(1. - v.x * v.x * inv, cross, -v.x));
        let t = n.dot(Vec3::new(cross, 1. - v.y * v.y * inv, -v.y));
        let uv = Vec2::new(if flipped { -u } else { u }, -t) * 0.496 + Vec2::splat(0.5);
        let size = Vec2::new(self.size[0] as f32, self.size[1] as f32);
        let p = (uv * size - Vec2::splat(0.5)).clamp(Vec2::ZERO, size - Vec2::ONE);
        let lo = p.floor().as_uvec2();
        let hi = (lo + 1).min(glam::UVec2::from_array(self.size) - 1);
        let weight = p.fract();
        let at = |x, y| {
            let [d, s] = self.pixels[(y * self.size[0] + x) as usize];
            rgb(d) * base + if specular { rgb(s) } else { Vec3::ZERO }
        };
        at(lo.x, lo.y).lerp(at(hi.x, lo.y), weight.x).lerp(at(lo.x, hi.y).lerp(at(hi.x, hi.y), weight.x), weight.y)
    }
}
