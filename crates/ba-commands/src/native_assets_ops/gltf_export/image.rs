//! `blender/exp/material/{image,encode_image}.py`: which pixels each glTF image
//! holds, how they are packed and encoded, and where they are written.

use super::Exporter;
use super::doc::{self, SideImage};
use crate::native_assets_ops::export::{
    RawImage, Rgba8, decode_rgba8, encode_jpeg_rgba8, encode_png_rgba8, encode_webp_rgba8,
    image_is_srgb, read_raw_image_tile,
};
use crate::native_assets_ops::{failed, ktx2};
use ba_core::dom::{Handle, Kind};
use ba_protocol::CommandError;
use rayon::prelude::*;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

pub(super) const R: usize = 0;
pub(super) const G: usize = 1;
pub(super) const B: usize = 2;
pub(super) const A: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Fill {
    Channel(Handle, usize),
    /// The luminance of an image's colour.
    Luminance(Handle),
    White,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Source {
    Image(Handle),
    Value(f32),
}

/// How one exported image is made.
#[derive(Clone, Default, Debug)]
pub(super) struct Recipe {
    pub fills: [Option<Fill>; 4],
    /// `export_keep_originals`: reference the file itself.
    pub original: Option<Handle>,
    /// The strength and rotation inputs of a grayscale anisotropy texture.
    pub anisotropy: Option<(Source, Source)>,
}

impl Recipe {
    pub(super) fn is_empty(&self) -> bool {
        self.original.is_none() && self.anisotropy.is_none() && self.fills.iter().all(Option::is_none)
    }

    /// Every channel copied in place from one image.
    pub(super) fn whole(&self) -> Option<Handle> {
        let mut found = None;
        for (channel, fill) in self.fills.iter().enumerate() {
            match fill {
                None => {}
                Some(Fill::Channel(image, source))
                    if *source == channel && found.is_none_or(|f| f == *image) =>
                {
                    found = Some(*image);
                }
                Some(_) => return None,
            }
        }
        found
    }

    fn images(&self) -> Vec<Handle> {
        let mut out = Vec::new();
        let mut add = |image: Handle| {
            if !out.contains(&image) {
                out.push(image);
            }
        };
        for fill in self.fills.iter().flatten() {
            match fill {
                Fill::Channel(image, _) | Fill::Luminance(image) => add(*image),
                Fill::White => {}
            }
        }
        if let Some((strength, rotation)) = self.anisotropy {
            for source in [strength, rotation] {
                if let Source::Image(image) = source {
                    add(image);
                }
            }
        }
        out
    }

    fn key(&self) -> String {
        format!("{:?}{:?}{:?}", self.fills, self.original, self.anisotropy)
    }
}

#[derive(Default)]
pub(super) struct Cache {
    raw: HashMap<(u64, Option<u32>), RawImage>,
    pixels: HashMap<(u64, Option<u32>), Rc<Rgba8>>,
    /// Image records by recipe, type and tile.
    records: HashMap<(String, &'static str, Option<u32>), Option<usize>>,
    names: HashSet<String>,
    /// Images written whole (the others are still "unused").
    used: HashSet<u64>,
    /// Records waiting for their bytes: images encode together at the end.
    pending: Vec<(Destination, Encode)>,
}

/// Where the bytes of a pending image go.
#[derive(Clone, Copy)]
enum Destination {
    View(usize),
    Side(usize),
}

/// The bytes of an image, or the work that makes them.
pub(super) enum Encoded {
    Ready(Vec<u8>),
    Encode(Encode),
}

pub(super) struct Encode {
    pixels: Rgba8,
    mime: &'static str,
    opaque: bool,
    srgb: bool,
    quality: u8,
    zstd: bool,
}

impl Encode {
    fn run(&self) -> Result<Vec<u8>, String> {
        let (w, h, data) = (self.pixels.width, self.pixels.height, &self.pixels.data);
        match self.mime {
            "image/jpeg" => encode_jpeg_rgba8(w, h, data, self.quality),
            "image/webp" => encode_webp_rgba8(w, h, data),
            "image/ktx2" => {
                let plain = ktx2::from_rgba8(w, h, data, self.srgb);
                Ok(if self.zstd { ktx2_zstd(&plain) } else { plain })
            }
            _ => encode_png_rgba8(w, h, data, self.opaque),
        }
    }
}

/// Encode every pending image and put its bytes where its record points.
pub(super) fn finish(x: &mut Exporter<'_>) -> Result<(), CommandError> {
    let pending = std::mem::take(&mut x.images.pending);
    let encoded: Vec<Result<Vec<u8>, String>> =
        pending.par_iter().map(|(_, job)| job.run()).collect();
    for ((destination, _), data) in pending.into_iter().zip(encoded) {
        let data = data.map_err(|e| failed(format!("glTF image encoding failed: {e}")))?;
        match destination {
            Destination::View(view) => x.doc.fill_view(view, &data),
            Destination::Side(at) => x.doc.side_images[at].data = data,
        }
    }
    Ok(())
}

fn tile(x: &Exporter<'_>, image: Handle) -> Option<u32> {
    let id = x.engine.value(image).ok().filter(|id| id.int("source") == 6)?;
    x.udim_tile.or_else(|| u32::try_from(id.follow("tiles.first")?.int("tile_number")).ok())
}

fn raw(x: &mut Exporter<'_>, image: Handle) -> Result<RawImage, CommandError> {
    let tile = tile(x, image);
    let key = (image.old(), tile);
    if let Some(found) = x.images.raw.get(&key) {
        return Ok(found.clone());
    }
    let path = x.engine.file_path();
    let found = if tile.is_none() && x.engine.image_is_dirty(image) {
        let pixels = x.engine.image_pixels(image)?;
        RawImage::Pixels(std::sync::Arc::new(
            crate::native_assets_ops::export::pixels_to_rgba8(&pixels, image_is_srgb(x.engine, image)),
        ))
    } else {
        read_raw_image_tile(x.engine, x.files, image, &path, tile)?
    };
    x.images.raw.insert(key, found.clone());
    Ok(found)
}

/// An image's 8-bit pixels, top row first, in its stored colour space.
pub(super) fn pixels(x: &mut Exporter<'_>, image: Handle) -> Result<Rc<Rgba8>, CommandError> {
    let key = (image.old(), tile(x, image));
    if let Some(found) = x.images.pixels.get(&key) {
        return Ok(found.clone());
    }
    let decoded = match raw(x, image)? {
        RawImage::Encoded(bytes) | RawImage::Bytes(bytes) => {
            let name = x.id_name(image);
            decode_rgba8(&bytes)
                .map_err(|e| failed(format!("glTF export image '{name}': {e}")))?
        }
        RawImage::Pixels(pixels) => (*pixels).clone(),
    };
    let decoded = Rc::new(decoded);
    x.images.pixels.insert(key, decoded.clone());
    Ok(decoded)
}

fn filepath(x: &Exporter<'_>, image: Handle) -> String {
    let path = x.engine.image_filepath(image).unwrap_or_default();
    match tile(x, image) {
        Some(tile) => ba_core::dom::media::image_udim_path(path, tile),
        None => path,
    }
}

/// Whether the image is a file of the given magic, by its packed bytes or path.
pub(super) fn is_a(x: &Exporter<'_>, image: Handle, mime: &str) -> bool {
    let Ok(value) = x.engine.value(image) else {
        return false;
    };
    // IMA_SRC_FILE and IMA_SRC_TILED.
    if !matches!(value.int("source"), 1 | 6) {
        return false;
    }
    let path = filepath(x, image).to_ascii_lowercase();
    if path.is_empty() {
        let Ok(Some(data)) = x.engine.image_packed_bytes(image) else {
            return false;
        };
        return match mime {
            "image/jpeg" => data.starts_with(&[0xff, 0xd8, 0xff]),
            "image/webp" => data.len() >= 12 && &data[8..12] == b"WEBP",
            _ => ktx2::is_ktx2(&data),
        };
    }
    match mime {
        "image/jpeg" => [".jpg", ".jpeg", ".jpe"].iter().any(|e| path.ends_with(e)),
        "image/webp" => path.ends_with(".webp"),
        _ => path.ends_with(".ktx2"),
    }
}

/// `__gather_mime_type`.
pub(super) fn mime_type(x: &Exporter<'_>, recipe: &Recipe, alpha_socket: bool) -> &'static str {
    let format = x.o.image_format.as_str();
    let subject = recipe.original.or_else(|| recipe.whole());
    if alpha_socket {
        return match format {
            "WEBP" => "image/webp",
            "KTX2" => "image/ktx2",
            _ if subject.is_some_and(|i| is_a(x, i, "image/webp")) => "image/webp",
            _ if subject.is_some_and(|i| is_a(x, i, "image/ktx2")) => "image/ktx2",
            _ => "image/png",
        };
    }
    match format {
        "WEBP" => "image/webp",
        "JPEG" => "image/jpeg",
        "KTX2" => "image/ktx2",
        _ => ["image/jpeg", "image/webp", "image/ktx2"]
            .into_iter()
            .find(|mime| subject.is_some_and(|i| is_a(x, i, mime)))
            .unwrap_or("image/png"),
    }
}

fn strip_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 => (&name[..at], &name[at..]),
        _ => (name, ""),
    }
}

/// `__gather_name`.
fn image_name(x: &Exporter<'_>, recipe: &Recipe) -> String {
    if let Some(original) = recipe.original {
        return x.id_name(original);
    }
    let images = recipe.images();
    let paths: HashSet<String> = images.iter().map(|&i| filepath(x, i)).collect();
    if paths.len() == 1
        && let Some(path) = paths.iter().next()
    {
        let file = path.rsplit(['/', '\\']).next().unwrap_or_default();
        let (name, extension) = strip_extension(file);
        if matches!(extension.to_ascii_lowercase().as_str(), ".png" | ".jpg" | ".jpeg")
            && !name.is_empty()
        {
            return name.to_owned();
        }
    }
    let names: Vec<String> = images
        .iter()
        .map(|&i| {
            let full = x.id_name(i);
            let (name, extension) = strip_extension(&full);
            if matches!(
                extension.to_ascii_lowercase().as_str(),
                ".png" | ".jpg" | ".jpeg" | ".webp" | ".ktx2"
            ) {
                name.to_owned()
            } else {
                full.clone()
            }
        })
        .collect();
    let joined = names.join("-");
    if joined.is_empty() {
        "Image".into()
    } else {
        joined
    }
}

fn matches_magic(data: &[u8], mime: &str) -> bool {
    match mime {
        "image/png" => data.starts_with(b"\x89PNG"),
        "image/jpeg" => data.starts_with(&[0xff, 0xd8, 0xff]),
        "image/webp" => data.len() >= 12 && &data[8..12] == b"WEBP",
        _ => ktx2::is_ktx2(data),
    }
}

/// A level compressed with zstd (supercompression scheme 2).
fn ktx2_zstd(plain: &[u8]) -> Vec<u8> {
    let field = |at: usize| {
        u64::from_le_bytes(plain[at..at + 8].try_into().unwrap_or_default()) as usize
    };
    let offset = field(80);
    let packed = ruzstd::encoding::compress_to_vec(
        &plain[offset..],
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    let mut out = plain[..offset].to_vec();
    out[44..48].copy_from_slice(&2u32.to_le_bytes());
    out[88..96].copy_from_slice(&(packed.len() as u64).to_le_bytes());
    out.extend_from_slice(&packed);
    out
}

fn encode_pixels(
    x: &mut Exporter<'_>,
    pixels: Rgba8,
    mime: &'static str,
    opaque: bool,
    srgb: bool,
) -> Encoded {
    let zstd = mime == "image/ktx2" && x.o.ktx_compression;
    if zstd && x.o.ktx_zstd_level > 1 {
        x.warn("KTX2 levels are compressed with zstd level 1");
    }
    Encoded::Encode(Encode {
        pixels,
        mime,
        opaque,
        srgb,
        quality: x.o.image_quality.clamp(1, 100),
        zstd,
    })
}

/// The pixels of `source` scaled to `width` x `height`.
fn sized(source: &Rgba8, width: u32, height: u32) -> std::borrow::Cow<'_, [u8]> {
    if source.width == width && source.height == height {
        return std::borrow::Cow::Borrowed(&source.data);
    }
    let Some(view) = ::image::ImageBuffer::<::image::Rgba<u8>, &[u8]>::from_raw(
        source.width,
        source.height,
        &source.data,
    ) else {
        return std::borrow::Cow::Owned(vec![255; width as usize * height as usize * 4]);
    };
    std::borrow::Cow::Owned(
        ::image::imageops::resize(&view, width, height, ::image::imageops::FilterType::Triangle)
            .into_raw(),
    )
}

/// Pack channels of several images into one.
fn composite(x: &mut Exporter<'_>, recipe: &Recipe) -> Result<Rgba8, CommandError> {
    let mut sources = Vec::new();
    for image in recipe.images() {
        sources.push((image, pixels(x, image)?));
    }
    let (width, height) = sources.iter().fold((0, 0), |(w, h), (_, p)| {
        (p.width.max(w), p.height.max(h))
    });
    let (width, height) = if sources.is_empty() {
        (4, 4)
    } else {
        (width, height)
    };
    let count = width as usize * height as usize;
    let mut out = vec![255u8; count * 4];
    let luminance = |p: &[u8]| {
        0.2989 * f32::from(p[0]) + 0.5870 * f32::from(p[1]) + 0.1140 * f32::from(p[2])
    };
    if let Some((strength, rotation)) = recipe.anisotropy {
        let channel = |source: Source| -> Vec<f32> {
            match source {
                Source::Image(image) => sources
                    .iter()
                    .find(|(i, _)| *i == image)
                    .map(|(_, p)| {
                        sized(p, width, height)
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|p| luminance(p) / 255.0)
                            .collect()
                    })
                    .unwrap_or_else(|| vec![1.0; count]),
                Source::Value(_) => vec![1.0; count],
            }
        };
        let strength = channel(strength);
        let rotation = channel(rotation);
        let unit = |v: f32| (((v + 1.0) / 2.0) * 255.0).round().clamp(0.0, 255.0) as u8;
        for (i, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let angle = rotation[i] * std::f32::consts::TAU;
            pixel[0] = unit(angle.cos());
            pixel[1] = unit(angle.sin());
            pixel[2] = (strength[i] * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    for (image, source) in &sources {
        let data = sized(source, width, height);
        for (channel, fill) in recipe.fills.iter().enumerate() {
            match fill {
                Some(Fill::Channel(from, at)) if from == image => {
                    for (out, pixel) in out.as_chunks_mut::<4>().0.iter_mut().zip(data.as_chunks::<4>().0) {
                        out[channel] = pixel[*at];
                    }
                }
                Some(Fill::Luminance(from)) if from == image => {
                    // Straight and premultiplied alpha weigh the luminance.
                    let straight = x
                        .engine
                        .value(*image)
                        .is_ok_and(|v| matches!(v.int("alpha_mode"), 0 | 1));
                    for (out, pixel) in out.as_chunks_mut::<4>().0.iter_mut().zip(data.as_chunks::<4>().0) {
                        let mut value = luminance(pixel);
                        if straight {
                            value *= f32::from(pixel[3]) / 255.0;
                        }
                        out[channel] = value.round().clamp(0.0, 255.0) as u8;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(Rgba8 {
        width,
        height,
        data: out.into(),
    })
}

/// The bytes of one image in `mime`: the source file when it already is one.
pub(super) fn encode(
    x: &mut Exporter<'_>,
    recipe: &Recipe,
    mime: &'static str,
    is_data: bool,
) -> Result<Encoded, CommandError> {
    if let Some(image) = recipe.original.or_else(|| recipe.whole()) {
        x.images.used.insert(image.old());
        match raw(x, image)? {
            RawImage::Encoded(bytes) | RawImage::Bytes(bytes) if matches_magic(&bytes, mime) => {
                return Ok(Encoded::Ready(bytes.to_vec()));
            }
            _ => {}
        }
        let source = pixels(x, image)?;
        // An image without an alpha channel saves without one.
        let opaque = source.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
        return Ok(encode_pixels(x, (*source).clone(), mime, opaque, !is_data));
    }
    let packed = composite(x, recipe)?;
    let opaque = recipe.fills[A].is_none();
    Ok(encode_pixels(x, packed, mime, opaque, !is_data))
}

/// `path` relative to `base`, both absolute.
fn relative(path: &Path, base: &Path) -> Option<PathBuf> {
    let parts = |p: &Path| {
        let mut out: Vec<Component<'_>> = Vec::new();
        for part in p.components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other),
            }
        }
        out.into_iter()
            .map(|c| c.as_os_str().to_owned())
            .collect::<Vec<_>>()
    };
    let (path, base) = (parts(path), parts(base));
    let common = path.iter().zip(&base).take_while(|(a, b)| a == b).count();
    if common == 0 {
        return None;
    }
    let mut out = PathBuf::new();
    for _ in common..base.len() {
        out.push("..");
    }
    out.extend(&path[common..]);
    Some(out)
}

/// The URI of an image kept as its original file, relative to the glTF.
fn original_uri(x: &mut Exporter<'_>, image: Handle) -> Result<Option<String>, CommandError> {
    let path = filepath(x, image);
    if path.is_empty() {
        return Ok(None);
    }
    let document = x.engine.file_path();
    let expanded = crate::expand_path(&path, &document)?;
    let resolved = x.files.locate(Path::new(&expanded))?;
    if !resolved.exists() {
        return Ok(None);
    }
    x.images.used.insert(image.old());
    Ok(relative(&resolved, &x.directory).map(|r| doc::uri(&r.to_string_lossy())))
}

/// A file name not yet taken in this export.
fn unique_file(x: &mut Exporter<'_>, name: &str, mime: &str) -> String {
    let extension = match mime {
        "image/jpeg" => ".jpg",
        "image/webp" => ".webp",
        "image/ktx2" => ".ktx2",
        _ => ".png",
    };
    let stem: String = name
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | '\0') { '_' } else { c })
        .collect();
    let stem = if matches!(stem.as_str(), "" | "." | "..") {
        "Image".to_owned()
    } else {
        stem
    };
    let mut file = format!("{stem}{extension}");
    let mut n = 1;
    while !x.images.names.insert(file.clone()) {
        file = format!("{stem}-{n}{extension}");
        n += 1;
    }
    file
}

/// An image record for bytes: a buffer view in a GLB, a file otherwise.
fn store(
    x: &mut Exporter<'_>,
    name: &str,
    mime: &str,
    encoded: Encoded,
) -> Result<usize, CommandError> {
    let (data, job) = match encoded {
        Encoded::Ready(data) => (data, None),
        Encoded::Encode(job) => (Vec::new(), Some(job)),
    };
    let record = if x.o.separate {
        let file = unique_file(x, name, mime);
        let directory = if x.o.texture_dir.is_empty() {
            x.directory.clone()
        } else {
            x.directory.join(&x.o.texture_dir)
        };
        let target = directory.join(&file);
        let target = x.files.locate(&target)?;
        let relative = relative(&target, &x.directory)
            .ok_or_else(|| failed("export_texture_dir has no path relative to the glTF"))?;
        let uri = doc::uri(&relative.to_string_lossy());
        if let Some(job) = job {
            x.images.pending.push((Destination::Side(x.doc.side_images.len()), job));
        }
        x.doc.side_images.push(SideImage {
            file: relative,
            data,
        });
        json!({"mimeType": mime, "name": name, "uri": uri})
    } else {
        let view = x.doc.view(&data, None);
        if let Some(job) = job {
            x.images.pending.push((Destination::View(view), job));
        }
        json!({"bufferView": view, "mimeType": mime, "name": name})
    };
    Ok(doc::unique(&mut x.doc.images, record))
}

/// The image record of a recipe in `mime`, if it has any data.
pub(super) fn gather(
    x: &mut Exporter<'_>,
    recipe: &Recipe,
    mime: &'static str,
    is_data: bool,
) -> Result<Option<usize>, CommandError> {
    let tile = x.udim_tile.filter(|_| recipe.original.or_else(|| recipe.whole())
        .is_some_and(|i| self::tile(x, i).is_some())
        || recipe.images().iter().any(|&i| self::tile(x, i).is_some()));
    let key = (recipe.key(), mime, tile);
    if let Some(&found) = x.images.records.get(&key) {
        return Ok(found);
    }
    let name = image_name(x, recipe);
    let found = if let Some(original) = recipe.original
        && x.o.separate
    {
        match original_uri(x, original)? {
            Some(uri) => Some(doc::unique(
                &mut x.doc.images,
                json!({"mimeType": mime, "name": name, "uri": uri}),
            )),
            None => None,
        }
    } else {
        match encode(x, recipe, mime, is_data)? {
            Encoded::Ready(data) if data.is_empty() => None,
            encoded => {
                let index = store(x, &name, mime, encoded)?;
                // A GLB holds the bytes and still names the kept original file.
                if let Some(original) = recipe.original
                    && let Some(uri) = original_uri(x, original)?
                {
                    x.doc.images[index]["uri"] = json!(uri);
                }
                Some(index)
            }
        }
    };
    x.images.records.insert(key, found);
    Ok(found)
}

/// The record of a second encoding of a recipe (WebP/KTX2 copies and fallbacks).
pub(super) fn gather_copy(
    x: &mut Exporter<'_>,
    recipe: &Recipe,
    mime: &'static str,
    is_data: bool,
) -> Result<Option<usize>, CommandError> {
    let mut recipe = recipe.clone();
    // A copy is new bytes, not a reference to the original file.
    if let Some(original) = recipe.original.take() {
        recipe.fills = [R, G, B, A].map(|c| Some(Fill::Channel(original, c)));
    }
    gather(x, &recipe, mime, is_data)
}

/// `export_unused_images`: every image no texture wrote whole.
pub(super) fn unused(x: &mut Exporter<'_>) -> Result<(), CommandError> {
    for image in x.engine.items(Kind::Image) {
        if x.images.used.contains(&image.old()) {
            continue;
        }
        let value = x.engine.value(image)?;
        // Viewer nodes and render results have no pixels of their own.
        if matches!(value.int("type"), 4 | 5) || value.int("source") == 3 {
            continue;
        }
        let recipe = Recipe {
            fills: [R, G, B, A].map(|c| Some(Fill::Channel(image, c))),
            ..Recipe::default()
        };
        let mime = mime_type(x, &recipe, false);
        match gather(x, &recipe, mime, false) {
            Ok(_) => {}
            Err(e) => x.warn(format!(
                "unused image '{}' was not exported: {}",
                x.id_name(image),
                e.message
            )),
        }
    }
    Ok(())
}
