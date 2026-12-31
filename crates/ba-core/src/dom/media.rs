//! Text and image media: text lines, packed image bytes, pixel codecs and the
//! native image_save adapter. Fields are located through the document SDNA so
//! both older filepath fields and the 5.3 name fields work.

use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::{Blend, Value};
mod apidata;
mod editor;
pub use editor::{EditorImageSample,EditorRenderPass,RenderChannel};
pub(super) use editor::{EditorTextureSlot, UvSyncSelection};
pub(super) use apidata::ApiImageBuffers;
use std::{
    borrow::Cow,
    collections::BTreeSet,
    io::Cursor,
    path::{Component, Path, PathBuf},
};

/// Decoded RGBA pixels in Blender order: four f32 channels per pixel, bottom
/// row first. Byte images are normalized to 0..=1 without colour conversion.
#[derive(Debug, Clone, PartialEq)]
pub struct ImagePixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<f32>,
    pub depth: u32,
    pub scalar: bool,
    pub resolution: [f32;2],
}

impl ImagePixels {
    pub fn new(width: u32, height: u32, rgba: Vec<f32>) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(ShimError::invalid("image dimensions must be non-zero"));
        }
        let expected = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| ShimError::range("image dimensions overflow"))?;
        if rgba.len() != expected {
            return Err(ShimError::range(format!(
                "expected {expected} RGBA components, got {}",
                rgba.len()
            )));
        }
        Ok(Self {
            width,
            height,
            rgba,
            depth:32,
            scalar:false,
            resolution:[2834.6458;2],
        })
    }

    pub fn from_encoded(bytes: &[u8]) -> Result<Self> {
        decode_image_pixels(bytes)
    }

    pub fn encoded(&self, format: &str) -> Result<Vec<u8>> {
        encode_image_pixels(format, self)
    }

    pub fn save(&self, format: &str, path: &Path) -> Result<()> {
        save_image_pixels(format, self, path)
    }

    /// Top-down RGBA8 bytes, quantized the way the raw image.save path does.
    pub fn rgba8_top_down(&self) -> Vec<u8> {
        let width = self.width as usize;
        let row = width * 4;
        let mut out = Vec::with_capacity(self.rgba.len());
        if self.rgba.len() >= 1 << 20 {
            use rayon::prelude::*;
            out.resize(self.rgba.len(), 0);
            out.par_chunks_exact_mut(row).zip(self.rgba.par_chunks_exact(row).rev())
                .for_each(|(dst, src)| {
                    for (d, &s) in dst.iter_mut().zip(src) { *d = channel_to_u8(s); }
                });
        } else {
            out.extend(self.rgba.chunks_exact(row).rev().flatten().copied().map(channel_to_u8));
        }
        out
    }
}

fn channel_to_u8(value: f32) -> u8 {
    if !value.is_finite() {
        0
    } else {
        (value.clamp(0., 1.) * 255.).round() as u8
    }
}

fn parse_output_format(format: &str) -> Result<image::ImageFormat> {
    let normalized = format.trim().to_ascii_uppercase();
    match normalized.as_str() {
        "PNG" => Ok(image::ImageFormat::Png),
        "JPEG" | "JPG" => Ok(image::ImageFormat::Jpeg),
        "WEBP" => Ok(image::ImageFormat::WebP),
        "OPEN_EXR" | "EXR" => Ok(image::ImageFormat::OpenExr),
        "TIFF" | "TIF" => Err(ShimError::unsupported(
            "TIFF encoding is not available in this build",
        )),
        _ => Err(ShimError::unsupported(format!(
            "unsupported image format '{format}'"
        ))),
    }
}

fn rgba_len(width: u32, height: u32) -> Result<usize> {
    if width == 0 || height == 0 {
        return Err(ShimError::range(format!(
            "invalid image dimensions {width}x{height}"
        )));
    }
    u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .and_then(|components| usize::try_from(components).ok())
        .ok_or_else(|| ShimError::range(format!("image dimensions overflow {width}x{height}")))
}

/// Decode PNG, JPEG, WebP or EXR bytes into bottom-row-first RGBA f32 pixels.
pub fn decode_image_pixels(bytes: &[u8]) -> Result<ImagePixels> {
    decode_image_pixels_with_limits(bytes,image::Limits::no_limits())
}
/// Decode script media with an allocation ceiling before converting it to floating-point RGBA.
pub fn decode_bounded_image_pixels(bytes: &[u8]) -> Result<ImagePixels> {
    decode_image_pixels_with_limits(bytes, image::Limits::default())
}
pub(super) fn decode_image_pixels_with_limits(bytes:&[u8], limits:image::Limits)->Result<ImagePixels> {
    if bytes.starts_with(&ba_imaging::exr_io::EXR_MAGIC) {
        return decode_image_pixels_inner(bytes, limits.clone()).or_else(|error| {
            let Some(restored) = ba_imaging::exr_io::recover_scanline_offsets(bytes) else { return Err(error); };
            decode_image_pixels_inner(&restored, limits)
        });
    }
    decode_image_pixels_inner(bytes, limits)
}

fn decode_image_pixels_inner(bytes: &[u8], limits: image::Limits) -> Result<ImagePixels> {
    if bytes.is_empty() {
        return Err(ShimError::invalid("image data is empty"));
    }
    let format = image::guess_format(bytes)
        .map_err(|error| ShimError::invalid(format!("cannot detect image format: {error}")))?;
    if !matches!(
        format,
        image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::WebP
            | image::ImageFormat::OpenExr
            | image::ImageFormat::Pnm
            | image::ImageFormat::Tiff
            | image::ImageFormat::Hdr
            | image::ImageFormat::Bmp
            | image::ImageFormat::Tga
    ) {
        return Err(ShimError::unsupported(format!(
            "unsupported image format {format:?}"
        )));
    }
    use image::ImageDecoder;
    if format == image::ImageFormat::OpenExr
        && let Some(pixels) = decode_streamed_scanline_exr(bytes, &limits)?
    {
        return Ok(pixels);
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let budget = limits.max_alloc;
    reader.limits(limits);
    let decoder=reader.into_decoder().map_err(|error|ShimError::invalid(format!("cannot decode image: {error}")))?;
    let (width,height)=decoder.dimensions();
    if let Some(max) = budget {
        let components = rgba_len(width, height)? as u64;
        if components > max / std::mem::size_of::<f32>() as u64 {
            return Err(ShimError::range("decoded RGBA buffer exceeds the allocation limit"));
        }
    }
    let color=decoder.color_type();
    let img=image::DynamicImage::from_decoder(decoder).map_err(|error|ShimError::invalid(format!("cannot decode image: {error}")))?;
    let raw = match img {
        image::DynamicImage::ImageRgba8(raw) if raw.len() >= 1 << 20 => {
            rgba8_flipped::<4>(raw.as_raw(), width as usize, height as usize)
        }
        image::DynamicImage::ImageRgb8(raw) if raw.len() >= 1 << 20 => {
            rgba8_flipped::<3>(raw.as_raw(), width as usize, height as usize)
        }
        img => {
            let mut raw=img.into_rgba32f().into_raw();
            let row=width as usize*4;
            for y in 0..height as usize/2{
                let opposite=(height as usize-1-y)*row;
                let (a,b)=raw.split_at_mut(opposite);
                a[y*row..(y+1)*row].swap_with_slice(&mut b[..row]);
            }
            raw
        }
    };
    let mut pixels=ImagePixels::new(width,height,raw)?;
    let channels=u32::from(color.channel_count());
    let floats=u32::from(color.bytes_per_pixel())>channels;
    pixels.depth=channels*if floats{32}else{8};
    pixels.scalar=channels==1;
    pixels.resolution=match format {
        image::ImageFormat::Png=>apidata::png_resolution(bytes),
        image::ImageFormat::Jpeg=>apidata::jpeg_resolution(bytes),
        image::ImageFormat::Tiff=>apidata::tiff_resolution(bytes),
        image::ImageFormat::OpenExr=>apidata::exr_resolution(bytes),
        _=>None,
    }.unwrap_or(pixels.resolution);
    Ok(pixels)
}

fn rgba8_flipped<const N: usize>(source: &[u8], width: usize, height: usize) -> Vec<f32> {
    use rayon::prelude::*;
    let mut out = vec![0.; width * height * 4];
    out.par_chunks_exact_mut(width * 4).zip(source.par_chunks_exact(width * N).rev())
        .for_each(|(out, src)| {
            for (out, src) in out.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<N>().0) {
                *out = [
                    f32::from(src[0]) / 255.,
                    f32::from(src[1]) / 255.,
                    f32::from(src[2]) / 255.,
                    if N == 4 { f32::from(src[3]) / 255. } else { 1. },
                ];
            }
        });
    out
}

