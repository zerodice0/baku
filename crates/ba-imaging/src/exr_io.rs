//! OpenEXR encoding with full Blender 5.3 parity: 16-bit half (`HALF`) and
//! 32-bit float (`FLOAT`), `BW`/`RGB`/`RGBA` channel modes, OpenEXR compression
//! codecs (`NONE`, `RLE`, `ZIPS`, `ZIP`, `PIZ`, `PXR24`, `B44`, `B44A`, `DWAA`,
//! `DWAB`), uncropped render-border `dataWindow` within full-canvas
//! `displayWindow`, and multilayer AOV passes.
use crate::{ImageStats, PngChannels, compute_image_stats_from_pixels, compute_image_stats_from_rgb8};
use exr::image::{Blocks, Layers};
use exr::meta::attribute::{ChannelDescription, Chromaticities, LineOrder};
use exr::prelude::{
    AnyChannel, AnyChannels, AttributeValue, Compression, Encoding, FlatSamples,
    Image, ImageAttributes, IntegerBounds, Layer, LayerAttributes, MetaData, ReadChannels,
    ReadLayers, SampleType, SmallVec, SpecificChannels, Text, Vec2, WritableImage, f16,
};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Seek, SeekFrom};
use std::path::Path;
mod packed_scanline;
mod zip_codec;
pub use packed_scanline::decode_rgb as decode_uncompressed_exr_rgba;

/// OpenEXR file magic bytes (`0x76, 0x2f, 0x31, 0x01`).
pub const EXR_MAGIC: [u8; 4] = [0x76, 0x2f, 0x31, 0x01];

/// OpenEXR reconstructs absent scanline offsets from the chunks. In particular,
/// Blender can pack a complete scanline EXR with an entirely zeroed offset table.
pub fn recover_scanline_offsets(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut cursor = Cursor::new(bytes);
    let meta = MetaData::read_from_buffered(&mut cursor, false).ok()?;
    let [header] = meta.headers.as_slice() else { return None; };
    if meta.requirements.is_multilayer() || header.deep
        || !matches!(header.blocks, exr::meta::BlockDescription::ScanLines)
    {
        return None;
    }
    let table = usize::try_from(cursor.position()).ok()?;
    let mut chunk = table.checked_add(header.chunk_count.checked_mul(8)?)?;
    let entries = bytes.get(table..chunk)?.as_chunks::<8>().0;
    if !entries.contains(&[0; 8]) {
        return None;
    }
    let first_line = header.own_attributes.layer_position.1;
    let lines_per_chunk = header.compression.scan_lines_per_block();
    let mut offsets = vec![0u64; entries.len()];
    for _ in entries {
        let [line, size] = bytes.get(chunk..chunk.checked_add(8)?)?.as_chunks::<4>().0 else {
            return None;
        };
        let line = usize::try_from(i32::from_le_bytes(*line).checked_sub(first_line)?).ok()?;
        if line % lines_per_chunk != 0 || line >= header.layer_size.1 {
            return None;
        }
        let i = line / lines_per_chunk;
        let offset = offsets.get_mut(i)?;
        if *offset != 0 {
            return None;
        }
        *offset = chunk as u64;
        let declared = u64::from_le_bytes(entries[i]);
        if declared != 0 && declared != *offset {
            return None;
        }
        let size = usize::try_from(i32::from_le_bytes(*size)).ok()?;
        chunk = chunk.checked_add(8)?.checked_add(size)?;
    }
    if chunk > bytes.len() {
        return None;
    }
    let mut restored = bytes.to_vec();
    for (dst, offset) in restored[table..table + entries.len() * 8].chunks_exact_mut(8).zip(offsets) {
        dst.copy_from_slice(&offset.to_le_bytes());
    }
    Some(restored)
}

/// Decode flat parts and the composited representation of deep scanline parts.
pub use crate::exr_deep::decode as decode_deep_scanline;

/// Standard OpenEXR / Color Interop Forum attribute identifying the color space.
pub const COLOR_INTEROP_ID_ATTR: &str = "colorInteropID";

/// Color Interop Forum identifier for scene-linear ITU-R BT.709 / D65.
pub const LIN_REC709_SCENE: &str = "lin_rec709_scene";

/// Standard ITU-R BT.709 primaries with D65 white point.
pub fn rec709_chromaticities() -> Chromaticities {
    Chromaticities {
        red: Vec2(0.64, 0.33),
        green: Vec2(0.30, 0.60),
        blue: Vec2(0.15, 0.06),
        white: Vec2(0.3127, 0.3290),
    }
}

fn scene_linear_image_attributes(disp_w: u32, disp_h: u32) -> ImageAttributes {
    let mut img_attrs = ImageAttributes::new(IntegerBounds::from_dimensions((
        disp_w as usize,
        disp_h as usize,
    )));
    img_attrs.pixel_aspect = 1.0;
    img_attrs.chromaticities = Some(rec709_chromaticities());
    img_attrs
}

fn tag_scene_linear_layer(attrs: &mut LayerAttributes) {
    attrs.other.insert(
        Text::from(COLOR_INTEROP_ID_ATTR),
        AttributeValue::Text(Text::from(LIN_REC709_SCENE)),
    );
}

/// True when a multilayer pass represents scene-linear color rather than a
/// non-color utility/data AOV (depth, normal, alpha, matte, cryptomatte, etc.).
fn is_scene_linear_color_pass(pass: &ExrPass<'_>) -> bool {
    let has_color_channel = pass
        .channels
        .iter()
        .any(|(name, _)| matches!(*name, "R" | "G" | "B" | "Y"));
    if !has_color_channel {
        return false;
    }
    let leaf = pass
        .name
        .rsplit('.')
        .next()
        .unwrap_or(pass.name)
        .to_ascii_lowercase();
    !(matches!(
        leaf.as_str(),
        "depth"
            | "z"
            | "normal"
            | "position"
            | "uv"
            | "vector"
            | "motion"
            | "mist"
            | "alpha"
            | "transmittance"
            | "holdout"
            | "matte"
            | "indexob"
            | "indexma"
            | "object_index"
            | "material_index"
    ) || leaf.starts_with("crypto"))
}

/// Sample precision written to an OpenEXR file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExrDepth {
    /// 16-bit IEEE 754 half-precision float (`HALF`).
    Half,
    /// 32-bit IEEE 754 single-precision float (`FLOAT`).
    Float,
}

impl ExrDepth {
    pub fn from_color_depth(depth: &str) -> Self {
        if depth == "16" {
            Self::Half
        } else {
            Self::Float
        }
    }
}

/// Channel layout for single-layer `OPEN_EXR` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExrChannels {
    /// Single luminance channel (`Y`).
    Grey,
    /// Three colour channels (`R`, `G`, `B`).
    Rgb,
    /// Four channels (`R`, `G`, `B`, `A`).
    Rgba,
}

impl ExrChannels {
    pub fn from_color_mode(mode: &str) -> Self {
        match mode {
            "BW" => Self::Grey,
            "RGB" => Self::Rgb,
            _ => Self::Rgba,
        }
    }
}

/// OpenEXR compression codec matching Blender 5.3's `image_settings.exr_codec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExrCodec {
    None,
    Rle,
    Zips,
    Zip,
    Piz,
    Pxr24,
    B44,
    B44a,
    Dwaa,
    Dwab,
}

impl ExrCodec {
    pub fn parse(name: &str) -> Result<Self, String> {
        match name.trim().to_ascii_uppercase().as_str() {
            "" | "ZIP" => Ok(Self::Zip),
            "NONE" => Ok(Self::None),
            "RLE" => Ok(Self::Rle),
            "ZIPS" => Ok(Self::Zips),
            "PIZ" => Ok(Self::Piz),
            "PXR24" => Ok(Self::Pxr24),
            "B44" => Ok(Self::B44),
            "B44A" => Ok(Self::B44a),
            "DWAA" => Ok(Self::Dwaa),
            "DWAB" => Ok(Self::Dwab),
            other => Err(format!("Unsupported OpenEXR codec '{other}'")),
        }
    }

    pub fn to_exr_compression(self) -> Compression {
        match self {
            Self::None => Compression::Uncompressed,
            Self::Rle => Compression::RLE,
            Self::Zips => Compression::ZIP1,
            Self::Zip => Compression::ZIP16,
            Self::Piz => Compression::PIZ,
            Self::Pxr24 => Compression::PXR24,
            Self::B44 => Compression::B44,
            Self::B44a => Compression::B44A,
            Self::Dwaa => Compression::DWAA(None),
            Self::Dwab => Compression::DWAB(None),
        }
    }
}

/// Display and data window geometry in top-left file pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExrWindow {
    /// Full canvas `[width, height]` (`displayWindow` is `[0, 0]..[w-1, h-1]`).
    pub display_size: [u32; 2],
    /// Top-left origin `[x, y]` of the stored pixel rectangle (`dataWindow.min`).
    pub data_origin: [i32; 2],
    /// Dimensions `[width, height]` of the stored pixel rectangle.
    pub data_size: [u32; 2],
}

impl ExrWindow {
    /// Full-frame window where `displayWindow == dataWindow`.
    pub fn full(width: u32, height: u32) -> Self {
        Self {
            display_size: [width, height],
            data_origin: [0, 0],
            data_size: [width, height],
        }
    }
}

/// Encoding options for single-layer or multilayer OpenEXR output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExrOptions {
    pub depth: ExrDepth,
    pub channels: ExrChannels,
    pub codec: ExrCodec,
    pub window: ExrWindow,
}

/// One named AOV/render pass for multilayer OpenEXR output.
#[derive(Debug, Clone)]
pub struct ExrPass<'a> {
    /// Layer/pass name (e.g. `"ViewLayer.Combined"`, `"ViewLayer.Depth"`, `"Normal"`).
    pub name: &'a str,
    /// Named scalar channel slices `(channel_name, values)` where each slice
    /// has length `data_size[0] * data_size[1]` in row-major top-down order.
    pub channels: Vec<(&'a str, Vec<f32>)>,
}

