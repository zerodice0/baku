use super::{Edit, Handle, ImagePixels, Key, NativeEngine, Result, ShimError, Value, rgba_len};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

type CachedPixels = (Handle, u64, i64, Option<PathBuf>, Arc<ImagePixels>);

/// The last requested buffer stays resident for pixel-wise reads. Availability survives
/// replacing that working buffer, as the document can regenerate its managed image buffers.
#[derive(Default)]
pub(in crate::dom) struct ApiImageBuffers {
    last: Option<CachedPixels>,
    available: HashMap<Handle, bool>,
}

pub(super) fn png_resolution(mut bytes: &[u8]) -> Option<[f32; 2]> {
    bytes = bytes.get(8..)?;
    while let Some(header) = bytes.get(..8) {
        let size = u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
        let kind = &header[4..];
        if kind == b"IDAT" {
            return None;
        }
        let data = bytes.get(8..8usize.checked_add(size)?)?;
        if kind == b"pHYs" && size == 9 && data[8] == 1 {
            return Some([
                u32::from_be_bytes(data[..4].try_into().ok()?) as f32,
                u32::from_be_bytes(data[4..8].try_into().ok()?) as f32,
            ]);
        }
        bytes = bytes.get(12usize.checked_add(size)?..)?;
    }
    None
}
fn srgb(x: f32) -> f32 {
    if x < 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}
fn hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h * 6.;
    let c = v * s;
    let x = c * (1. - ((h % 2.) - 1.).abs());
    let m = v - c;
    (match h as i32 {
        0 => [c, x, 0.],
        1 => [x, c, 0.],
        2 => [0., c, x],
        3 => [0., x, c],
        4 => [x, 0., c],
        _ => [c, 0., x],
    })
    .map(|x| x + m)
}