/// Blender's in-memory scanline writer leaves the offset table empty. The
/// chunks themselves are complete, so decode them in file order without seeking.
fn decode_streamed_scanline_exr(bytes: &[u8], limits: &image::Limits) -> Result<Option<ImagePixels>> {
    use exr::block::reader::ChunksReader;
    use exr::image::read::image::{LayersReader, ReadLayers};
    use exr::meta::BlockDescription;
    use exr::prelude::{ReadChannels, Vec2};

    let error = |error: exr::error::Error| ShimError::invalid(format!("cannot decode image: {error}"));
    let mut cursor = Cursor::new(bytes);
    let meta = exr::meta::MetaData::read_from_buffered(&mut cursor, false).map_err(error)?;
    let [header] = meta.headers.as_slice() else { return Ok(None); };
    if header.deep || !matches!(header.blocks, BlockDescription::ScanLines) {
        return Ok(None);
    }
    let Some(table_len) = header.chunk_count.checked_mul(size_of::<u64>()) else { return Ok(None); };
    let Some(start) = usize::try_from(cursor.position()).ok() else { return Ok(None); };
    let Some(table) = bytes.get(start..start.saturating_add(table_len)) else { return Ok(None); };
    if table.is_empty() || table.iter().any(|&b| b != 0) {
        return Ok(None);
    }
    let window = header.shared_attributes.display_window;
    let [width, height] = [window.size.width(), window.size.height()].map(|n| u32::try_from(n)
        .map_err(|_| ShimError::range("EXR dimensions exceed the supported integer range")));
    let (width, height) = (width?, height?);
    let count = rgba_len(width, height)?;
    if limits.max_image_width.is_some_and(|max| width > max)
        || limits.max_image_height.is_some_and(|max| height > max)
        || limits.max_alloc.is_some_and(|max| count as u64 > max / size_of::<f32>() as u64)
    {
        return Err(ShimError::range("decoded EXR image exceeds the allocation limit"));
    }
    let has_alpha = header.channels.find_index_of_channel(&"A".into()).is_some();
    let offset = header.own_attributes.layer_position - window.position;
    let reader = exr::block::read(Cursor::new(bytes), false).map_err(error)?;
    let spec = exr::prelude::read().no_deep_data().largest_resolution_level().rgba_channels(
        |_, _| vec![0.; count],
        |pixels: &mut Vec<f32>, pos: Vec2<usize>, (r, g, b, a): (f32, f32, f32, f32)| {
            let Vec2(x, y) = pos.to_i32() + offset;
            if x >= 0 && y >= 0 && (x as u32) < width && (y as u32) < height {
                let i = ((height as usize - 1 - y as usize) * width as usize + x as usize) * 4;
                pixels[i..i + 4].copy_from_slice(&[r, g, b, a]);
            }
        },
    ).first_valid_layer();
    let mut layers = spec.create_layers_reader(reader.headers()).map_err(error)?;
    reader.all_chunks(false).map_err(error)?
        .decompress_parallel(false, |meta, block| layers.read_block(&meta.headers, block))
        .map_err(error)?;
    let mut pixels = ImagePixels::new(width, height, layers.into_layers().channel_data.pixels)?;
    pixels.depth = if has_alpha { 128 } else { 96 };
    pixels.resolution = apidata::exr_resolution(bytes).unwrap_or(pixels.resolution);
    Ok(Some(pixels))
}

/// Encode bottom-row-first RGBA f32 pixels with the image crate.
pub fn encode_image_pixels(format: &str, pixels: &ImagePixels) -> Result<Vec<u8>> {
    let format_id = parse_output_format(format)?;
    let width = pixels.width;
    let height = pixels.height;
    let dynamic = match format_id {
        image::ImageFormat::OpenExr => {
            let row = width as usize * 4;
            let mut top_down = Vec::with_capacity(pixels.rgba.len());
            for y in (0..height as usize).rev() {
                top_down.extend_from_slice(&pixels.rgba[y * row..(y + 1) * row]);
            }
            let buffer = image::Rgba32FImage::from_raw(width, height, top_down)
                .ok_or_else(|| ShimError::invalid("invalid EXR pixel buffer"))?;
            image::DynamicImage::ImageRgba32F(buffer)
        }
        image::ImageFormat::Jpeg => {
            let rgba = pixels.rgba8_top_down();
            let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
            for pixel in rgba.as_chunks::<4>().0 {
                rgb.extend_from_slice(&pixel[..3]);
            }
            let buffer = image::RgbImage::from_raw(width, height, rgb)
                .ok_or_else(|| ShimError::invalid("invalid JPEG pixel buffer"))?;
            image::DynamicImage::ImageRgb8(buffer)
        }
        image::ImageFormat::Png | image::ImageFormat::WebP => {
            let rgba = pixels.rgba8_top_down();
            let buffer = image::RgbaImage::from_raw(width, height, rgba)
                .ok_or_else(|| ShimError::invalid("invalid image pixel buffer"))?;
            image::DynamicImage::ImageRgba8(buffer)
        }
        _ => return Err(ShimError::unsupported("unsupported output image format")),
    };
    let mut out = Cursor::new(Vec::new());
    dynamic
        .write_to(&mut out, format_id)
        .map_err(|error| ShimError::invalid(format!("cannot encode image: {error}")))?;
    Ok(out.into_inner())
}

pub fn save_image_pixels(format: &str, pixels: &ImagePixels, path: &Path) -> Result<()> {
    let bytes = encode_image_pixels(format, pixels)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// The Blender file_format string selected by an image.save path extension.
pub fn image_save_format_from_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("PNG"),
        "exr" => Some("OPEN_EXR"),
        "jpg" | "jpeg" => Some("JPEG"),
        "webp" => Some("WEBP"),
        "tif" | "tiff" => Some("TIFF"),
        _ => None,
    }
}

