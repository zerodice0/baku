use super::{Edit, Handle, ImagePixels, Key, NativeEngine, Result, ShimError, Value, rgba_len};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

type CachedPixels = (Handle, u64, i64, Option<PathBuf>, Arc<ImagePixels>);
struct CachedPaintRows {
    image: Handle,
    tile: Option<i64>,
    before: u64,
    revision: u64,
    bounds: [usize; 4],
    rows: ba_imaging::png_rows::PaintRows,
}

/// The last requested buffer stays resident for pixel-wise reads. Availability survives
/// replacing that working buffer, as the document can regenerate its managed image buffers.
#[derive(Default)]
pub(in crate::dom) struct ApiImageBuffers {
    last: Option<CachedPixels>,
    paint_rows: Option<CachedPaintRows>,
    render_result: Option<(Handle, Arc<ImagePixels>)>,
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
pub(super) fn jpeg_resolution(bytes:&[u8]) -> Option<[f32;2]> {
    let mut rest=bytes.strip_prefix(b"\xFF\xD8")?;
    loop {
        rest=rest.strip_prefix(b"\xFF")?;
        let (&marker,tail)=rest.split_first()?;
        rest=tail;
        if marker==0xFF { continue; }
        if matches!(marker,0xD9|0xDA) { return None; }
        let length=usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?));
        if length<2 { return None; }
        let body=rest.get(2..length)?;
        if marker==0xE0 && let Some(jfif)=body.strip_prefix(b"JFIF\0").filter(|p|p.len()>=7) {
            let scale=match jfif[2] {1=>1./0.0254,2=>100.,_=>return None};
            return Some([3,5].map(|i|f32::from(u16::from_be_bytes([jfif[i],jfif[i+1]]))*scale))
                .filter(|v|v.iter().all(|&v|v>0.));
        }
        rest=rest.get(length..)?;
    }
}

pub(super) fn tiff_resolution(bytes:&[u8]) -> Option<[f32;2]> {
    let little=match bytes.get(..4)? { b"II*\0"=>true,b"MM\0*"=>false,_=>return None };
    let u16_at=|i:usize| {
        let a=bytes.get(i..i.checked_add(2)?)?.try_into().ok()?;
        Some(if little{u16::from_le_bytes(a)}else{u16::from_be_bytes(a)})
    };
    let u32_at=|i:usize| {
        let a=bytes.get(i..i.checked_add(4)?)?.try_into().ok()?;
        Some(if little{u32::from_le_bytes(a)}else{u32::from_be_bytes(a)})
    };
    let dir=u32_at(4)? as usize;
    let n=usize::from(u16_at(dir)?);
    let mut resolution=[0.;2];
    let mut unit=2;
    for row in 0..n {
        let at=dir.checked_add(2+row*12)?;
        if u32_at(at+4)?!=1 { continue; }
        match (u16_at(at)?,u16_at(at+2)?) {
            (tag @ (282|283),5)=>{
                let p=u32_at(at+8)? as usize;
                resolution[usize::from(tag-282)]=u32_at(p)? as f32/u32_at(p.checked_add(4)?)? as f32;
            }
            (296,3)=>unit=u16_at(at+8)?,
            _=>{}
        }
    }
    let scale=match unit {2=>1./0.0254,3=>100.,_=>return None};
    resolution.iter().all(|&v|v.is_finite()&&v>0.).then(||resolution.map(|v|v*scale))
}