// Coverage from Blender's DejaVu Sans Mono datafile at the UV grid's fixed 54 px.
fn draw_grid_text(rgba: &mut [f32], width: u32, height: u32, float: bool) {
    const W: usize = 33;
    const H: usize = 48;
    static ALPHA: &[u8; 36 * W * H] = include_bytes!("apidata_grid_alpha.bin");
    let width = width as usize;
    let height = height as usize;
    if width <= 31 || height <= 34 {
        return;
    }
    let mut draw = |glyph: usize, x: usize, y: usize, white: bool| {
        let rows = ALPHA[glyph * W * H..(glyph + 1) * W * H].chunks_exact(W);
        for (dy, row) in rows.take(height.saturating_sub(y)).enumerate() {
            let dst = &mut rgba[((y + dy) * width + x.min(width)) * 4..((y + dy + 1) * width) * 4];
            for (&a, p) in row
                .iter()
                .zip(dst.chunks_exact_mut(4))
                .filter(|(a, _)| **a != 0)
            {
                if float {
                    let a = f32::from(a) / 255.;
                    let fg = if white { a } else { 0. };
                    for v in &mut p[..3] {
                        *v = (1. - a) * *v + fg;
                    }
                } else {
                    let a = u32::from(a);
                    let fg = if white { a * 255 } else { 0 };
                    for v in &mut p[..3] {
                        *v = (((255 - a) * (*v * 255.).round() as u32 + fg + 127) / 255) as f32
                            / 255.;
                    }
                }
            }
        }
    };
    for (j, y) in (0..height).step_by(128).enumerate() {
        for (i, x) in (0..width).step_by(128).enumerate() {
            for (dx, dy, ink) in [
                (-2, 0, true),
                (2, 0, true),
                (0, -2, true),
                (0, 2, true),
                (-2, -2, true),
                (2, 2, true),
                (-2, 2, true),
                (2, -2, true),
                (0, 0, false),
            ] {
                let px = (x + 33).saturating_add_signed(dx);
                let py = (y + 44 - 8).saturating_add_signed(dy);
                draw(j % 36, px, py, ink);
                draw((27 + i) % 36, px + W, py, ink);
            }
        }
    }
}
pub(super) fn generated_len(w: u32, h: u32) -> Result<usize> {
    let len = rgba_len(w, h)?;
    if len > 128 * 1024 * 1024 {
        return Err(ShimError::range("generated image buffer too large"));
    }
    Ok(len)
}
/// Blender's generated checker buffers (BKE_image_buf_fill_checker[_color]).
pub(super) fn generated(v: Value<'_>) -> Result<ImagePixels> {
    let v = v
        .follow("tiles.first")
        .filter(|tile| tile.int("gen_x") > 0)
        .unwrap_or(v);
    let (w, h) = (
        u32::try_from(v.int("gen_x")).unwrap_or(0),
        u32::try_from(v.int("gen_y")).unwrap_or(0),
    );
    let ty = v.int("gen_type");
    let float = v.int("gen_flag") & 1 != 0;
    let len = generated_len(w, h)?;
    let mut rgba = vec![0.; len];
    if ty == 0 {
        let mut c = v.floats::<4>("gen_color");
        if !float {
            c = c.map(|x| (x.clamp(0., 1.) * 255.).round() / 255.);
        }
        for dst in rgba.chunks_exact_mut(4) {
            dst.copy_from_slice(&c);
        }
    } else {
        let step = (w / 8).max(1).next_power_of_two().max(8);
        for (i, dst) in rgba.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            let c = if ty == 1 {
                let (cx, cy) = (x % 32, y % 32);
                if cx.abs_diff(16) < 4 && cy.abs_diff(16) < 4 && (cx == 16 || cy == 16) {
                    let c = hsv(
                        ((x / 32) as f32 * 0.125 - (y / 32) as f32 * 0.125).abs() % 1.,
                        0.9,
                        0.9,
                    );
                    if float {
                        c.map(srgb)
                    } else {
                        c.map(|x| (x * 255.).floor() / 255.)
                    }
                } else {
                    let dark = (x / 32 + y / 32) % 2 != 0;
                    [if float {
                        srgb(if dark { 0.25 } else { 0.58 })
                    } else {
                        f32::from(if dark { 64u8 } else { 150u8 }) / 255.
                    }; 3]
                }
            } else {
                let hue = ((x / step) as f64 / w as f64 * step as f64) as f32;
                let mut rgb = hsv(hue, 1., (0.1 + y as f64 * (0.4 / h as f64)) as f32);
                if float {
                    rgb = rgb.map(|x| {
                        if x < 0.081 {
                            x / 4.5
                        } else {
                            ((x + 0.099) / 1.099).powf(1. / 0.45)
                        }
                    });
                } else {
                    rgb = rgb.map(|x| (x * 255.).floor());
                }
                for (s, mut d) in [(1, 0.03_f32), (4, 0.05), (32, 0.07), (128, 0.15)] {
                    if (x / s) % 2 != (y / s) % 2 {
                        d *= 0.5;
                    }
                    rgb = rgb.map(|v| {
                        if float {
                            (v + d).min(1.)
                        } else {
                            (v + (d * 255.).floor()).min(255.)
                        }
                    });
                }
                if x % 32 == 0 || y % 32 == 0 {
                    rgb = rgb.map(|v| {
                        if float {
                            (v + 0.25).min(1.)
                        } else {
                            (v + 63.).min(255.)
                        }
                    });
                }
                if float { rgb } else { rgb.map(|x| x / 255.) }
            };
            dst.copy_from_slice(&[c[0], c[1], c[2], 1.]);
        }
    }
    if ty == 2 {
        draw_grid_text(&mut rgba, w, h, float);
        if float {
            for dst in rgba.chunks_exact_mut(4) {
                for v in &mut dst[..3] {
                    *v = srgb(*v);
                }
            }
        }
    }
    let mut pixels = ImagePixels::new(w, h, rgba)?;
    let depth = v.int("gen_depth");
    if depth > 0 {
        // SDNA stores channel planes at eight bits per channel; float buffers use 32.
        pixels.depth = if float && depth <= 32 { depth as u32 * 4 } else { depth as u32 };
    }
    Ok(pixels)
}