fn field_info(
    blend: &Blend<'static>,
    ty: &str,
    candidates: &[&'static str],
) -> Option<(&'static str, usize, bool)> {
    let dna = blend.dna();
    let sdna = dna.find(ty)?;
    for &name in candidates {
        if let Some(field) = dna.field(sdna, name) {
            return Some((name, field.size, field.pointer));
        }
    }
    None
}

fn has_field(blend: &Blend<'static>, ty: &str, name: &str) -> bool {
    let dna = blend.dna();
    dna.find(ty)
        .and_then(|sdna| dna.field(sdna, name))
        .is_some()
}

fn fit_path(path: &str, max_bytes: usize) -> &str {
    if path.len() <= max_bytes {
        return path;
    }
    let mut end = max_bytes;
    while end > 0 && !path.is_char_boundary(end) {
        end -= 1;
    }
    &path[..end]
}

fn read_path(value: Value<'_>, blend: &Blend<'static>, ty: &str) -> Result<String> {
    let (field, _, _) = field_info(blend, ty, &["filepath", "name"])
        .ok_or_else(|| ShimError::unsupported(format!("{ty} has no filepath field")))?;
    Ok(value.string(field).to_owned())
}

pub(super) fn write_path_in_edit(e: &mut Edit<'_>, key: Key, owner: u64, ty: &str, path: &str) -> Result<()> {
    if path.as_bytes().contains(&0) {
        return Err(ShimError::invalid("path contains NUL"));
    }
    let (field, size, pointer) = field_info(e.file, ty, &["filepath", "name"])
        .ok_or_else(|| ShimError::unsupported(format!("{ty} has no filepath field")))?;
    if pointer {
        let old = e.value(key).map(|v| v.ptr(field)).unwrap_or(0);
        if path.is_empty() {
            e.ptr(key, field, 0)?;
        } else {
            let mut bytes = Vec::with_capacity(path.len() + 1);
            bytes.extend_from_slice(path.as_bytes());
            bytes.push(0);
            let raw = e.raw(owner, &bytes)?;
            e.ptr(key, field, raw.old)?;
        }
        if old != 0 {
            e.delete(Key::data(owner, old))?;
        }
    } else {
        let fitted = fit_path(path, size.saturating_sub(1));
        e.string(key, field, fitted)?;
    }
    Ok(())
}

fn read_packed_file(owner: Value<'_>, packed_old: u64) -> Result<Option<(Value<'_>, &[u8])>> {
    if packed_old == 0 {
        return Ok(None);
    }
    let packed = owner
        .get(packed_old)
        .ok_or_else(|| ShimError::missing("packed image points at a missing PackedFile"))?;
    if packed.ty() != "PackedFile" {
        return Err(ShimError::invalid(format!(
            "expected PackedFile, found {}",
            packed.ty()
        )));
    }
    let size = packed.int("size");
    if size < 0 {
        return Err(ShimError::invalid("PackedFile has a negative size"));
    }
    let size =
        usize::try_from(size).map_err(|_| ShimError::range("PackedFile size out of range"))?;
    if size == 0 {
        return Ok(Some((packed, &[])));
    }
    let data = packed
        .data("data")
        .ok_or_else(|| ShimError::missing("PackedFile data block"))?;
    let bytes = data
        .get(..size)
        .ok_or_else(|| ShimError::invalid("PackedFile data is shorter than its size"))?;
    Ok(Some((packed, bytes)))
}

fn set_text_lines_in(e: &mut Edit<'_>, key: Key, lines: &[Vec<u8>]) -> Result<()> {
    let owner = key.old;
    let mut old_lines = Vec::new();
    let mut old_flags = 0i64;
    if let Ok(value) = e.value(key) {
        old_flags = value.int("flags");
        for line in value.list("lines") {
            old_lines.push((line.old(), line.ptr("line"), line.ptr("format")));
        }
    }
    for &(line_old, _, _) in &old_lines {
        e.unlink(key, "lines", Key::data(owner, line_old))?;
    }
    let mut delete = BTreeSet::new();
    for &(line_old, line_ptr, format_ptr) in &old_lines {
        delete.insert(line_old);
        if line_ptr != 0 {
            delete.insert(line_ptr);
        }
        if format_ptr != 0 {
            delete.insert(format_ptr);
        }
    }
    for old in delete {
        e.delete(Key::data(owner, old))?;
    }

    let mut first = 0u64;
    for line in lines {
        if line.len() > i32::MAX as usize {
            return Err(ShimError::range("text line is too long"));
        }
        let line_key = e.add(owner, "TextLine", 1)?;
        e.int(line_key, "len", line.len() as i64)?;
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line);
        bytes.push(0);
        let raw = e.raw(owner, &bytes)?;
        e.ptr(line_key, "line", raw.old)?;
        if has_field(e.file, "TextLine", "format") {
            e.ptr(line_key, "format", 0)?;
        }
        e.push(key, "lines", line_key)?;
        if first == 0 {
            first = line_key.old;
        }
    }
    if has_field(e.file, "Text", "flags") {
        e.int(key, "flags", old_flags | 1)?;
    }
    if has_field(e.file, "Text", "curl") {
        e.ptr(key, "curl", first)?;
    }
    if has_field(e.file, "Text", "sell") {
        e.ptr(key, "sell", first)?;
    }
    if has_field(e.file, "Text", "curc") {
        e.int(key, "curc", 0)?;
    }
    if has_field(e.file, "Text", "selc") {
        e.int(key, "selc", 0)?;
    }
    Ok(())
}

fn remove_image_packs(e: &mut Edit<'_>, key: Key, tile: Option<i64>) -> Result<()> {
    let owner = key.old;
    let mut old_items = Vec::new();
    let mut old_direct = Vec::new();
    let mut old_packed = Vec::new();
    let mut old_raw = Vec::new();
    if let Ok(value) = e.value(key) {
        let direct = if tile.is_none() { value.ptr("packedfile") } else { 0 };
        if direct != 0 {
            old_direct.push(direct);
            if let Some(packed) = value.get(direct) {
                let raw = packed.ptr("data");
                if raw != 0 {
                    old_raw.push(raw);
                }
            }
        }
        for item in value.list("packedfiles") {
            if tile.is_some_and(|tile| item.int("view") != 0 || item.int("tile_number") != tile) {
                continue;
            }
            old_items.push(item.old());
            let packed_old = item.ptr("packedfile");
            if packed_old != 0 {
                old_packed.push(packed_old);
                if let Some(packed) = item.get(packed_old) {
                    let raw = packed.ptr("data");
                    if raw != 0 {
                        old_raw.push(raw);
                    }
                }
            }
        }
    }
    for &item_old in &old_items {
        e.unlink(key, "packedfiles", Key::data(owner, item_old))?;
    }
    if !old_direct.is_empty() && has_field(e.file, "Image", "packedfile") {
        e.ptr(key, "packedfile", 0)?;
    }
    let mut delete = BTreeSet::new();
    delete.extend(old_raw);
    delete.extend(old_packed);
    delete.extend(old_direct);
    delete.extend(old_items);
    for old in delete {
        if old != 0 {
            e.delete(Key::data(owner, old))?;
        }
    }

    Ok(())
}

pub(super) fn set_image_packed_bytes_in(
    e: &mut Edit<'_>, key: Key, bytes: &[u8], path: &str, tile: Option<i64>,
) -> Result<()> {
    set_image_pack(e, key, Cow::Borrowed(bytes), path, tile)
}

fn set_image_pack(
    e: &mut Edit<'_>, key: Key, bytes: Cow<'_, [u8]>, path: &str, tile: Option<i64>,
) -> Result<()> {
    remove_image_packs(e, key, tile)?;
    append_image_pack(e, key, bytes, path, 0, tile.unwrap_or(1001))?;
    if tile.is_none()
        && has_field(e.file, "Image", "source")
        && e.value(key)?.int("source") != 6
    {
        e.int(key, "source", 1)?;
    }
    Ok(())
}

fn append_image_pack(
    e: &mut Edit<'_>, key: Key, bytes: Cow<'_, [u8]>, path: &str, view: i64, tile: i64,
) -> Result<()> {
    if path.as_bytes().contains(&0) {
        return Err(ShimError::invalid("path contains NUL"));
    }
    let owner = key.old;
    let size =
        i64::try_from(bytes.len()).map_err(|_| ShimError::range("packed image is too large"))?;
    if size > i64::from(i32::MAX) {
        return Err(ShimError::range(
            "packed image exceeds the 32-bit PackedFile size",
        ));
    }
    let raw_old = if bytes.is_empty() {
        0
    } else {
        match bytes {
            Cow::Borrowed(bytes) => e.raw(owner, bytes)?.old,
            Cow::Owned(bytes) => e.add_owned_raw_data(owner, bytes)?.old,
        }
    };
    let packed = e.add(owner, "PackedFile", 1)?;
    e.int(packed, "size", size)?;
    e.int(packed, "seek", 0)?;
    e.ptr(packed, "data", raw_old)?;
    if has_field(e.file, "Image", "packedfiles") {
        let item = e.add(owner, "ImagePackedFile", 1)?;
        e.ptr(item, "packedfile", packed.old)?;
        e.int(item, "view", view)?;
        e.int(item, "tile_number", tile)?;
        if let Some((_, size, pointer)) = field_info(e.file, "ImagePackedFile", &["filepath"]) {
            let fitted = if pointer {
                path
            } else {
                fit_path(path, size.saturating_sub(1))
            };
            e.string(item, "filepath", fitted)?;
        }
        e.push(key, "packedfiles", item)?;
    } else if has_field(e.file, "Image", "packedfile") {
        e.ptr(key, "packedfile", packed.old)?;
    } else {
        return Err(ShimError::unsupported(
            "Image has neither packedfiles nor packedfile",
        ));
    }
    Ok(())
}