fn make_channel(name: &str, values: Vec<f32>, depth: ExrDepth) -> AnyChannel<FlatSamples> {
    let samples = match depth {
        ExrDepth::Half => FlatSamples::F16(values.into_iter().map(f16::from_f32).collect()),
        ExrDepth::Float => FlatSamples::F32(values),
    };
    AnyChannel::new(Text::from(name), samples)
}

fn encoding_for(codec: ExrCodec) -> Encoding {
    Encoding {
        compression: codec.to_exr_compression(),
        ..Encoding::FAST_LOSSLESS
    }
}

fn validate_linear_rgba(linear_rgba: &[[f32; 4]], window: ExrWindow) -> Result<(), String> {
    let [dw, dh] = window.data_size;
    let [disp_w, disp_h] = window.display_size;
    if dw == 0 || dh == 0 || disp_w == 0 || disp_h == 0 {
        return Err("EXR dimensions must be non-zero".to_owned());
    }
    let expected = (dw as usize)
        .checked_mul(dh as usize)
        .ok_or_else(|| "EXR pixel count overflow".to_owned())?;
    if linear_rgba.len() != expected {
        return Err(format!(
            "EXR linear buffer has {} pixels for a {dw}x{dh} dataWindow",
            linear_rgba.len()
        ));
    }
    Ok(())
}

/// Encode a single-layer OpenEXR from row-major top-down scene-linear RGBA.
pub fn encode_exr_single(
    linear_rgba: &[[f32; 4]],
    options: ExrOptions,
) -> Result<Vec<u8>, String> {
    encode_exr_channels(linear_rgba, options, false)
}

/// Encode scene-linear pixels as `beauty.{A,B,G,R}`.
pub fn encode_exr_beauty(
    linear_rgba: &[[f32; 4]],
    depth: ExrDepth,
    codec: ExrCodec,
    window: ExrWindow,
) -> Result<Vec<u8>, String> {
    encode_exr_channels(linear_rgba, ExrOptions { depth, codec, window, channels: ExrChannels::Rgba }, true)
}

fn encode_exr_channels(
    linear_rgba: &[[f32; 4]],
    options: ExrOptions,
    beauty: bool,
) -> Result<Vec<u8>, String> {
    validate_linear_rgba(linear_rgba, options.window)?;
    let [dw, dh] = options.window.data_size;
    let [disp_w, disp_h] = options.window.display_size;
    let channel = |name| ChannelDescription::named(
        if beauty { match name { "A" => "beauty.A", "B" => "beauty.B", "G" => "beauty.G", "R" => "beauty.R", _ => name } } else { name },
        match options.depth {
        ExrDepth::Half => SampleType::F16,
        ExrDepth::Float => SampleType::F32,
    });
    let sample = |Vec2(x, y): Vec2<usize>| linear_rgba[y * dw as usize + x];
    let mut layer_attrs = LayerAttributes {
        layer_position: Vec2(options.window.data_origin[0], options.window.data_origin[1]),
        ..LayerAttributes::default()
    };
    tag_scene_linear_layer(&mut layer_attrs);
    let img_attrs = scene_linear_image_attributes(disp_w, disp_h);
    if matches!(options.codec, ExrCodec::Zip | ExrCodec::Zips) {
        let layout: &[(&str, i32)] = match options.channels {
            ExrChannels::Grey => &[("Y", -1)],
            ExrChannels::Rgb => &[("B", 2), ("G", 1), ("R", 0)],
            ExrChannels::Rgba => &[("A", 3), ("B", 2), ("G", 1), ("R", 0)],
        };
        let channel_indices: SmallVec<[i32; 4]> = layout.iter().map(|(_, i)| *i).collect();
        let header = exr::meta::header::Header::new(
            Text::from(""),
            (dw as usize, dh as usize),
            layout.iter().map(|&(name, _)| channel(name)).collect(),
        )
        .with_encoding(options.codec.to_exr_compression(), exr::meta::BlockDescription::ScanLines, LineOrder::Increasing)
        .with_attributes(layer_attrs)
        .with_shared_attributes(img_attrs);
        return encode_scanline_zip(linear_rgba, header, &channel_indices, options.depth)
            .map_err(|e| format!("EXR encode failed: {e}"));
    }
    let encoding = Encoding {
        compression: options.codec.to_exr_compression(),
        blocks: Blocks::ScanLines,
        line_order: LineOrder::Increasing,
    };
    let mut buf = Cursor::new(Vec::new());
    // The EXR writer extracts and converts one block at a time from the borrowed RGB(A) pixels.
    macro_rules! write_image {
        ($channels:expr) => {
            Image::new(
                img_attrs,
                Layer::new((dw as usize, dh as usize), layer_attrs, encoding, $channels),
            ).write().to_buffered(&mut buf)
        };
    }
    match options.channels {
        ExrChannels::Grey => write_image!(SpecificChannels::new((channel("Y"),), |p| {
            let [r, g, b, _] = sample(p);
            (0.2126 * r + 0.7152 * g + 0.0722 * b,)
        })),
        ExrChannels::Rgb => write_image!(SpecificChannels::new(
            (channel("R"), channel("G"), channel("B")), |p| {
                let [r, g, b, _] = sample(p);
                (r, g, b)
            },
        )),
        ExrChannels::Rgba => write_image!(SpecificChannels::new(
            (channel("R"), channel("G"), channel("B"), channel("A")), |p| {
                let [r, g, b, a] = sample(p);
                (r, g, b, a)
            },
        )),
    }.map_err(|e| format!("EXR encode failed: {e}"))?;
    Ok(buf.into_inner())
}

// Pack a single component per scanline as little endian, separating the even
// and odd bytes for the ZIP predictor when requested.
#[inline]
fn scanline_bytes<const N: usize>(
    pixels: &[[f32; 4]],
    channels: &[i32],
    width: usize,
    sample: impl Fn(f32) -> [u8; N],
    output: &mut [u8],
    predict: bool,
) {
    let stride = width * N * channels.len();
    if predict {
        let (even, odd) = output.split_at_mut(output.len() / 2);
        let combine = |(even, odd): (&mut [u8], &mut [u8]), bytes: [u8; N]| {
            for i in 0..N / 2 {
                even[i] = bytes[2 * i];
                odd[i] = bytes[2 * i + 1];
            }
        };
        for ((row, e), o) in pixels.chunks_exact(width).zip(even.chunks_exact_mut(stride / 2)).zip(odd.chunks_exact_mut(stride / 2)) {
            for ((&channel, e), o) in channels.iter().zip(e.chunks_exact_mut(width * N / 2)).zip(o.chunks_exact_mut(width * N / 2)) {
                let targets = e.chunks_exact_mut(N / 2).zip(o.chunks_exact_mut(N / 2));
                if channel < 0 {
                    for (&[r, g, b, _], target) in row.iter().zip(targets) {
                        combine(target, sample(0.2126 * r + 0.7152 * g + 0.0722 * b));
                    }
                } else {
                    for (pixel, target) in row.iter().zip(targets) {
                        combine(target, sample(pixel[channel as usize]));
                    }
                }
            }
        }
        zip_codec::predict(output);
    } else {
        for (row, dst) in pixels.chunks_exact(width).zip(output.chunks_exact_mut(stride)) {
            for (&channel, dst) in channels.iter().zip(dst.chunks_exact_mut(width * N)) {
                if channel < 0 {
                    for (&[r, g, b, _], chunk) in row.iter().zip(dst.chunks_exact_mut(N)) {
                        chunk.copy_from_slice(&sample(0.2126 * r + 0.7152 * g + 0.0722 * b));
                    }
                } else {
                    for (pixel, chunk) in row.iter().zip(dst.chunks_exact_mut(N)) {
                        chunk.copy_from_slice(&sample(pixel[channel as usize]));
                    }
                }
            }
        }
    }
}

fn encode_scanline_zip(
    pixels: &[[f32; 4]],
    header: exr::meta::header::Header,
    channels: &[i32],
    depth: ExrDepth,
) -> exr::error::Result<Vec<u8>> {
    let width = header.layer_size.0;
    encode_zip_parts(std::iter::once(header).collect(), |_, rows, work, predict| {
        let pixels = &pixels[rows.start * width..rows.end * width];
        match depth {
            ExrDepth::Half => scanline_bytes(pixels, channels, width, |x| f16::from_f32(x).to_bits().to_le_bytes(), work, predict),
            ExrDepth::Float => {
                #[cfg(target_arch = "x86_64")]
                if predict && channels == [3, 2, 1, 0] {
                    return zip_codec::pack_rgba32(pixels, width, work);
                }
                scanline_bytes(pixels, channels, width, f32::to_le_bytes, work, predict);
            }
        }
    })
}

