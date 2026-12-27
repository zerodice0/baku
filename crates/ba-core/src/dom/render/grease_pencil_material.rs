use super::*;
use crate::blend_bridge::ramp::Evaluator;
use crate::dom::media::{self, ImagePixels};
use ba_blend::material::{ColorRamp, RampStop};
use std::{io::Read, path::Path, sync::Arc};

pub(super) struct ImageTexture {
    pixels: ImagePixels,
    premul: bool,
}
impl ImageTexture {
    pub(super) fn packed(ima: Value<'_>) -> Option<&[u8]> {
        let packed = ima
            .list("packedfiles")
            .next()
            .and_then(|p| p.follow("packedfile"))
            .or_else(|| ima.follow("packedfile"))?;
        let n = usize::try_from(packed.int("size")).ok()?;
        packed.data("data")?.get(..n)
    }
    fn new(ima: Value<'_>, document: &Path) -> Option<Self> {
        // Stock GP binds a fresh ImageUser and its frame is zero.
        let mut pixels = read_image(ima, document, 0).ok()?;
        let color = ima.string("colorspace_settings.name");
        let alpha = ima.int("alpha_mode");
        let srgb = !matches!(color, "Non-Color" | "Raw" | "Linear" | "Linear Rec.709");
        if srgb || alpha == 3 {
            for p in pixels.rgba.as_chunks_mut::<4>().0 {
                if srgb {
                    for c in &mut p[..3] {
                        *c = if *c <= 0.04045 {
                            *c / 12.92
                        } else {
                            ((*c + 0.055) / 1.055).powf(2.4)
                        };
                    }
                }
                if alpha == 3 {
                    p[3] = 1.;
                }
            }
        }
        Some(Self {
            pixels,
            premul: alpha == 1,
        })
    }
    fn sample(&self, uv: Vec2, clamp: bool) -> Vec4 {
        let (w, h) = (self.pixels.width, self.pixels.height);
        if !uv.is_finite() || w == 0 || h == 0 {
            return Vec4::ZERO;
        }
        let uv = if clamp {
            uv.clamp(Vec2::ZERO, Vec2::ONE)
        } else {
            Vec2::new(uv.x.rem_euclid(1.), uv.y.rem_euclid(1.))
        };
        let px = uv.x * w as f32 - 0.5;
        let py = uv.y * h as f32 - 0.5;
        // The shader clamps the coordinates, not the repeat sampler. At U/V
        // equal to 0 or 1 the filter still blends the opposite image borders.
        let edge = |x: i32, n: u32| x.rem_euclid(n as i32) as u32;
        let at = |x, y| {
            let i = (edge(y, h) as usize * w as usize + edge(x, w) as usize) * 4;
            Vec4::from_slice(&self.pixels.rgba[i..i + 4])
        };
        let x = px.floor() as i32;
        let y = py.floor() as i32;
        let tx = px - px.floor();
        let ty = py - py.floor();
        let c = at(x, y)
            .lerp(at(x + 1, y), tx)
            .lerp(at(x, y + 1).lerp(at(x + 1, y + 1), tx), ty);
        if self.premul && c.w > 0. {
            (c.truncate() / c.w).extend(c.w)
        } else {
            c
        }
    }
}

pub(super) struct Texture {
    source: Source,
    mix: f32,
    transform: glam::Mat2,
    offset: Vec2,
    clamp: bool,
    pub(super) line_scale: f32,
}
enum Source {
    Image(Arc<ImageTexture>),
    Gradient { colors: Box<[Vec4]>, radial: bool },
}
fn srgb_vec(v: Vec4) -> Vec4 {
    Vec4::new(
        linear(srgb(v.x)),
        linear(srgb(v.y)),
        linear(srgb(v.z)),
        (v.w.clamp(0., 1.) * 255.).round() / 255.,
    )
}
pub(super) fn ramp(value: Value<'_>) -> Option<Evaluator> {
    let data = value.field("data")?;
    let stops = (0..value.int("tot").clamp(0, 32) as usize)
        .filter_map(|i| {
            let r = data.at(i)?;
            let pos = r.float("pos");
            Some(RampStop {
                position: pos,
                pos,
                color: [r.float("r"), r.float("g"), r.float("b"), r.float("a")],
            })
        })
        .collect();
    Evaluator::new(&ColorRamp {
        old: 0,
        name: String::new(),
        storage_old: value.old(),
        interpolation: value.int("ipotype") as u8,
        hue_interpolation: value.int("ipotype_hue") as u8,
        color_mode: value.int("color_mode") as u8,
        active: 0,
        stops,
    })
    .ok()
}
pub(in crate::dom) fn read_image(
    ima: Value<'_>,
    document: &Path,
    frame: i32,
) -> Result<ImagePixels> {
    use crate::dom::ShimError;
    const MAX_BYTES: u64 = 256 << 20;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 << 20);
    let n = ima.id_name();
    if ima.int("source") != 2
        && let Some(bytes) = ImageTexture::packed(ima)
    {
        if bytes.len() > MAX_BYTES as usize {
            return Err(ShimError::range(format!(
                "packed image '{n}' exceeds byte budget"
            )));
        }
        return media::decode_image_pixels_with_limits(bytes, limits);
    }
    let path = ima.string(if ima.field("filepath").is_some() {
        "filepath"
    } else {
        "name"
    });
    let seq;
    let path = match ima.int("source") {
        1 => path,
        2 => {
            seq = sequence_frame(path, frame);
            &seq
        }
        _ => {
            return Err(ShimError::unsupported(format!(
                "image '{n}' source {}",
                ima.int("source")
            )));
        }
    };
    let file = crate::blend_bridge::external_open(
        media::resolve_document_image(document, path)?
            .ok_or_else(|| ShimError::missing(format!("image '{n}' file '{path}'")))?,
    )?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES as usize {
        return Err(ShimError::range(format!("image '{n}' exceeds byte budget")));
    }
    media::decode_image_pixels_with_limits(&bytes, limits)
}