pub(super) fn resolve_document_image(doc_path: &Path, name: &str) -> Result<Option<PathBuf>> {
    if doc_path.as_os_str().is_empty() {
        return Ok(None);
    }
    let relative = Path::new(name.strip_prefix("//").unwrap_or(name));
    if !relative
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(ShimError::invalid(
            "expected a document-relative image path",
        ));
    }
    let base = doc_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let root = base.canonicalize()?;
    let Ok(target) = root.join(relative).canonicalize() else {
        return Ok(None);
    };
    if !target.starts_with(&root) || !target.is_file() {
        return Err(ShimError::invalid("image outside document"));
    }
    Ok(Some(target))
}

impl NativeEngine {
    pub fn text_line_bytes(&self, text: Handle) -> Result<Vec<Vec<u8>>> {
        let value = self.value(text)?;
        if value.ty() != "Text" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Text",
                value.id_name(),
                value.ty()
            )));
        }
        let mut lines = Vec::new();
        for line in value.list("lines") {
            let len = line.int("len");
            if len < 0 {
                return Err(ShimError::invalid("TextLine has a negative length"));
            }
            let len =
                usize::try_from(len).map_err(|_| ShimError::range("TextLine length overflow"))?;
            if len == 0 {
                lines.push(Vec::new());
                continue;
            }
            let data = line
                .data("line")
                .ok_or_else(|| ShimError::missing("TextLine line buffer"))?;
            let bytes = data
                .get(..len)
                .ok_or_else(|| ShimError::invalid("TextLine line buffer is shorter than len"))?;
            lines.push(bytes.to_vec());
        }
        Ok(lines)
    }

    pub fn text_lines(&self, text: Handle) -> Result<Vec<String>> {
        self.text_line_bytes(text)?
            .into_iter()
            .map(|bytes| {
                String::from_utf8(bytes)
                    .map_err(|error| ShimError::invalid(format!("Text line is not UTF-8: {error}")))
            })
            .collect()
    }

    pub fn text_string(&self, text: Handle) -> Result<String> {
        Ok(self.text_lines(text)?.join("\n"))
    }

    pub fn set_text_lines<S: AsRef<str>>(&mut self, text: Handle, lines: &[S]) -> Result<()> {
        let mut encoded = Vec::with_capacity(lines.len().max(1));
        for line in lines {
            let bytes = line.as_ref().as_bytes();
            if bytes.contains(&0) || bytes.contains(&b'\n') {
                return Err(ShimError::invalid(
                    "a text line cannot contain NUL or newline",
                ));
            }
            if bytes.len() > i32::MAX as usize {
                return Err(ShimError::range("text line is too long"));
            }
            encoded.push(bytes.to_vec());
        }
        if encoded.is_empty() {
            encoded.push(Vec::new());
        }
        let value = self.value(text)?;
        if value.ty() != "Text" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Text",
                value.id_name(),
                value.ty()
            )));
        }
        self.writable(text)?;
        let key = text.key;
        self.edit(move |e| set_text_lines_in(e, key, &encoded))
    }

    pub fn set_text_string(&mut self, text: Handle, body: &str) -> Result<()> {
        if body.as_bytes().contains(&0) {
            return Err(ShimError::invalid("text contains NUL"));
        }
        let lines: Vec<&str> = body.split('\n').collect();
        self.set_text_lines(text, &lines)
    }

    pub fn text_filepath(&self, text: Handle) -> Result<String> {
        let value = self.value(text)?;
        if value.ty() != "Text" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Text",
                value.id_name(),
                value.ty()
            )));
        }
        read_path(value, self.document(), "Text")
    }

    pub fn set_text_filepath(&mut self, text: Handle, path: &str) -> Result<()> {
        let value = self.value(text)?;
        if value.ty() != "Text" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Text",
                value.id_name(),
                value.ty()
            )));
        }
        self.writable(text)?;
        let key = text.key;
        let path = path.to_string();
        self.edit(move |e| write_path_in_edit(e, key, key.old, "Text", &path))
    }

    pub fn create_text(&mut self, name: &str, body: &str) -> Result<Handle> {
        self.transaction(|engine| {
            let handle = engine.create(Kind::Text, name)?;
            engine.set_text_string(handle, body)?;
            Ok(handle)
        })
    }

    pub fn font_filepath(&self, font: Handle) -> Result<String> {
        let value = self.value(font)?;
        if value.ty() != "VFont" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not VFont",
                value.id_name(),
                value.ty()
            )));
        }
        read_path(value, self.document(), "VFont")
    }

    pub fn set_font_filepath(&mut self, font: Handle, path: &str) -> Result<()> {
        let value = self.value(font)?;
        if value.ty() != "VFont" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not VFont",
                value.id_name(),
                value.ty()
            )));
        }
        self.writable(font)?;
        let key = font.key;
        let path = path.to_string();
        self.edit(move |e| write_path_in_edit(e, key, key.old, "VFont", &path))
    }

    pub fn volume_filepath(&self, volume: Handle) -> Result<String> {
        let value = self.value(volume)?;
        if value.ty() != "Volume" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Volume",
                value.id_name(),
                value.ty()
            )));
        }
        read_path(value, self.document(), "Volume")
    }

    pub fn set_volume_filepath(&mut self, volume: Handle, path: &str) -> Result<()> {
        let value = self.value(volume)?;
        if value.ty() != "Volume" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Volume",
                value.id_name(),
                value.ty()
            )));
        }
        self.writable(volume)?;
        let key = volume.key;
        let path = path.to_string();
        self.edit(move |e| write_path_in_edit(e, key, key.old, "Volume", &path))
    }

    fn is_linear_float_image(path: &str, bytes: &[u8]) -> bool {
        if bytes.starts_with(&[0x76, 0x2f, 0x31, 1])
            || bytes.starts_with(b"#?RADIANCE\n")
            || bytes.starts_with(b"#?RGBE\n")
        {
            return true;
        }
        let lower = path.to_ascii_lowercase();
        lower.ends_with(".exr") || lower.ends_with(".hdr")
    }

    pub fn editor_image_set_views(
        &mut self, image: Handle, format: i64, stereo: [i64; 4], views: &[(String, String)],
    ) -> Result<()> {
        self.writable(image)?;
        let record = self.value(image)?;
        let obsolete = record.list("views").map(|v| Key::data(image.owner(), v.old())).collect::<Vec<_>>();
        let stereo_old = record.ptr("stereo3d_format");
        let flag = record.int("flag");
        self.edit(|e| {
            for key in obsolete {
                e.unlink(image.key, "views", key)?;
                e.delete(key)?;
            }
            e.int(image.key, "flag", flag | (1 << 14))?;
            e.int(image.key, "views_format", format)?;
            if format == 1 {
                let key = if stereo_old == 0 { e.add(image.owner(), "Stereo3dFormat", 1)? }
                    else { Key::data(image.owner(), stereo_old) };
                for (field, value) in ["flag", "display_mode", "anaglyph_type", "interlace_type"].into_iter().zip(stereo) {
                    e.int(key, field, value)?;
                }
                e.ptr(image.key, "stereo3d_format", key.old)?;
            }
            for (name, path) in views {
                let key = e.add(image.owner(), "ImageView", 1)?;
                e.string(key, "name", name)?;
                e.string(key, "filepath", path)?;
                e.push(image.key, "views", key)?;
            }
            Ok(())
        })
    }

    pub fn set_image_external_meta(
        &mut self,
        image: Handle,
        path: &str,
        width: u32,
        height: u32,
    ) -> Result<()> {
        let value = self.value(image)?;
        if value.ty() != "Image" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Image",
                value.id_name(),
                value.ty()
            )));
        }
        self.writable(image)?;
        let key = image.key;
        let path = path.to_string();
        self.edit(move |e| {
            write_path_in_edit(e, key, key.old, "Image", &path)?;
            if has_field(e.file, "Image", "source") {
                e.int(key, "source", 1)?;
            }
            if has_field(e.file, "Image", "gen_x") {
                e.int(key, "gen_x", i64::from(width))?;
            }
            if has_field(e.file, "Image", "gen_y") {
                e.int(key, "gen_y", i64::from(height))?;
            }
            if Self::is_linear_float_image(&path, &[]) {
                e.string(key, "colorspace_settings.name", "Linear Rec.709")?;
                if has_field(e.file, "Image", "alpha_mode") {
                    e.int(key, "alpha_mode", 1)?;
                }
            }
            Ok(())
        })
    }

    pub fn set_image_generated_meta(
        &mut self,
        image: Handle,
        width: u32,
        height: u32,
        color: [f32; 4],
        float_buffer: bool,
        alpha: bool,
    ) -> Result<()> {
        let value = self.value(image)?;
        if value.ty() != "Image" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Image",
                value.id_name(),
                value.ty()
            )));
        }
        self.writable(image)?;
        let key = image.key;
        apidata::generated_len(width, height)?;
        let gen_flag = i64::from(float_buffer);
        let gen_depth = if alpha { 32 } else { 24 };
        self.edit(move |e| {
            if has_field(e.file, "Image", "gen_x") {
                e.int(key, "gen_x", i64::from(width))?;
            }
            if has_field(e.file, "Image", "gen_y") {
                e.int(key, "gen_y", i64::from(height))?;
            }
            if has_field(e.file, "Image", "gen_flag") {
                e.int(key, "gen_flag", gen_flag)?;
            }
            if has_field(e.file, "Image", "gen_depth") {
                e.int(key, "gen_depth", gen_depth)?;
            }
            if has_field(e.file, "Image", "gen_color") {
                e.floats(key, "gen_color", &color)?;
            }
            if float_buffer {
                e.string(key, "colorspace_settings.name", "Linear Rec.709")?;
            }
            apidata::set_tile(e, key, width, height, color, gen_flag, gen_depth)
        })
    }

    /// Whether `image` stores HDR / floating-point pixel data (generated float
    /// buffer, packed OpenEXR/HDR bytes, or an external `.exr`/`.hdr` file).
    pub fn image_is_float(&self, image: Handle) -> bool {
        let Ok(value) = self.value(image) else {
            return false;
        };
        if value.ty() != "Image" {
            return false;
        }
        if value.int("gen_flag") & 1 != 0 || value.int("gen_depth") >= 96 {
            return true;
        }
        if let Some(tile) = value.list("tiles").next()
            && (tile.int("gen_flag") & 1 != 0 || tile.int("gen_depth") >= 96)
        {
            return true;
        }
        let path = read_path(value, self.document(), "Image").unwrap_or_default();
        let bytes = self.image_packed_bytes(image).ok().flatten().unwrap_or_default();
        Self::is_linear_float_image(&path, &bytes)
    }

    pub fn image_filepath(&self, image: Handle) -> Result<String> {
        let value = self.value(image)?;
        if value.ty() != "Image" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Image",
                value.id_name(),
                value.ty()
            )));
        }
        read_path(value, self.document(), "Image")
    }

    pub fn set_image_filepath(&mut self, image: Handle, path: &str) -> Result<()> {
        let value = self.value(image)?;
        if value.ty() != "Image" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Image",
                value.id_name(),
                value.ty()
            )));
        }
        self.writable(image)?;
        // A generated image that is given a file becomes a file image;
        // otherwise its path would never be read.
        let generated = value.int("source") == 4;
        let key = image.key;
        let path = path.to_string();
        self.edit(move |e| {
            write_path_in_edit(e, key, key.old, "Image", &path)?;
            if generated && !path.is_empty() {
                e.int(key, "source", 1)?;
            }
            Ok(())
        })
    }

    pub fn image_packed_bytes(&self, image: Handle) -> Result<Option<Vec<u8>>> {
        Ok(self.image_packed_file(image)?.map(|(_, bytes)| bytes.to_vec()))
    }

    pub(super) fn image_packed_slice(&self, image: Handle) -> Result<Option<&[u8]>> {
        Ok(self.image_packed_file(image)?.map(|(_, bytes)| bytes))
    }

    /// Own the payload backing, not a copy of the packed bytes, for deferred decoding.
    pub fn image_shared_packed_bytes(&self, image: Handle) -> Result<Option<(ba_blend::codec::BlockPayload, usize)>> {
        let Some((packed, bytes)) = self.image_packed_file(image)? else { return Ok(None); };
        let payload = if bytes.is_empty() {
            Vec::new().into()
        } else {
            let owner = self.value(image)?.old();
            if let Some(payload) = packed.file().shared_local_payload(owner, packed.ptr("data")) {
                payload
            } else {
                bytes.to_vec().into()
            }
        };
        Ok(Some((payload, bytes.len())))
    }

    fn image_packed_file(&self, image: Handle) -> Result<Option<(Value<'_>, &[u8])>> {
        let value = self.value(image)?;
        if value.ty() != "Image" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Image",
                value.id_name(),
                value.ty()
            )));
        }
        let direct = value.ptr("packedfile");
        if direct != 0
            && let Some(bytes) = read_packed_file(value, direct)?
        {
            return Ok(Some(bytes));
        }
        let mut fallback = None;
        for item in value.list("packedfiles") {
            if item.ty() != "ImagePackedFile" {
                continue;
            }
            let packed_old = item.ptr("packedfile");
            let Some(bytes) = read_packed_file(item, packed_old)? else {
                continue;
            };
            if item.int("view") == 0 && item.int("tile_number") == 1001 {
                return Ok(Some(bytes));
            }
            if fallback.is_none() {
                fallback = Some(bytes);
            }
        }
        Ok(fallback)
    }

    /// Packed payloads retain their source path, view and UDIM tile number.
    pub fn image_pack_entries(&self, image: Handle) -> Result<Vec<(i64, i64, &str, &[u8])>> {
        let value = self.value(image)?;
        let mut entries = Vec::new();
        for item in value.list("packedfiles") {
            if let Some((_, bytes)) = read_packed_file(item, item.ptr("packedfile"))? {
                entries.push((item.int("view"), item.int("tile_number"), item.string("filepath"), bytes));
            }
        }
        if entries.is_empty()
            && let Some((_, bytes)) = read_packed_file(value, value.ptr("packedfile"))?
        {
            entries.push((0, 1001, value.string("filepath"), bytes));
        }
        Ok(entries)
    }

    pub fn replace_image_pack_entries(
        &mut self, image: Handle, entries: &[(i64, i64, String, Vec<u8>)],
    ) -> Result<()> {
        self.writable(image)?;
        let value = self.value(image)?;
        let generated = value.int("source") == 4;
        let tiles = value.list("tiles").filter(|tile| tile.int("gen_flag") & 2 != 0)
            .map(|tile| (Key::data(image.old(), tile.old()), tile.int("gen_flag") & !2))
            .collect::<Vec<_>>();
        self.edit(|e| {
            remove_image_packs(e, image.key, None)?;
            for (view, tile, path, bytes) in entries {
                append_image_pack(e, image.key, Cow::Borrowed(bytes), path, *view, *tile)?;
            }
            if generated {
                e.int(image.key, "source", 1)?;
                e.int(image.key, "type", 0)?;
            }
            for (tile, flags) in tiles {
                e.int(tile, "gen_flag", flags)?;
            }
            Ok(())
        })?;
        self.image_clear_dirty(image, true);
        self.apidata_image_evict(image);
        Ok(())
    }

    pub fn finish_image_unpack(
        &mut self, image: Handle, paths: &[(String, String)], image_path: Option<&str>,
    ) -> Result<()> {
        self.writable(image)?;
        let value = self.value(image)?;
        let names = value.list("views")
            .filter_map(|view| {
                let (_, path) = paths.iter().find(|(old, _)| old == view.string("filepath"))?;
                Some((Key::data(image.old(), view.old()), path))
            }).collect::<Vec<_>>();
        self.edit(|e| {
            for (view, path) in names {
                write_path_in_edit(e, view, image.old(), "ImageView", path)?;
            }
            if let Some(path) = image_path {
                write_path_in_edit(e, image.key, image.old(), "Image", path)?;
            }
            remove_image_packs(e, image.key, None)
        })?;
        self.image_clear_dirty(image, true);
        self.apidata_image_evict(image);
        Ok(())
    }

    pub fn remove_image_packed_bytes(&mut self, image: Handle) -> Result<()> {
        self.writable(image)?;
        if self.value(image)?.ty() != "Image" {
            return Err(ShimError::value("expected an Image"));
        }
        self.edit(|e| remove_image_packs(e, image.key, None))
    }

    pub fn set_image_packed_bytes(&mut self, image: Handle, bytes: &[u8]) -> Result<()> {
        self.set_packed_image_bytes(image, Cow::Borrowed(bytes))
    }

    pub fn set_image_packed_bytes_owned(&mut self, image: Handle, bytes: Vec<u8>) -> Result<()> {
        self.set_packed_image_bytes(image, Cow::Owned(bytes))
    }

    fn set_packed_image_bytes(&mut self, image: Handle, bytes: Cow<'_, [u8]>) -> Result<()> {
        let value = self.value(image)?;
        if value.ty() != "Image" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Image",
                value.id_name(),
                value.ty()
            )));
        }
        let path_field = field_info(self.document(), "Image", &["filepath", "name"])
            .ok_or_else(|| ShimError::unsupported("Image has no filepath field"))?
            .0;
        let path = value.string(path_field).to_owned();
        self.writable(image)?;
        let key = image.key;
        self.edit(move |e| set_image_pack(e, key, bytes, &path, None))
    }

    pub fn set_image_packed_bytes_for_export(&mut self, image: Handle, bytes: &[u8]) -> Result<()> {
        let value = self.value(image)?;
        if value.ty() != "Image" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Image",
                value.id_name(),
                value.ty()
            )));
        }
        let path_field = field_info(self.document(), "Image", &["filepath", "name"])
            .ok_or_else(|| ShimError::unsupported("Image has no filepath field"))?
            .0;
        let path = value.string(path_field).to_owned();
        let key = image.key;
        self.edit(move |e| set_image_packed_bytes_in(e, key, bytes, &path, None))
    }

    pub(crate) fn image_tile_pixels_for_view_with(
        &self, image: Handle, tile: u32, view: Option<&str>, resolve: impl Fn(&str) -> Result<Option<PathBuf>>,
    ) -> Result<ImagePixels> {
        let record = self.value(image)?;
        let view = view.unwrap_or("left");
        let selected = if record.int("flag") & (1<<14) != 0 && record.int("views_format") == 0 {
            record.list("views").enumerate().find(|(_,v)| v.string("name") == view)
        } else { None };
        let index = selected.map_or(0,|(index,_)| index as i64);
        let image_pixels = if let Some(packed) = record.list("packedfiles")
            .find(|p| p.int("view") == index && p.int("tile_number") == i64::from(tile))
            .and_then(|p| p.follow("packedfile"))
            && let Some(bytes) = packed.data("data").and_then(|data| data.get(..packed.int("size") as usize))
        {
            decode_image_pixels(bytes)?
        } else {
            let path = selected.map(|(_,v)| v.string("filepath")).filter(|path| !path.is_empty());
            let path = path.map_or_else(|| self.image_filepath(image),|path| Ok(path.to_owned()))?;
            let path = image_udim_path(path,tile);
            let resolved = resolve(&path)?.ok_or_else(|| ShimError::missing(format!("missing image tile {tile} at {path}")))?;
            decode_image_pixels(&std::fs::read(resolved)?)?
        };
        if record.int("flag") & (1<<14) != 0 && record.int("views_format") == 1
            && let Some(format) = record.follow("stereo3d_format")
        {
            let is_float = image_pixels.depth > 32;
            split_stereo_image(image_pixels,format,view,is_float)
        } else { Ok(image_pixels) }
    }

    pub fn image_pixels_for_view(&self, image: Handle, view: Option<&str>) -> Result<ImagePixels> {
        self.image_pixels_for_view_with(image, view, |name| resolve_document_image(&self.doc.path, name))
    }

    /// Allow the caller to authorize the resolved view's external input before any read.
    pub fn image_pixels_for_view_with(
        &self, image: Handle, view: Option<&str>, resolve: impl Fn(&str) -> Result<Option<PathBuf>>,
    ) -> Result<ImagePixels> {
        let record = self.value(image)?;
        if record.int("flag") & (1 << 14) == 0 { return self.image_pixels_with(image, &resolve); }
        let view = view.unwrap_or("left");
        if record.int("views_format") == 1 {
            let pixels = self.image_pixels_with(image, &resolve)?;
            let Some(format) = record.follow("stereo3d_format") else { return Ok(pixels); };
            return split_stereo_image(pixels, format, view, self.image_is_float(image));
        }
        let views = record.list("views");
        if let Some((index, selected)) = views.enumerate().find(|(_, v)| v.string("name") == view) {
            if let Some(packed) = record.list("packedfiles").find(|p| p.int("view") == index as i64)
                .and_then(|p| p.follow("packedfile"))
                && let Some(bytes) = packed.data("data").and_then(|b| b.get(..packed.int("size") as usize))
            {
                return decode_image_pixels(bytes);
            }
            if let Some(path) = resolve(selected.string("filepath"))? {
                return decode_image_pixels(&std::fs::read(path)?);
            }
            return Err(ShimError::missing(format!("Image '{}' has no pixels for view '{view}'", record.id_name())));
        }
        self.image_pixels_with(image, &resolve)
    }
}