pub(super) fn exr_resolution(bytes:&[u8]) -> Option<[f32;2]> {
    let metadata=exr::meta::MetaData::read_from_buffered(bytes,false).ok()?;
    let header=metadata.headers.first()?;
    let x=header.own_attributes.horizontal_density.unwrap_or(72.)/0.0254;
    let y=x*header.shared_attributes.pixel_aspect;
    (x>0. && y>0. && x.is_finite() && y.is_finite()).then_some([x,y])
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
        if source.is_none() && let Some((image, pixels)) = &state.render_result && *image == h {
            return Some(Arc::clone(pixels));
        }
        let (handle, rev, f, path, pixels) = state.last.as_ref()?;
        (*handle == h && *rev == self.authored_rev() && *f == frame && path.as_deref() == source)
            .then(|| Arc::clone(pixels))
    }
    pub(in crate::dom) fn apidata_store_render_pixels(&self, image: Handle, pixels: Arc<ImagePixels>) {
        let mut state = self.doc.apidata_buffers.lock().unwrap_or_else(|e| e.into_inner());
        state.available.insert(image, true);
        state.render_result = Some((image, pixels));
    }

    pub(super) fn retain_image_user_pixels(&self, image: Handle, previous_rev: u64) {
        let mut state = self.doc.apidata_buffers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((handle, rev, _, _, _)) = &mut state.last
            && *handle == image && *rev == previous_rev
        {
            *rev = self.authored_rev();
        }
    }

    /// Remove the cache's reference before editing an owned image buffer. The
    /// authored image remains unchanged and can be decoded again if editing fails.
    pub fn apidata_take_pixels(&self, pixels: Arc<ImagePixels>) -> ImagePixels {
        let mut state = self.doc.apidata_buffers.lock().unwrap_or_else(|e| e.into_inner());
        if state.last.as_ref().is_some_and(|(_, _, _, _, entry)| Arc::ptr_eq(entry, &pixels)) {
            state.last = None;
        }
        drop(state);
        Arc::unwrap_or_clone(pixels)
    }

    /// A generated solid canvas can synthesize untouched compressed row bands
    /// directly. A packed payload, even on a generated image, takes precedence.
    pub fn apidata_is_unpainted_solid(&self, image: Handle, number: Option<i64>) -> Result<bool> {
        let v = self.value(image)?;
        let tile = if let Some(n) = number {
            if v.list("packedfiles").any(|p| p.int("tile_number") == n && p.int("view") == 0) {
                return Ok(false);
            }
            let Some(tile) = v.list("tiles").find(|t| t.int("tile_number") == n) else { return Ok(false); };
            if tile.int("gen_flag") & 2 == 0 { return Ok(false); }
            tile
        } else {
            if v.int("source") != 4 || v.ptr("packedfile") != 0 || v.ptr("packedfiles.first") != 0 {
                return Ok(false);
            }
            v.follow("tiles.first").filter(|t| t.int("gen_x") > 0).unwrap_or(v)
        };
        Ok(tile.int("gen_type") == 0)
    }

    pub fn apidata_store_paint_rows(
        &mut self, image: Handle, tile: Option<i64>, pixels: ImagePixels,
        changed: &[bool], bounds: [usize; 4], solid: Option<[f32; 4]>,
    ) -> Result<()> {
        let before = self.authored_rev();
        let previous = {
            let mut state = self.doc.apidata_buffers.lock().unwrap_or_else(|e| e.into_inner());
            state.paint_rows.take().and_then(|cache| {
                (cache.image == image && cache.tile == tile && cache.revision == before).then_some(cache.rows)
            })
        };
        let (rows, encoded) = ba_imaging::png_rows::PaintRows::update(
            [pixels.width, pixels.height], &pixels.rgba, changed, solid, previous,
        ).map_err(ShimError::value)?;
        self.image_editor_store_pixels(image, tile, &encoded)?;
        self.apidata_remember_pixels(image, tile.unwrap_or(0), None, pixels);
        let mut state = self.doc.apidata_buffers.lock().unwrap_or_else(|e| e.into_inner());
        state.paint_rows = Some(CachedPaintRows { image, tile, before, revision: self.authored_rev(), bounds, rows });
        Ok(())
    }

    /// Bounds in bottom-origin canvas pixels, available only for the exact
    /// preceding texture revision. Readers that missed an edit get a full image.
    pub fn apidata_paint_bounds(&self, image: Handle, tile: Option<i64>) -> Option<(u64, [usize; 4])> {
        let state = self.doc.apidata_buffers.lock().unwrap_or_else(|e| e.into_inner());
        let p = state.paint_rows.as_ref()?;
        (p.image == image && p.tile == tile && p.revision == self.authored_rev()).then_some((p.before,p.bounds))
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
        if state.paint_rows.as_ref().is_some_and(|x| x.image == h) { state.paint_rows = None; }
        if state.render_result.as_ref().is_some_and(|x| x.0 == h) {
            state.render_result = None;
        }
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
        if self.value(h)?.int("source")==1 {self.image_editor_clear_file_passes(h);}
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
        self.apidata_inline_view(h,number,0)
    }

    pub fn apidata_inline_view(&self,h:Handle,number:Option<i64>,view:usize) -> Result<Option<ImagePixels>> {
        let v = self.value(h)?;
        if view!=0 {
            let number=number.or_else(||v.follow("tiles.first").map(|tile|tile.int("tile_number"))).unwrap_or(1001);
            let data=v.list("packedfiles").find(|p|p.int("view")==view as i64 && (v.int("source")!=6 || p.int("tile_number")==number))
                .and_then(|p|p.follow("packedfile")).and_then(|p|p.data("data")?.get(..usize::try_from(p.int("size")).ok()?));
            return data.map(ImagePixels::from_encoded).transpose();
        }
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
        if let Some(bytes) = self.image_packed_slice(h)? {
            return ImagePixels::from_encoded(bytes).map(Some);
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