fn encode_zip_parts(
    headers: exr::meta::Headers,
    pack: impl Fn(usize, std::ops::Range<usize>, &mut [u8], bool) + Sync,
) -> exr::error::Result<Vec<u8>> {
    use exr::block::chunk::{Chunk, CompressedBlock, CompressedScanLineBlock};
    use exr::block::writer::{ChunksWriter, write_chunks_with};
    use rayon::prelude::*;
    use zip_codec::Encoder;

    let mut destination = Cursor::new(Vec::new());
    write_chunks_with(&mut destination, headers, true, |meta, writer| {
        for (layer_index, header) in meta.headers.iter().enumerate() {
            let height = header.layer_size.1;
            let width = header.layer_size.0;
            let data_origin_y = header.own_attributes.layer_position.1;
            let lines = header.compression.scan_lines_per_block();
            let count = height.div_ceil(lines);
            let bytes_per_line = width * header.channels.bytes_per_pixel;
            let chunk = |(work, compressor): &mut (Vec<u8>, Encoder), index: usize| -> exr::error::Result<Chunk> {
                let start = index * lines;
                let rows = lines.min(height - start);
                let len = rows * bytes_per_line;
                work.resize(len, 0);
                pack(layer_index, start..start + rows, work, true);
                let mut bytes = Vec::with_capacity(len);
                if !compressor.compress(work, &mut bytes)? || bytes.len() >= len {
                    // OpenEXR stores uncompressed data when compression is not smaller.
                    bytes.resize(len, 0);
                    pack(layer_index, start..start + rows, &mut bytes, false);
                }
                Ok(Chunk {
                    layer_index,
                    compressed_block: CompressedBlock::ScanLine(CompressedScanLineBlock {
                        y_coordinate: data_origin_y + start as i32,
                        compressed_pixels_le: bytes,
                    }),
                })
            };
            let worker = || (Vec::new(), Encoder::new());
            if count < 4 {
                let mut state = worker();
                for index in 0..count {
                    writer.write_chunk(index, chunk(&mut state, index)?)?;
                }
            } else {
                // Bound the live compressed chunk buffers independently of image height.
                let batch = rayon::current_num_threads().clamp(1, 16) * 2;
                let mut result = Vec::with_capacity(batch);
                for start in (0..count).step_by(batch) {
                    (start..(start + batch).min(count)).into_par_iter()
                        .map_init(worker, |state, index| chunk(state, index))
                        .collect_into_vec(&mut result);
                    for (index, block) in (start..).zip(result.drain(..)) {
                        writer.write_chunk(index, block?)?;
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(destination.into_inner())
}

fn flat_scanline_bytes<const N: usize, T: Copy>(samples: &[T], bytes: impl Fn(T) -> [u8; N], dst: &mut [u8], base: usize, predict: bool) {
    if predict {
        let (even, odd) = dst.split_at_mut(dst.len() / 2);
        let range = base / 2..(base + samples.len() * N) / 2;
        for ((e, o), &sample) in even[range.clone()].chunks_exact_mut(N/2)
            .zip(odd[range].chunks_exact_mut(N/2)).zip(samples) {
            let value = bytes(sample);
            for i in 0..N/2 {
                e[i] = value[2*i];
                o[i] = value[2*i+1];
            }
        }
    } else {
        for (d, &sample) in dst[base..][..samples.len() * N].chunks_exact_mut(N).zip(samples) {
            d.copy_from_slice(&bytes(sample));
        }
    }
}

/// Encode flat EXR layers, keeping the lossless ZIP encoder on scanline images.
pub fn encode_exr_flat_layers(image: &Image<Layers<AnyChannels<FlatSamples>>>) -> exr::error::Result<Vec<u8>> {
    let writer = image.write();
    if image.layer_data.iter().all(|l| l.encoding.blocks == Blocks::ScanLines
        && matches!(l.encoding.compression, Compression::ZIP16 | Compression::ZIP1)
        && l.encoding.line_order == LineOrder::Increasing
        && l.channel_data.list.iter().all(|c| c.sampling == Vec2(1, 1)))
    {
        for layer in &image.layer_data {
            let pixels = layer.size.0.checked_mul(layer.size.1)
                .ok_or(exr::error::Error::Invalid("EXR layer pixel count overflow".into()))?;
            if layer.channel_data.list.iter().any(|c| c.sample_data.len() != pixels) {
                return Err(exr::error::Error::Invalid("EXR channel sample count does not match layer dimensions".into()));
            }
        }
        let headers = writer.infer_meta_data();
        return encode_zip_parts(headers, |part, rows, dst, predict| {
            let layer = &image.layer_data[part];
            let width = layer.size.0;
            let mut base = 0;
            for y in rows {
                let span = y * width..(y + 1) * width;
                for channel in &layer.channel_data.list {
                    let count = match &channel.sample_data {
                        FlatSamples::F16(data) => {
                            flat_scanline_bytes(&data[span.clone()], |x| x.to_bits().to_le_bytes(), dst, base, predict);
                            2
                        }
                        FlatSamples::F32(data) => {
                            flat_scanline_bytes(&data[span.clone()], f32::to_le_bytes, dst, base, predict);
                            4
                        }
                        FlatSamples::U32(data) => {
                            flat_scanline_bytes(&data[span.clone()], u32::to_le_bytes, dst, base, predict);
                            4
                        }
                    };
                    base += width * count;
                }
            }
            if predict { zip_codec::predict(dst); }
        });
    }
    let mut output = Cursor::new(Vec::new());
    writer.to_buffered(&mut output)?;
    Ok(output.into_inner())
}

/// Encode a multilayer OpenEXR containing one or more named AOV / render pass
/// layers (e.g. `ViewLayer.Combined`, `ViewLayer.Depth`, `ViewLayer.Normal`).
pub fn encode_exr_multilayer(
    passes: &[ExrPass<'_>],
    depth: ExrDepth,
    codec: ExrCodec,
    window: ExrWindow,
) -> Result<Vec<u8>, String> {
    let [dw, dh] = window.data_size;
    let [disp_w, disp_h] = window.display_size;
    if dw == 0 || dh == 0 || disp_w == 0 || disp_h == 0 {
        return Err("EXR dimensions must be non-zero".to_owned());
    }
    if passes.is_empty() {
        return Err("Multilayer EXR requires at least one pass".to_owned());
    }
    let expected = (dw as usize)
        .checked_mul(dh as usize)
        .ok_or_else(|| "EXR pixel count overflow".to_owned())?;
    let mut layers: Vec<Layer<AnyChannels<FlatSamples>>> = Vec::new();
    for pass in passes {
        if pass.channels.is_empty() {
            return Err(format!("EXR pass '{}' has no channels", pass.name));
        }
        let mut chans: SmallVec<[AnyChannel<FlatSamples>; 4]> = SmallVec::new();
        for (ch_name, values) in &pass.channels {
            if values.len() != expected {
                return Err(format!(
                    "EXR pass '{}.{}' has {} samples for {dw}x{dh}",
                    pass.name,
                    ch_name,
                    values.len()
                ));
            }
            chans.push(make_channel(ch_name, values.clone(), depth));
        }
        let mut attrs = LayerAttributes::named(Text::from(pass.name));
        attrs.layer_position = Vec2(window.data_origin[0], window.data_origin[1]);
        if is_scene_linear_color_pass(pass) {
            tag_scene_linear_layer(&mut attrs);
        }
        layers.push(Layer::new(
            (dw as usize, dh as usize),
            attrs,
            encoding_for(codec),
            AnyChannels::sort(chans),
        ));
    }
    let img_attrs = scene_linear_image_attributes(disp_w, disp_h);
    let image = Image::from_layers(img_attrs, layers);
    let mut buf = Cursor::new(Vec::new());
    image
        .write()
        .to_buffered(&mut buf)
        .map_err(|e| format!("Multilayer EXR encode failed: {e}"))?;
    Ok(buf.into_inner())
}

/// Summary produced after fully validating and decoding an OpenEXR buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedExr {
    pub display_size: [u32; 2],
    /// 16 when every channel is `HALF`, 32 when any channel is `FLOAT` or `UINT`.
    pub depth: u8,
    /// True when the primary (Combined/first) layer carries an `A` channel.
    pub alpha: bool,
    /// Layer names in header order (empty string for an unnamed single-part layer).
    pub layers: Vec<String>,
    /// True when the file is multi-part, has a named layer, or contains dotted `layer.channel` names.
    pub has_named_layers: bool,
    /// Total channel count across all layers.
    pub channel_count: usize,
    /// Luminance statistics computed from the primary layer's color channels.
    pub stats: ImageStats,
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    let c = v.min(1.0);
    let s = if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Strictly validate and fully decode an OpenEXR image from memory.
///
/// Checks the OpenEXR magic and version, parses every header (rejecting deep
/// data, empty channel lists, zero dimensions, and mismatched `displayWindow`),
/// decodes every scanline/tile of every layer and channel (so any truncated or
/// corrupted chunk fails), streams canonical metadata and decoded sample bits
/// into `on_pixel_bytes`, and returns summary metadata and `ImageStats`.
pub fn verify_exr(
    data: &[u8],
    expected_size: Option<[u32; 2]>,
    mut on_pixel_bytes: impl FnMut(&[u8]),
) -> Result<VerifiedExr, String> {
    if data.len() < 8 || !data.starts_with(&EXR_MAGIC) {
        return Err("empty or invalid EXR".to_owned());
    }
    if data[4] != 2 {
        return Err(format!("unsupported EXR version {}", data[4]));
    }
    let meta = MetaData::read_from_buffered(Cursor::new(data), true)
        .map_err(|e| format!("invalid EXR header: {e}"))?;
    if meta.headers.is_empty() {
        return Err("EXR contains no headers".to_owned());
    }
    let first_disp = meta.headers[0].shared_attributes.display_window;
    let disp_w = u32::try_from(first_disp.size.x())
        .map_err(|_| "EXR display width overflow".to_owned())?;
    let disp_h = u32::try_from(first_disp.size.y())
        .map_err(|_| "EXR display height overflow".to_owned())?;
    if disp_w == 0 || disp_h == 0 {
        return Err("EXR display dimensions must be non-zero".to_owned());
    }
    if let Some([ew, eh]) = expected_size
        && (disp_w != ew || disp_h != eh)
    {
        return Err(format!(
            "expected EXR dimensions {ew}x{eh}, got {disp_w}x{disp_h}"
        ));
    }
    let mut depth = 16u8;
    let mut channel_count = 0usize;
    let mut has_named_layers = meta.headers.len() > 1;
    let mut total_uncompressed: usize = 0;
    for (idx, hdr) in meta.headers.iter().enumerate() {
        if hdr.deep {
            return Err(format!("deep EXR layer {idx} is not supported"));
        }
        let disp = hdr.shared_attributes.display_window;
        if disp.size != first_disp.size || disp.position != first_disp.position {
            return Err(format!("EXR layer {idx} displayWindow mismatch"));
        }
        let dw = hdr.data_window();
        if dw.size.x() == 0 || dw.size.y() == 0 {
            return Err(format!("EXR layer {idx} has empty dataWindow"));
        }
        if hdr.channels.list.is_empty() {
            return Err(format!("EXR layer {idx} has no channels"));
        }
        if hdr
            .own_attributes
            .layer_name
            .as_ref()
            .is_some_and(|n| !n.as_slice().is_empty())
        {
            has_named_layers = true;
        }
        let px = dw
            .size
            .x()
            .checked_mul(dw.size.y())
            .ok_or_else(|| format!("EXR layer {idx} pixel count overflow"))?;
        for ch in &hdr.channels.list {
            if ch.name.to_string().contains('.') {
                has_named_layers = true;
            }
            let bpp = match ch.sample_type {
                SampleType::F16 => 2usize,
                SampleType::F32 | SampleType::U32 => {
                    depth = 32;
                    4usize
                }
            };
            let ch_bytes = px
                .checked_mul(bpp)
                .ok_or_else(|| format!("EXR layer {idx} channel size overflow"))?;
            total_uncompressed = total_uncompressed
                .checked_add(ch_bytes)
                .ok_or_else(|| "EXR total uncompressed size overflow".to_owned())?;
            channel_count += 1;
        }
    }
    let _ = total_uncompressed;

    // Decode every layer and every channel in pedantic mode so truncated or
    // corrupted chunks are always rejected.
    let image = exr::prelude::read()
        .no_deep_data()
        .largest_resolution_level()
        .all_channels()
        .all_layers()
        .all_attributes()
        .pedantic()
        .from_buffered(Cursor::new(data))
        .map_err(|e| format!("EXR decode failed: {e}"))?;

    if image.layer_data.len() != meta.headers.len() {
        return Err("EXR decoded layer count mismatch".to_owned());
    }

    // Stream canonical header color provenance + decoded samples for pixel hashing.
    on_pixel_bytes(&disp_w.to_le_bytes());
    on_pixel_bytes(&disp_h.to_le_bytes());
    if let Some(c) = &image.attributes.chromaticities {
        on_pixel_bytes(&[1]);
        for v in [
            c.red.x(),
            c.red.y(),
            c.green.x(),
            c.green.y(),
            c.blue.x(),
            c.blue.y(),
            c.white.x(),
            c.white.y(),
        ] {
            on_pixel_bytes(&v.to_le_bytes());
        }
    } else {
        on_pixel_bytes(&[0]);
    }
    on_pixel_bytes(&(image.layer_data.len() as u32).to_le_bytes());
    let mut layers = Vec::with_capacity(image.layer_data.len());
    for layer in &image.layer_data {
        let name = layer
            .attributes
            .layer_name
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        on_pixel_bytes(&(name.len() as u32).to_le_bytes());
        on_pixel_bytes(name.as_bytes());
        let pos = layer.attributes.layer_position;
        on_pixel_bytes(&pos.x().to_le_bytes());
        on_pixel_bytes(&pos.y().to_le_bytes());
        on_pixel_bytes(&(layer.size.x() as u32).to_le_bytes());
        on_pixel_bytes(&(layer.size.y() as u32).to_le_bytes());
        if let Some(AttributeValue::Text(cid)) =
            layer.attributes.other.get(&Text::from(COLOR_INTEROP_ID_ATTR))
        {
            let s = cid.as_slice();
            on_pixel_bytes(&[1]);
            on_pixel_bytes(&(s.len() as u32).to_le_bytes());
            on_pixel_bytes(s);
        } else {
            on_pixel_bytes(&[0]);
        }
        let expected_px = layer.size.x() * layer.size.y();
        on_pixel_bytes(&(layer.channel_data.list.len() as u32).to_le_bytes());
        for ch in &layer.channel_data.list {
            let cname = ch.name.as_slice();
            on_pixel_bytes(&(cname.len() as u32).to_le_bytes());
            on_pixel_bytes(cname);
            match &ch.sample_data {
                FlatSamples::F16(vals) => {
                    if vals.len() != expected_px {
                        return Err(format!("EXR channel '{}' sample count mismatch", ch.name));
                    }
                    on_pixel_bytes(&[0]);
                    let mut chunk = Vec::with_capacity(vals.len().min(4096) * 2);
                    for slice in vals.chunks(4096) {
                        chunk.clear();
                        for v in slice {
                            chunk.extend_from_slice(&v.to_le_bytes());
                        }
                        on_pixel_bytes(&chunk);
                    }
                }
                FlatSamples::F32(vals) => {
                    if vals.len() != expected_px {
                        return Err(format!("EXR channel '{}' sample count mismatch", ch.name));
                    }
                    on_pixel_bytes(&[1]);
                    let mut chunk = Vec::with_capacity(vals.len().min(4096) * 4);
                    for slice in vals.chunks(4096) {
                        chunk.clear();
                        for v in slice {
                            chunk.extend_from_slice(&v.to_le_bytes());
                        }
                        on_pixel_bytes(&chunk);
                    }
                }
                FlatSamples::U32(vals) => {
                    if vals.len() != expected_px {
                        return Err(format!("EXR channel '{}' sample count mismatch", ch.name));
                    }
                    on_pixel_bytes(&[2]);
                    let mut chunk = Vec::with_capacity(vals.len().min(4096) * 4);
                    for slice in vals.chunks(4096) {
                        chunk.clear();
                        for v in slice {
                            chunk.extend_from_slice(&v.to_le_bytes());
                        }
                        on_pixel_bytes(&chunk);
                    }
                }
            }
        }
        layers.push(name);
    }

    // Compute ImageStats from the primary (Combined or first) layer.
    let primary = image
        .layer_data
        .iter()
        .find(|l| {
            l.attributes.layer_name.as_ref().is_some_and(|n| {
                let s = n.to_string();
                s == "Combined" || s.ends_with(".Combined") || s.eq_ignore_ascii_case("beauty")
            })
        })
        .unwrap_or(&image.layer_data[0]);
    let find_ch = |want: &[&str]| -> Option<Vec<f32>> {
        for &target in want {
            if let Some(ch) = primary
                .channel_data
                .list
                .iter()
                .find(|c| c.name.as_slice() == target.as_bytes())
            {
                return Some(ch.sample_data.values_as_f32().collect());
            }
        }
        None
    };
    let pw = primary.size.x() as u32;
    let ph = primary.size.y() as u32;
    let pcount = primary.size.x() * primary.size.y();
    let r = find_ch(&["R", "beauty.R", "Combined.R", "ViewLayer.Combined.R"]);
    let g = find_ch(&["G", "beauty.G", "Combined.G", "ViewLayer.Combined.G"]);
    let b = find_ch(&["B", "beauty.B", "Combined.B", "ViewLayer.Combined.B"]);
    let a = find_ch(&["A", "beauty.A", "Combined.A", "ViewLayer.Combined.A"]);
    let y = if r.is_none() && g.is_none() && b.is_none() {
        find_ch(&["Y", "Z", "V"]).or_else(|| {
            primary
                .channel_data
                .list
                .first()
                .map(|c| c.sample_data.values_as_f32().collect())
        })
    } else {
        None
    };
    let alpha = a.is_some();
    let sample = |ch: &Option<Vec<f32>>, i: usize| ch.as_ref().map_or(0.0, |v| v[i]);
    let stats = if let Some(a_vals) = &a {
        let mut rgba = Vec::with_capacity(pcount * 4);
        for (i, &av) in a_vals.iter().enumerate().take(pcount) {
            let (rv, gv, bv) = if let Some(yv) = &y {
                (yv[i], yv[i], yv[i])
            } else {
                (sample(&r, i), sample(&g, i), sample(&b, i))
            };
            rgba.push(linear_to_srgb_u8(rv));
            rgba.push(linear_to_srgb_u8(gv));
            rgba.push(linear_to_srgb_u8(bv));
            rgba.push(if av.is_finite() {
                (av.clamp(0.0, 1.0) * 255.0).round() as u8
            } else {
                0
            });
        }
        compute_image_stats_from_pixels(pw, ph, &rgba, PngChannels::Rgba)?
    } else {
        let mut rgb = Vec::with_capacity(pcount * 3);
        for i in 0..pcount {
            let (rv, gv, bv) = if let Some(yv) = &y {
                (yv[i], yv[i], yv[i])
            } else {
                (sample(&r, i), sample(&g, i), sample(&b, i))
            };
            rgb.push(linear_to_srgb_u8(rv));
            rgb.push(linear_to_srgb_u8(gv));
            rgb.push(linear_to_srgb_u8(bv));
        }
        let img = image::RgbImage::from_raw(pw, ph, rgb)
            .ok_or_else(|| "EXR stats buffer size mismatch".to_owned())?;
        compute_image_stats_from_rgb8(&img)
    };

    Ok(VerifiedExr {
        display_size: [disp_w, disp_h],
        depth,
        alpha,
        layers,
        has_named_layers,
        channel_count,
        stats,
    })
}

/// Preferred layer/prefix names tried when decoding an OpenEXR without an
/// explicit layer and without unnamed flat `R`/`G`/`B` channels.
pub const DEFAULT_EXR_LAYERS: &[&str] = &["beauty", "Combined", "ViewLayer.Combined"];

/// True when `bytes` begins with the 4-byte OpenEXR magic header.
pub fn is_exr_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(&EXR_MAGIC)
}

/// Decoded row-major top-down scene-linear RGBA float32 OpenEXR layer.
///
/// HDR values are preserved verbatim without clamping. Opaque RGB and scalar
/// layers set alpha to `1.0` and `has_alpha` to `false`.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedExrRgba {
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    /// Matched layer name or dotted channel prefix (`None` for unnamed flat `R`/`G`/`B`).
    pub layer: Option<String>,
    pub pixels: Vec<[f32; 4]>,
}

impl DecodedExrRgba {
    /// Convert into a linear float `DynamicImage` (`ImageRgba32F` when the
    /// decoded layer carries alpha, `ImageRgb32F` otherwise).
    pub fn into_dynamic_image(self) -> Result<image::DynamicImage, String> {
        if self.has_alpha {
            let mut raw = Vec::with_capacity(self.pixels.len() * 4);
            for p in self.pixels {
                raw.extend_from_slice(&p);
            }
            image::Rgba32FImage::from_raw(self.width, self.height, raw)
                .map(image::DynamicImage::ImageRgba32F)
                .ok_or_else(|| "EXR RGBA32F buffer size mismatch".to_owned())
        } else {
            let mut raw = Vec::with_capacity(self.pixels.len() * 3);
            for p in self.pixels {
                raw.extend_from_slice(&[p[0], p[1], p[2]]);
            }
            image::Rgb32FImage::from_raw(self.width, self.height, raw)
                .map(image::DynamicImage::ImageRgb32F)
                .ok_or_else(|| "EXR RGB32F buffer size mismatch".to_owned())
        }
    }

    /// Transfer linear RGB to clipped sRGB8, ignoring alpha.
    pub fn to_srgb8_rgb(&self) -> image::RgbImage {
        let mut raw = Vec::with_capacity(self.pixels.len() * 3);
        for p in &self.pixels {
            raw.push(linear_to_srgb_u8(p[0]));
            raw.push(linear_to_srgb_u8(p[1]));
            raw.push(linear_to_srgb_u8(p[2]));
        }
        image::RgbImage::from_raw(self.width, self.height, raw)
            .expect("DecodedExrRgba pixel count matches width * height")
    }

    /// Transfer linear RGB to clipped sRGB8 and clamp alpha to `0..=255`.
    pub fn to_srgb8_rgba(&self) -> image::RgbaImage {
        let mut raw = Vec::with_capacity(self.pixels.len() * 4);
        for p in &self.pixels {
            raw.push(linear_to_srgb_u8(p[0]));
            raw.push(linear_to_srgb_u8(p[1]));
            raw.push(linear_to_srgb_u8(p[2]));
            raw.push(if p[3].is_finite() {
                (p[3].clamp(0.0, 1.0) * 255.0).round() as u8
            } else {
                0
            });
        }
        image::RgbaImage::from_raw(self.width, self.height, raw)
            .expect("DecodedExrRgba pixel count matches width * height")
    }

    /// Tone-map scene-linear RGB through Baku's default AgX display transform
    /// into display-referred sRGB8.
    pub fn to_agx_rgb8(&self) -> Result<image::RgbImage, String> {
        let view = crate::view::DisplayView::new("AgX", "", 0.0, 1.0)
            .map_err(|e| format!("AgX display view: {e}"))?;
        let mut out = vec![0u8; self.pixels.len() * 3];
        for (dst, src) in out.as_chunks_mut::<3>().0.iter_mut().zip(&self.pixels) {
            let mapped = view.apply([src[0], src[1], src[2]]);
            for c in 0..3 {
                dst[c] = (mapped[c].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
        image::RgbImage::from_raw(self.width, self.height, out)
            .ok_or_else(|| "EXR display buffer size mismatch".to_owned())
    }
}

struct ExrPartInfo {
    deep: bool,
    name: Option<String>,
    channels: Vec<String>,
}

#[derive(Clone, Copy)]
enum ExrChannelPick {
    Rgb {
        r: usize,
        g: usize,
        b: usize,
        a: Option<usize>,
    },
    Scalar {
        c: usize,
    },
}

struct ExrLayerSelection {
    part: usize,
    layer: Option<String>,
    pick: ExrChannelPick,
}

fn non_empty_layer_name(name: Option<&Text>) -> Option<String> {
    name.filter(|n| !n.as_slice().is_empty())
        .map(ToString::to_string)
}

fn find_channel_idx(channels: &[String], prefix: Option<&str>, leaf: &str) -> Option<usize> {
    match prefix {
        None => channels.iter().position(|c| c == leaf),
        Some(p) => channels.iter().position(|c| {
            c.len() == p.len() + 1 + leaf.len()
                && c.starts_with(p)
                && c.as_bytes()[p.len()] == b'.'
                && c.ends_with(leaf)
        }),
    }
}

fn find_triplet(
    channels: &[String],
    prefix: Option<&str>,
    names: [&str; 3],
    alpha: Option<&str>,
) -> Option<ExrChannelPick> {
    let r = find_channel_idx(channels, prefix, names[0])?;
    let g = find_channel_idx(channels, prefix, names[1])?;
    let b = find_channel_idx(channels, prefix, names[2])?;
    let a = alpha.and_then(|al| find_channel_idx(channels, prefix, al));
    Some(ExrChannelPick::Rgb { r, g, b, a })
}

fn find_scalar(channels: &[String], prefix: Option<&str>) -> Option<ExrChannelPick> {
    for leaf in ["Y", "Z", "V"] {
        if let Some(c) = find_channel_idx(channels, prefix, leaf) {
            return Some(ExrChannelPick::Scalar { c });
        }
    }
    None
}

fn describe_exr_parts(parts: &[ExrPartInfo]) -> String {
    let mut layers = BTreeSet::new();
    let mut channels = Vec::new();
    for part in parts {
        if let Some(name) = &part.name {
            if part.deep {
                layers.insert(format!("{name} (deep)"));
            } else {
                layers.insert(name.clone());
            }
        }
        for ch in &part.channels {
            if let Some(name) = &part.name {
                if ch.starts_with(name.as_str()) && ch.as_bytes().get(name.len()) == Some(&b'.') {
                    channels.push(ch.clone());
                } else {
                    channels.push(format!("{name}:{ch}"));
                }
                if let Some((prefix, _)) = ch.rsplit_once('.') {
                    layers.insert(prefix.to_owned());
                }
            } else {
                channels.push(ch.clone());
                if let Some((prefix, _)) = ch.rsplit_once('.') {
                    layers.insert(prefix.to_owned());
                } else if matches!(ch.as_str(), "R" | "G" | "B" | "A") {
                    layers.insert("<default>".to_owned());
                } else {
                    layers.insert(ch.clone());
                }
            }
        }
    }
    let layer_list: Vec<_> = layers.into_iter().collect();
    format!(
        "available layers: [{}]; channels: [{}]",
        layer_list.join(", "),
        channels.join(", ")
    )
}

fn select_exr_layer(
    parts: &[ExrPartInfo],
    requested: Option<&str>,
) -> Result<ExrLayerSelection, String> {
    if let Some(req) = requested {
        if req.is_empty() {
            return Err(format!(
                "EXR layer name must not be empty; {}",
                describe_exr_parts(parts)
            ));
        }
        // 1. Named multi-part layer with RGB(A) channels.
        for (i, part) in parts.iter().enumerate() {
            if !part.deep
                && part.name.as_deref() == Some(req)
                && let Some(pick) = find_triplet(&part.channels, None, ["R", "G", "B"], Some("A"))
                    .or_else(|| {
                        find_triplet(&part.channels, Some(req), ["R", "G", "B"], Some("A"))
                    })
            {
                return Ok(ExrLayerSelection {
                    part: i,
                    layer: Some(req.to_owned()),
                    pick,
                });
            }
        }
        // 2. Dotted `<req>.{R,G,B[,A]}` channels in any non-deep part.
        for (i, part) in parts.iter().enumerate() {
            if !part.deep
                && let Some(pick) =
                    find_triplet(&part.channels, Some(req), ["R", "G", "B"], Some("A"))
            {
                return Ok(ExrLayerSelection {
                    part: i,
                    layer: Some(req.to_owned()),
                    pick,
                });
            }
        }
        // 3. Named multi-part vector (`X,Y,Z`) or scalar (`Y`/`Z`/`V`/single) utility layer.
        for (i, part) in parts.iter().enumerate() {
            if !part.deep
                && part.name.as_deref() == Some(req)
                && let Some(pick) = find_triplet(&part.channels, None, ["X", "Y", "Z"], None)
                    .or_else(|| find_triplet(&part.channels, Some(req), ["X", "Y", "Z"], None))
                    .or_else(|| find_scalar(&part.channels, None))
                    .or_else(|| find_scalar(&part.channels, Some(req)))
                    .or_else(|| {
                        (part.channels.len() == 1).then_some(ExrChannelPick::Scalar { c: 0 })
                    })
            {
                return Ok(ExrLayerSelection {
                    part: i,
                    layer: Some(req.to_owned()),
                    pick,
                });
            }
        }
        // 4. Dotted vector/scalar or exact standalone channel (e.g. `depth`, `alpha`).
        for (i, part) in parts.iter().enumerate() {
            if !part.deep
                && let Some(pick) = find_triplet(&part.channels, Some(req), ["X", "Y", "Z"], None)
                    .or_else(|| find_scalar(&part.channels, Some(req)))
                    .or_else(|| {
                        find_channel_idx(&part.channels, None, req)
                            .map(|c| ExrChannelPick::Scalar { c })
                    })
            {
                return Ok(ExrLayerSelection {
                    part: i,
                    layer: Some(req.to_owned()),
                    pick,
                });
            }
        }
        return Err(format!(
            "EXR layer '{req}' not found; {}",
            describe_exr_parts(parts)
        ));
    }

    // Default selection:
    // 1. Unnamed flat `R,G,B[,A]`.
    for (i, part) in parts.iter().enumerate() {
        if !part.deep
            && part.name.is_none()
            && let Some(pick) = find_triplet(&part.channels, None, ["R", "G", "B"], Some("A"))
        {
            return Ok(ExrLayerSelection {
                part: i,
                layer: None,
                pick,
            });
        }
    }
    // 2. Preferred beauty / Blender Combined layers (named part or dotted channel prefix).
    for &pref in DEFAULT_EXR_LAYERS {
        for (i, part) in parts.iter().enumerate() {
            if !part.deep
                && part.name.as_deref() == Some(pref)
                && let Some(pick) = find_triplet(&part.channels, None, ["R", "G", "B"], Some("A"))
                    .or_else(|| {
                        find_triplet(&part.channels, Some(pref), ["R", "G", "B"], Some("A"))
                    })
            {
                return Ok(ExrLayerSelection {
                    part: i,
                    layer: Some(pref.to_owned()),
                    pick,
                });
            }
        }
        for (i, part) in parts.iter().enumerate() {
            if !part.deep
                && let Some(pick) =
                    find_triplet(&part.channels, Some(pref), ["R", "G", "B"], Some("A"))
            {
                return Ok(ExrLayerSelection {
                    part: i,
                    layer: Some(pref.to_owned()),
                    pick,
                });
            }
        }
    }
    // 3. Any named non-deep part carrying flat `R,G,B[,A]`.
    for (i, part) in parts.iter().enumerate() {
        if !part.deep
            && let Some(pick) = find_triplet(&part.channels, None, ["R", "G", "B"], Some("A"))
        {
            return Ok(ExrLayerSelection {
                part: i,
                layer: part.name.clone(),
                pick,
            });
        }
    }

    Err(format!(
        "EXR contains no supported RGB(A) layer (tried R/G/B, {}); {}",
        DEFAULT_EXR_LAYERS.join(", "),
        describe_exr_parts(parts)
    ))
}

fn meta_parts(meta: &MetaData) -> Vec<ExrPartInfo> {
    meta.headers
        .iter()
        .map(|hdr| ExrPartInfo {
            deep: hdr.deep,
            name: non_empty_layer_name(hdr.own_attributes.layer_name.as_ref()),
            channels: hdr
                .channels
                .list
                .iter()
                .map(|c| c.name.to_string())
                .collect(),
        })
        .collect()
}

fn checked_exr_size(size: Vec2<usize>) -> Result<[u32; 2], String> {
    let w = u32::try_from(size.x()).map_err(|_| "EXR width overflow".to_owned())?;
    let h = u32::try_from(size.y()).map_err(|_| "EXR height overflow".to_owned())?;
    if w == 0 || h == 0 {
        return Err("EXR dimensions must be non-zero".to_owned());
    }
    (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "EXR pixel count overflow".to_owned())?;
    Ok([w, h])
}

#[inline]
fn sample_f32(samples: &FlatSamples, idx: usize) -> f32 {
    match samples {
        FlatSamples::F16(v) => v[idx].to_f32(),
        FlatSamples::F32(v) => v[idx],
        FlatSamples::U32(v) => v[idx] as f32,
    }
}

/// Read the `[width, height]` of the selected OpenEXR layer from its header
/// without decoding pixel data.
pub fn exr_dimensions_from_reader<R: BufRead + Seek>(
    reader: R,
    layer: Option<&str>,
) -> Result<[u32; 2], String> {
    let meta =
        MetaData::read_from_buffered(reader, false).map_err(|e| format!("invalid EXR header: {e}"))?;
    if meta.headers.is_empty() {
        return Err("EXR contains no headers".to_owned());
    }
    let parts = meta_parts(&meta);
    let sel = select_exr_layer(&parts, layer)?;
    checked_exr_size(meta.headers[sel.part].layer_size)
}

/// Read the `[width, height]` of the selected OpenEXR layer from in-memory bytes
/// without decoding pixel data.
pub fn exr_dimensions_from_bytes(bytes: &[u8], layer: Option<&str>) -> Result<[u32; 2], String> {
    exr_dimensions_from_reader(Cursor::new(bytes), layer)
}

/// Decode an OpenEXR layer into row-major top-down scene-linear RGBA float32.
///
/// When `layer` is `Some(name)`, matches a named part or dotted `<name>.{R,G,B[,A]}`
/// channel group (plus `X,Y,Z` or scalar `Y`/`Z`/`V`/exact-name utility passes),
/// returning an error listing all available layers and channels on mismatch.
/// When `layer` is `None`, prefers unnamed flat `R,G,B[,A]`, then falls back to
/// `beauty`, `Combined`, and `ViewLayer.Combined`, then any named `R,G,B[,A]` part.
pub fn read_exr_rgba_from_reader<R: BufRead + Seek>(
    mut reader: R,
    layer: Option<&str>,
) -> Result<DecodedExrRgba, String> {
    // Validate header and resolve the requested layer before decompressing chunks.
    let _ = exr_dimensions_from_reader(&mut reader, layer)?;
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| format!("EXR seek failed: {e}"))?;

    let image = exr::prelude::read()
        .no_deep_data()
        .largest_resolution_level()
        .all_channels()
        .all_layers()
        .all_attributes()
        .from_buffered(reader)
        .map_err(|e| format!("EXR decode failed: {e}"))?;

    let decoded_parts: Vec<ExrPartInfo> = image
        .layer_data
        .iter()
        .map(|l| ExrPartInfo {
            deep: false,
            name: non_empty_layer_name(l.attributes.layer_name.as_ref()),
            channels: l
                .channel_data
                .list
                .iter()
                .map(|c| c.name.to_string())
                .collect(),
        })
        .collect();
    let sel = select_exr_layer(&decoded_parts, layer)?;
    let chosen = &image.layer_data[sel.part];
    let [width, height] = checked_exr_size(chosen.size)?;
    let count = (width as usize) * (height as usize);
    let chans = &chosen.channel_data.list;
    let check_len = |idx: usize| -> Result<&FlatSamples, String> {
        let ch = &chans[idx];
        if ch.sample_data.len() != count {
            return Err(format!(
                "EXR channel '{}' has {} samples for {width}x{height}",
                ch.name,
                ch.sample_data.len()
            ));
        }
        Ok(&ch.sample_data)
    };

    let mut pixels = Vec::with_capacity(count);
    let has_alpha = match sel.pick {
        ExrChannelPick::Rgb { r, g, b, a } => {
            let rs = check_len(r)?;
            let gs = check_len(g)?;
            let bs = check_len(b)?;
            let a_s = a.map(check_len).transpose()?;
            for i in 0..count {
                let av = a_s.map_or(1.0, |s| sample_f32(s, i));
                pixels.push([sample_f32(rs, i), sample_f32(gs, i), sample_f32(bs, i), av]);
            }
            a_s.is_some()
        }
        ExrChannelPick::Scalar { c } => {
            let cs = check_len(c)?;
            for i in 0..count {
                let v = sample_f32(cs, i);
                pixels.push([v, v, v, 1.0]);
            }
            false
        }
    };

    Ok(DecodedExrRgba {
        width,
        height,
        has_alpha,
        layer: sel.layer,
        pixels,
    })
}

/// Decode an OpenEXR layer from in-memory bytes.
pub fn read_exr_rgba_from_bytes(
    bytes: &[u8],
    layer: Option<&str>,
) -> Result<DecodedExrRgba, String> {
    read_exr_rgba_from_reader(Cursor::new(bytes), layer)
}

/// Decode an OpenEXR layer from a file on disk.
pub fn read_exr_rgba_from_file(
    path: &Path,
    layer: Option<&str>,
) -> Result<DecodedExrRgba, String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    read_exr_rgba_from_reader(BufReader::new(file), layer)
        .map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32) -> Vec<[f32; 4]> {
        (0..h)
            .flat_map(|y| {
                (0..w).map(move |x| {
                    [
                        x as f32 / w as f32 * 4.0,
                        y as f32 / h as f32 * 2.0,
                        0.25,
                        0.75,
                    ]
                })
            })
            .collect()
    }

    #[test]
    fn half_rgb_and_float_rgba_and_bw_encode_exact_channels_and_types() {
        let px = gradient(8, 6);
        let half_rgb = encode_exr_single(
            &px,
            ExrOptions {
                depth: ExrDepth::Half,
                channels: ExrChannels::Rgb,
                codec: ExrCodec::Zip,
                window: ExrWindow::full(8, 6),
            },
        )
        .unwrap();
        let meta = MetaData::read_from_buffered(Cursor::new(&half_rgb), false).unwrap();
        let hdr = &meta.headers[0];
        let names: Vec<_> = hdr
            .channels
            .list
            .iter()
            .map(|c| c.name.to_string())
            .collect();
        assert_eq!(names, vec!["B", "G", "R"]);
        assert!(hdr.channels.list.iter().all(|c| c.sample_type == SampleType::F16));
        assert_eq!(hdr.compression, Compression::ZIP16);

        let float_bw = encode_exr_single(
            &px,
            ExrOptions {
                depth: ExrDepth::Float,
                channels: ExrChannels::Grey,
                codec: ExrCodec::Piz,
                window: ExrWindow::full(8, 6),
            },
        )
        .unwrap();
        let meta_bw = MetaData::read_from_buffered(Cursor::new(&float_bw), false).unwrap();
        let hdr_bw = &meta_bw.headers[0];
        assert_eq!(hdr_bw.channels.list.len(), 1);
        assert_eq!(hdr_bw.channels.list[0].name.to_string(), "Y");
        assert_eq!(hdr_bw.channels.list[0].sample_type, SampleType::F32);
        assert_eq!(hdr_bw.compression, Compression::PIZ);
    }

    #[test]
    fn all_supported_codecs_roundtrip_header() {
        let px = gradient(16, 16);
        for (name, expected) in [
            ("NONE", Compression::Uncompressed),
            ("RLE", Compression::RLE),
            ("ZIPS", Compression::ZIP1),
            ("ZIP", Compression::ZIP16),
            ("PIZ", Compression::PIZ),
            ("PXR24", Compression::PXR24),
            ("B44", Compression::B44),
            ("B44A", Compression::B44A),
            ("DWAA", Compression::DWAA(None)),
            ("DWAB", Compression::DWAB(None)),
        ] {
            let codec = ExrCodec::parse(name).unwrap();
            let bytes = encode_exr_single(
                &px,
                ExrOptions {
                    depth: ExrDepth::Half,
                    channels: ExrChannels::Rgba,
                    codec,
                    window: ExrWindow::full(16, 16),
                },
            )
            .unwrap();
            let meta = MetaData::read_from_buffered(Cursor::new(&bytes), false).unwrap();
            assert_eq!(
                std::mem::discriminant(&meta.headers[0].compression),
                std::mem::discriminant(&expected),
                "codec {name}"
            );
        }
        assert!(ExrCodec::parse("HTJ2K").is_err());
    }

    #[test]
    fn zip_scanlines_preserve_pixels_across_blocks_and_border_origin() {
        let (w, h) = (17, 67);
        let pixels = gradient(w, h);
        for codec in [ExrCodec::Zip, ExrCodec::Zips] {
            for depth in [ExrDepth::Half, ExrDepth::Float] {
                let bytes = encode_exr_single(&pixels, ExrOptions {
                    depth, channels: ExrChannels::Rgba, codec,
                    window: ExrWindow { display_size: [32, 80], data_origin: [3, 5], data_size: [w, h] },
                }).unwrap();
                let decoded = exr::prelude::read().no_deep_data().largest_resolution_level()
                    .rgba_channels(
                        |size, _| vec![[0.; 4]; size.width() * size.height()],
                        move |out, pos, (r, g, b, a): (f32, f32, f32, f32)| {
                            out[pos.y() * w as usize + pos.x()] = [r, g, b, a];
                        },
                    )
                    .first_valid_layer().all_attributes().from_buffered(Cursor::new(&bytes)).unwrap();
                assert_eq!(decoded.layer_data.attributes.layer_position, Vec2(3, 5));
                let expected: Vec<_> = pixels.iter().map(|p| match depth {
                    ExrDepth::Half => p.map(|v| f16::from_f32(v).to_f32()),
                    ExrDepth::Float => *p,
                }).collect();
                assert_eq!(decoded.layer_data.channel_data.pixels, expected);
            }
        }
    }

    #[test]
    fn zip_multipart_preserves_mixed_channels_and_independent_data_windows() {
        let mut layers = Layers::new();
        let half = AnyChannel::new(Text::from("R"), FlatSamples::F16(vec![f16::from_f32(0.25); 3 * 65]));
        let ids = AnyChannel::new(Text::from("ID"), FlatSamples::U32((0..3 * 65).map(|i| 0xf0000000 + i).collect()));
        let z = AnyChannel::new(Text::from("Z"), FlatSamples::F32((0..5 * 41).map(|i| i as f32 * 0.125).collect()));
        let mut a = LayerAttributes::named("Mixed");
        a.layer_position = Vec2(1, 3);
        layers.push(Layer::new((3, 65), a, Encoding::SMALL_LOSSLESS,
            AnyChannels::sort(SmallVec::from_vec(vec![ids, half]))));
        let mut b = LayerAttributes::named("Depth");
        b.layer_position = Vec2(4, 7);
        layers.push(Layer::new((5, 41), b, Encoding { compression: Compression::ZIP1, ..Encoding::SMALL_LOSSLESS },
            AnyChannels::sort(SmallVec::from_vec(vec![z]))));
        let input = Image::from_layers(ImageAttributes::new(IntegerBounds::from_dimensions((12, 80))), layers);
        let bytes = encode_exr_flat_layers(&input).unwrap();
        let decoded = exr::prelude::read().no_deep_data().largest_resolution_level()
            .all_channels().all_layers().all_attributes().pedantic().from_buffered(Cursor::new(bytes)).unwrap();
        assert_eq!(decoded.layer_data.len(), input.layer_data.len());
        for (read, source) in decoded.layer_data.iter().zip(&input.layer_data) {
            assert_eq!(read.attributes.layer_position, source.attributes.layer_position);
            assert_eq!(read.encoding.compression, source.encoding.compression);
            assert_eq!(read.channel_data, source.channel_data);
        }
    }

    #[test]
    fn uncompressed_scanlines_read_zeroed_offsets_in_file_order() {
        let (w, h) = (13, 5);
        let pixels = gradient(w, h);
        for depth in [ExrDepth::Half, ExrDepth::Float] {
            let mut bytes = encode_exr_single(&pixels, ExrOptions {
                depth, channels: ExrChannels::Rgb, codec: ExrCodec::None,
                window: ExrWindow { display_size: [w, h], data_origin: [0, 0], data_size: [w, h] },
            }).unwrap();
            let mut cursor = Cursor::new(&bytes);
            MetaData::read_from_buffered(&mut cursor, false).unwrap();
            let table_start = cursor.position() as usize;
            bytes[table_start..table_start + h as usize * 8].fill(0);
            let (shape, read) = decode_uncompressed_exr_rgba(&bytes, usize::MAX).unwrap();
            assert_eq!(shape, [w as usize, h as usize]);
            for (decoded, &[r, g, b, _]) in read.iter().zip(&pixels) {
                let expected = match depth {
                    ExrDepth::Half => [r, g, b, 1.].map(|v| f16::from_f32(v).to_f32()),
                    ExrDepth::Float => [r, g, b, 1.],
                };
                assert_eq!(*decoded, expected);
            }
            assert!(decode_uncompressed_exr_rgba(&bytes[..bytes.len() - 1], usize::MAX).is_none());
        }
    }

    #[test]
    fn uncropped_border_sets_distinct_data_window_and_display_window() {
        let px = gradient(8, 6);
        let bytes = encode_exr_single(
            &px,
            ExrOptions {
                depth: ExrDepth::Float,
                channels: ExrChannels::Rgba,
                codec: ExrCodec::Zip,
                window: ExrWindow {
                    display_size: [32, 24],
                    data_origin: [4, 6],
                    data_size: [8, 6],
                },
            },
        )
        .unwrap();
        let meta = MetaData::read_from_buffered(Cursor::new(&bytes), false).unwrap();
        let hdr = &meta.headers[0];
        let disp = hdr.shared_attributes.display_window;
        let data = hdr.data_window();
        assert_eq!(
            [disp.position.x(), disp.position.y(), disp.max().x(), disp.max().y()],
            [0, 0, 31, 23]
        );
        assert_eq!(
            [data.position.x(), data.position.y(), data.max().x(), data.max().y()],
            [4, 6, 11, 11]
        );
    }

    #[test]
    fn multilayer_aov_passes_write_named_layers() {
        let n = 4 * 4;
        let passes = vec![
            ExrPass {
                name: "ViewLayer.Combined",
                channels: vec![
                    ("R", vec![1.0; n]),
                    ("G", vec![0.5; n]),
                    ("B", vec![0.25; n]),
                    ("A", vec![1.0; n]),
                ],
            },
            ExrPass {
                name: "ViewLayer.Depth",
                channels: vec![("Z", vec![5.5; n])],
            },
            ExrPass {
                name: "ViewLayer.Normal",
                channels: vec![
                    ("X", vec![0.0; n]),
                    ("Y", vec![0.0; n]),
                    ("Z", vec![1.0; n]),
                ],
            },
        ];
        let bytes =
            encode_exr_multilayer(&passes, ExrDepth::Half, ExrCodec::Zip, ExrWindow::full(4, 4))
                .unwrap();
        let meta = MetaData::read_from_buffered(Cursor::new(&bytes), false).unwrap();
        assert_eq!(meta.headers.len(), 3);
        let names: Vec<_> = meta
            .headers
            .iter()
            .map(|h| h.own_attributes.layer_name.as_ref().unwrap().to_string())
            .collect();
        assert_eq!(
            names,
            vec!["ViewLayer.Combined", "ViewLayer.Depth", "ViewLayer.Normal"]
        );
    }

    #[test]
    fn scene_linear_exr_writes_color_interop_id_and_rec709_chromaticities() {
        let px = gradient(8, 6);
        let single = encode_exr_single(
            &px,
            ExrOptions {
                depth: ExrDepth::Half,
                channels: ExrChannels::Rgba,
                codec: ExrCodec::Zip,
                window: ExrWindow::full(8, 6),
            },
        )
        .unwrap();
        let meta = MetaData::read_from_buffered(Cursor::new(&single), true).unwrap();
        let hdr = &meta.headers[0];
        assert_eq!(
            hdr.shared_attributes.chromaticities,
            Some(rec709_chromaticities())
        );
        assert_eq!(
            hdr.own_attributes
                .other
                .get(&Text::from(COLOR_INTEROP_ID_ATTR)),
            Some(&AttributeValue::Text(Text::from(LIN_REC709_SCENE)))
        );

        let n = 4 * 4;
        let passes = vec![
            ExrPass {
                name: "ViewLayer.Combined",
                channels: vec![
                    ("R", vec![1.0; n]),
                    ("G", vec![0.5; n]),
                    ("B", vec![0.25; n]),
                    ("A", vec![1.0; n]),
                ],
            },
            ExrPass {
                name: "ViewLayer.DiffDir",
                channels: vec![
                    ("R", vec![0.2; n]),
                    ("G", vec![0.2; n]),
                    ("B", vec![0.2; n]),
                ],
            },
            ExrPass {
                name: "ViewLayer.Depth",
                channels: vec![("Z", vec![5.5; n])],
            },
            ExrPass {
                name: "ViewLayer.Normal",
                channels: vec![
                    ("R", vec![0.0; n]),
                    ("G", vec![0.0; n]),
                    ("B", vec![1.0; n]),
                ],
            },
        ];
        let multi =
            encode_exr_multilayer(&passes, ExrDepth::Float, ExrCodec::Zip, ExrWindow::full(4, 4))
                .unwrap();
        let mmeta = MetaData::read_from_buffered(Cursor::new(&multi), true).unwrap();
        for hdr in &mmeta.headers {
            assert_eq!(
                hdr.shared_attributes.chromaticities,
                Some(rec709_chromaticities())
            );
        }
        let cid_key = Text::from(COLOR_INTEROP_ID_ATTR);
        let expected_cid = Some(&AttributeValue::Text(Text::from(LIN_REC709_SCENE)));
        assert_eq!(mmeta.headers[0].own_attributes.other.get(&cid_key), expected_cid);
        assert_eq!(mmeta.headers[1].own_attributes.other.get(&cid_key), expected_cid);
        // Utility/non-color passes must not be tagged as scene-linear color.
        assert_eq!(mmeta.headers[2].own_attributes.other.get(&cid_key), None);
        assert_eq!(mmeta.headers[3].own_attributes.other.get(&cid_key), None);
    }

    #[test]
    fn packed_scanline_exr_recovers_a_missing_chunk_table_but_not_missing_chunks() {
        let mut channels = SmallVec::new();
        channels.push(make_channel(
            "Y", gradient(8, 24).into_iter().map(|p| p[1]).collect(), ExrDepth::Half,
        ));
        let layer = Layer::new(
            (8usize, 24usize), LayerAttributes::default(),
            Encoding {
                blocks: exr::prelude::Blocks::ScanLines,
                compression: Compression::ZIP16,
                line_order: exr::prelude::LineOrder::Increasing,
            },
            AnyChannels::sort(channels),
        );
        let image = Image { attributes: scene_linear_image_attributes(8, 24), layer_data: layer };
        let mut buffer = Cursor::new(Vec::new());
        image.write().to_buffered(&mut buffer).unwrap();
        let original = buffer.into_inner();
        let mut cursor = Cursor::new(original.as_slice());
        let meta = MetaData::read_from_buffered(&mut cursor, false).unwrap();
        let table = cursor.position() as usize;
        let end = table + meta.headers[0].chunk_count * 8;
        assert!(end > table + 8);
        let mut packed = original.clone();
        packed[table..end].fill(0);
        assert_eq!(recover_scanline_offsets(&packed), Some(original));
        packed.pop();
        assert!(recover_scanline_offsets(&packed).is_none());
    }

    #[test]
    fn verify_exr_accepts_valid_and_rejects_truncated_or_mismatched() {
        let px = gradient(16, 12);
        let bytes = encode_exr_single(
            &px,
            ExrOptions {
                depth: ExrDepth::Half,
                channels: ExrChannels::Rgba,
                codec: ExrCodec::Zip,
                window: ExrWindow::full(16, 12),
            },
        )
        .unwrap();
        let mut seen = 0usize;
        let info = verify_exr(&bytes, Some([16, 12]), |b| seen += b.len()).unwrap();
        assert_eq!(info.display_size, [16, 12]);
        assert_eq!(info.depth, 16);
        assert!(info.alpha);
        assert_eq!(info.channel_count, 4);
        assert!(!info.stats.is_blank);
        assert!(seen > 0);

        // Wrong dimensions rejected.
        assert!(verify_exr(&bytes, Some([16, 11]), |_| {}).is_err());
        // Truncations at every boundary rejected.
        for cut in [0, 1, 4, 8, 32, bytes.len() / 2, bytes.len() - 4, bytes.len() - 1] {
            assert!(
                verify_exr(&bytes[..cut], Some([16, 12]), |_| {}).is_err(),
                "truncation at {cut}/{} must fail",
                bytes.len()
            );
        }
        // Corrupted payload rejected.
        let mut bad = bytes.clone();
        let last = bad.len() - 2;
        bad[last] ^= 0xff;
        assert!(verify_exr(&bad, Some([16, 12]), |_| {}).is_err());
        // Non-EXR rejected.
        assert!(verify_exr(b"\x89PNG\r\n\x1a\n1234", Some([16, 12]), |_| {}).is_err());
    }

    fn encode_single_part_channels(
        w: usize,
        h: usize,
        channels: &[(&str, Vec<f32>)],
    ) -> Vec<u8> {
        let mut list: SmallVec<[AnyChannel<FlatSamples>; 4]> = SmallVec::new();
        for (name, vals) in channels {
            list.push(AnyChannel::new(*name, FlatSamples::F32(vals.clone())));
        }
        let mut attrs = LayerAttributes::default();
        tag_scene_linear_layer(&mut attrs);
        let encoding = Encoding {
            compression: Compression::ZIP16,
            ..Encoding::FAST_LOSSLESS
        };
        let layer = Layer::new((w, h), attrs, encoding, AnyChannels::sort(list));
        let image = Image::from_layer(layer);
        let mut buf = Cursor::new(Vec::new());
        image.write().to_buffered(&mut buf).unwrap();
        buf.into_inner()
    }

    #[test]
    fn read_exr_rgba_handles_flat_beauty_combined_and_explicit_layers() {
        // 1. Flat RGBA EXR preserves HDR linear values and alpha.
        let flat_px = vec![[3.5, -0.25, 0.5, 0.25], [0.0, 1.0, 12.0, 1.0]];
        let flat_bytes = encode_exr_single(
            &flat_px,
            ExrOptions {
                depth: ExrDepth::Float,
                channels: ExrChannels::Rgba,
                codec: ExrCodec::Zip,
                window: ExrWindow::full(2, 1),
            },
        )
        .unwrap();
        assert_eq!(exr_dimensions_from_bytes(&flat_bytes, None).unwrap(), [2, 1]);
        let flat = read_exr_rgba_from_bytes(&flat_bytes, None).unwrap();
        assert_eq!((flat.width, flat.height, flat.has_alpha), (2, 1, true));
        assert_eq!(flat.layer, None);
        assert_eq!(flat.pixels, flat_px);

        // 2. Opaque flat RGB sets alpha = 1.0 and has_alpha = false.
        let rgb_bytes = encode_exr_single(
            &flat_px,
            ExrOptions {
                depth: ExrDepth::Float,
                channels: ExrChannels::Rgb,
                codec: ExrCodec::Zip,
                window: ExrWindow::full(2, 1),
            },
        )
        .unwrap();
        let rgb = read_exr_rgba_from_bytes(&rgb_bytes, None).unwrap();
        assert!(!rgb.has_alpha);
        assert_eq!(rgb.pixels[0], [3.5, -0.25, 0.5, 1.0]);
        assert!(matches!(
            rgb.into_dynamic_image().unwrap(),
            image::DynamicImage::ImageRgb32F(_)
        ));

        // 3. Single-part ZIP16 `beauty.{R,G,B,A}` (matching `write_warm_exr`) + `normal.{R,G,B}` + `depth`.
        let multi_aov = encode_single_part_channels(
            2,
            1,
            &[
                ("beauty.R", vec![6.0, 0.2]),
                ("beauty.G", vec![0.5, 4.0]),
                ("beauty.B", vec![0.1, 0.25]),
                ("beauty.A", vec![0.75, 1.0]),
                ("normal.R", vec![0.0, 1.0]),
                ("normal.G", vec![0.0, 0.0]),
                ("normal.B", vec![1.0, 0.0]),
                ("depth", vec![5.5, 9.25]),
            ],
        );
        assert_eq!(exr_dimensions_from_bytes(&multi_aov, None).unwrap(), [2, 1]);
        let beauty = read_exr_rgba_from_bytes(&multi_aov, None).unwrap();
        assert_eq!(beauty.layer.as_deref(), Some("beauty"));
        assert!(beauty.has_alpha);
        assert_eq!(beauty.pixels, vec![[6.0, 0.5, 0.1, 0.75], [0.2, 4.0, 0.25, 1.0]]);

        let normal = read_exr_rgba_from_bytes(&multi_aov, Some("normal")).unwrap();
        assert_eq!(normal.layer.as_deref(), Some("normal"));
        assert!(!normal.has_alpha);
        assert_eq!(normal.pixels, vec![[0.0, 0.0, 1.0, 1.0], [1.0, 0.0, 0.0, 1.0]]);

        let depth = read_exr_rgba_from_bytes(&multi_aov, Some("depth")).unwrap();
        assert!(!depth.has_alpha);
        assert_eq!(depth.pixels, vec![[5.5, 5.5, 5.5, 1.0], [9.25, 9.25, 9.25, 1.0]]);

        let err = read_exr_rgba_from_bytes(&multi_aov, Some("bogus")).unwrap_err();
        assert!(err.contains("bogus"), "err={err}");
        assert!(err.contains("beauty"), "err={err}");
        assert!(err.contains("normal"), "err={err}");
        assert!(err.contains("depth"), "err={err}");
        assert!(err.contains("beauty.R"), "err={err}");

        // 4. Flat R,G,B wins over beauty.{R,G,B} when both exist and no layer is specified.
        let both = encode_single_part_channels(
            1,
            1,
            &[
                ("R", vec![1.0]),
                ("G", vec![2.0]),
                ("B", vec![3.0]),
                ("beauty.R", vec![9.0]),
                ("beauty.G", vec![8.0]),
                ("beauty.B", vec![7.0]),
            ],
        );
        assert_eq!(read_exr_rgba_from_bytes(&both, None).unwrap().pixels, vec![[1.0, 2.0, 3.0, 1.0]]);
        assert_eq!(
            read_exr_rgba_from_bytes(&both, Some("beauty")).unwrap().pixels,
            vec![[9.0, 8.0, 7.0, 1.0]]
        );

        // 5. Blender single-part `Combined.*` and `ViewLayer.Combined.*` fallbacks.
        for prefix in ["Combined", "ViewLayer.Combined"] {
            let bytes = encode_single_part_channels(
                1,
                1,
                &[
                    (&format!("{prefix}.R"), vec![2.0]),
                    (&format!("{prefix}.G"), vec![0.5]),
                    (&format!("{prefix}.B"), vec![0.25]),
                ],
            );
            let dec = read_exr_rgba_from_bytes(&bytes, None).unwrap();
            assert_eq!(dec.layer.as_deref(), Some(prefix));
            assert_eq!(dec.pixels, vec![[2.0, 0.5, 0.25, 1.0]]);
        }

        // 6. Multi-part EXR prefers `ViewLayer.Combined` even when `ViewLayer.Normal` comes first.
        let passes = vec![
            ExrPass {
                name: "ViewLayer.Normal",
                channels: vec![("R", vec![0.0]), ("G", vec![0.0]), ("B", vec![1.0])],
            },
            ExrPass {
                name: "ViewLayer.Combined",
                channels: vec![
                    ("R", vec![2.5]),
                    ("G", vec![1.5]),
                    ("B", vec![0.5]),
                    ("A", vec![0.8]),
                ],
            },
            ExrPass {
                name: "ViewLayer.Depth",
                channels: vec![("Z", vec![4.0])],
            },
        ];
        let mp = encode_exr_multilayer(&passes, ExrDepth::Float, ExrCodec::Zip, ExrWindow::full(1, 1))
            .unwrap();
        let dec_mp = read_exr_rgba_from_bytes(&mp, None).unwrap();
        assert_eq!(dec_mp.layer.as_deref(), Some("ViewLayer.Combined"));
        assert_eq!(dec_mp.pixels, vec![[2.5, 1.5, 0.5, 0.8]]);
        let dec_n = read_exr_rgba_from_bytes(&mp, Some("ViewLayer.Normal")).unwrap();
        assert_eq!(dec_n.pixels, vec![[0.0, 0.0, 1.0, 1.0]]);

        // 7. Depth-only EXR without --layer fails with available layers/channels listed.
        let depth_only = encode_single_part_channels(1, 1, &[("depth", vec![3.0])]);
        let err = read_exr_rgba_from_bytes(&depth_only, None).unwrap_err();
        assert!(err.contains("depth"), "err={err}");
    }
}