pub fn image_udim_path(mut path: String, tile: u32) -> String {
    let offset = tile.saturating_sub(1001);
    if path.contains("<UDIM>") || path.contains("<UVTILE>") {
        return path.replace("<UDIM>",&tile.to_string()).replace("<UVTILE>",&format!("u{}_v{}",offset%10+1,offset/10+1));
    }
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    let begin = path.len()-name.len();
    let end = begin+name.rfind('.').unwrap_or(name.len());
    if end >= begin+4
        && (end == begin+4 || !path.as_bytes()[end-5].is_ascii_digit())
        && path.get(end-4..end).and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| (1001..=2000).contains(&n))
    {
        path.replace_range(end-4..end,&tile.to_string());
    }
    path
}

pub(crate) fn split_stereo_image(
    mut image_data: ImagePixels, format: ba_blend::Value<'_>, view: &str, is_float: bool,
) -> Result<ImagePixels> {
            let right = (view == "right") as usize;
            let mode = format.int("display_mode");
            let flags = format.int("flag");
            let (w, h) = (image_data.width as usize, image_data.height as usize);
            match mode {
                0 => {
                    let eyes = match format.int("anaglyph_type") { 1 => [1, 0, 1], 2 => [0, 0, 1], _ => [0, 1, 1] };
                    for pixel in image_data.rgba.as_chunks_mut::<4>().0 {
                        for c in 0..3 { if eyes[c] != right { pixel[c] = 0.; } }
                    }
                }
                1 => {
                    let interlace = format.int("interlace_type");
                    let eye = right ^ (flags & 1) as usize ^ (!is_float) as usize;
                    for (i, pixel) in image_data.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let parity = match interlace { 0 => i / w, 1 => i % w, _ => i % w + i / w };
                        if parity & 1 != eye { *pixel = [0.; 4]; }
                    }
                }
                2 => image_data.rgba.fill(0.),
                3 | 4 => {
                    let horizontal = mode == 3;
                    let half = if horizontal { (flags & 2 != 0) as usize ^ right } else { 1 - right };
                    let squeezed = flags & 4 != 0;
                    if squeezed {
                        let mut resampled = Vec::with_capacity(image_data.rgba.len());
                        for y in 0..h {
                            for x in 0..w {
                                let i = if horizontal { x + half * w } else { y + half * h };
                                let limit = if horizontal { w } else { h };
                                let pos = (i as f32 * 0.5 - 0.25).clamp(0., (limit - 1) as f32);
                                let a = pos as usize;
                                let b = (a + 1).min(limit - 1);
                                let offset = |k| (if horizontal { y * w + k } else { k * w + x }) * 4;
                                let blend = pos.fract();
                                for c in 0..4 {
                                    resampled.push(image_data.rgba[offset(a) + c] * (1. - blend) + image_data.rgba[offset(b) + c] * blend);
                                }
                            }
                        }
                        image_data.rgba = resampled;
                    } else if horizontal && w >= 2 {
                        let width = w / 2;
                        for y in 0..h {
                            let start = (y * w + width * half) * 4;
                            image_data.rgba.copy_within(start..start + 4 * width, y * 4 * width);
                        }
                        image_data.width = width as u32;
                        image_data.rgba.truncate(width * h * 4);
                    } else if !horizontal && h >= 2 {
                        let height = h / 2;
                        let count = height * w * 4;
                        image_data.rgba.copy_within(half * count..(half + 1) * count, 0);
                        image_data.height = height as u32;
                        image_data.rgba.truncate(count);
                    } else { return Err(ShimError::value("stereo image is too small to contain both eyes")); }
                }
                _ => return Err(ShimError::value("unknown stereo display format")),
            }
    Ok(image_data)
}

