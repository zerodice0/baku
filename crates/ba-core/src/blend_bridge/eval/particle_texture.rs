//! Scalar and RGB legacy textures shared by particle systems and texture forces.
use ba_blend::{Value, hair::particle_birth::particle_turbulence};
use glam::Vec3;
use std::{borrow::Cow, io::Read, path::Path};

const IMAGE_LIMIT: usize = 64 * 1024 * 1024;

fn image_bytes<'a>(image: Value<'a>, dir: Option<&Path>) -> Option<Cow<'a, [u8]>> {
    if let Some(packed) = image.list("packedfiles").next().and_then(|i| i.follow("packedfile"))
        .or_else(|| image.follow("packedfile"))
    {
        let length = usize::try_from(packed.int("size")).ok()?;
        if length > IMAGE_LIMIT { return None; }
        return packed.data("data")?.get(..length).map(Cow::Borrowed);
    }
    if !crate::blend_bridge::eval::external_reads_allowed() { return None; }
    let field = if image.field("filepath").is_some() { "filepath" } else { "name" };
    let name = image.string(field).replace('\\', "/");
    if name.is_empty() { return None; }
    let relative = name.strip_prefix("//");
    let path = Path::new(relative.unwrap_or(&name));
    let base = if relative.is_some() || !path.is_absolute() { Some(dir?.canonicalize().ok()?) } else { None };
    if relative.is_some() && path.is_absolute() { return None; }
    let file = base.as_ref().map_or_else(|| path.to_path_buf(), |base| base.join(path)).canonicalize().ok()?;
    if image.file().root_bound().or(base.as_deref()).is_some_and(|root| !file.starts_with(root)) { return None; }
    let file = std::fs::File::open(file).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > IMAGE_LIMIT as u64 { return None; }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(IMAGE_LIMIT as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= IMAGE_LIMIT).then_some(Cow::Owned(bytes))
}

pub(super) struct Texture {
    kind: Kind,
    bright: f32,
    contrast: f32,
    clamp: bool,
}

enum Kind {
    Blend {
        shape: i64,
        flip: bool,
    },
    Clouds {
        size: f32,
        depth: i32,
        color: bool,
        hard: bool,
        basis: i32,
    },
    Image {
        pixels: image::RgbaImage,
        extend: i64,
        repeat: [f32; 2],
        crop: [f32; 4],
    },
}

#[derive(Clone, Copy)]
pub(super) enum ValueAt {
    Scalar(f32),
    Rgb(Vec3),
}
impl ValueAt {
    pub(super) fn scalar(self) -> f32 {
        match self {
            Self::Scalar(x) => x,
            Self::Rgb(v) => (v.x + v.y + v.z) / 3.,
        }
    }
}

impl Texture {
    pub(super) fn from_tex(tex: Value<'_>, dir: Option<&Path>) -> Option<Self> {
        let flags = tex.int("flag");
        if tex.ty() != "Tex" || flags & 1 != 0 || tex.int("use_nodes") != 0 {
            return None;
        }
        let kind = match tex.int("type") {
            5 => Kind::Blend {
                shape: tex.int("stype"),
                flip: flags & 2 != 0,
            },
            1 if matches!(tex.int("noisebasis"), 0..=8) => Kind::Clouds {
                size: tex.float("noisesize"),
                depth: i32::try_from(tex.int("noisedepth")).ok()?.clamp(0, 20),
                color: tex.int("stype") != 0,
                hard: tex.int("noisetype") != 0,
                basis: tex.int("noisebasis") as i32,
            },
            8 if matches!(tex.int("extend"), 1..=4) && flags & ((1 << 7) | (1 << 8)) == 0 => {
                let cursor = std::io::Cursor::new(image_bytes(tex.follow("ima")?, dir)?);
                let mut r = image::ImageReader::new(cursor).with_guessed_format().ok()?;
                let mut limits = image::Limits::default();
                limits.max_alloc = Some(IMAGE_LIMIT as u64);
                limits.max_image_width = Some(8192);
                limits.max_image_height = Some(8192);
                r.limits(limits);
                Kind::Image {
                    pixels: r.decode().ok()?.to_rgba8(),
                    extend: tex.int("extend"),
                    repeat: [
                        tex.int("xrepeat").max(1) as f32,
                        tex.int("yrepeat").max(1) as f32,
                    ],
                    crop: [
                        tex.float("cropxmin"),
                        tex.float("cropymin"),
                        tex.float("cropxmax"),
                        tex.float("cropymax"),
                    ],
                }
            }
            _ => return None,
        };
        Some(Self {
            kind,
            bright: tex.float("bright"),
            contrast: tex.float("contrast"),
            clamp: flags & (1 << 10) == 0,
        })
    }