fn sequence_frame(path: &str, frame: i32) -> String {
    let name = path.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let end = path[name..].rfind('.').map_or(path.len(), |i| name + i);
    let Some(last) = path[name..end].rfind(|c: char| c.is_ascii_digit()) else {
        return path.to_owned();
    };
    let last = name + last + 1;
    let begin = path[name..last]
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(name, |i| name + i + 1);
    format!(
        "{}{:0width$}{}",
        &path[..begin],
        frame,
        &path[last..],
        width = last - begin
    )
}
impl Texture {
    pub(super) fn read(
        style: Value<'_>,
        fill: bool,
        document: &Path,
        images: &mut HashMap<u64, Option<Arc<ImageTexture>>>,
    ) -> Option<Arc<Self>> {
        let kind = style.int(if fill { "fill_style" } else { "stroke_style" });
        let gradient = fill && kind == 1;
        let source = if gradient {
            let ev = ramp(style.follow("gradient")?)?;
            // GP builds a normalized RGBA8 color-band texture, not a float ramp.
            const N: usize = 257;
            let colors = (0..N)
                .map(|i| srgb_vec(Vec4::from_array(ev.sample(i as f32 / (N - 1) as f32))))
                .collect();
            Source::Gradient {
                colors,
                radial: style.int("gradient_type") == 1,
            }
        } else if (fill && kind == 3) || (!fill && kind == 1) {
            let ima = style.follow(if fill { "ima" } else { "sima" })?;
            Source::Image(
                images
                    .entry(ima.old())
                    .or_insert_with(|| ImageTexture::new(ima, document).map(Arc::new))
                    .as_ref()?
                    .clone(),
            )
        } else {
            return None;
        };
        let val = |x: f32| {
            if x.is_finite() && x != 0. {
                x.recip()
            } else {
                0.
            }
        };
        let transform = if fill {
            let scale = Vec2::from_array(style.floats("texture_scale"));
            glam::Mat2::from_diagonal(Vec2::new(val(scale.x), val(scale.y)))
                * glam::Mat2::from_angle(-style.float("texture_angle"))
        } else {
            glam::Mat2::IDENTITY
        };
        Some(Arc::new(Self {
            source,
            transform,
            offset: if fill {
                Vec2::splat(0.5) + transform * Vec2::from_array(style.floats("texture_offset"))
            } else {
                Vec2::ZERO
            },
            clamp: fill && style.int("flag") & 16 != 0,
            line_scale: 500. * val(style.float("texture_pixsize")),
            mix: if gradient {
                1.
            } else {
                1. - style
                    .float(if fill {
                        "mix_factor"
                    } else {
                        "mix_stroke_factor"
                    })
                    .clamp(0., 1.)
            },
        }))
    }
    pub(super) fn gradient(&self) -> bool {
        matches!(self.source, Source::Gradient { .. })
    }
    pub(super) fn shade(&self, uv: Vec2, color: Vec4) -> Vec4 {
        let uv = self.transform * uv + self.offset;
        let tex = match &self.source {
            Source::Image(image) => image.sample(uv, self.clamp),
            Source::Gradient { colors, radial } => {
                let t = if *radial {
                    (uv * 2. - Vec2::ONE).length()
                } else {
                    uv.x
                };
                let x = (t.clamp(0., 1.) * colors.len() as f32 - 0.5)
                    .clamp(0., (colors.len() - 1) as f32);
                colors[x.floor() as usize].lerp(colors[x.ceil() as usize], x.fract())
            }
        };
        color
            .truncate()
            .lerp(tex.truncate(), self.mix)
            .extend(color.w * tex.w)
    }
}

pub(super) struct FillCoordinates {
    anchor: Vec3,
    basis: [Vec3; 2],
    transform: glam::Mat2,
    offset: Vec2,
}
impl FillCoordinates {
    pub(super) fn new(s: &Stroke, normal: Vec3) -> Self {
        let (anchor, basis) = if s.points.len() >= 3 {
            let a = s.points[0].xyz;
            let x = (s.points[1].xyz - a).normalize_or_zero();
            let y = normal.cross(x).normalize_or_zero();
            if y == Vec3::ZERO {
                (Vec3::ZERO, [Vec3::X, Vec3::Y])
            } else {
                (a, [x, y])
            }
        } else {
            (Vec3::ZERO, [Vec3::X, Vec3::Y])
        };
        let inv = |x: f32| if x == 0. { 0. } else { x.recip() };
        let transform = glam::Mat2::from_angle(s.fill_uv_rotation)
            * glam::Mat2::from_diagonal(Vec2::new(inv(s.fill_uv_scale.x), inv(s.fill_uv_scale.y)));
        Self {
            anchor,
            basis,
            transform,
            offset: s.fill_uv_offset,
        }
    }
    pub(super) fn at(&self, p: Vec3) -> Vec2 {
        let v = p - self.anchor;
        self.transform * Vec2::new(self.basis[0].dot(v), self.basis[1].dot(v)) + self.offset
    }
}