impl NativeEngine {
    pub fn image_pixels(&self, image: Handle) -> Result<ImagePixels> {
        self.image_pixels_with(image, &|name| resolve_document_image(&self.doc.path, name))
    }

    fn image_pixels_with(
        &self, image: Handle, resolve: &impl Fn(&str) -> Result<Option<PathBuf>>,
    ) -> Result<ImagePixels> {
        let value = self.value(image)?;
        if value.ty() != "Image" {
            return Err(ShimError::invalid(format!(
                "'{}' is {}, not Image",
                value.id_name(),
                value.ty()
            )));
        }
        let path = field_info(self.document(), "Image", &["filepath", "name"])
            .map(|(field, _, _)| value.string(field).to_owned())
            .unwrap_or_default();
        let name = value.id_name().to_owned();
        if let Some(pixels) = self.apidata_inline_image(image)? {
            return Ok(pixels);
        }
        if !path.is_empty() && let Some(file) = resolve(&path)? {
            let bytes = std::fs::read(file)?;
            return decode_image_pixels(&bytes);
        }
        Err(ShimError::missing(format!(
            "Image '{name}' has no packed or readable pixels"
        )))
    }

    pub fn set_image_pixels(&mut self, image: Handle, pixels: &ImagePixels) -> Result<()> {
        self.set_image_pixels_as(image, pixels, "PNG")
    }