    pub(super) fn at(&self, p: Vec3) -> ValueAt {
        let adjust = |x: f32| {
            let x = (x - 0.5) * self.contrast + self.bright - 0.5;
            if self.clamp { x.clamp(0., 1.) } else { x }
        };
        match &self.kind {
            Kind::Blend { shape, flip } => {
                let (x, y) = if *flip { (p.y, p.x) } else { (p.x, p.y) };
                let a = (1. + x) * 0.5;
                let v = match shape {
                    0 => a,
                    1 => a.max(0.).powi(2),
                    2 => {
                        let a = a.clamp(0., 1.);
                        a * a * (3. - 2. * a)
                    }
                    3 => (2. + x + y) * 0.25,
                    4 => (1. - p.length()).max(0.),
                    5 => (1. - p.length()).max(0.).powi(2),
                    6 => y.atan2(x) / std::f32::consts::TAU + 0.5,
                    _ => a,
                };
                ValueAt::Scalar(adjust(v))
            }
            Kind::Clouds {
                size,
                depth,
                color,
                hard,
                basis,
            } => {
                let noise = |x, y, z| {
                    if *basis == 1 {
                        return super::super::clouds::turbulence(
                            [x, y, z],
                            if *size == 0. { 1. } else { size.recip() },
                            *depth as u32,
                            *hard,
                        );
                    }
                    particle_turbulence(*size, x, y, z, *depth, *basis, *hard)
                };
                let a = adjust(noise(p.x, p.y, p.z));
                if *color {
                    ValueAt::Rgb(Vec3::new(
                        a,
                        adjust(noise(p.y, p.x, p.z)),
                        adjust(noise(p.y, p.z, p.x)),
                    ))
                } else {
                    ValueAt::Scalar(a)
                }
            }
            Kind::Image {
                pixels,
                extend,
                repeat,
                crop,
            } => {
                let uv = p * 0.5 + Vec3::splat(0.5);
                let mut u = uv.x * repeat[0];
                let mut v = uv.y * repeat[1];
                if *extend == 3 {
                    u = u.rem_euclid(1.);
                    v = v.rem_euclid(1.);
                }
                u = crop[0] + (crop[2] - crop[0]) * u;
                v = crop[1] + (crop[3] - crop[1]) * v;
                if matches!(*extend, 2 | 4)
                    && (u < 0.
                        || u > 1.
                        || v < 0.
                        || v > 1.
                        || (*extend == 4 && (uv.z < 0. || uv.z > 1.)))
                {
                    return ValueAt::Rgb(Vec3::ZERO);
                }
                let (w, h) = pixels.dimensions();
                if w == 0 || h == 0 {
                    return ValueAt::Rgb(Vec3::ZERO);
                }
                let x = (u * w as f32 - 0.5).clamp(0., (w - 1) as f32);
                let y = ((1. - v) * h as f32 - 0.5).clamp(0., (h - 1) as f32);
                let (x0, y0) = (x as u32, y as u32);
                let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
                let sample = |a, b| {
                    let [r, g, b, _] = pixels.get_pixel(a, b).0;
                    Vec3::new(r as f32, g as f32, b as f32) / 255.
                };
                let tx = x - x0 as f32;
                let ty = y - y0 as f32;
                let c = sample(x0, y0)
                    .lerp(sample(x1, y0), tx)
                    .lerp(sample(x0, y1).lerp(sample(x1, y1), tx), ty);
                ValueAt::Rgb(Vec3::new(adjust(c.x), adjust(c.y), adjust(c.z)))
            }
        }
    }
}