pub(super) fn set_tile(
    e: &mut Edit<'_>,
    k: Key,
    w: u32,
    h: u32,
    c: [f32; 4],
    flags: i64,
    depth: i64,
) -> Result<()> {
    if e.file.dna().find("ImageTile").is_none() {
        return Ok(());
    }
    let old = e.value(k)?.ptr("tiles.first");
    let tile = if old == 0 {
        let a = e.add(k.old, "ImageTile", 1)?;
        e.int(a, "tile_number", 1001)?;
        e.push(k, "tiles", a)?;
        a
    } else {
        Key::data(k.old, old)
    };
    e.int(tile, "gen_x", w.into())?;
    e.int(tile, "gen_y", h.into())?;
    e.int(tile, "gen_type", 0)?;
    e.int(tile, "gen_depth", depth)?;
    e.int(tile, "gen_flag", flags | 2)?;
    e.floats(tile, "gen_color", &c)
}

impl NativeEngine {
    pub fn apidata_cached_pixels(
        &self,
        h: Handle,
        frame: i64,
        source: Option<&Path>,
    ) -> Option<Arc<ImagePixels>> {
        let state = self
            .doc
            .apidata_buffers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (handle, rev, f, path, pixels) = state.last.as_ref()?;
        (*handle == h && *rev == self.authored_rev() && *f == frame && path.as_deref() == source)
            .then(|| Arc::clone(pixels))
    }
    pub fn apidata_remember_pixels(
        &self,
        h: Handle,
        frame: i64,
        source: Option<PathBuf>,
        pixels: ImagePixels,
    ) -> Arc<ImagePixels> {
        let pixels = Arc::new(pixels);
        let mut state = self
            .doc
            .apidata_buffers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.available.insert(h, true);
        state.last = Some((h, self.authored_rev(), frame, source, Arc::clone(&pixels)));
        pixels
    }
    pub fn apidata_image_has_data(&self, h: Handle) -> Result<bool> {
        let v = self.value(h)?;
        if let Some(&ready) = self
            .doc
            .apidata_buffers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .available
            .get(&h)
        {
            return Ok(ready);
        }
        Ok(v.ptr("packedfiles.first") != 0
            || v.ptr("packedfile") != 0
            || v.int("source") == 4
            || (v.int("source") == 6
                && v.follow("tiles.first")
                    .is_some_and(|t| t.int("gen_flag") & 2 != 0)))
    }
    pub fn apidata_image_evict(&self, h: Handle) {
        let mut state = self
            .doc
            .apidata_buffers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.available.insert(h, false);
        if state.last.as_ref().is_some_and(|x| x.0 == h) {
            state.last = None;
        }
    }
    pub fn apidata_image_make_tiled(&mut self, h: Handle) -> Result<()> {
        self.writable(h)?;
        self.edit(|e| e.int(h.key, "source", 6))
    }
    pub fn apidata_image_buffers_free(&mut self, h: Handle) -> Result<()> {
        self.writable(h)?;
        if self.image_is_ephemeral_packed(h) {
            let v = self.value(h)?;
            let rows: Vec<_> = v
                .list("packedfiles")
                .filter_map(|p| {
                    p.follow("packedfile")
                        .map(|b| (p.old(), b.old(), b.ptr("data")))
                })
                .collect();
            self.edit(|e| {
                for (p, b, data) in rows {
                    let key = Key::data(h.owner(), p);
                    e.unlink(h.key, "packedfiles", key)?;
                    e.delete(key)?;
                    e.delete(Key::data(h.owner(), b))?;
                    if data != 0 {
                        e.delete(Key::data(h.owner(), data))?;
                    }
                }
                if e.value(h.key)?.int("gen_x") > 0 && e.value(h.key)?.string("filepath").is_empty()
                {
                    e.int(h.key, "source", 4)?;
                }
                Ok(())
            })?;
        }
        self.image_clear_dirty(h, true);
        self.apidata_image_evict(h);
        Ok(())
    }
    pub fn apidata_tile_active(&self, image: Handle) -> Result<Option<Handle>> {
        let v=self.value(image)?;
        if v.ty()!="Image"||v.int("source")!=6{return Ok(None);}
        let i=v.int("active_tile_index").max(0) as usize;
        v.list("tiles").nth(i).map(|t|self.handle(Key::data(image.owner(),t.old()))).transpose()
    }