    pub fn set_image_pixels_as(
        &mut self,
        image: Handle,
        pixels: &ImagePixels,
        format: &str,
    ) -> Result<()> {
        let bytes = encode_image_pixels(format, pixels)?;
        let value = self.value(image)?;
        if value.ty() != "Image" || value.int("source") != 6 {
            return self.set_image_packed_bytes(image, &bytes);
        }
        self.writable(image)?;
        // Image.pixels addresses the first tile by default; never replace other
        // tiles or alternate views while updating that buffer.
        let tile = value.follow("tiles.first")
            .ok_or_else(|| ShimError::missing("tiled image has no first tile"))?
            .int("tile_number");
        let path_field = field_info(self.document(), "Image", &["filepath", "name"])
            .ok_or_else(|| ShimError::unsupported("Image has no filepath field"))?.0;
        let path = value.string(path_field).to_owned();
        self.edit(move |e| set_image_packed_bytes_in(e, image.key, &bytes, &path, Some(tile)))
    }

    pub fn create_packed_image(
        &mut self,
        name: &str,
        filepath: &str,
        bytes: &[u8],
    ) -> Result<Handle> {
        self.transaction(|engine| {
            let handle = engine.create(Kind::Image, name)?;
            if !filepath.is_empty() {
                engine.set_image_filepath(handle, filepath)?;
            }
            engine.set_image_packed_bytes(handle, bytes)?;
            if Self::is_linear_float_image(filepath, bytes)
                || Self::is_linear_float_image(name, bytes)
            {
                let key = handle.key;
                engine.edit(move |e| {
                    e.string(key, "colorspace_settings.name", "Linear Rec.709")?;
                    if has_field(e.file, "Image", "alpha_mode") {
                        e.int(key, "alpha_mode", 1)?;
                    }
                    Ok(())
                })?;
            }
            Ok(handle)
        })
    }

    /// Native image.save adapter: find the Image by name, decode its pixels and
    /// write them in the requested Blender file_format. The Image is unchanged.
    pub fn image_save(&self, image: &str, path: &Path, file_format: &str) -> Result<()> {
        if path.as_os_str().is_empty() {
            return Err(ShimError::invalid("image save path is empty"));
        }
        if path.is_dir() {
            return Err(ShimError::invalid(format!(
                "image save path is a directory: {}",
                path.display()
            )));
        }
        let format = if file_format.trim().is_empty() {
            image_save_format_from_path(path).ok_or_else(|| {
                ShimError::invalid(format!(
                    "cannot tell image format from '{}'",
                    path.display()
                ))
            })?
        } else {
            file_format
        };
        let handle = self
            .find(Kind::Image, image)
            .map_err(|_| ShimError::missing(format!("Image '{image}' not found")))?;
        let pixels = self.image_pixels(handle)?;
        let bytes = encode_image_pixels(format, &pixels)?;
        std::fs::write(path, bytes)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::ResetSpec;
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};

    fn png_bytes(image: &RgbaImage) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn assert_pixels_close(a: &ImagePixels, b: &ImagePixels, tolerance: f32) {
        assert_eq!((a.width, a.height), (b.width, b.height));
        assert_eq!(a.rgba.len(), b.rgba.len());
        for (left, right) in a.rgba.iter().zip(&b.rgba) {
            assert!(
                (left - right).abs() <= tolerance,
                "pixel mismatch: {left} vs {right}"
            );
        }
    }

    #[test]
    fn streamed_scanline_exr_preserves_float_rgba_and_row_order() {
        use exr::{meta::MetaData, prelude::*};
        let mut bytes = Cursor::new(Vec::new());
        let layer = Layer::new(
            (3, 2),
            LayerAttributes::default(),
            Encoding { blocks: Blocks::ScanLines, compression: Compression::Uncompressed, line_order: LineOrder::Increasing },
            SpecificChannels::rgba(|Vec2(x, y)| (x as f32 * 0.4, y as f32 * 0.8, 1.25f32, 0.3f32 + y as f32 * 0.2)),
        );
        Image::from_layer(layer).write().to_buffered(&mut bytes).unwrap();
        bytes.set_position(0);
        let meta = MetaData::read_from_buffered(&mut bytes, false).unwrap();
        let start = bytes.position() as usize;
        let mut bytes = bytes.into_inner();
        bytes[start..start + meta.headers[0].chunk_count * 8].fill(0);
        let decoded = ImagePixels::from_encoded(&bytes).unwrap();
        assert_eq!((decoded.width, decoded.height, decoded.depth), (3, 2, 128));
        assert_eq!(&decoded.rgba[0..4], &[0., 0.8, 1.25, 0.5]);
        assert_eq!(&decoded.rgba[20..24], &[0.8, 0., 1.25, 0.3]);
    }

    #[test]
    fn text_lines_roundtrip_and_filepath_on_real_sdna() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let dna = engine.document().dna();
        let text_sdna = dna
            .find("Text")
            .ok_or_else(|| ShimError::missing("real SDNA has no Text struct"))?;
        assert!(dna.find("TextLine").is_some());
        assert!(dna.field(text_sdna, "lines").is_some());

        let text = engine.create(Kind::Text, "Script")?;
        engine.set_text_lines(text, &["first", "second", ""])?;
        assert_eq!(engine.text_lines(text)?, vec!["first", "second", ""]);
        assert_eq!(engine.text_string(text)?, "first\nsecond\n");

