use super::{Pixel, Raster, Record};
use image::{DynamicImage, GenericImageView, ImageBuffer};

#[derive(Clone, Copy)]
pub(crate) struct PackedStereo {
    mode: i64,
    flags: i64,
    subtype: i64,
}

impl PackedStereo {
    pub(crate) fn from_strip(scene: Record<'_>, strip: Record<'_>) -> Option<Self> {
        if scene.int("r.scemode") & (1 << 21) == 0 || strip.int("views_format") != 1
            || strip.int("flag") & (1 << 29) == 0
            || ba_core::dom::render::enabled_render_views(scene).take(2).count() < 2
        {
            return None;
        }
        let settings = strip.follow("stereo3d_format")?;
        let mode = settings.int("display_mode");
        let subtype = match mode {
            0 => settings.int("anaglyph_type"),
            1 => settings.int("interlace_type"),
            3 | 4 => 0,
            _ => return None,
        };
        Some(Self { mode, flags: settings.int("flag"), subtype })
    }

    fn unpack(&self, size: [usize; 2], eye: usize, float: bool, pixel: impl Fn(usize, usize) -> Pixel)
        -> Option<([usize; 2], Vec<Pixel>)> {
        let [w, h] = size;
        let squeezed = self.flags & 4 != 0;
        let [ow, oh] = match (self.mode, squeezed) {
            (3, false) => [w / 2, h],
            (4, false) => [w, h / 2],
            _ => size,
        };
        if ow == 0 || oh == 0 { return None; }
        let mut out = Vec::with_capacity(ow.checked_mul(oh)?);
        // Blender's row parity is measured from the bottom edge. Byte and float
        // interlace readers also use opposite eye slots.
        let swap = (self.flags as usize & 1) ^ usize::from(!float);
        for y in 0..oh {
            for x in 0..ow {
                let result = match self.mode {
                    3 | 4 => {
                        let cx = if self.mode == 3 { x + ow * (eye ^ usize::from(self.flags & 2 != 0)) } else { x };
                        let cy = if self.mode == 4 { y + oh * eye } else { y };
                        if !squeezed { pixel(cx, cy) } else {
                            // Unsqueeze the packed image before splitting it into eyes.
                            let horiz = self.mode == 3;
                            let coordinate = if horiz { cx } else { cy };
                            let n = if horiz { w } else { h };
                            let value = ((coordinate as f32 + 0.5) * 0.5 - 0.5).clamp(0., (n - 1) as f32);
                            let a = value.floor() as usize;
                            let b = (a + 1).min(n - 1);
                            let [lo, hi] = if horiz { [pixel(a, cy), pixel(b, cy)] } else { [pixel(cx, a), pixel(cx, b)] };
                            let t = value.fract();
                            std::array::from_fn(|i| (hi[i] - lo[i]).mul_add(t, lo[i]))
                        }
                    }
                    0 => {
                        let channels = match self.subtype { 1 => [1, 0, 1], 2 => [0, 0, 1], _ => [0, 1, 1] };
                        let mut value = pixel(x, y);
                        for (i, channel) in channels.into_iter().enumerate() {
                            if channel != eye { value[i] = 0.; }
                        }
                        value
                    }
                    1 => {
                        let row = h - 1 - y;
                        let order = match self.subtype { 1 => x, 2 => x + row, _ => row };
                        if (order & 1) ^ swap == eye { pixel(x, y) } else { [0.; 4] }
                    }
                    _ => pixel(x, y),
                };
                out.push(result);
            }
        }
        Some(([ow, oh], out))
    }

    pub(super) fn raster(self, source: &Raster, eye: usize) -> Option<Raster> {
        let ([w, h], pixels) = self.unpack([source.w, source.h], eye.min(1), source.float,
            |x, y| source.pixel(y * source.w + x))?;
        Some(Raster::from_pixels(w, h, pixels, source.float))
    }

    pub(crate) fn image(self, source: &DynamicImage, eye: usize) -> Option<DynamicImage> {
        let size = [source.width() as usize, source.height() as usize];
        let float = matches!(source, DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_));
        let ([w, h], pixels) = self.unpack(size, eye.min(1), float, |x, y| {
            let [x, y] = [x as u32, y as u32];
            match source {
                DynamicImage::ImageRgba32F(img) => img.get_pixel(x, y).0,
                DynamicImage::ImageRgb32F(img) => {
                    let [r, g, b] = img.get_pixel(x, y).0;
                    [r, g, b, 1.]
                }
                _ => source.get_pixel(x, y).0.map(|x| f32::from(x) / 255.),
            }
        })?;
        if float {
            ImageBuffer::from_raw(w as u32, h as u32, pixels.into_flattened()).map(DynamicImage::ImageRgba32F)
        } else {
            let bytes = pixels.into_iter().flatten().map(|v| (v.clamp(0., 1.) * 255.).round() as u8).collect();
            ImageBuffer::from_raw(w as u32, h as u32, bytes).map(DynamicImage::ImageRgba8)
        }
    }
}