    pub fn apidata_tile_remove_active(&mut self, image: Handle) -> Result<bool> {
        let Some(tile)=self.apidata_tile_active(image)? else{return Ok(false);};
        let v=self.value(image)?;
        let count=v.list("tiles").count();
        if count<=1{return Ok(false);}
        let index=v.int("active_tile_index");
        let number=self.value(tile)?.int("tile_number");
        self.writable(image)?;
        self.edit(|e|{
            super::remove_image_packs(e,image.key,Some(number))?;
            e.unlink(image.key,"tiles",tile.key)?;
            e.delete(tile.key)?;
            e.int(image.key,"active_tile_index",index.min(count as i64-2))
        })?;
        self.image_clear_dirty(image,true);
        self.apidata_image_evict(image);
        Ok(true)
    }

    pub fn apidata_tile_generate(&mut self, image: Handle, size: [i32;2], kind: i64, rgba: [f32;4], float: bool, alpha: bool) -> Result<bool> {
        let Some(tile)=self.apidata_tile_active(image)? else{return Ok(false);};
        let number=self.value(tile)?.int("tile_number");
        self.writable(image)?;
        self.edit(|e|{
            super::remove_image_packs(e,image.key,Some(number))?;
            e.int(tile.key,"gen_x",i64::from(size[0]))?;
            e.int(tile.key,"gen_y",i64::from(size[1]))?;
            e.int(tile.key,"gen_type",kind)?;
            e.int(tile.key,"gen_flag",2|i64::from(float))?;
            e.int(tile.key,"gen_depth",if alpha{32}else{24})?;
            e.floats(tile.key,"gen_color",&rgba)
        })?;
        self.image_clear_dirty(image,true);
        self.apidata_image_evict(image);
        Ok(true)
    }

    /// Read only bytes present in the document; this path never resolves a filepath.
    pub fn apidata_inline_image(&self, h: Handle) -> Result<Option<ImagePixels>> {
        self.apidata_inline_tile(h, None)
    }
    pub fn apidata_inline_tile(
        &self,
        h: Handle,
        number: Option<i64>,
    ) -> Result<Option<ImagePixels>> {
        let v = self.value(h)?;
        if v.int("source") == 6 {
            let tile = if let Some(n) = number {
                v.list("tiles").find(|tile| tile.int("tile_number") == n)
            } else {
                v.follow("tiles.first")
            };
            let Some(tile) = tile else {
                return Ok(None);
            };
            let n = tile.int("tile_number");
            for record in v
                .list("packedfiles")
                .filter(|p| p.int("tile_number") == n && p.int("view") == 0)
            {
                if let Some(packed) = record.follow("packedfile")
                    && let Some(bytes) = packed.data("data")
                    && let Some(bytes) = usize::try_from(packed.int("size"))
                        .ok()
                        .and_then(|n| bytes.get(..n))
                {
                    return ImagePixels::from_encoded(bytes).map(Some);
                }
            }
            if tile.int("gen_flag") & 2 != 0 {
                return generated(tile).map(Some);
            }
            return Ok(None);
        }
        if let Some(bytes) = self.image_packed_bytes(h)? {
            return ImagePixels::from_encoded(&bytes).map(Some);
        }
        if v.int("source") == 4
            || (v.int("source") == 6
                && v.follow("tiles.first")
                    .is_some_and(|t| t.int("gen_flag") & 2 != 0))
        {
            if v.int("gen_x") <= 0 && !v.follow("tiles.first").is_some_and(|t| t.int("gen_x") > 0) {
                return Ok(None);
            }
            return generated(v).map(Some);
        }
        Ok(None)
    }
}