        // Replacing with fewer lines must unlink and delete the old TextLines.
        engine.set_text_lines(text, &["one"])?;
        assert_eq!(engine.text_lines(text)?, vec!["one"]);

        engine.set_text_string(text, "alpha\nbeta")?;
        assert_eq!(engine.text_lines(text)?, vec!["alpha", "beta"]);
        engine.set_text_string(text, "")?;
        assert_eq!(engine.text_lines(text)?, vec![""]);

        engine.set_text_filepath(text, "//scripts/note.py")?;
        assert_eq!(engine.text_filepath(text)?, "//scripts/note.py");
        engine.set_text_filepath(text, "")?;
        assert_eq!(engine.text_filepath(text)?, "");
        assert!(engine.set_text_lines(text, &["bad\nline"]).is_err());
        Ok(())
    }

    #[test]
    fn packed_image_bytes_and_filepath_roundtrip() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let dna = engine.document().dna();
        let image_sdna = dna
            .find("Image")
            .ok_or_else(|| ShimError::missing("real SDNA has no Image struct"))?;
        assert!(dna.field(image_sdna, "packedfiles").is_some());
        assert!(dna.find("ImagePackedFile").is_some());
        assert!(dna.find("PackedFile").is_some());

        let image = engine.create(Kind::Image, "Packed")?;
        engine.set_image_filepath(image, "//tex/packed.png")?;
        assert_eq!(engine.image_filepath(image)?, "//tex/packed.png");
        assert!(engine.image_packed_bytes(image)?.is_none());

        let first =
            RgbaImage::from_fn(3, 2, |x, y| Rgba([(x * 40) as u8, (y * 70) as u8, 33, 255]));
        let bytes = png_bytes(&first);
        engine.set_image_packed_bytes(image, &bytes)?;
        assert_eq!(
            engine.image_packed_bytes(image)?.as_deref(),
            Some(bytes.as_slice())
        );

        let parsed: Vec<_> = engine.document().images().collect();
        let parsed_image = parsed
            .iter()
            .find(|item| item.name == "Packed")
            .ok_or_else(|| ShimError::missing("packed image not indexed"))?;
        assert_eq!(parsed_image.filepath(), "//tex/packed.png");
        assert_eq!(
            parsed_image.packed_bytes(engine.document()),
            Some(bytes.as_slice())
        );
        assert_eq!(parsed_image.packed_files.len(), 1);
        assert_eq!(parsed_image.packed_files[0].tile_number, 1001);
        assert_eq!(parsed_image.packed_files[0].filepath(), "//tex/packed.png");

        let second = RgbaImage::from_pixel(2, 2, Rgba([9, 18, 27, 255]));
        let bytes2 = png_bytes(&second);
        engine.set_image_packed_bytes(image, &bytes2)?;
        assert_eq!(
            engine.image_packed_bytes(image)?.as_deref(),
            Some(bytes2.as_slice())
        );
        let parsed: Vec<_> = engine.document().images().collect();
        let parsed_image = parsed
            .iter()
            .find(|item| item.name == "Packed")
            .ok_or_else(|| ShimError::missing("replaced image not indexed"))?;
        assert_eq!(parsed_image.packed_files.len(), 1);
        assert_eq!(
            parsed_image.packed_bytes(engine.document()),
            Some(bytes2.as_slice())
        );
        Ok(())
    }

    #[test]
    fn pixel_decode_encode_and_image_save_roundtrip() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let image = engine.create(Kind::Image, "Pixels")?;
        engine.set_image_filepath(image, "//pixels.png")?;
        let source = ImagePixels::new(
            2,
            2,
            vec![
                1., 0., 0., 1., 0., 1., 0., 1., 0., 0., 1., 1., 1., 1., 1., 1.,
            ],
        )?;
        engine.set_image_pixels(image, &source)?;
        let packed = engine
            .image_packed_bytes(image)?
            .ok_or_else(|| ShimError::missing("packed pixels"))?;
        let decoded = decode_image_pixels(&packed)?;
        assert_pixels_close(&decoded, &source, 1. / 255.);

        let saved_png = encode_image_pixels("PNG", &decoded)?;
        let decoded_png = decode_image_pixels(&saved_png)?;
        assert_pixels_close(&decoded_png, &decoded, 1e-6);

        let saved_exr = encode_image_pixels("OPEN_EXR", &decoded)?;
        let decoded_exr = decode_image_pixels(&saved_exr)?;
        assert_pixels_close(&decoded_exr, &decoded, 1e-3);

        let dir = tempfile::tempdir()?;
        let out = dir.path().join("out.png");
        engine.image_save("Pixels", &out, "PNG")?;
        let saved = decode_image_pixels(&std::fs::read(&out)?)?;
        assert_pixels_close(&saved, &decoded, 1e-6);
        assert_eq!(image_save_format_from_path(&out), Some("PNG"));
        assert!(engine.image_save("Missing", &out, "PNG").is_err());
        Ok(())
    }

    #[test]
    fn packed_image_sets_file_source_and_generated_source_is_four() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let rgb = RgbaImage::from_pixel(2, 2, Rgba([10, 20, 30, 255]));
        let image = engine.create_packed_image("Tex", "//tex.png", &png_bytes(&rgb))?;
        assert_eq!(engine.value(image)?.int("source"), 1);

        let generated = engine.create(Kind::Image, "Gen")?;
        let key = generated.key;
        engine.edit(|e| {
            e.int(key, "source", 4)?;
            apidata::set_tile(e, key, 2, 2, [1.0, 0.0, 0.0, 1.0], 0, 32)
        })?;
        let pixels = engine.image_pixels(generated)?;
        assert_eq!((pixels.width, pixels.height), (2, 2));
        assert_eq!(&pixels.rgba[..4], &[1.0, 0.0, 0.0, 1.0]);

        let movie = engine.create(Kind::Image, "Movie")?;
        engine.set_image_filepath(movie, "//movie.mov")?;
        assert!(engine.image_pixels(movie).is_err());
        Ok(())
    }

    #[test]
    fn image_pixels_resolves_document_relative_paths_and_confines_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tex = dir.path().join("tex");
        std::fs::create_dir_all(&tex)?;
        let rgb = RgbaImage::from_pixel(2, 3, Rgba([7, 8, 9, 255]));
        let png = png_bytes(&rgb);
        std::fs::write(tex.join("albedo.png"), &png)?;

        let mut engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let relative = engine.create(Kind::Image, "Albedo")?;
        engine.set_image_filepath(relative, "//tex/albedo.png")?;
        let blend = dir.path().join("scene.blend");
        engine.file_save(&blend, false, false)?;

        let opened = NativeEngine::open(&blend)?;
        let relative = opened.find(Kind::Image, "Albedo")?;
        let pixels = opened.image_pixels(relative)?;
        assert_eq!((pixels.width, pixels.height), (2, 3));

        let outside_dir = tempfile::tempdir()?;
        let outside_png = outside_dir.path().join("albedo.png");
        std::fs::write(&outside_png, &png)?;
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let outside = engine.create(Kind::Image, "Outside")?;
        engine.set_image_filepath(outside, outside_png.to_str().unwrap())?;
        let blend = dir.path().join("outside.blend");
        engine.file_save(&blend, false, false)?;
        let opened = NativeEngine::open(&blend)?;
        let outside = opened.find(Kind::Image, "Outside")?;
        assert!(opened.image_pixels(outside).is_err());
        Ok(())
    }

    #[test]
    fn create_text_and_packed_image_roll_back_on_error() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let before = engine.checkpoint();
        assert!(engine.create_text("BadText", "a\0b").is_err());
        assert!(!engine.diff(&before).authored_changed);
        assert!(engine.find(Kind::Text, "BadText").is_err());

        let before = engine.checkpoint();
        let rgb = RgbaImage::from_pixel(1, 1, Rgba([1, 2, 3, 255]));
        assert!(
            engine
                .create_packed_image("BadImage", "a\0b", &png_bytes(&rgb))
                .is_err()
        );
        assert!(!engine.diff(&before).authored_changed);
        assert!(engine.find(Kind::Image, "BadImage").is_err());
        Ok(())
    }
}
