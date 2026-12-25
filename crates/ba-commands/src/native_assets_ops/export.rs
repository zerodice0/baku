//! "asset.export" and "export.glb": the scene written for another tool.
//!
//! GLB and .gltf come from the evaluated frame through `ba_core::glb`, with
//! the document's material names and PBR images, then have their textures
//! resized and their geometry compressed as asked, and with the objects'
//! motion over a frame range as an animation. OBJ, STL, PLY, ASCII USD and
//! FBX come from the polygon model.
use super::{
    NativeContext, animation, deform, draco, elapsed_ms, failed, fbx,
    files::{Output, Payload, same_file, stage_beside},
    flag, gltf, invalid, ktx2, meshopt,
    names, obj, ply, required_text,
    scene::{self, Selection},
    stl, text, usd,
};
use ba_core::{
    dom::{
        Handle, Kind, NativeEngine,
        media::{ImagePixels, decode_image_pixels},
    },
    glb::{
        CustomAttributeNote, EntityNote, EntityNotes, ExportOptions, MaterialNote, MaterialNotes,
        MeshNote, SamplerNote, TextureNote, TextureTransform,
    },
};
use ba_protocol::{CommandError, ErrorCode};
use ba_scene_graph::Id;
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

const EXTENSIONS: &str = ".glb, .gltf, .usd, .usda, .usdc, .usdz, .abc, .obj, .stl, .ply, .fbx";
const LIMITS: &[&str] = &[
    "triangles",
    "primitives",
    "materials",
    "textures",
    "max_texture_edge",
    "texture_bytes",
    "total_bytes",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Glb,
    Gltf,
    Usd,
    Abc,
    Obj,
    Stl,
    Ply,
    Fbx,
}

impl Format {
    /// The result's lower-case format name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Glb => "glb",
            Self::Gltf => "gltf",
            Self::Usd => "usd",
            Self::Abc => "abc",
            Self::Obj => "obj",
            Self::Stl => "stl",
            Self::Ply => "ply",
            Self::Fbx => "fbx",
        }
    }

    fn spec_name(self) -> &'static str {
        match self {
            Self::Glb => "GLB",
            Self::Gltf => "GLTF",
            Self::Usd => "USD",
            Self::Abc => "ALEMBIC",
            Self::Obj => "OBJ",
            Self::Stl => "STL",
            Self::Ply => "PLY",
            Self::Fbx => "FBX",
        }
    }

    fn what(self) -> &'static str {
        match self {
            Self::Glb => "binary glTF",
            Self::Gltf => "separate files (.gltf + .bin)",
            Self::Usd => "USD",
            Self::Abc => "Alembic",
            Self::Obj => "OBJ",
            Self::Stl => "STL",
            Self::Ply => "PLY",
            Self::Fbx => "FBX",
        }
    }

    fn extensions(self) -> &'static str {
        match self {
            Self::Glb => ".glb",
            Self::Gltf => ".gltf",
            Self::Usd => ".usd, .usda, .usdc or .usdz",
            Self::Abc => ".abc",
            Self::Obj => ".obj",
            Self::Stl => ".stl",
            Self::Ply => ".ply",
            Self::Fbx => ".fbx",
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "glb" => Some(Self::Glb),
            "gltf" => Some(Self::Gltf),
            "usd" | "usda" | "usdc" | "usdz" => Some(Self::Usd),
            "abc" => Some(Self::Abc),
            "obj" => Some(Self::Obj),
            "stl" => Some(Self::Stl),
            "ply" => Some(Self::Ply),
            "fbx" => Some(Self::Fbx),
            _ => None,
        }
    }

    fn from_spec_name(name: &str) -> Option<Self> {
        [
            Self::Glb,
            Self::Gltf,
            Self::Usd,
            Self::Abc,
            Self::Obj,
            Self::Stl,
            Self::Ply,
            Self::Fbx,
        ]
        .into_iter()
        .find(|format| format.spec_name().eq_ignore_ascii_case(name.trim()))
    }
}

/// The format the path's extension sets, and whether glTF images go beside its buffer.
fn resolve_format(params: &Value, path: &Path) -> Result<(Format, bool), CommandError> {
    let from_path = Format::from_path(path);
    let Some(requested) = text(params, "format")? else {
        return from_path.map(|format| (format, false)).ok_or_else(|| {
            invalid(
                format!(
                    "Cannot tell the export format from '{}': the path must end in one of {EXTENSIONS}",
                    path.display()
                ),
                "Use one of those extensions; the format follows from it.",
            )
        });
    };
    let separate_images = requested.trim().eq_ignore_ascii_case("GLTF_SEPARATE");
    let requested = if separate_images {
        Format::Gltf
    } else {
        Format::from_spec_name(requested).ok_or_else(|| {
            invalid(
                format!("Unsupported asset format '{requested}'"),
                "Omit format: the path's extension sets it.",
            )
        })?
    };
    match from_path {
        Some(format) if format == requested => Ok((format, separate_images)),
        Some(format) => Err(invalid(
            format!(
                "path ends in .{}; use format: '{}' for {} or a {} path for {}",
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase(),
                format.spec_name(),
                format.what(),
                requested.extensions(),
                requested.what()
            ),
            "Omit format: the path's extension sets it.",
        )),
        None => Err(invalid(
            format!(
                "path '{}' does not end in {}, which format '{}' writes",
                path.display(),
                requested.extensions(),
                requested.spec_name()
            ),
            format!(
                "Use a {} path, or omit format and let the extension set it.",
                requested.extensions()
            ),
        )),
    }
}

/// A request the native writers cannot honour is refused, never approximated.
fn unsupported(message: impl Into<String>, hint: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::InvalidState, message).with_hint(hint)
}

struct Policy {
    max_texture_edge: Option<u64>,
    budget: Option<Map<String, Value>>,
}

fn policy(params: &Value, gltf: bool) -> Result<Policy, CommandError> {
    let max_texture_edge = match params.get("max_texture_edge") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|v| (1..=16384).contains(v))
                .ok_or_else(|| {
                    invalid(
                        "max_texture_edge must be an integer from 1 to 16384",
                        "Pass the longest texture side in pixels, e.g. 1024.",
                    )
                })?,
        ),
    };
    let budget = match params.get("budget") {
        None | Some(Value::Null) => None,
        Some(Value::Object(limits)) => {
            for (key, value) in limits {
                if !LIMITS.contains(&key.as_str()) {
                    return Err(invalid(
                        format!("Unknown budget limit '{key}'"),
                        format!("Limits: {}.", LIMITS.join(", ")),
                    ));
                }
                if value.as_u64().is_none_or(|v| v < 1) {
                    return Err(invalid(
                        format!("budget.{key} must be a positive integer"),
                        "Pass the most the export may have, e.g. {\"triangles\": 100000}.",
                    ));
                }
            }
            Some(limits.clone())
        }
        Some(_) => {
            return Err(invalid(
                "budget must be an object of limits",
                "e.g. {\"triangles\": 100000, \"texture_bytes\": 67108864}.",
            ));
        }
    };
    if !gltf && (max_texture_edge.is_some() || budget.is_some()) {
        return Err(invalid(
            "max_texture_edge and budget need a glTF export",
            "Export to a .glb or .gltf path, or omit them.",
        ));
    }
    Ok(Policy {
        max_texture_edge,
        budget,
    })
}

fn frame(params: &Value, key: &str) -> Result<Option<i64>, CommandError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_i64().map(Some).ok_or_else(|| {
            invalid(
                format!("'{key}' must be an integer frame"),
                "Example: {\"frame_start\": 1, \"frame_end\": 48}.",
            )
        }),
    }
}

/// Whether bytes are a PNG file.
fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// Whether bytes are a JPEG file.
fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\xff\xd8\xff")
}

#[derive(Clone, Debug)]
struct Rgba8 {
    width: u32,
    height: u32,
    data: Arc<[u8]>,
}

#[derive(Clone)]
enum RawImage {
    Encoded(Arc<[u8]>),
    Bytes(Arc<[u8]>),
    Pixels(Arc<Rgba8>),
}

fn channel_u8(value: f32) -> u8 {
    if !value.is_finite() {
        0
    } else {
        (value.clamp(0., 1.) * 255.).round() as u8
    }
}

fn linear_to_srgb_u8(value: f32) -> u8 {
    if !value.is_finite() {
        return 0;
    }
    let v = value.clamp(0.0, 1.0);
    let srgb = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn image_is_srgb(engine: &NativeEngine, handle: Handle) -> bool {
    let cs = engine
        .get_json(handle, "colorspace_settings.name")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    cs.is_empty() || cs.eq_ignore_ascii_case("sRGB")
}

fn pixels_to_rgba8(pixels: &ImagePixels, srgb: bool) -> Rgba8 {
    let width = pixels.width;
    let height = pixels.height;
    let row = width as usize * 4;
    let mut data = Vec::with_capacity(pixels.rgba.len());
    for y in (0..height as usize).rev() {
        for pixel in pixels.rgba[y * row..(y + 1) * row].as_chunks::<4>().0 {
            if srgb {
                data.push(linear_to_srgb_u8(pixel[0]));
                data.push(linear_to_srgb_u8(pixel[1]));
                data.push(linear_to_srgb_u8(pixel[2]));
                data.push(channel_u8(pixel[3]));
            } else {
                for &value in pixel {
                    data.push(channel_u8(value));
                }
            }
        }
    }
    Rgba8 {
        width,
        height,
        data: data.into(),
    }
}

fn decode_rgba8(bytes: &[u8]) -> Result<Rgba8, String> {
    if let Ok(image) = image::load_from_memory(bytes) {
        let rgba = image.to_rgba8();
        let (width, height) = rgba.dimensions();
        return Ok(Rgba8 {
            width,
            height,
            data: rgba.into_raw().into(),
        });
    }
    let pixels = decode_image_pixels(bytes).map_err(|error| error.message)?;
    Ok(pixels_to_rgba8(&pixels, false))
}

/// Read one authored Image once: packed or external bytes when there are any,
/// otherwise its pixels. The live document is never touched.
fn read_raw_image(
    engine: &NativeEngine,
    files: &dyn super::files::FileHost,
    handle: Handle,
    doc_path: &str,
) -> Result<RawImage, CommandError> {
    let value = engine
        .value(handle)
        .map_err(|error| failed(format!("glTF export image: {}", error.message)))?;
    let name = value.id_name().to_owned();
    let srgb = image_is_srgb(engine, handle);
    let packed = engine.image_packed_bytes(handle).ok().flatten();
    let ephemeral = engine.image_is_ephemeral_packed(handle);
    if let Some(bytes) = packed {
        if !ephemeral {
            if bytes.starts_with(b"v/1\x01") {
                let pixels = engine.image_pixels(handle).map_err(|error| {
                    failed(format!("glTF export image '{name}': {}", error.message))
                })?;
                return Ok(RawImage::Pixels(Arc::new(pixels_to_rgba8(&pixels, srgb))));
            }
            return Ok(classify_image_bytes(bytes));
        }
        if is_png(&bytes) || is_jpeg(&bytes) {
            return Ok(RawImage::Encoded(bytes.into()));
        }
        let pixels = engine
            .image_pixels(handle)
            .map_err(|error| failed(format!("glTF export image '{name}': {}", error.message)))?;
        return Ok(RawImage::Pixels(Arc::new(pixels_to_rgba8(&pixels, srgb))));
    }
    let raw_fp = engine.image_filepath(handle).unwrap_or_default();
    if !raw_fp.is_empty() {
        let lib_path = value.follow("id.lib").map(|lib| {
            let fp = if lib.field("filepath").is_some() && !lib.string("filepath").is_empty() {
                lib.string("filepath")
            } else {
                lib.string("name")
            };
            fp.to_owned()
        });
        let base_blend = if let Some(ref lfp) = lib_path {
            let lexp = crate::expand_path(lfp, doc_path)
                .map_err(|e| failed(format!("glTF export library '{lfp}': {}", e.message)))?;
            let lres = files
                .source(Path::new(&lexp))
                .map_err(|e| failed(format!("glTF export library '{lfp}': {}", e.message)))?;
            lres.to_string_lossy().into_owned()
        } else {
            doc_path.to_owned()
        };
        let expanded = crate::expand_path(&raw_fp, &base_blend)
            .map_err(|e| failed(format!("glTF export texture '{raw_fp}': {}", e.message)))?;
        let resolved = files
            .source(Path::new(&expanded))
            .map_err(|e| failed(format!("glTF export texture '{raw_fp}': {}", e.message)))?;
        let bytes = files
            .read(&resolved)
            .map_err(|e| failed(format!("glTF export texture '{raw_fp}': {}", e.message)))?;
        if bytes.is_empty() {
            return Err(failed(format!(
                "glTF export texture '{raw_fp}': the file is empty"
            )));
        }
        return Ok(classify_image_bytes(bytes));
    }
    let source = value.int("source");
    let gen_x = value.int("gen_x");
    let gen_y = value.int("gen_y");
    if source == 4 && gen_x > 0 && gen_y > 0 {
        let width = u32::try_from(gen_x)
            .ok()
            .filter(|w| *w > 0 && *w <= 32768)
            .ok_or_else(|| failed(format!("glTF export image '{name}': invalid width")))?;
        let height = u32::try_from(gen_y)
            .ok()
            .filter(|h| *h > 0 && *h <= 32768)
            .ok_or_else(|| failed(format!("glTF export image '{name}': invalid height")))?;
        if u64::from(width) * u64::from(height) > 268_435_456 {
            return Err(failed(format!(
                "glTF export image '{name}': generated image is too large"
            )));
        }
        let color = value.floats::<4>("gen_color");
        let pixel = color.map(channel_u8);
        let mut data = Vec::with_capacity(width as usize * height as usize * 4);
        for _ in 0..width as usize * height as usize {
            data.extend_from_slice(&pixel);
        }
        return Ok(RawImage::Pixels(Arc::new(Rgba8 {
            width,
            height,
            data: data.into(),
        })));
    }
    let pixels = engine
        .image_pixels(handle)
        .map_err(|error| failed(format!("glTF export image '{name}': {}", error.message)))?;
    Ok(RawImage::Pixels(Arc::new(pixels_to_rgba8(&pixels, srgb))))
}

pub(super) fn portable_image(
    engine: &NativeEngine,
    files: &dyn super::files::FileHost,
    handle: Handle,
) -> Result<Vec<u8>, CommandError> {
    let raw = read_raw_image(engine, files, handle, &engine.file_path())?;
    match raw {
        RawImage::Encoded(bytes) if is_png(&bytes) || is_jpeg(&bytes) => Ok(bytes.to_vec()),
        RawImage::Encoded(bytes) | RawImage::Bytes(bytes) => {
            let pixels = decode_rgba8(&bytes).map_err(failed)?;
            encode_png_rgba8(pixels.width, pixels.height, &pixels.data, false).map_err(failed)
        }
        RawImage::Pixels(pixels) => {
            encode_png_rgba8(pixels.width, pixels.height, &pixels.data, false).map_err(failed)
        }
    }
}

fn is_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

fn classify_image_bytes(bytes: Vec<u8>) -> RawImage {
    if is_png(&bytes) || is_jpeg(&bytes) || is_webp(&bytes) || ktx2::is_ktx2(&bytes) {
        RawImage::Encoded(bytes.into())
    } else {
        RawImage::Bytes(bytes.into())
    }
}

fn encode_png_rgba8(width: u32, height: u32, data: &[u8], rgb: bool) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(if rgb {
        png::ColorType::Rgb
    } else {
        png::ColorType::Rgba
    });
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Sub);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    if rgb {
        let mut bytes = Vec::with_capacity(data.len() / 4 * 3);
        for pixel in data.as_chunks::<4>().0 {
            bytes.extend_from_slice(&pixel[..3]);
        }
        writer.write_image_data(&bytes).map_err(|e| e.to_string())?;
    } else {
        writer.write_image_data(data).map_err(|e| e.to_string())?;
    }
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

fn encode_jpeg_rgba8(width: u32, height: u32, data: &[u8], quality: u8) -> Result<Vec<u8>, String> {
    let rgb: Vec<u8> = data
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

fn encode_webp_rgba8(width: u32, height: u32, data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut out)
        .encode(data, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

fn encode_rgba8(image: &Rgba8, format: &str) -> Result<Arc<[u8]>, String> {
    match format {
        "JPEG" => {
            return encode_jpeg_rgba8(image.width, image.height, &image.data, 75).map(Into::into);
        }
        "WEBP" => return encode_webp_rgba8(image.width, image.height, &image.data).map(Into::into),
        "KTX2" => return Ok(ktx2::from_rgba8(image.width, image.height, &image.data, true).into()),
        _ => {}
    }
    let opaque = image
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[3] == 255);
    encode_png_rgba8(image.width, image.height, &image.data, opaque).map(Into::into)
}

fn passthrough(raw: &RawImage, format: &str) -> Option<Arc<[u8]>> {
    match raw {
        RawImage::Encoded(bytes) => match format {
            "AUTO" => (is_png(bytes) || is_jpeg(bytes)).then(|| bytes.clone()),
            "JPEG" => is_jpeg(bytes).then(|| bytes.clone()),
            "WEBP" => is_webp(bytes).then(|| bytes.clone()),
            "KTX2" => ktx2::is_ktx2(bytes).then(|| bytes.clone()),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PackKey {
    channels: [Option<(u64, u8)>; 4],
}

fn register_pack(
    key: PackKey,
    packs: &mut Vec<PackKey>,
    indices: &mut HashMap<PackKey, usize>,
) -> usize {
    if let Some(&index) = indices.get(&key) {
        return index;
    }
    let index = packs.len();
    packs.push(key);
    indices.insert(key, index);
    index
}

fn pack_rgba8(key: &PackKey, decoded: &HashMap<u64, Arc<Rgba8>>) -> Result<Arc<[u8]>, String> {
    let mut width = 0u32;
    let mut height = 0u32;
    for channel in key.channels.iter().flatten() {
        let source = decoded
            .get(&channel.0)
            .ok_or_else(|| "packed image source was not decoded".to_string())?;
        width = width.max(source.width);
        height = height.max(source.height);
    }
    let width = width.max(1);
    let height = height.max(1);
    let mut data = vec![255u8; width as usize * height as usize * 4];
    for (out_channel, slot) in key.channels.iter().enumerate() {
        let Some((handle, channel)) = slot else {
            continue;
        };
        let source = &decoded[handle];
        for y in 0..height as usize {
            let sy = if source.height == height {
                y
            } else {
                (y * source.height as usize / height as usize).min(source.height as usize - 1)
            };
            for x in 0..width as usize {
                let sx = if source.width == width {
                    x
                } else {
                    (x * source.width as usize / width as usize).min(source.width as usize - 1)
                };
                let src = (sy * source.width as usize + sx) * 4 + *channel as usize;
                let dst = (y * width as usize + x) * 4 + out_channel;
                data[dst] = source.data[src];
            }
        }
    }
    encode_png_rgba8(width, height, &data, false).map(Into::into)
}

fn node_kind(engine: &NativeEngine, node: Handle) -> String {
    engine
        .value(node)
        .map(|value| value.string("idname").to_owned())
        .unwrap_or_default()
}

fn socket_value(engine: &NativeEngine, socket: Handle) -> Option<Value> {
    engine.get_json(socket, "default_value").ok()
}

fn socket_float(engine: &NativeEngine, socket: Handle) -> Option<f32> {
    let value = socket_value(engine, socket)?;
    value
        .as_f64()
        .or_else(|| {
            value
                .as_array()
                .and_then(|list| list.first())
                .and_then(Value::as_f64)
        })
        .map(|value| value as f32)
}

fn socket_floats<const N: usize>(engine: &NativeEngine, socket: Handle) -> Option<[f32; N]> {
    scene::floats::<N>(socket_value(engine, socket))
}

/// The source node, source output socket and output identifier feeding a socket.
fn linked_socket(
    engine: &NativeEngine,
    tree: Handle,
    socket: Handle,
) -> Option<(Handle, Handle, String)> {
    let links = engine.links(tree).ok()?;
    let nodes = engine.nodes(tree).ok()?;
    for link in links {
        let value = engine.value(link).ok()?;
        let flag = value.int("flag");
        if value.ptr("tosock") != socket.old() || flag & 16 != 0 {
            continue;
        }
        let from_node_old = value.ptr("fromnode");
        let from_sock_old = value.ptr("fromsock");
        let source = nodes
            .iter()
            .copied()
            .find(|node| node.old() == from_node_old)?;
        let output = engine
            .outputs(source)
            .ok()?
            .into_iter()
            .find(|output| output.old() == from_sock_old)?;
        let identifier = engine.value(output).ok()?.string("identifier").to_owned();
        return Some((source, output, identifier));
    }
    None
}

fn socket_by_names(engine: &NativeEngine, node: Handle, names: &[&str]) -> Option<Handle> {
    for name in names {
        if let Ok(socket) = engine.find_socket(node, name) {
            return Some(socket);
        }
    }
    None
}

fn input_socket(engine: &NativeEngine, node: Handle, names: &[&str]) -> Option<Handle> {
    socket_by_names(engine, node, names)
}

fn node_string_property(engine: &NativeEngine, node: Handle, key: &str) -> Option<String> {
    if let Ok(value) = engine.get_json(node, key)
        && let Some(text) = value.as_str()
        && !text.is_empty()
    {
        return Some(text.to_owned());
    }
    let value = engine.value(node).ok()?;
    if value.field(key).is_some() {
        let text = value.string(key);
        if !text.is_empty() {
            return Some(text.to_owned());
        }
    }
    if let Some(storage) = value.follow("storage")
        && storage.field(key).is_some()
    {
        let text = storage.string(key);
        if !text.is_empty() {
            return Some(text.to_owned());
        }
    }
    None
}

fn socket_default_f32(engine: &NativeEngine, socket: Handle) -> Option<f32> {
    socket_float(engine, socket)
}

/// A scalar read through a linked Value/Math(MULTIPLY) node or an unlinked socket default.
fn scalar_input(engine: &NativeEngine, tree: Handle, node: Handle, names: &[&str]) -> Option<f32> {
    let socket = input_socket(engine, node, names)?;
    let Some((source, output, _)) = linked_socket(engine, tree, socket) else {
        return socket_default_f32(engine, socket);
    };
    match node_kind(engine, source).as_str() {
        "ShaderNodeValue" => socket_default_f32(engine, output).or_else(|| {
            input_socket(engine, source, &["Value"]).and_then(|s| socket_default_f32(engine, s))
        }),
        "ShaderNodeMath" => {
            if engine.value(source).ok()?.string("operation") != "MULTIPLY" {
                return None;
            }
            let a = input_socket(engine, source, &["Value"]).and_then(|s| {
                if linked_socket(engine, tree, s).is_none() {
                    socket_default_f32(engine, s)
                } else {
                    None
                }
            });
            let inputs = engine.inputs(source).ok()?;
            let second = inputs.get(1).copied().and_then(|s| {
                if linked_socket(engine, tree, s).is_none() {
                    socket_default_f32(engine, s)
                } else {
                    None
                }
            });
            match (a, second) {
                (Some(a), Some(b)) => Some(a * b),
                (Some(value), None) | (None, Some(value)) => Some(value),
                _ => None,
            }
        }
        _ => socket_default_f32(engine, socket),
    }
}

fn mapping_transform(
    engine: &NativeEngine,
    mapping: Handle,
    warnings: &mut Vec<String>,
    material_name: &str,
) -> Option<TextureTransform> {
    let vector_type = engine.value(mapping).ok()?.int("custom1") as i32;
    let location = input_socket(engine, mapping, &["Location"])
        .and_then(|s| socket_floats::<3>(engine, s))
        .unwrap_or([0.; 3]);
    let rotation = input_socket(engine, mapping, &["Rotation"])
        .and_then(|s| socket_floats::<3>(engine, s))
        .unwrap_or([0.; 3]);
    let scale = input_socket(engine, mapping, &["Scale"])
        .and_then(|s| socket_floats::<3>(engine, s))
        .unwrap_or([1.; 3]);
    if rotation[0] != 0.0 || rotation[1] != 0.0 {
        warnings.push(format!(
            "material '{material_name}': only Z rotation can be exported as a texture transform"
        ));
        return None;
    }
    if vector_type == 3 {
        warnings.push(format!(
            "material '{material_name}': Mapping type NORMAL cannot be exported, texture transform skipped"
        ));
        return None;
    }
    let mut offset = [location[0], location[1]];
    let mut angle = rotation[2];
    let mut factors = [scale[0], scale[1]];
    match vector_type {
        1 => {
            if (angle.abs() > 1e-5 && (factors[0] - factors[1]).abs() > 1e-5)
                || factors[0].abs() < 1e-5
                || factors[1].abs() < 1e-5
            {
                warnings.push(format!(
                    "material '{material_name}': Mapping type TEXTURE cannot be inverted, texture transform skipped"
                ));
                return None;
            }
            let (sin, cos) = (-angle).sin_cos();
            let (x, y) = (-offset[0], -offset[1]);
            offset = [
                (cos * x - sin * y) / factors[0],
                (sin * x + cos * y) / factors[1],
            ];
            angle = -angle;
            factors = [1.0 / factors[0], 1.0 / factors[1]];
        }
        2 => offset = [0.0, 0.0],
        _ => {}
    }
    let (sin, cos) = angle.sin_cos();
    let gltf_offset = [
        offset[0] - factors[1] * sin,
        1.0 - offset[1] - factors[1] * cos,
    ];
    let transform = TextureTransform {
        offset: (gltf_offset[0] != 0.0 || gltf_offset[1] != 0.0).then_some(gltf_offset),
        rotation: (angle != 0.0).then_some(angle),
        scale: (factors[0] != 1.0 || factors[1] != 1.0).then_some(factors),
    };
    (!transform.is_empty()).then_some(transform)
}

#[derive(Clone, Default)]
struct Binding {
    tex_coord: u32,
    transform: Option<TextureTransform>,
    sampler: Option<SamplerNote>,
}

#[derive(Clone)]
struct ImageRef {
    handle: Handle,
    binding: Binding,
}

#[derive(Clone)]
struct ChannelRef {
    handle: Handle,
    channel: usize,
    /// True when a SeparateColor/RGB/XYZ explicitly chose the channel; false when plugged directly.
    explicit: bool,
    binding: Binding,
}

fn texture_sampler(engine: &NativeEngine, texture: Handle) -> Option<SamplerNote> {
    let interp = engine
        .get_json(texture, "interpolation")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let ext = engine
        .get_json(texture, "extension")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let (mag_filter, min_filter) = if interp.eq_ignore_ascii_case("Closest") {
        (Some(9728), Some(9984)) // NEAREST, NEAREST_MIPMAP_NEAREST
    } else {
        (Some(9729), Some(9987)) // LINEAR, LINEAR_MIPMAP_LINEAR
    };
    let wrap = match ext.to_ascii_uppercase().as_str() {
        "EXTEND" | "CLIP" => 33071, // CLAMP_TO_EDGE
        "MIRROR" => 33648,          // MIRRORED_REPEAT
        _ => 10497,                 // REPEAT
    };
    Some(SamplerNote {
        mag_filter,
        min_filter,
        wrap_s: wrap,
        wrap_t: wrap,
    })
}

fn texture_binding(
    engine: &NativeEngine,
    tree: Handle,
    texture: Handle,
    uv_names: &[String],
    active_uv: usize,
    warnings: &mut Vec<String>,
    material_name: &str,
) -> Binding {
    let mut binding = Binding {
        tex_coord: 0,
        transform: None,
        sampler: texture_sampler(engine, texture),
    };
    let mut node = texture;
    for _ in 0..16 {
        let Some(vector) = input_socket(engine, node, &["Vector"]) else {
            break;
        };
        let Some((source, _, output)) = linked_socket(engine, tree, vector) else {
            break;
        };
        match node_kind(engine, source).as_str() {
            "ShaderNodeMapping" => {
                if binding.transform.is_none() {
                    binding.transform = mapping_transform(engine, source, warnings, material_name);
                }
                node = source;
            }
            "ShaderNodeUVMap" => {
                if let Some(name) = node_string_property(engine, source, "uv_map")
                    && let Some(index) = uv_names.iter().position(|candidate| candidate == &name)
                {
                    binding.tex_coord = index as u32;
                }
                break;
            }
            "ShaderNodeTexCoord" => {
                if output == "UV" {
                    binding.tex_coord = active_uv as u32;
                }
                break;
            }
            "ShaderNodeAttribute" => {
                if let Some(name) = node_string_property(engine, source, "attribute_name")
                    && let Some(index) = uv_names.iter().position(|candidate| candidate == &name)
                {
                    binding.tex_coord = index as u32;
                }
                break;
            }
            _ => break,
        }
    }
    binding
}

#[allow(clippy::too_many_arguments)]
fn image_from_source(
    engine: &NativeEngine,
    tree: Handle,
    source: Handle,
    output: &str,
    uv_names: &[String],
    active_uv: usize,
    warnings: &mut Vec<String>,
    material_name: &str,
    depth: usize,
) -> Option<ImageRef> {
    if depth > 24 {
        return None;
    }
    match node_kind(engine, source).as_str() {
        "ShaderNodeTexImage" => {
            let handle = engine.ptr(source, "image").ok().flatten()?;
            let binding = texture_binding(
                engine,
                tree,
                source,
                uv_names,
                active_uv,
                warnings,
                material_name,
            );
            Some(ImageRef { handle, binding })
        }
        "NodeReroute" => {
            let socket = engine.inputs(source).ok()?.into_iter().next()?;
            image_from_socket(
                engine,
                tree,
                socket,
                uv_names,
                active_uv,
                warnings,
                material_name,
                depth + 1,
            )
        }
        "ShaderNodeGroup" => {
            // Traverse inside the node group from its matching GroupOutput back to GroupInput.
            if let Some(inner_tree) = group_tree_handle(engine, source)
                && let Ok(inner_nodes) = engine.nodes(inner_tree)
                && let Some(group_out) = inner_nodes
                    .into_iter()
                    .find(|&n| node_kind(engine, n) == "NodeGroupOutput")
                && let Some(out_sock) = input_socket(engine, group_out, &[output]).or_else(|| {
                    engine
                        .inputs(group_out)
                        .ok()
                        .and_then(|v| v.into_iter().next())
                })
                && let Some(found) = image_from_group_socket(
                    engine,
                    tree,
                    source,
                    inner_tree,
                    out_sock,
                    uv_names,
                    active_uv,
                    warnings,
                    material_name,
                    depth + 1,
                )
            {
                return Some(found);
            }
            None
        }
        "ShaderNodeNormalMap" => {
            let socket = input_socket(engine, source, &["Color"])?;
            image_from_socket(
                engine,
                tree,
                socket,
                uv_names,
                active_uv,
                warnings,
                material_name,
                depth + 1,
            )
        }
        "ShaderNodeBump" => None,
        "ShaderNodeSeparateColor" | "ShaderNodeSeparateRGB" | "ShaderNodeSeparateXYZ" => {
            let socket = input_socket(engine, source, &["Color", "Image"])?;
            image_from_socket(
                engine,
                tree,
                socket,
                uv_names,
                active_uv,
                warnings,
                material_name,
                depth + 1,
            )
        }
        _ => {
            let _ = output;
            for input in engine.inputs(source).ok()? {
                if linked_socket(engine, tree, input).is_some()
                    && let Some(found) = image_from_socket(
                        engine,
                        tree,
                        input,
                        uv_names,
                        active_uv,
                        warnings,
                        material_name,
                        depth + 1,
                    )
                {
                    return Some(found);
                }
            }
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn image_from_socket(
    engine: &NativeEngine,
    tree: Handle,
    socket: Handle,
    uv_names: &[String],
    active_uv: usize,
    warnings: &mut Vec<String>,
    material_name: &str,
    depth: usize,
) -> Option<ImageRef> {
    if depth > 24 {
        return None;
    }
    let (source, _, output) = linked_socket(engine, tree, socket)?;
    image_from_source(
        engine,
        tree,
        source,
        &output,
        uv_names,
        active_uv,
        warnings,
        material_name,
        depth + 1,
    )
}

#[allow(clippy::too_many_arguments)]
fn channel_from_source(
    engine: &NativeEngine,
    tree: Handle,
    source: Handle,
    output: &str,
    uv_names: &[String],
    active_uv: usize,
    warnings: &mut Vec<String>,
    material_name: &str,
    depth: usize,
) -> Option<ChannelRef> {
    if depth > 24 {
        return None;
    }
    match node_kind(engine, source).as_str() {
        "NodeReroute" => {
            let socket = engine.inputs(source).ok()?.into_iter().next()?;
            channel_from_socket(
                engine,
                tree,
                socket,
                uv_names,
                active_uv,
                warnings,
                material_name,
                depth + 1,
            )
        }
        "ShaderNodeTexImage" => {
            let handle = engine.ptr(source, "image").ok().flatten()?;
            let binding = texture_binding(
                engine,
                tree,
                source,
                uv_names,
                active_uv,
                warnings,
                material_name,
            );
            Some(ChannelRef {
                handle,
                channel: 0,
                explicit: false,
                binding,
            })
        }
        "ShaderNodeSeparateColor" | "ShaderNodeSeparateRGB" | "ShaderNodeSeparateXYZ" => {
            let channel = match output {
                "Red" | "X" => 0,
                "Green" | "Y" => 1,
                "Blue" | "Z" => 2,
                "Alpha" | "W" => 3,
                _ => 0,
            };
            let socket = input_socket(engine, source, &["Color", "Image"])?;
            let mut inner = channel_from_socket(
                engine,
                tree,
                socket,
                uv_names,
                active_uv,
                warnings,
                material_name,
                depth + 1,
            )?;
            inner.channel = channel;
            inner.explicit = true;
            Some(inner)
        }
        _ => {
            let _ = output;
            for input in engine.inputs(source).ok()? {
                if linked_socket(engine, tree, input).is_some()
                    && let Some(found) = channel_from_socket(
                        engine,
                        tree,
                        input,
                        uv_names,
                        active_uv,
                        warnings,
                        material_name,
                        depth + 1,
                    )
                {
                    return Some(found);
                }
            }
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn channel_from_socket(
    engine: &NativeEngine,
    tree: Handle,
    socket: Handle,
    uv_names: &[String],
    active_uv: usize,
    warnings: &mut Vec<String>,
    material_name: &str,
    depth: usize,
) -> Option<ChannelRef> {
    if depth > 24 {
        return None;
    }
    let (source, _, output) = linked_socket(engine, tree, socket)?;
    channel_from_source(
        engine,
        tree,
        source,
        &output,
        uv_names,
        active_uv,
        warnings,
        material_name,
        depth + 1,
    )
}

fn group_tree_handle(engine: &NativeEngine, group: Handle) -> Option<Handle> {
    let old = engine.value(group).ok()?.ptr("id");
    if old == 0 {
        return None;
    }
    engine
        .items(Kind::ShaderNodeTree)
        .into_iter()
        .find(|handle| handle.old() == old)
}

fn group_tree_name(engine: &NativeEngine, group: Handle) -> Option<String> {
    let tree = group_tree_handle(engine, group)?;
    Some(engine.value(tree).ok()?.id_name().to_owned())
}

#[allow(clippy::too_many_arguments)]
fn image_from_group_socket(
    engine: &NativeEngine,
    outer_tree: Handle,
    group_node: Handle,
    inner_tree: Handle,
    inner_socket: Handle,
    uv_names: &[String],
    active_uv: usize,
    warnings: &mut Vec<String>,
    material_name: &str,
    depth: usize,
) -> Option<ImageRef> {
    if depth > 24 {
        return None;
    }
    let (src, _, out_name) = linked_socket(engine, inner_tree, inner_socket)?;
    if node_kind(engine, src) == "NodeGroupInput" {
        let outer_sock = input_socket(engine, group_node, &[&out_name])?;
        return image_from_socket(
            engine,
            outer_tree,
            outer_sock,
            uv_names,
            active_uv,
            warnings,
            material_name,
            depth + 1,
        );
    }
    image_from_source(
        engine,
        inner_tree,
        src,
        &out_name,
        uv_names,
        active_uv,
        warnings,
        material_name,
        depth + 1,
    )
}

/// Extract an optional scalar multiplier when a socket feeds through a MULTIPLY Math node
/// combining one linked texture and one unlinked constant scalar.
fn multiply_scalar_factor(engine: &NativeEngine, tree: Handle, socket: Handle) -> Option<f32> {
    let (source, _, _) = linked_socket(engine, tree, socket)?;
    if node_kind(engine, source) != "ShaderNodeMath" {
        return None;
    }
    let op = engine
        .get_json(source, "operation")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    if !op.eq_ignore_ascii_case("MULTIPLY") {
        return None;
    }
    let inputs = engine.inputs(source).ok()?;
    let mut linked = 0usize;
    let mut constant = None;
    for inp in inputs.into_iter().take(2) {
        if linked_socket(engine, tree, inp).is_some() {
            linked += 1;
        } else {
            constant = socket_default_f32(engine, inp);
        }
    }
    (linked == 1).then_some(constant).flatten()
}

/// Extract an optional color multiplier when a Base Color socket feeds through a MULTIPLY Mix node
/// combining one linked texture and one unlinked constant color.
fn multiply_color_factor(engine: &NativeEngine, tree: Handle, socket: Handle) -> Option<[f32; 3]> {
    let (source, _, _) = linked_socket(engine, tree, socket)?;
    if !matches!(
        node_kind(engine, source).as_str(),
        "ShaderNodeMix" | "ShaderNodeMixRGB"
    ) {
        return None;
    }
    let blend = engine
        .value(source)
        .ok()
        .map(|v| v.string("blend_type").to_owned())
        .or_else(|| {
            engine
                .get_json(source, "blend_type")
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
        })
        .unwrap_or_default();
    if !blend.eq_ignore_ascii_case("MULTIPLY") {
        return None;
    }
    let inputs = engine.inputs(source).ok()?;
    let mut linked_count = 0usize;
    let mut const_color = None;
    for inp in inputs {
        let sname = engine
            .value(inp)
            .ok()
            .map(|v| v.string("name").to_owned())
            .unwrap_or_default();
        if sname == "Factor" || sname == "Fac" {
            continue;
        }
        if linked_socket(engine, tree, inp).is_some() {
            linked_count += 1;
        } else if let Some(c) = socket_floats::<4>(engine, inp) {
            const_color = Some([c[0], c[1], c[2]]);
        } else if let Some(c) = socket_floats::<3>(engine, inp) {
            const_color = Some(c);
        }
    }
    (linked_count == 1).then_some(const_color).flatten()
}

fn occlusion_from_groups(
    engine: &NativeEngine,
    tree: Handle,
    uv_names: &[String],
    active_uv: usize,
    warnings: &mut Vec<String>,
    material_name: &str,
) -> Option<ChannelRef> {
    for node in engine.nodes(tree).ok()? {
        if node_kind(engine, node) != "ShaderNodeGroup" {
            continue;
        }
        let is_gltf = group_tree_name(engine, node).is_some_and(|name| {
            name == "glTF Settings" || name.starts_with("glTF Material Output")
        });
        let socket = input_socket(engine, node, &["Occlusion"]);
        if !is_gltf && socket.is_none() {
            continue;
        }
        if let Some(socket) = socket
            && linked_socket(engine, tree, socket).is_some()
            && let Some(found) = channel_from_socket(
                engine,
                tree,
                socket,
                uv_names,
                active_uv,
                warnings,
                material_name,
                0,
            )
        {
            return Some(found);
        }
    }
    None
}

fn base_color_from_socket(
    engine: &NativeEngine,
    tree: Handle,
    socket: Handle,
    uv_names: &[String],
    active_uv: usize,
    warnings: &mut Vec<String>,
    material_name: &str,
) -> (Option<ImageRef>, Option<ChannelRef>) {
    let Some((source, _, output)) = linked_socket(engine, tree, socket) else {
        return (None, None);
    };
    if matches!(
        node_kind(engine, source).as_str(),
        "ShaderNodeMix" | "ShaderNodeMixRGB"
    ) && engine
        .value(source)
        .ok()
        .is_some_and(|value| value.string("blend_type") == "MULTIPLY")
    {
        let Some(inputs) = engine.inputs(source).ok() else {
            return (None, None);
        };
        let mut images = Vec::new();
        for input in inputs {
            if linked_socket(engine, tree, input).is_some()
                && let Some(image) = image_from_socket(
                    engine,
                    tree,
                    input,
                    uv_names,
                    active_uv,
                    warnings,
                    material_name,
                    0,
                )
            {
                images.push((input, image));
            }
        }
        if let Some((_, base)) = images.first().cloned() {
            let occlusion = images.iter().skip(1).find_map(|(input, _)| {
                channel_from_socket(
                    engine,
                    tree,
                    *input,
                    uv_names,
                    active_uv,
                    warnings,
                    material_name,
                    0,
                )
            });
            return (Some(base), occlusion);
        }
        let _ = output;
    }
    (
        image_from_source(
            engine,
            tree,
            source,
            &output,
            uv_names,
            active_uv,
            warnings,
            material_name,
            0,
        ),
        None,
    )
}

#[derive(Clone)]
struct PlannedMaterial {
    id: ba_scene_graph::Id,
    name: String,
    base_color: Option<(ImageRef, Binding)>,
    base_color_factor: [f32; 4],
    alpha_mode: Option<String>,
    alpha_cutoff: Option<f32>,
    rough: Option<ChannelRef>,
    metal: Option<ChannelRef>,
    roughness_factor: f32,
    metallic_factor: f32,
    normal: Option<(ImageRef, f32)>,
    occlusion: Option<ChannelRef>,
    emissive: Option<ImageRef>,
    emissive_factor: Option<[f32; 3]>,
    emissive_strength: Option<f32>,
    clearcoat_factor: Option<f32>,
    clearcoat_roughness_factor: Option<f32>,
    clearcoat_texture: Option<ImageRef>,
    clearcoat_roughness_texture: Option<ImageRef>,
    clearcoat_normal_texture: Option<(ImageRef, f32)>,
    transmission_factor: Option<f32>,
    transmission_texture: Option<ImageRef>,
    sheen_color_factor: Option<[f32; 3]>,
    sheen_roughness_factor: Option<f32>,
    sheen_color_texture: Option<ImageRef>,
    sheen_roughness_texture: Option<ImageRef>,
    unlit: bool,
    ior: Option<f32>,
    specular_factor: Option<f32>,
    specular_color_factor: Option<[f32; 3]>,
    specular_texture: Option<ImageRef>,
    specular_color_texture: Option<ImageRef>,
    volume_thickness_factor: Option<f32>,
    volume_thickness_texture: Option<ImageRef>,
    volume_attenuation_distance: Option<f32>,
    volume_attenuation_color: Option<[f32; 3]>,
    anisotropy_strength: Option<f32>,
    anisotropy_rotation: Option<f32>,
    anisotropy_texture: Option<ImageRef>,
    iridescence_factor: Option<f32>,
    iridescence_ior: Option<f32>,
    iridescence_thickness_min: Option<f32>,
    iridescence_thickness_max: Option<f32>,
    iridescence_texture: Option<ImageRef>,
    iridescence_thickness_texture: Option<ImageRef>,
    dispersion: Option<f32>,
    double_sided: bool,
    extras: Option<Value>,
}

struct PreparedRoles {
    base: Option<(ImageRef, Binding)>,
    metallic_roughness: Option<(OutRef, Binding)>,
    normal: Option<(OutRef, Binding, f32)>,
    occlusion: Option<(OutRef, Binding)>,
    emissive: Option<(OutRef, Binding)>,
    clearcoat: Option<(OutRef, Binding)>,
    clearcoat_roughness: Option<(OutRef, Binding)>,
    clearcoat_normal: Option<(OutRef, Binding, f32)>,
    transmission: Option<(OutRef, Binding)>,
    sheen_color: Option<(OutRef, Binding)>,
    sheen_roughness: Option<(OutRef, Binding)>,
    specular: Option<(OutRef, Binding)>,
    specular_color: Option<(OutRef, Binding)>,
    volume_thickness: Option<(OutRef, Binding)>,
    anisotropy: Option<(OutRef, Binding)>,
    iridescence: Option<(OutRef, Binding)>,
    iridescence_thickness: Option<(OutRef, Binding)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutRef {
    Source(u64),
    Pack(usize),
}

fn collect_extras(engine: &NativeEngine, handle: Handle) -> Option<Value> {
    let keys = engine.idprop_keys(handle).ok()?;
    let mut map = Map::new();
    for key in keys {
        if matches!(
            key.as_str(),
            "cycles" | "cycles_visibility" | "cycles_curves" | "glTF2ExportSettings"
        ) || key.starts_with("gltf")
        {
            continue;
        }
        if let Ok(value) = engine.idprop_get(handle, &key)
            && !value.is_null()
        {
            map.insert(key, value);
        }
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

fn analyze_material(
    engine: &NativeEngine,
    id: Id,
    handle: Handle,
    value: ba_blend::Value<'_>,
    uv_names: &[String],
    active_uv: usize,
    export_extras: bool,
    warnings: &mut Vec<String>,
) -> Option<PlannedMaterial> {
    let name = value.id_name().to_owned();
    let double_sided = engine
        .idprop_get(handle, "gltf_double_sided")
        .ok()
        .and_then(|v| v.as_bool())
        .or_else(|| {
            engine
                .get_json(handle, "use_backface_culling")
                .ok()
                .and_then(|v| v.as_bool())
                .map(|cull| !cull)
        })
        .unwrap_or_else(|| (value.int("blend_flag") & (1 << 2)) == 0);
    let extras = if export_extras {
        collect_extras(engine, handle)
    } else {
        None
    };
    let empty_plan = |extras: Option<Value>| PlannedMaterial {
        id,
        name: name.clone(),
        base_color: None,
        base_color_factor: [0.8, 0.8, 0.8, 1.0],
        alpha_mode: None,
        alpha_cutoff: None,
        rough: None,
        metal: None,
        roughness_factor: 0.5,
        metallic_factor: 0.0,
        normal: None,
        occlusion: None,
        emissive: None,
        emissive_factor: None,
        emissive_strength: None,
        clearcoat_factor: None,
        clearcoat_roughness_factor: None,
        clearcoat_texture: None,
        clearcoat_roughness_texture: None,
        clearcoat_normal_texture: None,
        transmission_factor: None,
        transmission_texture: None,
        sheen_color_factor: None,
        sheen_roughness_factor: None,
        sheen_color_texture: None,
        sheen_roughness_texture: None,
        unlit: false,
        ior: None,
        specular_factor: None,
        specular_color_factor: None,
        specular_texture: None,
        specular_color_texture: None,
        volume_thickness_factor: None,
        volume_thickness_texture: None,
        volume_attenuation_distance: None,
        volume_attenuation_color: None,
        anisotropy_strength: None,
        anisotropy_rotation: None,
        anisotropy_texture: None,
        iridescence_factor: None,
        iridescence_ior: None,
        iridescence_thickness_min: None,
        iridescence_thickness_max: None,
        iridescence_texture: None,
        iridescence_thickness_texture: None,
        dispersion: None,
        double_sided,
        extras,
    };
    let Some(tree) = engine.node_tree(handle).ok().flatten() else {
        return Some(empty_plan(extras));
    };
    let nodes = engine.nodes(tree).ok()?;
    let principled = nodes
        .iter()
        .copied()
        .find(|node| node_kind(engine, *node) == "ShaderNodeBsdfPrincipled");
    let emission_node = nodes
        .iter()
        .copied()
        .find(|node| node_kind(engine, *node) == "ShaderNodeEmission");
    let background = nodes
        .iter()
        .copied()
        .find(|node| node_kind(engine, *node) == "ShaderNodeBackground");
    let unlit_mix = nodes.iter().copied().find(|&n| {
        node_kind(engine, n) == "ShaderNodeMixShader"
            && input_socket(engine, n, &["Fac"])
                .and_then(|s| linked_socket(engine, tree, s))
                .is_some_and(|(src, _, out)| {
                    node_kind(engine, src) == "ShaderNodeLightPath" && out == "Is Camera Ray"
                })
    });
    let is_unlit = principled.is_none() && (background.is_some() || unlit_mix.is_some());
    let surface = principled.or(background).or(emission_node);
    let Some(surface) = surface else {
        return Some(empty_plan(extras));
    };
    let is_principled = principled == Some(surface);
    let _ = &value;
    let base_socket = if is_principled {
        input_socket(engine, surface, &["Base Color", "BaseColor"])
    } else {
        None
    };
    let base_default = base_socket
        .and_then(|socket| socket_floats::<4>(engine, socket))
        .unwrap_or([0.8, 0.8, 0.8, 1.0]);
    let (base_image, mix_occlusion) = if let Some(socket) = base_socket {
        base_color_from_socket(engine, tree, socket, uv_names, active_uv, warnings, &name)
    } else {
        (None, None)
    };
    let alpha_socket = if is_principled {
        input_socket(engine, surface, &["Alpha"])
    } else {
        None
    };
    let alpha_value = alpha_socket
        .and_then(|socket| socket_default_f32(engine, socket))
        .unwrap_or(1.0)
        .clamp(0., 1.);
    let alpha_linked =
        alpha_socket.is_some_and(|socket| linked_socket(engine, tree, socket).is_some());
    let base_mult = base_socket.and_then(|s| multiply_color_factor(engine, tree, s));
    let base_color_factor = if is_unlit {
        let col_sock = input_socket(engine, surface, &["Color"]);
        let col = col_sock
            .and_then(|s| socket_floats::<4>(engine, s))
            .unwrap_or([1.0, 1.0, 1.0, 1.0]);
        [
            col[0].clamp(0., 1.),
            col[1].clamp(0., 1.),
            col[2].clamp(0., 1.),
            alpha_value,
        ]
    } else if !is_principled {
        [0., 0., 0., 1.]
    } else if base_image.is_some() {
        let m = base_mult.unwrap_or([1.0, 1.0, 1.0]);
        [
            m[0].clamp(0., 1.),
            m[1].clamp(0., 1.),
            m[2].clamp(0., 1.),
            alpha_value,
        ]
    } else {
        [
            base_default[0].clamp(0., 1.),
            base_default[1].clamp(0., 1.),
            base_default[2].clamp(0., 1.),
            alpha_value,
        ]
    };
    let rough_socket = is_principled
        .then(|| input_socket(engine, surface, &["Roughness"]))
        .flatten();
    let metal_socket = is_principled
        .then(|| input_socket(engine, surface, &["Metallic"]))
        .flatten();
    // When a ShaderNodeTexImage is connected directly without SeparateColor, preserve
    // ORM layout: G=1 for Roughness and B=2 for Metallic (for grayscale R==G==B, identical).
    let rough = rough_socket.and_then(|socket| {
        channel_from_socket(
            engine, tree, socket, uv_names, active_uv, warnings, &name, 0,
        )
        .map(|mut ch| {
            if !ch.explicit {
                ch.channel = 1;
            }
            ch
        })
    });
    let metal = metal_socket.and_then(|socket| {
        channel_from_socket(
            engine, tree, socket, uv_names, active_uv, warnings, &name, 0,
        )
        .map(|mut ch| {
            if !ch.explicit {
                ch.channel = 2;
            }
            ch
        })
    });
    let roughness_factor = if rough.is_some() {
        rough_socket
            .and_then(|s| multiply_scalar_factor(engine, tree, s))
            .unwrap_or(1.0)
            .clamp(0., 1.)
    } else {
        rough_socket
            .and_then(|socket| socket_default_f32(engine, socket))
            .unwrap_or(0.5)
    };
    let metallic_factor = if metal.is_some() {
        metal_socket
            .and_then(|s| multiply_scalar_factor(engine, tree, s))
            .unwrap_or(1.0)
            .clamp(0., 1.)
    } else {
        metal_socket
            .and_then(|socket| socket_default_f32(engine, socket))
            .unwrap_or(0.0)
    };
    let mut occlusion =
        occlusion_from_groups(engine, tree, uv_names, active_uv, warnings, &name).or(mix_occlusion);
    // An ORM image packed as R=AO, G=roughness, B=metallic already carries
    // occlusion in its red channel; expose that channel when no other
    // occlusion link names one.
    if occlusion.is_none()
        && let (Some(rough), Some(metal)) = (&rough, &metal)
        && rough.handle.old() == metal.handle.old()
        && rough.channel == 1
        && metal.channel == 2
    {
        occlusion = Some(ChannelRef {
            handle: rough.handle,
            channel: 0,
            explicit: false,
            binding: rough.binding.clone(),
        });
    }
    if occlusion.is_none()
        && let Some(socket) = base_socket
    {
        let (_, mix_occ) =
            base_color_from_socket(engine, tree, socket, uv_names, active_uv, warnings, &name);
        occlusion = mix_occ;
    }
    if is_principled
        && occlusion.is_none()
        && let Ok(group_nodes) = engine.nodes(tree)
    {
        for node in group_nodes {
            if node_kind(engine, node) != "ShaderNodeGroup" {
                continue;
            }
            if group_tree_name(engine, node).is_some_and(|group_name| {
                group_name == "glTF Settings" || group_name.starts_with("glTF Material Output")
            }) && let Some(socket) = input_socket(engine, node, &["Occlusion"])
                && linked_socket(engine, tree, socket).is_some()
            {
                occlusion = channel_from_socket(
                    engine, tree, socket, uv_names, active_uv, warnings, &name, 0,
                );
                if occlusion.is_some() {
                    break;
                }
            }
        }
    }
    let normal = if is_principled {
        input_socket(engine, surface, &["Normal"]).and_then(|mut socket| {
            for _ in 0..8 {
                let (source, _, _) = linked_socket(engine, tree, socket)?;
                let kind = node_kind(engine, source);
                if kind == "NodeReroute" {
                    socket = engine.inputs(source).ok()?.into_iter().next()?;
                    continue;
                }
                if kind == "ShaderNodeBump" {
                    if let Some(chained) = input_socket(engine, source, &["Normal"])
                        && linked_socket(engine, tree, chained).is_some()
                    {
                        socket = chained;
                        continue;
                    }
                    warnings.push(format!(
                        "material '{name}': ShaderNodeBump height map skipped (glTF normalTexture requires a tangent-space normal map)"
                    ));
                    return None;
                }
                if kind == "ShaderNodeNormalMap" {
                    let tangent = engine
                        .value(source)
                        .ok()
                        .and_then(|value| value.follow("storage"))
                        .is_none_or(|storage| storage.int("space") == 0);
                    if !tangent {
                        return None;
                    }
                    let strength = scalar_input(engine, tree, source, &["Strength"]).unwrap_or(1.0);
                    let color = input_socket(engine, source, &["Color"])?;
                    let mut image = image_from_socket(
                        engine,
                        tree,
                        color,
                        uv_names,
                        active_uv,
                        warnings,
                        &name,
                        0,
                    )?;
                    if let Some(uv_name) = node_string_property(engine, source, "uv_map")
                        && let Some(index) =
                            uv_names.iter().position(|candidate| candidate == &uv_name)
                    {
                        image.binding.tex_coord = index as u32;
                    }
                    return Some((image, strength));
                }
                return None;
            }
            None
        })
    } else {
        None
    };
    let (emission_color_socket, emission_strength_socket, default_strength) = if is_principled {
        (
            input_socket(engine, surface, &["Emission Color", "Emission"]),
            input_socket(engine, surface, &["Emission Strength"]),
            0.0,
        )
    } else {
        (
            input_socket(engine, surface, &["Color"]),
            input_socket(engine, surface, &["Strength"]),
            1.0,
        )
    };
    let emission_raw_strength = emission_strength_socket
        .and_then(|socket| {
            scalar_input(
                engine,
                tree,
                surface,
                &[engine.value(socket).ok()?.string("name").to_owned()]
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            )
        })
        .or_else(|| {
            emission_strength_socket.and_then(|socket| {
                let name = engine.value(socket).ok()?.string("name").to_owned();
                if linked_socket(engine, tree, socket).is_none() {
                    socket_default_f32(engine, socket)
                } else if name == "Emission Strength" || name == "Strength" {
                    scalar_input(engine, tree, surface, &[name.as_str()])
                } else {
                    None
                }
            })
        })
        .unwrap_or(default_strength);
    let emission_raw_strength = if emission_raw_strength.is_finite() {
        emission_raw_strength.max(0.0)
    } else {
        0.0
    };
    let emissive_image = if emission_raw_strength > 0.0 {
        emission_color_socket.and_then(|socket| {
            image_from_socket(
                engine, tree, socket, uv_names, active_uv, warnings, &name, 0,
            )
        })
    } else {
        None
    };
    let emission_color_default = emission_color_socket
        .and_then(|socket| {
            socket_floats::<3>(engine, socket)
                .or_else(|| socket_floats::<4>(engine, socket).map(|c| [c[0], c[1], c[2]]))
        })
        .unwrap_or([0.; 3]);
    let mut emission_color = emission_color_default.map(|v| v.max(0.0));
    if emissive_image.is_some() && emission_color.iter().all(|&value| value <= 0.0) {
        emission_color = [1.; 3];
    }
    let mut emission_radiance = emission_color.map(|value| value * emission_raw_strength);
    let peak = emission_radiance.iter().copied().fold(0.0_f32, f32::max);
    let mut emissive_strength = None;
    if peak > 1.0 {
        emissive_strength = Some(peak);
        emission_radiance = emission_radiance.map(|value| value / peak);
    }
    let emissive_factor = (emissive_image.is_some()
        || emission_radiance.iter().any(|&value| value > 0.0))
    .then_some(emission_radiance);
    let emissive_image = if emission_raw_strength > 0.0 {
        emissive_image
    } else {
        None
    };
    let clearcoat_factor = if is_principled {
        scalar_input(engine, tree, surface, &["Coat Weight", "Clearcoat"])
            .filter(|v| v.is_finite() && *v > 0.0)
    } else {
        None
    };
    let clearcoat_roughness_factor = if is_principled {
        scalar_input(
            engine,
            tree,
            surface,
            &["Coat Roughness", "Clearcoat Roughness"],
        )
        .filter(|v| v.is_finite())
    } else {
        None
    };
    let clearcoat_texture = if is_principled {
        input_socket(engine, surface, &["Coat Weight", "Clearcoat"]).and_then(|socket| {
            image_from_socket(
                engine, tree, socket, uv_names, active_uv, warnings, &name, 0,
            )
        })
    } else {
        None
    };
    let clearcoat_roughness_texture = if is_principled {
        input_socket(engine, surface, &["Coat Roughness", "Clearcoat Roughness"]).and_then(
            |socket| {
                image_from_socket(
                    engine, tree, socket, uv_names, active_uv, warnings, &name, 0,
                )
            },
        )
    } else {
        None
    };
    let clearcoat_normal_texture = if is_principled {
        input_socket(engine, surface, &["Coat Normal", "Clearcoat Normal"]).and_then(|socket| {
            let (source, _, _) = linked_socket(engine, tree, socket)?;
            let kind = node_kind(engine, source);
            if kind == "ShaderNodeNormalMap" {
                let strength = scalar_input(engine, tree, source, &["Strength"]).unwrap_or(1.0);
                let color = input_socket(engine, source, &["Color"])?;
                let image = image_from_socket(
                    engine, tree, color, uv_names, active_uv, warnings, &name, 0,
                )?;
                Some((image, strength))
            } else {
                image_from_socket(
                    engine, tree, socket, uv_names, active_uv, warnings, &name, 0,
                )
                .map(|image| (image, 1.0))
            }
        })
    } else {
        None
    };
    let transmission_factor = if is_principled {
        scalar_input(
            engine,
            tree,
            surface,
            &["Transmission Weight", "Transmission"],
        )
        .filter(|v| v.is_finite() && *v > 0.0)
    } else {
        None
    };
    let transmission_texture = if is_principled {
        input_socket(engine, surface, &["Transmission Weight", "Transmission"]).and_then(|socket| {
            image_from_socket(
                engine, tree, socket, uv_names, active_uv, warnings, &name, 0,
            )
        })
    } else {
        None
    };
    let sheen_weight = if is_principled {
        scalar_input(engine, tree, surface, &["Sheen Weight", "Sheen"])
            .filter(|v| v.is_finite() && *v > 0.0)
    } else {
        None
    };
    let sheen_roughness_factor = if is_principled {
        scalar_input(engine, tree, surface, &["Sheen Roughness"]).filter(|v| v.is_finite())
    } else {
        None
    };
    let sheen_color_texture = if is_principled {
        input_socket(engine, surface, &["Sheen Tint"]).and_then(|socket| {
            image_from_socket(
                engine, tree, socket, uv_names, active_uv, warnings, &name, 0,
            )
        })
    } else {
        None
    };
    let sheen_roughness_texture = if is_principled {
        input_socket(engine, surface, &["Sheen Roughness"]).and_then(|socket| {
            image_from_socket(
                engine, tree, socket, uv_names, active_uv, warnings, &name, 0,
            )
        })
    } else {
        None
    };
    let sheen_color_factor = if let Some(weight) = sheen_weight {
        let tint = input_socket(engine, surface, &["Sheen Tint"])
            .and_then(|socket| {
                socket_floats::<3>(engine, socket)
                    .or_else(|| socket_floats::<4>(engine, socket).map(|c| [c[0], c[1], c[2]]))
            })
            .unwrap_or([1.0, 1.0, 1.0]);
        Some([
            (tint[0].max(0.0) * weight).clamp(0.0, 1.0),
            (tint[1].max(0.0) * weight).clamp(0.0, 1.0),
            (tint[2].max(0.0) * weight).clamp(0.0, 1.0),
        ])
    } else {
        None
    };
    // Detect alphaMode: MASK from ShaderNodeMath GREATER_THAN/LESS_THAN on Alpha or blend_method == CLIP
    let mut alpha_cutoff: Option<f32> = None;
    let blend_method = engine
        .idprop_get(handle, "gltf_alpha_mode")
        .ok()
        .and_then(|v| {
            v.as_str().map(|s| match s {
                "MASK" => "CLIP".to_owned(),
                other => other.to_owned(),
            })
        })
        .or_else(|| {
            engine
                .get_json(handle, "blend_method")
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| match value.int("blend_method") {
            3 => "CLIP".into(),
            4 => "HASHED".into(),
            5 => "BLEND".into(),
            _ => String::new(),
        });
    let alpha_threshold = engine
        .idprop_get(handle, "gltf_alpha_cutoff")
        .ok()
        .and_then(|v| v.as_f64())
        .or_else(|| {
            engine
                .get_json(handle, "alpha_threshold")
                .ok()
                .and_then(|v| v.as_f64())
        })
        .map(|v| v as f32)
        .or_else(|| {
            let t = value.float("alpha_threshold");
            (t > 0.0 && t.is_finite()).then_some(t)
        });
    let math_mask_cutoff = alpha_socket.and_then(|sock| {
        let (src, _, _) = linked_socket(engine, tree, sock)?;
        if node_kind(engine, src) != "ShaderNodeMath" {
            return None;
        }
        let op = engine
            .get_json(src, "operation")
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        if op.eq_ignore_ascii_case("GREATER_THAN") || op.eq_ignore_ascii_case("LESS_THAN") {
            let inputs = engine.inputs(src).ok()?;
            inputs.get(1).and_then(|&s| socket_default_f32(engine, s))
        } else {
            None
        }
    });
    let alpha_mode = if let Some(cut) = math_mask_cutoff {
        alpha_cutoff = Some(cut.clamp(0.0, 1.0));
        Some("MASK".into())
    } else if blend_method.eq_ignore_ascii_case("CLIP") {
        alpha_cutoff = Some(alpha_threshold.unwrap_or(0.5).clamp(0.0, 1.0));
        Some("MASK".into())
    } else if blend_method.eq_ignore_ascii_case("OPAQUE") {
        None
    } else if alpha_linked || alpha_value < 1.0 {
        Some("BLEND".into())
    } else {
        None
    };

    // Remaining KHR_materials_* extensions
    let ior = if is_principled {
        scalar_input(engine, tree, surface, &["IOR"])
            .filter(|v| v.is_finite() && (*v - 1.5).abs() > 1e-4)
    } else {
        None
    };
    let specular_factor = if is_principled {
        scalar_input(engine, tree, surface, &["Specular IOR Level", "Specular"])
            .map(|v| (v * 2.0).clamp(0.0, 1.0))
            .filter(|v| v.is_finite() && (*v - 1.0).abs() > 1e-4)
    } else {
        None
    };
    let specular_color_factor = if is_principled {
        input_socket(engine, surface, &["Specular Tint"]).and_then(|s| {
            let c = socket_floats::<4>(engine, s)
                .map(|c| [c[0], c[1], c[2]])
                .or_else(|| socket_floats::<3>(engine, s))?;
            c.iter().any(|&v| (v - 1.0).abs() > 1e-4).then_some(c)
        })
    } else {
        None
    };
    let specular_texture = if is_principled {
        input_socket(engine, surface, &["Specular IOR Level", "Specular"]).and_then(|s| {
            image_from_socket(engine, tree, s, uv_names, active_uv, warnings, &name, 0)
        })
    } else {
        None
    };
    let specular_color_texture = if is_principled {
        input_socket(engine, surface, &["Specular Tint"]).and_then(|s| {
            image_from_socket(engine, tree, s, uv_names, active_uv, warnings, &name, 0)
        })
    } else {
        None
    };

    // KHR_materials_volume: VolumeAbsorption on Material Output Volume + glTF Settings Thickness
    let mut volume_attenuation_distance = None;
    let mut volume_attenuation_color = None;
    if let Some(mat_out) = nodes
        .iter()
        .copied()
        .find(|&n| node_kind(engine, n) == "ShaderNodeOutputMaterial")
        && let Some(vol_sock) = input_socket(engine, mat_out, &["Volume"])
        && let Some((vol_src, _, _)) = linked_socket(engine, tree, vol_sock)
        && node_kind(engine, vol_src) == "ShaderNodeVolumeAbsorption"
    {
        if let Some(density) = scalar_input(engine, tree, vol_src, &["Density"])
            && density > 1e-6
        {
            volume_attenuation_distance = Some(1.0 / density);
        }
        if let Some(col_sock) = input_socket(engine, vol_src, &["Color"]) {
            volume_attenuation_color = socket_floats::<4>(engine, col_sock)
                .map(|c| [c[0], c[1], c[2]])
                .or_else(|| socket_floats::<3>(engine, col_sock));
        }
    }
    let mut volume_thickness_factor = None;
    let mut volume_thickness_texture = None;
    let mut iridescence_factor = None;
    let mut iridescence_ior = None;
    let mut iridescence_thickness_min = None;
    let mut iridescence_thickness_max = None;
    let mut iridescence_texture = None;
    let mut iridescence_thickness_texture = None;
    for &node in &nodes {
        if node_kind(engine, node) != "ShaderNodeGroup" {
            continue;
        }
        if group_tree_name(engine, node)
            .is_some_and(|gn| gn == "glTF Settings" || gn.starts_with("glTF Material Output"))
        {
            if let Some(s) = input_socket(engine, node, &["Thickness"]) {
                volume_thickness_factor = socket_default_f32(engine, s).filter(|v| *v > 0.0);
                volume_thickness_texture =
                    image_from_socket(engine, tree, s, uv_names, active_uv, warnings, &name, 0);
            }
            if let Some(s) = input_socket(engine, node, &["Iridescence"]) {
                iridescence_factor = socket_default_f32(engine, s).filter(|v| *v > 0.0);
                iridescence_texture =
                    image_from_socket(engine, tree, s, uv_names, active_uv, warnings, &name, 0);
            }
            if let Some(s) = input_socket(engine, node, &["Iridescence IOR"]) {
                iridescence_ior = socket_default_f32(engine, s);
            }
            if let Some(s) = input_socket(engine, node, &["Iridescence Thickness Minimum"]) {
                iridescence_thickness_min = socket_default_f32(engine, s);
            }
            if let Some(s) = input_socket(engine, node, &["Iridescence Thickness Maximum"]) {
                iridescence_thickness_max = socket_default_f32(engine, s);
            }
            if let Some(s) = input_socket(engine, node, &["Iridescence Thickness"]) {
                iridescence_thickness_texture =
                    image_from_socket(engine, tree, s, uv_names, active_uv, warnings, &name, 0);
            }
        }
    }
    let anisotropy_strength = if is_principled {
        scalar_input(engine, tree, surface, &["Anisotropic"]).filter(|v| v.is_finite() && *v > 0.0)
    } else {
        None
    };
    let anisotropy_rotation = if is_principled {
        scalar_input(engine, tree, surface, &["Anisotropic Rotation"])
            .filter(|v| v.is_finite() && *v != 0.0)
            .map(|v| v * std::f32::consts::TAU)
    } else {
        None
    };
    let anisotropy_texture = if is_principled {
        input_socket(engine, surface, &["Anisotropic"]).and_then(|s| {
            image_from_socket(engine, tree, s, uv_names, active_uv, warnings, &name, 0)
        })
    } else {
        None
    };
    let dispersion = if is_principled {
        scalar_input(engine, tree, surface, &["Dispersion"]).filter(|v| v.is_finite() && *v > 0.0)
    } else {
        None
    };
    // Also read unlit base color texture if Background/Emission has a linked Color image
    let final_base = if is_unlit && base_image.is_none() {
        input_socket(engine, surface, &["Color"]).and_then(|s| {
            image_from_socket(engine, tree, s, uv_names, active_uv, warnings, &name, 0).map(|img| {
                let binding = img.binding.clone();
                (img, binding)
            })
        })
    } else {
        base_image.map(|image| {
            let binding = image.binding.clone();
            (image, binding)
        })
    };

    Some(PlannedMaterial {
        id,
        name,
        base_color: final_base,
        base_color_factor,
        alpha_mode,
        alpha_cutoff,
        rough,
        metal,
        roughness_factor,
        metallic_factor,
        normal,
        occlusion,
        emissive: if is_unlit { None } else { emissive_image },
        emissive_factor: if is_unlit { None } else { emissive_factor },
        emissive_strength: if is_unlit { None } else { emissive_strength },
        clearcoat_factor,
        clearcoat_roughness_factor,
        clearcoat_texture,
        clearcoat_roughness_texture,
        clearcoat_normal_texture,
        transmission_factor,
        transmission_texture,
        sheen_color_factor,
        sheen_roughness_factor,
        sheen_color_texture,
        sheen_roughness_texture,
        unlit: is_unlit,
        ior,
        specular_factor,
        specular_color_factor,
        specular_texture,
        specular_color_texture,
        volume_thickness_factor,
        volume_thickness_texture,
        volume_attenuation_distance,
        volume_attenuation_color,
        anisotropy_strength,
        anisotropy_rotation,
        anisotropy_texture,
        iridescence_factor,
        iridescence_ior,
        iridescence_thickness_min,
        iridescence_thickness_max,
        iridescence_texture,
        iridescence_thickness_texture,
        dispersion,
        double_sided,
        extras,
    })
}

fn prepare_images(
    engine: &NativeEngine,
    files: &dyn super::files::FileHost,
    plans: &mut [PlannedMaterial],
    image_format: &str,
    doc_path: &str,
    warnings: &mut Vec<String>,
) -> Result<PreparedImages, CommandError> {
    let mut handles: HashMap<u64, Handle> = HashMap::new();
    let mut add = |handle: Handle| {
        handles.entry(handle.old()).or_insert(handle);
    };
    for plan in plans.iter() {
        if let Some((image, _)) = &plan.base_color {
            add(image.handle);
        }
        if let Some((image, _)) = &plan.normal {
            add(image.handle);
        }
        if let Some(image) = &plan.emissive {
            add(image.handle);
        }
        if let Some(channel) = &plan.rough {
            add(channel.handle);
        }
        if let Some(channel) = &plan.metal {
            add(channel.handle);
        }
        if let Some(channel) = &plan.occlusion {
            add(channel.handle);
        }
        if let Some(image) = &plan.clearcoat_texture {
            add(image.handle);
        }
        if let Some(image) = &plan.clearcoat_roughness_texture {
            add(image.handle);
        }
        if let Some((image, _)) = &plan.clearcoat_normal_texture {
            add(image.handle);
        }
        if let Some(image) = &plan.transmission_texture {
            add(image.handle);
        }
        if let Some(image) = &plan.sheen_color_texture {
            add(image.handle);
        }
        if let Some(image) = &plan.sheen_roughness_texture {
            add(image.handle);
        }
        if let Some(image) = &plan.specular_texture {
            add(image.handle);
        }
        if let Some(image) = &plan.specular_color_texture {
            add(image.handle);
        }
        if let Some(image) = &plan.volume_thickness_texture {
            add(image.handle);
        }
        if let Some(image) = &plan.anisotropy_texture {
            add(image.handle);
        }
        if let Some(image) = &plan.iridescence_texture {
            add(image.handle);
        }
        if let Some(image) = &plan.iridescence_thickness_texture {
            add(image.handle);
        }
    }
    let mut raw: HashMap<u64, RawImage> = HashMap::new();
    for (&old, &handle) in &handles {
        raw.insert(old, read_raw_image(engine, files, handle, doc_path)?);
    }
    let mut source_needed: HashSet<u64> = HashSet::new();
    let mut decode_needed: HashSet<u64> = HashSet::new();
    let mut packs: Vec<PackKey> = Vec::new();
    let mut pack_indices: HashMap<PackKey, usize> = HashMap::new();
    let mut roles: Vec<PreparedRoles> = Vec::with_capacity(plans.len());
    for plan in plans.iter() {
        let base = plan.base_color.as_ref().map(|(image, binding)| {
            source_needed.insert(image.handle.old());
            (image.clone(), binding.clone())
        });
        let normal = plan.normal.as_ref().map(|(image, scale)| {
            source_needed.insert(image.handle.old());
            (
                OutRef::Source(image.handle.old()),
                image.binding.clone(),
                *scale,
            )
        });
        let emissive = plan.emissive.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let clearcoat = plan.clearcoat_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let clearcoat_roughness = plan.clearcoat_roughness_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let clearcoat_normal = plan
            .clearcoat_normal_texture
            .as_ref()
            .map(|(image, scale)| {
                source_needed.insert(image.handle.old());
                (
                    OutRef::Source(image.handle.old()),
                    image.binding.clone(),
                    *scale,
                )
            });
        let transmission = plan.transmission_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let sheen_color = plan.sheen_color_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let sheen_roughness = plan.sheen_roughness_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let specular = plan.specular_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let specular_color = plan.specular_color_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let volume_thickness = plan.volume_thickness_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let anisotropy = plan.anisotropy_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let iridescence = plan.iridescence_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let iridescence_thickness = plan.iridescence_thickness_texture.as_ref().map(|image| {
            source_needed.insert(image.handle.old());
            (OutRef::Source(image.handle.old()), image.binding.clone())
        });
        let mut metallic_roughness = None;
        let mut occlusion_ref = None;
        let mut occlusion_binding = plan.occlusion.as_ref().map(|c| c.binding.clone());
        let is_passthrough_mr = match (&plan.rough, &plan.metal) {
            (Some(rough), Some(metal)) => {
                rough.handle.old() == metal.handle.old() && rough.channel == 1 && metal.channel == 2
            }
            _ => false,
        };
        if is_passthrough_mr {
            let handle = plan
                .rough
                .as_ref()
                .map(|c| c.handle)
                .or_else(|| plan.metal.as_ref().map(|c| c.handle))
                .unwrap();
            source_needed.insert(handle.old());
            let binding = plan
                .rough
                .as_ref()
                .map(|c| c.binding.clone())
                .or_else(|| plan.metal.as_ref().map(|c| c.binding.clone()))
                .unwrap_or_default();
            metallic_roughness = Some((OutRef::Source(handle.old()), binding));
            if let Some(occlusion) = &plan.occlusion {
                if occlusion.handle.old() == handle.old() && occlusion.channel == 0 {
                    occlusion_ref = Some(OutRef::Source(handle.old()));
                } else if occlusion.channel == 0 {
                    source_needed.insert(occlusion.handle.old());
                    occlusion_ref = Some(OutRef::Source(occlusion.handle.old()));
                } else {
                    let mut channels = [None; 4];
                    channels[0] = Some((occlusion.handle.old(), occlusion.channel as u8));
                    decode_needed.insert(occlusion.handle.old());
                    occlusion_ref = Some(OutRef::Pack(register_pack(
                        PackKey { channels },
                        &mut packs,
                        &mut pack_indices,
                    )));
                }
            }
        } else if plan.rough.is_some() || plan.metal.is_some() {
            let mut channels = [None; 4];
            if let Some(occlusion) = &plan.occlusion {
                channels[0] = Some((occlusion.handle.old(), occlusion.channel as u8));
                decode_needed.insert(occlusion.handle.old());
            }
            if let Some(rough) = &plan.rough {
                channels[1] = Some((rough.handle.old(), rough.channel as u8));
                decode_needed.insert(rough.handle.old());
            }
            if let Some(metal) = &plan.metal {
                channels[2] = Some((metal.handle.old(), metal.channel as u8));
                decode_needed.insert(metal.handle.old());
            }
            let key = PackKey { channels };
            let index = register_pack(key, &mut packs, &mut pack_indices);
            let binding = plan
                .rough
                .as_ref()
                .map(|c| c.binding.clone())
                .or_else(|| plan.metal.as_ref().map(|c| c.binding.clone()))
                .unwrap_or_default();
            metallic_roughness = Some((OutRef::Pack(index), binding));
            if plan.occlusion.is_some() {
                occlusion_ref = Some(OutRef::Pack(index));
            }
        } else if let Some(occlusion) = &plan.occlusion {
            if occlusion.channel == 0 {
                source_needed.insert(occlusion.handle.old());
                occlusion_ref = Some(OutRef::Source(occlusion.handle.old()));
            } else {
                let mut channels = [None; 4];
                channels[0] = Some((occlusion.handle.old(), occlusion.channel as u8));
                decode_needed.insert(occlusion.handle.old());
                let index = register_pack(PackKey { channels }, &mut packs, &mut pack_indices);
                occlusion_ref = Some(OutRef::Pack(index));
            }
        }
        if occlusion_ref.is_none() {
            occlusion_binding = None;
        }
        roles.push(PreparedRoles {
            base,
            metallic_roughness,
            normal,
            occlusion: occlusion_ref.zip(occlusion_binding),
            emissive,
            clearcoat,
            clearcoat_roughness,
            clearcoat_normal,
            transmission,
            sheen_color,
            sheen_roughness,
            specular,
            specular_color,
            volume_thickness,
            anisotropy,
            iridescence,
            iridescence_thickness,
        });
    }
    for &handle in &source_needed {
        if passthrough(&raw[&handle], image_format).is_none() {
            decode_needed.insert(handle);
        }
    }
    let mut decoded: HashMap<u64, Arc<Rgba8>> = HashMap::new();
    let decode_jobs: Vec<_> = decode_needed
        .iter()
        .map(|&handle| match &raw[&handle] {
            RawImage::Pixels(pixels) => (handle, Some(pixels.clone()), None),
            RawImage::Encoded(bytes) | RawImage::Bytes(bytes) => {
                (handle, None, Some(bytes.clone()))
            }
        })
        .collect();
    let decoded_results: Vec<(u64, Result<Arc<Rgba8>, String>)> = decode_jobs
        .into_par_iter()
        .map(|(handle, pixels, bytes)| {
            let result = match pixels {
                Some(pixels) => Ok(pixels),
                None => decode_rgba8(&bytes.unwrap_or_default()).map(Arc::new),
            };
            (handle, result)
        })
        .collect();
    for (handle, result) in decoded_results {
        match result {
            Ok(pixels) => {
                decoded.insert(handle, pixels);
            }
            Err(error) => warnings.push(format!(
                "glTF export: an image could not be decoded: {error}"
            )),
        }
    }
    let mut source_outputs: HashMap<u64, Arc<[u8]>> = HashMap::new();
    let mut encode_jobs: Vec<(u64, Arc<Rgba8>, String)> = Vec::new();
    for &handle in &source_needed {
        if let Some(bytes) = passthrough(&raw[&handle], image_format) {
            source_outputs.insert(handle, bytes);
        } else if let Some(pixels) = decoded.get(&handle) {
            encode_jobs.push((handle, pixels.clone(), image_format.to_owned()));
        }
    }
    let encoded_results: Vec<_> = encode_jobs
        .into_par_iter()
        .map(|(handle, pixels, format)| (handle, encode_rgba8(&pixels, &format)))
        .collect();
    for (handle, result) in encoded_results {
        match result {
            Ok(bytes) => {
                source_outputs.insert(handle, bytes);
            }
            Err(error) => warnings.push(format!(
                "glTF export: an image could not be encoded: {error}"
            )),
        }
    }
    for (index, pack) in packs.iter().enumerate() {
        let _ = index;
        if !pack
            .channels
            .iter()
            .flatten()
            .all(|(handle, _)| decoded.contains_key(handle))
        {
            warnings.push("glTF export: a packed texture source could not be decoded".into());
        }
    }
    let pack_results: Vec<_> = packs
        .iter()
        .enumerate()
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(|(index, key)| (index, pack_rgba8(key, &decoded)))
        .collect();
    let mut pack_outputs: Vec<Arc<[u8]>> = vec![Arc::from([]); packs.len()];
    let mut pack_valid = vec![true; packs.len()];
    for (index, result) in pack_results {
        match result {
            Ok(bytes) => pack_outputs[index] = bytes,
            Err(error) => {
                warnings.push(format!("glTF export: packed texture: {error}"));
                pack_valid[index] = false;
            }
        }
    }
    let _ = pack_valid;
    Ok((source_outputs, pack_outputs, roles))
}

fn to_material_notes(
    engine: &NativeEngine,
    plans: &[PlannedMaterial],
    roles: &[PreparedRoles],
    source_outputs: &HashMap<u64, Arc<[u8]>>,
    pack_outputs: &[Arc<[u8]>],
) -> MaterialNotes {
    let resolve = |reference: OutRef| -> Option<Arc<[u8]>> {
        match reference {
            OutRef::Source(handle) => source_outputs.get(&handle).cloned(),
            OutRef::Pack(index) => pack_outputs
                .get(index)
                .cloned()
                .filter(|bytes| !bytes.is_empty()),
        }
    };
    let names = engine.items(Kind::Image).into_iter().filter_map(|handle| {
        engine.value(handle).ok().map(|v| (handle.old(), v.id_name().to_owned()))
    }).collect::<HashMap<_, _>>();
    let name_for = |value| match value {
        OutRef::Source(id) => names.get(&id).cloned(),
        OutRef::Pack(_) => None,
    };
    let mut notes = MaterialNotes::new();
    for (plan, role) in plans.iter().zip(roles) {
        let base_color = role.base.as_ref().and_then(|(image, binding)| {
            let bytes = source_outputs.get(&image.handle.old())?.clone();
            Some(TextureNote {
                bytes: Some(bytes),
                name: name_for(OutRef::Source(image.handle.old())),
                tex_coord: binding.tex_coord,
                transform: binding.transform.clone(),
                sampler: binding.sampler,
                scale: None,
                strength: None,
            })
        });
        let simple_tex = |slot: &Option<(OutRef, Binding)>| {
            slot.as_ref().and_then(|(reference, binding)| {
                let bytes = resolve(*reference)?;
                Some(TextureNote {
                    bytes: Some(bytes),
                    name: name_for(*reference),
                    tex_coord: binding.tex_coord,
                    transform: binding.transform.clone(),
                    sampler: binding.sampler,
                    scale: None,
                    strength: None,
                })
            })
        };
        let metallic_roughness = simple_tex(&role.metallic_roughness);
        let normal = role.normal.as_ref().and_then(|(reference, binding, scale)| {
            let bytes = resolve(*reference)?;
            Some(TextureNote {
                bytes: Some(bytes),
                name: name_for(*reference),
                tex_coord: binding.tex_coord,
                transform: binding.transform.clone(),
                sampler: binding.sampler,
                scale: Some(*scale),
                strength: None,
            })
        });
        let occlusion = simple_tex(&role.occlusion);
        let emissive = simple_tex(&role.emissive);
        let clearcoat_texture = simple_tex(&role.clearcoat);
        let clearcoat_roughness_texture = simple_tex(&role.clearcoat_roughness);
        let clearcoat_normal_texture =
            role.clearcoat_normal
                .as_ref()
                .and_then(|(reference, binding, scale)| {
                    let bytes = resolve(*reference)?;
                    Some(TextureNote {
                        bytes: Some(bytes),
                        name: name_for(*reference),
                        tex_coord: binding.tex_coord,
                        transform: binding.transform.clone(),
                        sampler: binding.sampler,
                        scale: Some(*scale),
                        strength: None,
                    })
                });
        let transmission_texture = simple_tex(&role.transmission);
        let sheen_color_texture = simple_tex(&role.sheen_color);
        let sheen_roughness_texture = simple_tex(&role.sheen_roughness);
        let specular_texture = simple_tex(&role.specular);
        let specular_color_texture = simple_tex(&role.specular_color);
        let volume_thickness_texture = simple_tex(&role.volume_thickness);
        let anisotropy_texture = simple_tex(&role.anisotropy);
        let iridescence_texture = simple_tex(&role.iridescence);
        let iridescence_thickness_texture = simple_tex(&role.iridescence_thickness);
        notes.insert(
            plan.id,
            MaterialNote {
                name: plan.name.clone(),
                base_color,
                metallic_roughness,
                normal,
                occlusion,
                emissive,
                base_color_factor: Some(plan.base_color_factor),
                metallic_factor: Some(plan.metallic_factor),
                roughness_factor: Some(plan.roughness_factor),
                emissive_factor: plan.emissive_factor,
                emissive_strength: plan.emissive_strength,
                clearcoat_factor: plan.clearcoat_factor,
                clearcoat_roughness_factor: plan.clearcoat_roughness_factor,
                clearcoat_texture,
                clearcoat_roughness_texture,
                clearcoat_normal_texture,
                transmission_factor: plan.transmission_factor,
                transmission_texture,
                sheen_color_factor: plan.sheen_color_factor,
                sheen_roughness_factor: plan.sheen_roughness_factor,
                sheen_color_texture,
                sheen_roughness_texture,
                unlit: plan.unlit,
                ior: plan.ior,
                specular_factor: plan.specular_factor,
                specular_color_factor: plan.specular_color_factor,
                specular_texture,
                specular_color_texture,
                volume_thickness_factor: plan.volume_thickness_factor,
                volume_thickness_texture,
                volume_attenuation_distance: plan.volume_attenuation_distance,
                volume_attenuation_color: plan.volume_attenuation_color,
                anisotropy_strength: plan.anisotropy_strength,
                anisotropy_rotation: plan.anisotropy_rotation,
                anisotropy_texture,
                iridescence_factor: plan.iridescence_factor,
                iridescence_ior: plan.iridescence_ior,
                iridescence_thickness_min: plan.iridescence_thickness_min,
                iridescence_thickness_max: plan.iridescence_thickness_max,
                iridescence_texture,
                iridescence_thickness_texture,
                dispersion: plan.dispersion,
                alpha_mode: plan.alpha_mode.clone(),
                alpha_cutoff: plan.alpha_cutoff,
                double_sided: Some(plan.double_sided),
                extras: plan.extras.clone(),
            },
        );
    }
    notes
}

type PreparedImages = (HashMap<u64, Arc<[u8]>>, Vec<Arc<[u8]>>, Vec<PreparedRoles>);

#[allow(clippy::too_many_arguments)]
fn material_notes(
    engine: &NativeEngine,
    material_ids: &HashMap<String, ba_scene_graph::Id>,
    files: &dyn super::files::FileHost,
    uv_names: &[String],
    active_uv: usize,
    export_extras: bool,
    image_format: &str,
    doc_path: &str,
    warnings: &mut Vec<String>,
) -> Result<MaterialNotes, CommandError> {
    let mut plans = Vec::new();
    let mut defaults: Option<usize> = None;
    for handle in engine.items(Kind::Material) {
        let Ok(value) = engine.value(handle) else { continue };
        let Some(&id) = material_ids.get(value.id_name()) else { continue };
        // This tag certifies unchanged authored defaults, including the
        // absence of custom properties; only the export name and ID vary.
        let canonical = engine.document().is_default_material(value.old());
        if canonical && let Some(index) = defaults {
            let mut plan = PlannedMaterial::clone(&plans[index]);
            plan.id = id;
            plan.name.clear();
            plan.name.push_str(value.id_name());
            plans.push(plan);
            continue;
        }
        let warnings_before = warnings.len();
        if let Some(plan) = analyze_material(engine, id, handle, value, uv_names, active_uv, export_extras, warnings) {
            if canonical && warnings.len() == warnings_before {
                defaults = Some(plans.len());
            }
            plans.push(plan);
        }
    }
    let (source_outputs, pack_outputs, roles) =
        prepare_images(engine, files, &mut plans, image_format, doc_path, warnings)?;
    Ok(to_material_notes(
        engine,
        &plans,
        &roles,
        &source_outputs,
        &pack_outputs,
    ))
}

pub(super) fn authored_corner_map(
    authored: &ba_blend::mesh::Mesh,
    triangles: &[[u32; 3]],
) -> Option<Vec<(usize, usize, usize)>> {
    let mut map = Vec::new();
    visit_authored_corners(authored, triangles, |corner, face, vertex| {
        if map.is_empty() {
            map.reserve_exact(triangles.len() * 3);
        }
        map.push((corner, face, vertex));
        Some(())
    })?;
    Some(map)
}

fn visit_authored_corners(
    authored: &ba_blend::mesh::Mesh,
    triangles: &[[u32; 3]],
    mut visit: impl FnMut(usize, usize, usize) -> Option<()>,
) -> Option<()> {
    let offsets = &authored.face_offsets;
    if offsets.len() < 2 {
        return triangles.is_empty().then_some(());
    }
    if offsets.iter().any(|&value| value < 0) || offsets[0] != 0 {
        return None;
    }
    let expected: usize = offsets
        .windows(2)
        .map(|pair| (pair[1] - pair[0]) as usize)
        .map(|count| count.saturating_sub(2))
        .sum();
    if expected != triangles.len() {
        return None;
    }
    let faces = offsets.len() - 1;
    let mut triangle = 0usize;
    let mut corners = HashMap::new();
    for face in 0..faces {
        let start = offsets[face] as usize;
        let end = offsets[face + 1] as usize;
        let count = end.saturating_sub(start).saturating_sub(2);
        if count > 2 {
            corners.clear();
            for corner in start..end {
                corners.entry(*authored.corner_verts.get(corner)?).or_insert(corner);
            }
        }
        for _ in 0..count {
            let tri = *triangles.get(triangle)?;
            triangle += 1;
            for vertex in tri {
                let vertex = vertex as i32;
                let corner = if count > 2 {
                    corners.get(&vertex).copied()
                } else {
                    (start..end).find(|&corner| authored.corner_verts.get(corner).copied() == Some(vertex))
                }?;
                visit(corner, face, vertex as usize)?;
            }
        }
    }
    (triangle == triangles.len()).then_some(())
}

struct NearestVertex {
    point: [f32; 3],
    index: usize,
    axis: usize,
}

fn partition_vertices(vertices: &mut [NearestVertex]) {
    if vertices.len() < 2 {
        return;
    }
    // A cyclic split repeatedly visits both halves on a flat or thin mesh.
    // Use the widest axis of this partition before choosing its median.
    let mut lo = vertices[0].point;
    let mut hi = lo;
    for v in &vertices[1..] {
        for i in 0..3 {
            lo[i] = lo[i].min(v.point[i]);
            hi[i] = hi[i].max(v.point[i]);
        }
    }
    let extent = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
    let mut axis = usize::from(extent[1] > extent[0]);
    if extent[2] > extent[axis] {
        axis = 2;
    }
    let mid = vertices.len() / 2;
    let (left, root, right) = vertices.select_nth_unstable_by(mid, |a, b| {
        a.point[axis].total_cmp(&b.point[axis])
    });
    root.axis = axis;
    partition_vertices(left);
    partition_vertices(right);
}

fn nearest_vertex(vertices: &[NearestVertex], p: [f32; 3], best: &mut (f32, usize)) {
    let (left, tail) = vertices.split_at(vertices.len() / 2);
    let Some((root, right)) = tail.split_first() else { return };
    let [x, y, z] = root.point;
    let delta = [p[0] - x, p[1] - y, p[2] - z];
    let [dx, dy, dz] = delta;
    let d2 = dx * dx + dy * dy + dz * dz;
    // The exhaustive search chose the first vertex for exact ties.
    if d2 < best.0 || (d2 == best.0 && root.index < best.1) {
        *best = (d2, root.index);
    }
    let d = delta[root.axis];
    let (near, far) = if d <= 0.0 { (left, right) } else { (right, left) };
    if !near.is_empty() {
        nearest_vertex(near, p, best);
    }
    if !far.is_empty() && d * d <= best.0 {
        nearest_vertex(far, p, best);
    }
}

/// Fallback transfer map when a constructive modifier (Subsurf, Bevel, Mirror, Solidify, etc.)
/// changed triangle count: maps each evaluated triangle corner to the closest authored vertex
/// and one of its incident corners/faces so secondary UVs, vertex colors and custom attributes
/// survive instead of being silently wiped.
fn nearest_corner_map(
    authored: &ba_blend::mesh::Mesh,
    mesh: &ba_scene_graph::Mesh,
) -> Option<Vec<(usize, usize, usize)>> {
    if authored.positions.is_empty() || authored.face_offsets.len() < 2 || mesh.indices.is_empty() {
        return None;
    }
    // Precompute one representative (corner, face) per authored vertex.
    let mut vert_rep = vec![(usize::MAX, 0usize); authored.positions.len()];
    let face_count = authored.face_offsets.len() - 1;
    for f in 0..face_count {
        let start = authored.face_offsets[f].max(0) as usize;
        let end = authored.face_offsets[f + 1].max(0) as usize;
        let start = start.min(authored.corner_verts.len());
        let end = end.clamp(start, authored.corner_verts.len());
        for (offset, &cv) in authored.corner_verts[start..end].iter().enumerate() {
            if let Some(rep) = vert_rep.get_mut(cv as usize) && rep.0 == usize::MAX {
                *rep = (start + offset, f);
            }
        }
    }
    let mut vertices: Vec<_> = authored.positions.iter().copied().enumerate()
        .filter_map(|(index, point)| point.iter().all(|v| v.is_finite())
            .then_some(NearestVertex { point, index, axis: 0 }))
        .collect();
    partition_vertices(&mut vertices);
    let find = |p: [f32; 3]| {
        let mut best = (f32::INFINITY, 0);
        if p.iter().all(|v| v.is_finite()) {
            nearest_vertex(&vertices, p, &mut best);
        }
        best.1
    };
    let mut nearest = vec![usize::MAX; mesh.positions.len()];
    let mut map = Vec::with_capacity(mesh.indices.len() * 3);
    for tri in &mesh.indices {
        for &v_idx in tri {
            let vertex = v_idx as usize;
            let authored_vertex = if let Some(slot) = nearest.get_mut(vertex) {
                if *slot == usize::MAX {
                    *slot = find(mesh.positions[vertex]);
                }
                *slot
            } else {
                find([0.0; 3])
            };
            let (corner, face) = match vert_rep[authored_vertex] {
                (usize::MAX, _) => (0, 0),
                pair => pair,
            };
            map.push((corner, face, authored_vertex));
        }
    }
    Some(map)
}

fn expand_floats(
    data: &[f32],
    width: usize,
    domain: ba_blend::mesh::MeshDomain,
    map: &[(usize, usize, usize)],
) -> Option<Vec<f32>> {
    let mut out = Vec::with_capacity(map.len() * width);
    for &(corner, face, vertex) in map {
        let element = match domain {
            ba_blend::mesh::MeshDomain::Point => vertex,
            ba_blend::mesh::MeshDomain::Face => face,
            ba_blend::mesh::MeshDomain::Corner => corner,
            _ => return None,
        };
        let start = element.checked_mul(width)?;
        let slice = data.get(start..start + width)?;
        out.extend(
            slice
                .iter()
                .map(|value| if value.is_finite() { *value } else { 0.0 }),
        );
    }
    Some(out)
}

fn expand_pairs<T: Copy + Default>(
    data: &[T],
    domain: ba_blend::mesh::MeshDomain,
    map: &[(usize, usize, usize)],
) -> Option<Vec<T>> {
    let mut out = Vec::with_capacity(map.len());
    for &(corner, face, vertex) in map {
        let element = match domain {
            ba_blend::mesh::MeshDomain::Point => vertex,
            ba_blend::mesh::MeshDomain::Face => face,
            ba_blend::mesh::MeshDomain::Corner => corner,
            _ => return None,
        };
        out.push(*data.get(element)?);
    }
    Some(out)
}

fn custom_attribute_name(name: &str) -> String {
    let upper = name.to_ascii_uppercase();
    if upper.starts_with('_') || upper.starts_with("KHR_") {
        upper
    } else {
        format!("_{upper}")
    }
}

struct CornerMapCache<'a> {
    offsets: Vec<i32>,
    corners: Vec<i32>,
    triangles: &'a [[u32; 3]],
    // Nearest-corner transfer depends on both position streams as well.
    nearest: Option<(Vec<[f32; 3]>, &'a [[f32; 3]])>,
    map: Vec<(usize, usize, usize)>,
}

impl CornerMapCache<'_> {
    fn bytes(&self) -> usize {
        self.map.capacity() * size_of::<(usize, usize, usize)>()
            + (self.offsets.capacity() + self.corners.capacity()) * size_of::<i32>()
            + self.nearest.as_ref().map_or(0, |(positions, _)| {
                positions.capacity() * size_of::<[f32; 3]>()
            })
    }

    fn matches(&self, authored: &ba_blend::mesh::Mesh, evaluated: &ba_scene_graph::Mesh) -> bool {
        let same_positions = |a: &[[f32; 3]], b: &[[f32; 3]]| {
            std::ptr::eq(a, b) || (a.len() == b.len()
                && a.as_flattened().iter().zip(b.as_flattened())
                    .all(|(a, b)| a.to_bits() == b.to_bits()))
        };
        self.offsets == authored.face_offsets
            && self.corners == authored.corner_verts
            && self.triangles == evaluated.indices.as_slice()
            && self.nearest.as_ref().is_none_or(|(source, target)| {
                same_positions(source, &authored.positions)
                    && same_positions(target, &evaluated.positions)
            })
    }
}

fn build_entity_notes(
    engine: &NativeEngine,
    objects: &scene::ObjectIndex,
    scene: &ba_scene_graph::Scene,
    name_of: &impl Fn(ba_scene_graph::H) -> String,
    params: &GltfParams,
    warnings: &mut Vec<String>,
) -> Result<(EntityNotes, Vec<String>, usize), CommandError> {
    let mut notes = EntityNotes::new();
    let mut uv_names: Vec<String> = Vec::new();
    let mut active_uv_name: Option<String> = None;
    let mut topology = VecDeque::<CornerMapCache<'_>>::new();
    let mut topology_bytes = 0;
    const MAX_MAP_BYTES: usize = 12 << 20;
    const MAX_MAPS: usize = 16;
    for entity in scene.entities.values() {
        let name = name_of(entity.name);
        if name.is_empty() {
            continue;
        }
        let object = objects.get(&name);
        let mut note = EntityNote::default();
        let data_handle = object.and_then(|object| engine.ptr(object, "data").ok().flatten());
        if let Some(data) = data_handle {
            let ty = engine
                .value(data)
                .map(|value| value.ty().to_owned())
                .unwrap_or_default();
            if matches!(ty.as_str(), "Lamp" | "Light") {
                let range = engine
                    .get_json(data, "use_custom_distance")
                    .ok()
                    .and_then(|v| v.as_bool())
                    .filter(|&b| b)
                    .and_then(|_| engine.get_json(data, "cutoff_distance").ok())
                    .and_then(|v| v.as_f64())
                    .or_else(|| {
                        engine
                            .idprop_get(data, "gltf_light_range")
                            .ok()
                            .and_then(|v| v.as_f64())
                    });
                if let Some(cutoff) = range
                    && cutoff.is_finite()
                    && cutoff > 0.0
                {
                    note.light_range = Some(cutoff as f32);
                }
            }
            if params.extras {
                if let Some(object) = object {
                    note.node_extras = collect_extras(engine, object);
                }
                match ty.as_str() {
                    "Camera" => note.camera_extras = collect_extras(engine, data),
                    "Lamp" | "Light" => note.light_extras = collect_extras(engine, data),
                    _ => {}
                }
            }
        } else if params.extras
            && let Some(object) = object
        {
            note.node_extras = collect_extras(engine, object);
        }
        if entity.geometry != [0; 16]
            && let Some(object) = object
            && let Ok(mut authored) = engine.mesh_read(object)
            && let Some(bsg_mesh) = scene.meshes.get(&entity.geometry)
        {
            let transfer_uvs = params.texcoords && (!authored.uv_maps.is_empty() || !authored.uvs.is_empty());
            let transfer_colors = params.vertex_color != "NONE" && !authored.colors.is_empty();
            let shared_uv = transfer_uvs && !transfer_colors && !params.attributes
                && authored.uv_maps.len() <= 1
                && bsg_mesh.uv.len() == bsg_mesh.indices.len() * 3
                && {
                    let source = match authored.uv_maps.as_slice() {
                        [] => Some(authored.uvs.as_ref()),
                        [layer] if layer.domain == ba_blend::mesh::MeshDomain::Corner => Some(layer.values.as_ref()),
                        _ => None,
                    };
                    source.filter(|uv| uv.len() == authored.corner_verts.len()).is_some_and(|uv| {
                        let mut evaluated = bsg_mesh.uv.iter();
                        visit_authored_corners(&authored, &bsg_mesh.indices, |corner, _, _| {
                            let point = uv.get(corner)?.map(f32::to_bits);
                            (evaluated.next()?.map(f32::to_bits) == point).then_some(())
                        }).is_some()
                    })
                };
            let (map, nearest) = if shared_uv || !(transfer_uvs || transfer_colors || params.attributes) {
                (None, false)
            } else if let Some(hit) = topology.iter()
                .position(|cached| cached.matches(&authored, bsg_mesh))
            {
                let entry = topology.remove(hit).unwrap();
                topology.push_front(entry);
                (Some(Cow::Borrowed(topology[0].map.as_slice())), false)
            } else if let Some(map) = authored_corner_map(&authored, &bsg_mesh.indices) {
                (Some(Cow::Owned(map)), false)
            } else {
                (nearest_corner_map(&authored, bsg_mesh).map(Cow::Owned), true)
            };
            for layer in &authored.uv_maps {
                if !uv_names.contains(&layer.name) {
                    uv_names.push(layer.name.clone());
                }
            }
            if active_uv_name.is_none()
                && let Some(data) = data_handle
                && let Ok(value) = engine.value(data)
            {
                let active = value.string("active_uv_map_attribute").to_owned();
                if !active.is_empty() {
                    active_uv_name = Some(active);
                }
            }
            let mut mesh_note = MeshNote::default();
            if shared_uv {
                mesh_note.uv_layers.push(bsg_mesh.uv.clone());
            }
            if let Some(map) = &map {
                if transfer_uvs && !authored.uv_maps.is_empty() {
                    for layer in &authored.uv_maps {
                        if layer.domain != ba_blend::mesh::MeshDomain::Corner
                            || layer.values.len() != authored.corner_verts.len()
                        {
                            continue;
                        }
                        if let Some(values) = expand_pairs(&layer.values, layer.domain, map) {
                            mesh_note.uv_layers.push(values.into());
                        }
                    }
                } else if transfer_uvs
                    && authored.uvs.len() == authored.corner_verts.len()
                    && let Some(values) = expand_pairs(
                        authored.uvs.as_ref(),
                        ba_blend::mesh::MeshDomain::Corner,
                        map,
                    )
                {
                    mesh_note.uv_layers.push(values.into());
                }
                let explicit_active_index = || -> Option<usize> {
                    if let Some(data) = data_handle
                        && let Ok(value) = engine.value(data)
                    {
                        let active = value.string("active_color_attribute").to_owned();
                        let default = value.string("default_color_attribute").to_owned();
                        for candidate in [active, default] {
                            if !candidate.is_empty()
                                && let Some(index) = authored
                                    .colors
                                    .iter()
                                    .position(|layer| layer.name == candidate)
                            {
                                return Some(index);
                            }
                        }
                    }
                    None
                };
                let active_color_index = || {
                    explicit_active_index().or_else(|| (!authored.colors.is_empty()).then_some(0))
                };
                // Check if any assigned material references a vertex color attribute in its node tree
                // (matching Blender 5.3 io_scene_gltf2 manage_VC).
                let inspect_color_materials = !authored.colors.is_empty()
                    && (params.vertex_color == "MATERIAL"
                        || (params.vertex_color == "NAME" && params.all_vertex_colors));
                let material_slots = if inspect_color_materials {
                    engine.material_slots(object).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let has_material = material_slots.iter().any(Option::is_some);
                let mut material_vc: Option<Option<String>> = None;
                for mat_handle in material_slots.iter().flatten().filter(|_| params.vertex_color == "MATERIAL") {
                    if let Ok(mat_val) = engine.value(*mat_handle)
                        && let Some(tree_val) = mat_val.follow("nodetree")
                        && tree_val.ty() == "bNodeTree"
                    {
                        let tree = ba_blend::material::NodeTree::from_value(tree_val);
                        for node in &tree.nodes {
                            if node.idname == "ShaderNodeVertexColor" {
                                let layer_name = engine
                                    .document()
                                    .get(node.old)
                                    .and_then(|v| v.follow("storage"))
                                    .map(|s| s.string("layer_name").to_owned())
                                    .unwrap_or_default();
                                material_vc = Some((!layer_name.is_empty()).then_some(layer_name));
                                break;
                            }
                            if node.idname == "ShaderNodeAttribute" {
                                let attr_name = engine
                                    .document()
                                    .get(node.old)
                                    .and_then(|v| v.follow("storage"))
                                    .map(|s| s.string("name").to_owned())
                                    .unwrap_or_default();
                                if !attr_name.is_empty()
                                    && authored.colors.iter().any(|c| c.name == attr_name)
                                {
                                    material_vc = Some(Some(attr_name));
                                    break;
                                }
                            }
                        }
                    }
                    if material_vc.is_some() {
                        break;
                    }
                }
                let mut emit_fake_color0 = false;
                // Only the selected COLOR_0 can change position; other layers
                // keep the mesh's attribute order, regardless of their names.
                let remaining = |skip: &[usize]| -> Vec<usize> {
                    (0..authored.colors.len())
                        .filter(|index| !skip.contains(index))
                        .collect()
                };
                let choose: Vec<usize> = match params.vertex_color.as_str() {
                    "NONE" => Vec::new(),
                    "NAME" => {
                        let mut order = Vec::new();
                        if let Some(target_name) = params.vertex_color_name.as_deref()
                            && let Some(idx) = authored
                                .colors
                                .iter()
                                .position(|layer| layer.name == target_name)
                        {
                            order.push(idx);
                        }
                        if params.all_vertex_colors {
                            if order.is_empty() && has_material && !authored.colors.is_empty() {
                                emit_fake_color0 = true;
                            }
                            let rest = remaining(&order);
                            order.extend(rest);
                        }
                        order
                    }
                    "MATERIAL" => {
                        let mut order = Vec::new();
                        if let Some(used_name) = &material_vc {
                            let idx = match used_name {
                                Some(name) => {
                                    authored.colors.iter().position(|layer| layer.name == *name)
                                }
                                None => active_color_index(),
                            };
                            if let Some(i) = idx {
                                order.push(i);
                            }
                        } else if !has_material && let Some(i) = active_color_index() {
                            order.push(i);
                        }
                        if params.all_vertex_colors && !authored.colors.is_empty() {
                            // Blender 5.3 io_scene_gltf2: when materials exist but none use a
                            // vertex color attribute, insert a neutral white COLOR_0 so glTF
                            // viewers do not multiply baseColor by an unused color attribute,
                            // and place the mesh's color attributes in COLOR_1, COLOR_2, ...
                            if has_material && order.is_empty() {
                                emit_fake_color0 = true;
                            }
                            if let Some(active_idx) = active_color_index()
                                && !order.contains(&active_idx)
                            {
                                order.push(active_idx);
                            }
                            let rest = remaining(&order);
                            order.extend(rest);
                        }
                        order
                    }
                    "ACTIVE" if !params.all_vertex_colors => {
                        active_color_index().into_iter().collect()
                    }
                    _ => {
                        // ACTIVE (with all_vertex_colors) or ALL: active/default as COLOR_0,
                        // followed by all remaining color attributes as COLOR_1, COLOR_2, ...
                        let mut order = Vec::with_capacity(authored.colors.len());
                        if let Some(active_idx) = active_color_index() {
                            order.push(active_idx);
                        }
                        let rest = remaining(&order);
                        order.extend(rest);
                        order
                    }
                };
                if emit_fake_color0 {
                    mesh_note.colors.push(vec![[1.0, 1.0, 1.0, 1.0]; map.len()]);
                }
                for index in choose {
                    if let Some(layer) = authored.colors.get(index)
                        && matches!(
                            layer.domain,
                            ba_blend::mesh::MeshDomain::Point
                                | ba_blend::mesh::MeshDomain::Corner
                                | ba_blend::mesh::MeshDomain::Face
                        )
                        && let Some(values) = expand_pairs(&layer.values, layer.domain, map)
                    {
                        mesh_note.colors.push(values);
                    }
                }
                if params.attributes {
                    let uv_set: HashSet<&str> = authored
                        .uv_maps
                        .iter()
                        .map(|layer| layer.name.as_str())
                        .collect();
                    let color_set: HashSet<&str> = authored
                        .colors
                        .iter()
                        .map(|layer| layer.name.as_str())
                        .collect();
                    let skip = |name: &str| {
                        name.starts_with('.')
                            || matches!(
                                name,
                                "position" | "sharp_face" | "sharp_edge" | "material_index"
                            )
                            || uv_set.contains(name)
                            || color_set.contains(name)
                    };
                    if let Ok((generic, _)) = engine.document().generic_attributes(&authored) {
                        for attr in generic {
                            if skip(&attr.name) || attr.domain == ba_blend::mesh::MeshDomain::Edge {
                                continue;
                            }
                            let (values, width) = match &attr.values {
                                ba_blend::mesh::AttributeValues::Bool(values) => (
                                    values
                                        .iter()
                                        .map(|v| if *v { 1.0 } else { 0.0 })
                                        .collect::<Vec<f32>>(),
                                    1,
                                ),
                                ba_blend::mesh::AttributeValues::Int(values) => {
                                    (values.iter().map(|v| *v as f32).collect::<Vec<f32>>(), 1)
                                }
                                ba_blend::mesh::AttributeValues::Float(values) => {
                                    (values.clone(), 1)
                                }
                                ba_blend::mesh::AttributeValues::Vector(values) => {
                                    (values.iter().flat_map(|v| *v).collect::<Vec<f32>>(), 3)
                                }
                            };
                            let values = if attr.single && values.len() == width {
                                let count = match attr.domain {
                                    ba_blend::mesh::MeshDomain::Point => authored.positions.len(),
                                    ba_blend::mesh::MeshDomain::Face => authored.face_count(),
                                    ba_blend::mesh::MeshDomain::Corner => {
                                        authored.corner_verts.len()
                                    }
                                    _ => 0,
                                };
                                values.iter().copied().cycle().take(count * width).collect()
                            } else {
                                values
                            };
                            if let Some(expanded) = expand_floats(&values, width, attr.domain, map)
                            {
                                mesh_note.custom.push(CustomAttributeNote {
                                    name: custom_attribute_name(&attr.name),
                                    width,
                                    values: expanded,
                                });
                            }
                        }
                    }
                    for layer in &authored.float2_attributes {
                        if skip(&layer.name)
                            || matches!(
                                layer.domain,
                                ba_blend::mesh::MeshDomain::Edge
                                    | ba_blend::mesh::MeshDomain::Other
                            )
                        {
                            continue;
                        }
                        let flat: Vec<f32> = layer.values.iter().flat_map(|uv| *uv).collect();
                        if let Some(expanded) = expand_floats(&flat, 2, layer.domain, map) {
                            mesh_note.custom.push(CustomAttributeNote {
                                name: custom_attribute_name(&layer.name),
                                width: 2,
                                values: expanded,
                            });
                        }
                    }
                }
            }
            if let Some(data) = data_handle {
                mesh_note.name = engine.value(data).ok().map(|value| value.id_name().to_owned());
                if params.extras {
                    mesh_note.extras = collect_extras(engine, data);
                }
            }
            if let Some(Cow::Owned(map)) = map {
                let entry = CornerMapCache {
                    offsets: std::mem::take(&mut authored.face_offsets),
                    corners: std::mem::take(&mut authored.corner_verts),
                    triangles: bsg_mesh.indices.as_slice(),
                    nearest: nearest.then(|| (std::mem::take(&mut authored.positions), bsg_mesh.positions.as_slice())),
                    map,
                };
                let bytes = entry.bytes();
                if bytes <= MAX_MAP_BYTES {
                    while topology_bytes + bytes > MAX_MAP_BYTES || topology.len() == MAX_MAPS {
                        topology_bytes -= topology.pop_back().unwrap().bytes();
                    }
                    topology_bytes += bytes;
                    topology.push_front(entry);
                }
            }
            note.mesh = Some(mesh_note);
        }
        if note.node_extras.is_some()
            || note.mesh.is_some()
            || note.camera_extras.is_some()
            || note.light_extras.is_some()
        {
            notes.insert(entity.id, note);
        }
    }
    let _ = warnings;
    let active_uv = active_uv_name
        .as_deref()
        .and_then(|name| uv_names.iter().position(|candidate| candidate == name))
        .unwrap_or(0);
    Ok((notes, uv_names, active_uv))
}

#[derive(Clone, Debug)]
struct GltfParams {
    y_up: bool,
    cameras: bool,
    lights: bool,
    extras: bool,
    attributes: bool,
    vertex_color: String,
    vertex_color_name: Option<String>,
    all_vertex_colors: bool,
    animation_mode: animation::AnimationMode,
    animation_mode_explicit: bool,
    force_sampling: bool,
    image_format: String,
    tangents: bool,
    texcoords: bool,
    normals: bool,
    materials: bool,
    copyright: Option<String>,
    pointer_animation: bool,
    mesh_edges: bool,
}

fn parse_gltf_params(params: &Value) -> Result<GltfParams, CommandError> {
    let vertex_color = text(params, "export_vertex_color")?
        .unwrap_or("MATERIAL")
        .to_ascii_uppercase();
    if !matches!(
        vertex_color.as_str(),
        "NONE" | "ACTIVE" | "ALL" | "MATERIAL" | "NAME"
    ) {
        return Err(invalid(
            format!("Invalid export_vertex_color '{vertex_color}'"),
            "Use MATERIAL, ACTIVE, ALL, NAME or NONE.",
        ));
    }
    let animation_mode_text = text(params, "export_animation_mode")?
        .unwrap_or("ACTIONS")
        .to_ascii_uppercase();
    let animation_mode = match animation_mode_text.as_str() {
        "ACTIONS" => animation::AnimationMode::Actions,
        "NLA_TRACKS" => animation::AnimationMode::NlaTracks,
        "ACTIVE_ACTIONS" => animation::AnimationMode::ActiveActions,
        "SCENE" => animation::AnimationMode::Scene,
        other => {
            return Err(invalid(
                format!("Invalid export_animation_mode '{other}'"),
                "Use ACTIONS, NLA_TRACKS, ACTIVE_ACTIONS or SCENE.",
            ));
        }
    };
    let animation_mode_explicit = params
        .get("export_animation_mode")
        .is_some_and(|value| !value.is_null());
    let image_format = text(params, "export_image_format")?
        .unwrap_or("AUTO")
        .to_ascii_uppercase();
    match image_format.as_str() {
        "AUTO" | "JPEG" | "WEBP" | "KTX2" => {}
        other => {
            return Err(invalid(
                format!("Unsupported export_image_format '{other}'"),
                "Use AUTO, JPEG, WEBP or KTX2.",
            ));
        }
    }
    let materials = match params.get("export_materials") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => match value.to_ascii_uppercase().as_str() {
            "NONE" => false,
            "EXPORT" | "PLACEHOLDER" | "" => true,
            other => {
                return Err(invalid(
                    format!("Invalid export_materials '{other}'"),
                    "Use EXPORT, PLACEHOLDER or NONE.",
                ));
            }
        },
        Some(_) => {
            return Err(invalid(
                "export_materials must be a string or boolean",
                "Use EXPORT, PLACEHOLDER or NONE.",
            ));
        }
    };
    let copyright = text(params, "export_copyright")?
        .map(str::to_owned)
        .filter(|value| !value.is_empty());
    Ok(GltfParams {
        mesh_edges: flag(params, "use_mesh_edges", false)?,
        y_up: flag(params, "export_yup", true)?,
        cameras: flag(params, "export_cameras", true)?,
        lights: flag(params, "export_lights", true)?,
        extras: flag(params, "export_extras", false)?,
        attributes: flag(params, "export_attributes", false)?,
        vertex_color,
        vertex_color_name: text(params, "export_vertex_color_name")?
            .map(str::to_owned)
            .filter(|value| !value.is_empty()),
        all_vertex_colors: flag(params, "export_all_vertex_colors", true)?,
        animation_mode,
        animation_mode_explicit,
        force_sampling: flag(params, "export_force_sampling", false)?,
        image_format,
        tangents: flag(params, "export_tangents", true)?,
        texcoords: flag(params, "export_texcoords", true)?,
        normals: flag(params, "export_normals", true)?,
        materials,
        copyright,
        pointer_animation: flag(params, "export_pointer_animation", false)?,
    })
}

fn apply_linked_staging(scene: &mut ba_scene_graph::Scene) {
    use std::collections::HashMap;
    let mut link_bindings: HashMap<String, Vec<(usize, ba_scene_graph::Id)>> = HashMap::new();
    let mut uv_bindings: HashMap<String, ([u8; 32], Vec<[f32; 2]>)> = HashMap::new();
    let mut neutral_hash: Option<ba_scene_graph::H> = None;

    for blob in scene.assets.0.values() {
        if blob.starts_with(b"BALINK01") && blob.len() >= 40 {
            if let Ok(nh) = blob[8..40].try_into() {
                neutral_hash = Some(nh);
            }
            let mut pos = 40usize;
            while pos + 4 <= blob.len() {
                let nlen = u32::from_le_bytes(blob[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4;
                if pos + nlen + 20 > blob.len() {
                    break;
                }
                if let Ok(nm) = std::str::from_utf8(&blob[pos..pos + nlen]) {
                    let sidx =
                        u32::from_le_bytes(blob[pos + nlen..pos + nlen + 4].try_into().unwrap())
                            as usize;
                    let mid: ba_scene_graph::Id =
                        blob[pos + nlen + 4..pos + nlen + 20].try_into().unwrap();
                    link_bindings
                        .entry(nm.to_owned())
                        .or_default()
                        .push((sidx, mid));
                }
                pos += nlen + 20;
            }
        } else if blob.starts_with(b"BALUV001") && blob.len() >= 44 {
            let topo: [u8; 32] = blob[8..40].try_into().unwrap();
            let nlen = u32::from_le_bytes(blob[40..44].try_into().unwrap()) as usize;
            if 44 + nlen <= blob.len()
                && let Ok(nm) = std::str::from_utf8(&blob[44..44 + nlen])
            {
                let raw = &blob[44 + nlen..];
                if raw.len().is_multiple_of(8) {
                    let mut uvs = Vec::with_capacity(raw.len() / 8);
                    for chunk in raw.as_chunks::<8>().0 {
                        let u = f32::from_le_bytes(chunk[0..4].try_into().unwrap());
                        let v = f32::from_le_bytes(chunk[4..8].try_into().unwrap());
                        uvs.push([u, v]);
                    }
                    uv_bindings.insert(nm.to_owned(), (topo, uvs));
                }
            }
        }
    }

    if link_bindings.is_empty() && uv_bindings.is_empty() {
        return;
    }

    let entity_ids: Vec<ba_scene_graph::Id> = scene.entities.keys().copied().collect();
    for eid in entity_ids {
        let (ename, geom_id, cur_override) = {
            let ent = &scene.entities[&eid];
            if ent.geometry == [0; 16] || ent.name == ba_scene_graph::NULL {
                continue;
            }
            let Some(nb) = scene.resources.bytes(ent.name) else {
                continue;
            };
            let Some(nm) = scene::resource_name(Some(nb)) else {
                continue;
            };
            (nm, ent.geometry, ent.override_slots)
        };

        if let Some((topo, uvs)) = uv_bindings.get(&ename)
            && let Some(mesh) = scene.meshes.get(&geom_id)
            && mesh.uv.is_empty()
            && uvs.len() == mesh.indices.len() * 3
        {
            let idx_bytes: Vec<u8> = mesh
                .indices
                .iter()
                .flatten()
                .copied()
                .flat_map(u32::to_le_bytes)
                .collect();
            let actual =
                ba_scene_graph::wire::slab_hash(13, 9, 12, mesh.indices.len() as u64, &idx_bytes);
            if &actual == topo {
                let mut cloned = mesh.clone();
                cloned.uv = uvs.clone().into();
                let mut new_gid = eid;
                new_gid[0] ^= 0xA5;
                new_gid[15] ^= 0x5A;
                scene.meshes.insert(new_gid, cloned);
                if let Some(ent) = scene.entities.get_mut(&eid) {
                    ent.geometry = new_gid;
                }
            }
        }

        let geom_id = scene.entities[&eid].geometry;
        if let Some(binds) = link_bindings.get(&ename)
            && let Some(mesh) = scene.meshes.get(&geom_id)
        {
            let max_slot = binds.iter().map(|(i, _)| *i).max().unwrap_or(0);
            let mut slots: Vec<ba_scene_graph::Id> = if cur_override != ba_scene_graph::NULL
                && let Some(bytes) = scene.resources.bytes(cur_override)
            {
                bytes.as_chunks::<16>().0.to_vec()
            } else {
                mesh.slots.clone()
            };
            if slots.len() <= max_slot {
                slots.resize(max_slot + 1, [0; 16]);
                let mut cloned = mesh.clone();
                cloned.slots.resize(max_slot + 1, [0; 16]);
                let mut new_gid = geom_id;
                new_gid[1] ^= 0x3C;
                scene.meshes.insert(new_gid, cloned);
                if let Some(ent) = scene.entities.get_mut(&eid) {
                    ent.geometry = new_gid;
                }
            }
            for &(sidx, mid) in binds {
                let cur = slots[sidx];
                let is_neutral = cur == [0; 16]
                    || scene.materials.get(&cur).is_some_and(|g| {
                        if let Some(nh) = neutral_hash
                            && let Ok(gh) = scene.resources.material(g)
                        {
                            gh == nh
                        } else {
                            g.links.is_empty() && g.nodes.len() <= 2
                        }
                    });
                if is_neutral {
                    slots[sidx] = mid;
                }
            }
            let flat: Vec<u8> = slots.into_iter().flatten().collect();
            if let Ok(ov_h) = scene.resources.raw(1, flat)
                && let Some(ent) = scene.entities.get_mut(&eid)
            {
                ent.override_slots = ov_h;
            }
        }
    }
}

fn bsg_from_authored(
    authored: &ba_blend::mesh::Mesh,
    existing_slots: &[ba_scene_graph::Id],
) -> ba_scene_graph::Mesh {
    let positions: Vec<[f32; 3]> = authored.positions.clone();
    let mut indices = Vec::new();
    let mut tri_material = Vec::new();
    let mut normals = Vec::new();
    let mut uv = Vec::new();
    let has_uv = !authored.uvs.is_empty() && authored.uvs.len() == authored.corner_verts.len();
    let face_count = authored.face_offsets.len().saturating_sub(1);
    for f in 0..face_count {
        let start = authored.face_offsets[f].max(0) as usize;
        let end = authored.face_offsets[f + 1].max(0) as usize;
        if end < start + 3 || end > authored.corner_verts.len() {
            continue;
        }
        let mat = authored
            .material_indices
            .get(f)
            .copied()
            .unwrap_or(0)
            .max(0) as u32;
        for k in 1..(end - start - 1) {
            let c0 = start;
            let c1 = start + k;
            let c2 = start + k + 1;
            let v0 = authored.corner_verts[c0] as u32;
            let v1 = authored.corner_verts[c1] as u32;
            let v2 = authored.corner_verts[c2] as u32;
            if v0 == v1 || v1 == v2 || v0 == v2 {
                continue;
            }
            indices.push([v0, v1, v2]);
            tri_material.push(mat);
            let p0 = glam::Vec3::from_array(positions[v0 as usize]);
            let p1 = glam::Vec3::from_array(positions[v1 as usize]);
            let p2 = glam::Vec3::from_array(positions[v2 as usize]);
            let n = (p1 - p0).cross(p2 - p0).normalize_or_zero().to_array();
            normals.extend([n, n, n]);
            if has_uv {
                uv.push(authored.uvs[c0]);
                uv.push(authored.uvs[c1]);
                uv.push(authored.uvs[c2]);
            }
        }
    }
    let tri_flags = vec![0u8; indices.len()];
    ba_scene_graph::Mesh {
        positions: positions.into(),
        indices: indices.into(),
        normals: normals.into(),
        corner_normals: true,
        uv: uv.into(),
        tri_material: tri_material.into(),
        tri_flags: tri_flags.into(),
        attrs: Vec::new(),
        slots: existing_slots.to_vec(),
        author_topology: ba_scene_graph::NULL,
        deform: ba_scene_graph::NULL,
    }
}

struct StagedGlb {
    file: tempfile::TempPath,
    draft: ba_core::glb::FileDraft,
    written: Vec<String>,
    node_ids: Vec<Id>,
    mesh_nodes: Vec<(usize, Id)>,
    variants: Vec<VariantMesh>,
}

struct VariantMesh {
    mesh: usize,
    slots: BTreeSet<u32>,
    variants: Map<String, Value>,
}

fn attach_variants(json: &mut Value, variants: Vec<VariantMesh>) -> bool {
    if variants.is_empty() {
        return false;
    }
    const EXTENSION: &str = "KHR_materials_variants";
    let materials: HashMap<_, _> = json["materials"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, material)| material["name"].as_str().map(|name| (name.to_owned(), i)))
        .collect();
    let mut names = Vec::new();
    for variant_mesh in variants {
        for (primitive, slot) in variant_mesh.slots.into_iter().enumerate() {
            let mut mapping = BTreeMap::<usize, Vec<usize>>::new();
            for (name, slots) in &variant_mesh.variants {
                let Some(material) = slots.get(slot as usize).and_then(Value::as_str).and_then(|name| materials.get(name)) else {
                    continue;
                };
                let variant = names.iter().position(|v| v == name).unwrap_or_else(|| {
                    names.push(name.clone());
                    names.len() - 1
                });
                mapping.entry(*material).or_default().push(variant);
            }
            if !mapping.is_empty() {
                let mappings: Vec<_> = mapping.into_iter()
                    .map(|(material, variants)| json!({"material": material, "variants": variants}))
                    .collect();
                    if let Some(mesh) = json["nodes"][variant_mesh.mesh]["mesh"].as_u64() {
                    json["meshes"][mesh as usize]["primitives"][primitive]["extensions"][EXTENSION] =
                        json!({"mappings": mappings});
                }
            }
        }
    }
    if names.is_empty() {
        return false;
    }
    json["extensions"][EXTENSION] = json!({"variants": names.into_iter().map(|name| json!({"name":name})).collect::<Vec<_>>()});
    gltf::add_extension_used(json, EXTENSION);
    true
}

fn free_geometry_id(meshes: &BTreeMap<Id, ba_scene_graph::Mesh>, seed: Id) -> Id {
    let mut id = u128::from_le_bytes(seed);
    while meshes.contains_key(&id.to_le_bytes()) {
        id = id.wrapping_add(1);
    }
    id.to_le_bytes()
}

/// Write geometry beside the destination, retaining the emitted node identities.
fn stage_glb(
    engine: &NativeEngine,
    objects: &scene::ObjectIndex,
    files: &dyn super::files::FileHost,
    wanted: Option<&HashSet<String>>,
    apply_modifiers: bool,
    destination: &Path,
    warnings: &mut Vec<String>,
    params: &GltfParams,
    deform: &mut deform::Deformations,
    qa: bool,
) -> Result<StagedGlb, CommandError> {
    let error = |e: anyhow::Error| failed(format!("glTF export failed: {e:#}"));
    let snapshot = engine.snapshot();
    let name_of = |name| {
        (name != ba_scene_graph::NULL)
            .then(|| scene::resource_name(snapshot.bytes(name)))
            .flatten()
            .unwrap_or_default()
    };
    let mut scene = ba_core::scene::rebuild(&snapshot).map_err(error)?;
    let material_ids = engine.material_frame_ids().unwrap_or_default();
    apply_linked_staging(&mut scene);
    if let Some(wanted) = wanted {
        scene
            .entities
            .retain(|_, entity| wanted.contains(&name_of(entity.name)));
        let kept = &scene.entities;
        scene
            .cameras
            .retain(|_, camera| kept.contains_key(&camera.entity));
        scene
            .lights
            .retain(|_, light| kept.contains_key(&light.entity));
    }
    let mut posed = HashMap::new();
    // Use the current frame's visibility, identity and transform, replacing
    // only the chosen mesh's geometry with its private bind evaluation.
    for (&id, d) in &mut deform.meshes {
        if let Some(entity) = scene.entities.get_mut(&id)
            && let Some(mesh) = d.bind.take()
        {
            if let Some(current) = scene.meshes.get(&entity.geometry)
                && current.indices == mesh.indices
                && current.positions.len() == mesh.positions.len()
            {
                posed.insert(id, current.positions.clone());
            }
            entity.geometry = free_geometry_id(&scene.meshes, id);
            scene.meshes.insert(entity.geometry, mesh);
        }
    }
    // The evaluated frame carries a mesh's material slot table; a script that
    // appends a material to the mesh data leaves the object's slot table alone,
    // so keep the written mesh's slots in step with the authored datablocks.
    let entity_ids: Vec<ba_scene_graph::Id> = scene.entities.keys().copied().collect();
    let mut replacements = HashMap::new();
    for eid in entity_ids {
        let (geom, ename) = {
            let entity = &scene.entities[&eid];
            (entity.geometry, name_of(entity.name))
        };
        if geom == [0; 16] || ename.is_empty() {
            continue;
        }
        let Some(object) = objects.get(&ename) else {
            continue;
        };
        if !apply_modifiers
            && !deform.meshes.contains_key(&eid)
            && let Ok(Some(data)) = engine.ptr(object, "data")
            && let Some(existing) = scene.meshes.get(&geom)
        {
            let key = (geom, data);
            let replacement = if let Some(&id) = replacements.get(&key) {
                Some(id)
            } else if let Ok(authored) = engine.mesh_read(object) {
                let base = bsg_from_authored(&authored, &existing.slots);
                let id = free_geometry_id(&scene.meshes, eid);
                scene.meshes.insert(id, base);
                replacements.insert(key, id);
                Some(id)
            } else {
                None
            };
            if let Some(id) = replacement {
                scene.entities.get_mut(&eid).unwrap().geometry = id;
            }
        }
        let geom = scene.entities[&eid].geometry;
        let Ok(slots) = engine.material_slots(object) else {
            continue;
        };
        if slots.is_empty() {
            continue;
        }
        let Some(mesh) = scene.meshes.get(&geom) else {
            continue;
        };
        let existing = &mesh.slots;
        let mut resolved = Vec::with_capacity(slots.len());
        for (index, slot) in slots.into_iter().enumerate() {
            let fallback = existing.get(index).copied().unwrap_or([0; 16]);
            let id = slot
                .and_then(|handle| engine.value(handle).ok())
                .and_then(|material| material_ids.get(material.id_name()).copied())
                .filter(|id| scene.materials.contains_key(id))
                .unwrap_or(fallback);
            resolved.push(id);
        }
        if mesh.slots != resolved {
            // A slot can be linked to an object rather than its mesh data.
            if mesh.slots.len() == resolved.len() {
                let flat = resolved.into_iter().flatten().collect();
                let slots = scene.resources.raw(1, flat).map_err(|e| failed(e.to_string()))?;
                scene.entities.get_mut(&eid).unwrap().override_slots = slots;
            } else {
                let mut replacement = mesh.clone();
                replacement.slots = resolved;
                let id = free_geometry_id(&scene.meshes, eid);
                scene.meshes.insert(id, replacement);
                let entity = scene.entities.get_mut(&eid).unwrap();
                entity.geometry = id;
                entity.override_slots = ba_scene_graph::NULL;
            }
        }
    }
    let mut line_notes = HashMap::new();
    if params.mesh_edges {
        for (&id, entity) in &scene.entities {
            if entity.visibility == 0 && entity.flags & 1 == 0 {
                continue;
            }
            let name = name_of(entity.name);
            let Some(object) = objects.get(&name) else { continue };
            let Some(read) = engine.object_polygon_mesh_in(
                object, apply_modifiers, warnings, None,
            )? else { continue };
            let mesh = read.mesh;
            let mut used = vec![false; mesh.edges.len()];
            for &edge in &mesh.corner_edges {
                if let Some(slot) = used.get_mut(edge as usize) {
                    *slot = true;
                }
            }
            let edges: Vec<_> = mesh.edges.iter().zip(used).filter_map(|(edge, used)| {
                (!used).then_some(edge.map(|v| v as u32))
            }).collect();
            if !edges.is_empty() {
                let positions = Arc::try_unwrap(mesh).map_or_else(|mesh| mesh.positions.clone(), |mesh| mesh.positions);
                line_notes.insert(id, ba_core::glb::LineNote { positions, edges });
            }
        }
        for &id in line_notes.keys() {
            if scene.entities[&id].geometry == [0; 16] {
                let geometry = free_geometry_id(&scene.meshes, id);
                scene.meshes.insert(geometry, ba_scene_graph::Mesh::default());
                scene.entities.get_mut(&id).unwrap().geometry = geometry;
            }
        }
    }
    // ba_core emits all mesh nodes in entity order, then all optics in entity order.
    let mut written = Vec::new();
    let mut node_ids = Vec::new();
    let mut mesh_nodes = Vec::new();
    let mut optics = Vec::new();
    let mut variants = Vec::new();
    let cameras: HashSet<_> = scene.cameras.values().map(|c| c.entity).collect();
    let lights: HashSet<_> = scene.lights.values().map(|l| l.entity).collect();
    let mut variant_names = None;
    for entity in scene.entities.values() {
        if entity.visibility == 0 && entity.flags & 1 == 0 {
            continue;
        }
        let name = name_of(entity.name);
        let drawn = scene.meshes.get(&entity.geometry)
            .filter(|mesh| !mesh.indices.is_empty() || line_notes.contains_key(&entity.id));
        let optic = if cameras.contains(&entity.id) { params.cameras }
            else { params.lights && lights.contains(&entity.id) };
        if let Some(mesh) = drawn {
            let index = node_ids.len();
            node_ids.push(entity.id);
            if deform.meshes.contains_key(&entity.id) {
                mesh_nodes.push((index, entity.id));
            }
            if params.materials
                && let Some(object) = objects.get(&name)
                && let Ok(Some(data)) = engine.ptr(object, "data")
                && let Ok(properties) = super::variants::read_mesh(engine, data, &mut variant_names)
                && !properties.is_empty()
            {
                let mut slots: BTreeSet<_> = mesh.tri_material.iter().copied().collect();
                if slots.is_empty() {
                    slots.insert(0);
                }
                variants.push(VariantMesh { mesh: index, slots, variants: properties });
            }
        }
        if optic {
            optics.push(entity.id);
        }
        if (drawn.is_some() || optic) && !name.is_empty() {
            written.push(name);
        }
    }
    node_ids.extend(optics);
    if params.lights {
        for light in scene.lights.values() {
            if light.kind == 4
                && let Some(ent) = scene.entities.get(&light.entity)
                && (ent.visibility != 0 || ent.flags & 1 != 0)
            {
                let lname = name_of(ent.name);
                warnings.push(format!(
                    "light '{lname}': AREA lights have no KHR_lights_punctual equivalent; exported transform node only"
                ));
            }
        }
    }
    let (mut entities, uv_names, active_uv) =
        build_entity_notes(engine, objects, &scene, &name_of, params, warnings)?;
    for (id, lines) in line_notes {
        entities.entry(id).or_default().mesh.get_or_insert_with(MeshNote::default).lines = Some(lines);
    }
    for &(_, id) in &mesh_nodes {
        let Some(d) = deform.meshes.get_mut(&id) else { continue; };
        let note = &mut entities.entry(id).or_default().mesh.get_or_insert_with(MeshNote::default).deformation;
        note.posed = posed.remove(&id).map_or_else(Vec::new, |positions| positions.into_vec());
        note.influences = std::mem::take(&mut d.weights);
        note.morphs = d.morphs.iter_mut().map(|m| std::mem::take(&mut m.offsets)).collect();
    }
    let notes = if params.materials {
        material_notes(
            engine,
            &material_ids,
            files,
            &uv_names,
            active_uv,
            params.extras,
            &params.image_format,
            engine.file_path().as_str(),
            warnings,
        )?
    } else {
        MaterialNotes::new()
    };
    let scene_extras = params
        .extras
        .then(|| {
            engine
                .active_scene()
                .ok()
                .and_then(|scene| collect_extras(engine, scene))
        })
        .flatten();
    let options = ExportOptions {
        local_meshes: !qa,
        y_up: params.y_up,
        cameras: params.cameras,
        lights: params.lights,
        extras: params.extras,
        texcoords: params.texcoords,
        normals: params.normals,
        tangents: params.tangents,
        materials: params.materials,
        copyright: params.copyright.clone(),
        scene_extras,
    };
    let file = stage_beside(destination)?;
    let draft = ba_core::glb::file_draft(&scene, &file, notes, entities, options, qa)
        .map_err(error)?;
    Ok(StagedGlb { file, draft, written, node_ids, mesh_nodes, variants })
}

fn violations(receipt: &Value, budget: &Map<String, Value>, contributors: &gltf::Contributors) -> Vec<Value> {
    ["triangles", "primitives", "materials", "textures", "max_texture_edge", "texture_bytes", "total_bytes"]
        .into_iter()
        .filter_map(|limit| {
            let (max, actual) = (budget.get(limit)?.as_u64()?, receipt[limit].as_u64()?);
            if actual <= max {
                return None;
            }
            let mut entry = json!({"limit": limit, "max": max, "actual": actual});
            if let Some(top) = contributors.get(limit) {
                entry["top"] = json!(top);
            }
            Some(entry)
        })
        .collect()
}

/// Follow an existing chain of links, never create what a dangling one names.
fn dangling(ctx: &NativeContext<'_>, path: &Path) -> Result<(), CommandError> {
    let given = ctx.files.locate(path)?;
    if given.is_symlink() && !given.exists() {
        return Err(failed(format!(
            "'{}' is a symbolic link to nothing; export to its target or remove it",
            given.display()
        )));
    }
    Ok(())
}

/// Where a sidecar of `path` goes. It must be a file of its own.
fn sidecar(
    ctx: &NativeContext<'_>,
    path: &Path,
    extension: &str,
) -> Result<(std::path::PathBuf, String), CommandError> {
    let beside = path.with_extension(extension);
    let name = beside
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    dangling(ctx, &beside)?;
    let destination = ctx.files.destination(&beside)?;
    if same_file(&destination, path) {
        return Err(invalid(
            format!("'{}' is a link to the export's own file", beside.display()),
            "Remove the link, or export under another name.",
        ));
    }
    Ok((destination, name))
}

fn stage_encoded<T>(
    path: &Path,
    write: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> std::io::Result<T>,
) -> Result<(Output, u64, T), CommandError> {
    use std::io::Write as _;
    let staged = stage_beside(path)?;
    let io = |e| failed(format!("Cannot write '{}': {e}", path.display()));
    let mut out = std::io::BufWriter::with_capacity(128 * 1024, std::fs::File::create(&staged).map_err(io)?);
    let info = write(&mut out).map_err(io)?;
    out.flush().map_err(io)?;
    let len = out.get_ref().metadata().map_err(io)?.len();
    Ok((Output { path: path.to_owned(), data: Payload::Staged(staged) }, len, info))
}

pub fn asset_export(ctx: &mut NativeContext<'_>, params: &Value) -> Result<Value, CommandError> {
    export(ctx, params, false)
}

pub fn export_glb(ctx: &mut NativeContext<'_>, params: &Value) -> Result<Value, CommandError> {
    export(ctx, params, true)
}

fn export(ctx: &mut NativeContext<'_>, params: &Value, qa: bool) -> Result<Value, CommandError> {
    let started = Instant::now();
    let path_text = required_text(
        params,
        "path",
        "Pass the absolute file path, e.g. {\"path\": \"/tmp/hero.glb\"}.",
    )?;
    if !qa {
        dangling(ctx, Path::new(path_text))?;
    }
    let path = ctx.files.destination(Path::new(path_text))?;
    if qa && crate::file_rollback::in_place(&path) {
        return Err(failed(format!("'{}' has more than one name (a hard link)", path.display())));
    }
    if qa && Format::from_path(&path) != Some(Format::Glb) {
        return Err(invalid(
            "export.glb needs a .glb destination",
            "Pass path ending in .glb.",
        ));
    }
    let (format, separate_images) = resolve_format(params, &path)?;
    let is_gltf = matches!(format, Format::Glb | Format::Gltf);
    let policy = policy(params, is_gltf)?;
    let selection = Selection {
        objects: names(params, "objects")?,
        selected_only: flag(params, "selected_only", false)?,
        apply_modifiers: flag(params, "apply_modifiers", true)?,
    };
    let animations = match params.get("export_animations") {
        None | Some(Value::Null) => None,
        Some(_) => Some(flag(params, "export_animations", true)?),
    };
    let range = (frame(params, "frame_start")?, frame(params, "frame_end")?);
    let ranged = range.0.is_some() || range.1.is_some();
    // A bound left out is the scene's.
    let span = {
        let scene = ctx.engine.active_scene()?;
        let of = |key: &str, fallback: i64| {
            let stored = ctx.engine.get_json(scene, key).ok();
            stored.and_then(|v| v.as_i64()).unwrap_or(fallback)
        };
        let start = range.0.unwrap_or_else(|| of("frame_start", 1));
        let end = range.1.unwrap_or_else(|| of("frame_end", 250));
        (start, end)
    };
    if ranged && span.0 > span.1 {
        return Err(invalid(
            format!("frame_start {} is after frame_end {}", span.0, span.1),
            "Pass frame_start <= frame_end.",
        ));
    }
    if !selection.objects.is_empty() && selection.selected_only {
        return Err(invalid(
            "Pass either objects or selected_only, not both",
            "objects exports exactly the listed objects; selected_only exports the current selection.",
        ));
    }
    if ranged && animations == Some(false) {
        return Err(invalid(
            "frame_start/frame_end need export_animations",
            "Omit export_animations (a frame range turns it on) or drop the frame range for a static export.",
        ));
    }
    let has_actions = !ctx.engine.items(Kind::Action).is_empty();
    let animate = !qa
        && match animations {
            Some(v) => v,
            None => ranged || ((is_gltf || format == Format::Fbx) && has_actions),
        };
    let compression = text(params, "gltf_compression")?.unwrap_or("none");
    if !matches!(compression, "none" | "meshopt" | "draco") {
        return Err(invalid(
            "Invalid gltf_compression",
            "Use none, meshopt or draco.",
        ));
    }
    if compression != "none" && !is_gltf {
        return Err(invalid(
            "gltf_compression needs a glTF file",
            "Export to .glb or .gltf, or omit gltf_compression.",
        ));
    }
    if animate && format == Format::Stl {
        return Err(invalid(
            "stl files hold no animation",
            "Omit export_animations and frame_start/frame_end, or export to glb/gltf, fbx, usd, abc or obj.",
        ));
    }
    if matches!(format, Format::Usd | Format::Abc) && !selection.apply_modifiers {
        return Err(invalid(
            format!(
                "The {} exporter always writes modifier results",
                format.name()
            ),
            "Omit apply_modifiers, or export to glb/gltf, fbx, obj or stl to keep modifiers unapplied.",
        ));
    }
    ctx.engine.depsgraph_update()?;
    if format == Format::Abc {
        return super::alembic::export(ctx, path, params, &selection);
    }
    let wanted = scene::wanted(ctx.engine, &selection)?;

    let path_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if animate && !is_gltf && !matches!(format, Format::Fbx | Format::Obj | Format::Usd) {
        return Err(unsupported(
            format!(
                "The native {} writer exports the current frame only",
                format.name()
            ),
            "Omit export_animations and frame_start/frame_end to export the current frame, or export to .glb, .gltf, .fbx or .obj.",
        ));
    }
    if animate && span.0 > span.1 {
        return Err(invalid(
            format!("The scene's frame range {} to {} is empty", span.0, span.1),
            "Pass frame_start and frame_end.",
        ));
    }
    let mut warnings = Vec::new();
    if is_gltf {
        scene::append_warnings(&mut warnings, ctx.engine.warnings());
    }
    // These formats write the current geometry, not its skin.
    if matches!(format, Format::Obj | Format::Stl | Format::Ply) {
        for name in scene::object_names(ctx.engine) {
            let chosen = wanted.as_ref().is_none_or(|wanted| wanted.contains(&name));
            let rigged = chosen
                && ctx.engine.find(Kind::Object, &name).is_ok_and(|object| {
                    ctx.engine.modifiers(object).is_ok_and(|modifiers| {
                        modifiers.iter().any(|&modifier| {
                            ctx.engine.modifier_kind(modifier).is_ok_and(|kind| kind == "ARMATURE")
                        })
                    })
                });
            if rigged {
                warnings.push(format!(
                    "'{name}': its skin is not exported; the mesh is written in its current pose"
                ));
            }
        }
    }
    if !qa && animations.is_none() && !animate && has_actions {
        warnings.push("animation is not exported: the native writer writes the current frame".into());
    }

    let mut result = Map::new();
    let mut outputs = Vec::new();
    let bytes;
    let mut objects;
    if is_gltf {
        let gltf_params = parse_gltf_params(params)?;
        let object_index = scene::ObjectIndex::new(ctx.engine);
        let mut deformation = deform::collect(ctx.engine, &object_index, wanted.as_ref(), selection.apply_modifiers, &mut warnings)?;
        let camera_fovs = gltf_params.cameras && gltf_params.pointer_animation;
        // Bare frame bounds still request a baked slice; glTF's default mode
        // without a range is ACTIONS, as in Blender.
        let mode = animate.then_some(if !gltf_params.animation_mode_explicit && ranged {
            animation::AnimationMode::Scene
        } else {
            gltf_params.animation_mode
        });
        let samples = if mode == Some(animation::AnimationMode::Scene) {
            deformation.sample(ctx.engine, span, camera_fovs, &mut warnings)?
        } else {
            Vec::new()
        };
        let checkpoint = if !flag(params, "export_current_frame", true)? && ctx.engine.frame() != 0 {
            Some(ctx.engine.checkpoint())
        } else {
            None
        };
        let staged_result = (|| {
            if checkpoint.is_some() {
                ctx.engine.frame_set(0)?;
            }
            stage_glb(
                ctx.engine,
                &object_index,
                &*ctx.files,
                wanted.as_ref(),
                selection.apply_modifiers,
                &path,
                &mut warnings,
                &gltf_params,
                &mut deformation,
                qa,
            )
        })();
        if let Some(checkpoint) = checkpoint {
            ctx.engine.restore(&checkpoint)?;
        }
        let StagedGlb { file: staged, draft, written, mesh_nodes, node_ids, variants } = staged_result?;
        let ba_core::glb::FileDraft { text, bin: base, bin_len: mut base_len, stats } = draft;
        let stage = |text, base_len, bin: &[u8]| {
            let len = gltf::write_staged_glb(&staged, text, &base, base_len, bin)
                .map_err(|e| failed(format!("Could not write the exported glTF: {e}")))?;
            Ok::<_, CommandError>((staged, len))
        };
        objects = written;
        if qa && objects.iter().any(|name| {
            object_index.get(name).is_some_and(|object| {
                ba_core::blend_bridge::object_has_export_animation(ctx.engine.document(), object.old())
            })
        }) {
            warnings.push(ba_core::blend_bridge::STATIC_GLB_ANIMATION_WARNING.into());
        }
        if mesh_nodes.is_empty() && variants.is_empty() && let Some(stats) = stats {
            if !stats.has_triangles() {
                return Err(failed("GLB export: no triangles in exported scene"));
            }
            let (staged, len) = stage(text, base_len, &[])?;
            let mut report = stats.report(&path, len);
            if !warnings.is_empty() {
                report["warnings"] = json!(warnings);
            }
            ctx.files.publish(vec![Output {
                path,
                data: Payload::Staged(staged),
            }])?;
            return Ok(report);
        }
        let read_back = |e: String| failed(format!("Could not read back the exported glTF: {e}"));
        let mut json: Value = serde_json::from_slice(&text).map_err(|e| read_back(e.to_string()))?;
        // Only operations that rewrite existing views need the entire BIN in
        // memory. Plain and animated GLB exports leave geometry on disk.
        let mut bin = if format == Format::Gltf || policy.max_texture_edge.is_some() || compression != "none" {
            gltf::read_bin(&base, 0..std::mem::take(&mut base_len)).map_err(read_back)?
        } else {
            Vec::new()
        };
        let edited_text = |json| serde_json::to_vec(json)
            .map_err(|e| failed(format!("Could not write the exported glTF: {e}")));
        // Textures are resized before the geometry is compressed: a
        // compressed file's views cannot be moved.
        let mut rewritten = !mesh_nodes.is_empty();
        if animate || rewritten {
            let animated = if mode == Some(animation::AnimationMode::NlaTracks) {
                animation::write_nla(ctx.engine, &object_index, &mut json, &mut bin, base_len, &mut deformation,
                    &mesh_nodes, &node_ids, gltf_params.y_up, camera_fovs, gltf_params.force_sampling, &mut warnings)?
            } else {
                animation::write(
                    ctx.engine, &mut json, &mut bin, base_len, &deformation, &mesh_nodes,
                    &node_ids, &samples, mode, gltf_params.force_sampling, ranged.then_some(span), &object_index, gltf_params.y_up, &mut warnings,
                )?
            };
            rewritten |= animated;
            if !animated && (animations == Some(true) || ranged)
                && matches!(mode, Some(animation::AnimationMode::Actions | animation::AnimationMode::Scene))
            {
                warnings.push(format!(
                    "no object moves or deforms between frames {} and {}: no animation was written",
                    span.0, span.1
                ));
            }
        }
        rewritten |= attach_variants(&mut json, variants);
        if let Some(stats) = stats {
            let (staged, len) = stage(edited_text(&json)?, base_len, &bin)?;
            let mut report = stats.report(&path, len);
            if !warnings.is_empty() {
                report["warnings"] = json!(warnings);
            }
            ctx.files.publish(vec![Output { path, data: Payload::Staged(staged) }])?;
            return Ok(report);
        }
        if let Some(edge) = policy.max_texture_edge {
            let resized =
                gltf::cap_textures(&mut json, &mut bin, edge as u32).map_err(|e| {
                    failed(format!("max_texture_edge: {e}"))
                        .with_hint("Nothing was written. Omit max_texture_edge for this file.")
                })?;
            rewritten |= resized > 0;
        }
        if compression != "none" && !bin.is_empty() {
            match compression {
                "draco" => draco::compress(&mut json, &mut bin, params),
                _ => meshopt::compress(&mut json, &mut bin),
            }
            .map_err(|e| failed(format!("glTF {compression} compression failed: {e}")))?;
            bin.resize(bin.len().next_multiple_of(4), 0);
            json["buffers"][0]["byteLength"] = json!(bin.len());
            rewritten = true;
        }
        let (mut receipt, contributors) = gltf::measure(
            &json,
            |range| {
                let outside = || "image lies outside the binary chunk".to_string();
                if base_len == 0 {
                    bin.get(range).map(std::borrow::Cow::Borrowed).ok_or_else(outside)
                } else if range.end <= base_len {
                    gltf::read_bin(&base, range)
                        .map(std::borrow::Cow::Owned)
                } else {
                    Err(outside())
                }
            },
            policy.budget.as_ref(),
        ).map_err(read_back)?;
        let (file_bytes, total) = if format == Format::Glb {
            let (staged, len) = stage(if rewritten { edited_text(&json)? } else { text }, base_len, &bin)?;
            outputs.push(Output {
                path: path.clone(),
                data: Payload::Staged(staged),
            });
            (len, len)
        } else {
            let (bin_path, bin_name) = sidecar(ctx, &path, "bin")?;
            let image_sidecars =
                separate_images.then(|| path.file_name().unwrap_or_default().to_string_lossy());
            let files = gltf::split(json, bin, &bin_name, image_sidecars.as_deref())
                .map_err(read_back)?;
            let size = files.text.len() as u64;
            let mut total = size + files.bin.len() as u64;
            outputs.push(Output::bytes(path.clone(), files.text));
            if !files.bin.is_empty() {
                outputs.push(Output::bytes(bin_path, files.bin));
            }
            for (name, data) in files.images {
                let image_path = path.with_file_name(name);
                dangling(ctx, &image_path)?;
                let destination = ctx.files.destination(&image_path)?;
                if outputs.iter().any(|out| same_file(&out.path, &destination)) {
                    return Err(failed(format!("'{}' names another output of this export", image_path.display())));
                }
                total += data.len() as u64;
                outputs.push(Output::bytes(destination, data));
            }
            (size, total)
        };
        receipt["total_bytes"] = json!(total);
        if let Some(budget) = &policy.budget {
            let over = violations(&receipt, budget, &contributors);
            if !over.is_empty() {
                let summary: Vec<String> = over
                    .iter()
                    .map(|v| {
                        format!(
                            "{} {} > {}",
                            v["limit"].as_str().unwrap_or(""),
                            v["actual"],
                            v["max"]
                        )
                    })
                    .collect();
                return Err(invalid(
                    format!("Export over budget: {}", summary.join("; ")),
                    "Nothing was written. Reduce what details.violations lists, or raise the limits.",
                )
                .with_details(json!({"violations": over, "gltf": receipt})));
            }
        }
        bytes = file_bytes;
        result.insert("gltf".into(), receipt);
    } else {
        let mut deform = if matches!(format, Format::Fbx | Format::Usd) {
            let objects = scene::ObjectIndex::new(ctx.engine);
            let mut deform = deform::collect(ctx.engine, &objects, wanted.as_ref(), selection.apply_modifiers, &mut warnings)?;
            if format == Format::Fbx {
                deform.collect_fbx_rigs(ctx.engine, &objects, wanted.as_ref())?;
            }
            deform
        } else {
            deform::Deformations::default()
        };
        let (fbx_actions, fbx_nla) = if format == Format::Fbx && animate && !ranged {
            (flag(params, "bake_anim_use_all_actions", true)?, flag(params, "bake_anim_use_nla_strips", true)?)
        } else { (false, false) };
        let samples = if animate && matches!(format, Format::Fbx | Format::Usd) && !fbx_actions && !fbx_nla {
            deform.sample(ctx.engine, span, false, &mut warnings)?
        } else {
            Vec::new()
        };
        let deformation_moves = deform.moves();
        let (mut model, mut written) = scene::collect_deformed(
            ctx.engine, &selection, wanted.as_ref(), &mut deform, &*ctx.files, format == Format::Fbx,
        )?;
        scene::append_warnings(&mut warnings, std::mem::take(&mut model.warnings));
        let mesh_names = written.clone();
        if matches!(format, Format::Fbx | Format::Usd) {
            scene::collect_optics(ctx.engine, &selection, &mut model, &mut written)?;
        }
        if model.meshes.is_empty() && model.cameras.is_empty() && model.lights.is_empty()
            && !matches!(format, Format::Usd | Format::Fbx)
        {
            return Err(invalid(
                "Nothing to export: the selection has no mesh geometry",
                "Name mesh objects in 'objects', or omit it to export the whole scene.",
            ));
        }
        objects = written;
        match format {
            Format::Obj => {
                let out_dir = path.parent().unwrap_or(Path::new(".")).to_owned();
                if animate && span.1 > span.0 {
                    // Multi-frame OBJ sequence export: {stem}_{frame:04}.obj + shared .mtl & textures
                    let stem = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "export".into());
                    let checkpoint = ctx.engine.checkpoint();
                    let mut total_bytes = 0u64;
                    let mut emitted_tex: HashSet<String> = HashSet::new();
                    let mut frame_files: Vec<String> = Vec::new();
                    let seq_res: Result<(), CommandError> = (span.0..=span.1).try_for_each(|f| {
                        let fi = i32::try_from(f).map_err(|_| failed("frame out of range"))?;
                        ctx.engine.frame_set(fi)?;
                        let (mut frame_model, _) = scene::collect_deformed(
                            ctx.engine, &selection, wanted.as_ref(), &mut Default::default(), &*ctx.files, false,
                        )?;
                        scene::append_warnings(&mut warnings, std::mem::take(&mut frame_model.warnings));
                        let base = stem.trim_end_matches('#');
                        let digits = if base.len() == stem.len() { 4 } else { stem.len() - base.len() };
                        let sign = if fi < 0 { "-" } else { "" };
                        let number = fi.unsigned_abs();
                        let frame_obj_path = ctx.files.destination(
                            &out_dir.join(format!("{base}{sign}{number:0digits$}.obj")),
                        )?;
                        let (mtl_path, mtl_name) = sidecar(ctx, &frame_obj_path, "mtl")?;
                        let (obj, len, written) = stage_encoded(&frame_obj_path, |out| obj::write_to(&frame_model, &mtl_name, out))?;
                        total_bytes += len;
                        frame_files.push(frame_obj_path.to_string_lossy().into_owned());
                        outputs.push(obj);
                        outputs.push(Output::bytes(mtl_path, written.mtl));
                        for (tname, tbytes) in written.textures {
                            if emitted_tex.insert(tname.clone()) {
                                let tpath = ctx.files.destination(&out_dir.join(&tname))?;
                                outputs.push(Output::bytes(tpath, tbytes));
                            }
                        }
                        Ok(())
                    });
                    let _ = ctx.engine.restore(&checkpoint);
                    seq_res?;
                    bytes = total_bytes;
                    result.insert("files".into(), json!(frame_files));
                } else {
                    let (mtl_path, mtl_name) = sidecar(ctx, &path, "mtl")?;
                    let (obj, len, written) = stage_encoded(&path, |out| obj::write_to(&model, &mtl_name, out))?;
                    if !obj::representable(&mtl_name) {
                        warnings.push(format!(
                            "an OBJ line cannot name '{mtl_name}': readers will not find the material library"
                        ));
                    }
                    bytes = len;
                    outputs.push(obj);
                    outputs.push(Output::bytes(mtl_path, written.mtl));
                    for (tname, tbytes) in written.textures {
                        let tpath = ctx.files.destination(&out_dir.join(&tname))?;
                        outputs.push(Output::bytes(tpath, tbytes));
                    }
                }
            }
            Format::Stl => {
                let ascii = flag(params, "ascii", false)? || flag(params, "ascii_format", false)?;
                let (stl, len, ()) = stage_encoded(&path, |out| {
                    if ascii {
                        let stem = path.file_stem().map_or(std::borrow::Cow::Borrowed("Baku"), |s| s.to_string_lossy());
                        stl::write_ascii_to(&model, &stem, out)
                    } else {
                        stl::write_binary_to(&model, out)
                    }
                })?;
                bytes = len;
                outputs.push(stl);
            }
            Format::Ply => {
                let ascii = flag(params, "ascii", false)? || flag(params, "ascii_format", false)?;
                let (ply, len, ()) = stage_encoded(&path, |out| ply::write_to(&model, ascii, out))?;
                bytes = len;
                outputs.push(ply);
            }
            Format::Usd => {
                usd::collect_hierarchy(ctx.engine, &mut model, &mesh_names, wanted.as_ref(), animate.then_some(span), &mut warnings)?;
                objects = model.usd.nodes.iter()
                    .filter(|node| node.target.is_some() || wanted.as_ref().is_none_or(|names| names.contains(&node.name)))
                    .map(|node| node.name.clone()).collect();
                usd::capture_materials(ctx.engine, &mut model, &mut warnings)?;
                for mesh in &model.meshes {
                    let mut sides = mesh.slots.iter().map(|&slot| slot.is_none_or(|i| model.materials[i].double_sided));
                    if let Some(first) = sides.next() && sides.any(|side| side != first) {
                        warnings.push(format!("'{}': USD writes mixed material backface settings as double-sided", mesh.name));
                    }
                }
                if model.usd.nodes.is_empty() {
                    return Err(invalid("Nothing to export: no selected USD prims", "Select an object or omit 'objects'."));
                }
                let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("stage");
                let (usd, len, textures) = stage_encoded(&path, |out| usd::write(&model, &path_ext, stem, out))?;
                bytes = len;
                outputs.push(usd);
                let dir = path.parent().unwrap_or(Path::new("."));
                for (name, data) in textures {
                    let resource = ctx.files.destination(&dir.join(name))?;
                    outputs.push(Output::bytes(resource, data));
                }
            }
            _ => {
                model.fbx_add_leaf_bones = flag(params, "add_leaf_bones", false)?;
                if let Some((first, _)) = model.rig_frames {
                    scene::collect_motions(&mut model, &mesh_names, ctx.engine, &samples, first);
                }
                fbx::collect_empty_hierarchy(ctx.engine, &mut model, &mesh_names, wanted.as_ref(), &samples)?;
                fbx::collect_rig_children(ctx.engine, &mut model, &mesh_names, &samples)?;
                if fbx_actions || fbx_nla {
                    model.fbx_force_startend = flag(params, "bake_anim_force_startend_keying", true)?;
                    fbx::takes::collect(ctx.engine, &mut model, &mesh_names, wanted.as_ref(), &deform, &mut warnings, fbx_actions, fbx_nla)?;
                }
                if model.meshes.is_empty() && model.cameras.is_empty() && model.lights.is_empty()
                    && model.import_parents.is_empty() && model.rigs.is_empty()
                {
                    return Err(invalid("Nothing to export: no selected FBX objects", "Select an object or omit 'objects'."));
                }
                objects.extend(model.import_parents.iter().map(|node| node.name.clone()));
                objects.extend(model.rigs.iter().map(|rig| rig.name.clone()));
                if model.rig_frames.is_some() {
                    if model.animations.is_empty() && !deformation_moves && (animations == Some(true) || ranged) {
                        warnings.push(format!(
                            "no object moves or deforms between frames {} and {}: no animation was written",
                            span.0, span.1
                        ));
                    }
                }
                let fps = animation::fps(ctx.engine)?;
                let staged = stage_beside(&path)?;
                let out_dir = path.parent().unwrap_or(Path::new("."));
                let mut used = HashSet::new();
                let mut filenames = Vec::with_capacity(model.textures.len());
                let mut sidecars = Vec::with_capacity(model.textures.len());
                for texture in &model.textures {
                    let image = ctx.engine.find(Kind::Image, &texture.name).ok();
                    let source = image.and_then(|image| {
                        if ctx.engine.image_packed_bytes(image).ok().flatten().is_some() {
                            return None;
                        }
                        ctx.engine.image_filepath(image).ok().filter(|p| !p.is_empty())
                    });
                    let Some(source) = source else {
                        filenames.push(None);
                        sidecars.push(None);
                        continue;
                    };
                    let base = fbx::texture_name(texture);
                    let expanded = crate::expand_path(&source, &ctx.engine.file_path()).ok();
                    let existing = expanded.as_deref().and_then(|p| ctx.files.source(Path::new(p)).ok());
                    if existing.as_deref().is_some_and(|p| p == out_dir.join(&base))
                        && used.insert(base.to_lowercase())
                    {
                        filenames.push(Some(base));
                        sidecars.push(None);
                        continue;
                    }
                    let mut name = format!("textures/{base}");
                    let mut suffix = 1;
                    while !used.insert(name.to_lowercase()) {
                        let (stem, ext) = base.rsplit_once('.').unwrap_or((&base, "png"));
                        name = format!("textures/{stem}_{suffix}.{ext}");
                        suffix += 1;
                    }
                    let given = out_dir.join(&name);
                    dangling(ctx, &given)?;
                    sidecars.push(Some(ctx.files.destination(&given)?));
                    filenames.push(Some(name));
                }
                bytes = fbx::write_at_with_textures(&model, &staged, fps, &filenames)
                    .map_err(|e| failed(format!("FBX export failed: {e}")))?;
                for (texture, output) in model.textures.drain(..).zip(sidecars) {
                    if let Some(output) = output {
                        if same_file(&output, &path) || outputs.iter().any(|out| same_file(&out.path, &output)) {
                            return Err(failed(format!("'{}' names another output of this export", output.display())));
                        }
                        outputs.push(Output::bytes(output, texture.bytes));
                    }
                }
                outputs.push(Output {
                    path: path.clone(),
                    data: Payload::Staged(staged),
                });
                if model
                    .materials
                    .iter()
                    .any(|material| material.metallic_roughness_texture.is_some())
                {
                    warnings.push(
                        "metallic-roughness textures are not written: an FBX Phong material has no slot for them"
                            .into(),
                    );
                }
            }
        }
    }
    ctx.files.publish(outputs)?;
    result.insert("path".into(), json!(path_text));
    result.insert("format".into(), json!(format.name()));
    result.insert("bytes".into(), json!(bytes));
    result.insert("objects".into(), json!(objects));
    result.insert("apply_modifiers".into(), json!(selection.apply_modifiers));
    if !warnings.is_empty() {
        result.insert("warnings".into(), json!(warnings));
    }
    result.insert("elapsed_ms".into(), elapsed_ms(started));
    Ok(Value::Object(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_core::dom::ResetSpec;

    fn factory() -> NativeEngine {
        let bytes = ResetSpec { factory: true, ..Default::default() }.encode().unwrap();
        NativeEngine::from_bytes(&bytes).unwrap()
    }

    #[test]
    fn gltf_nearest_corner_preserves_first_authored_vertex_on_ties() {
        let authored = ba_blend::mesh::Mesh {
            positions: vec![[1., 0., 0.], [-1., 0., 0.], [0., 2., 0.], [-1., 0., 0.]],
            face_offsets: vec![0, 4],
            corner_verts: vec![0, 1, 2, 3],
            ..Default::default()
        };
        let evaluated = ba_scene_graph::Mesh {
            positions: vec![[0., 0., 0.], [-1., 0., 0.], [0., 1.75, 0.]].into(),
            indices: vec![[0, 1, 2]].into(),
            ..Default::default()
        };
        assert_eq!(nearest_corner_map(&authored, &evaluated), Some(vec![(0, 0, 0), (1, 0, 1), (2, 0, 2)]));
    }

    #[test]
    fn parity_f_evaluated_export_warns_again_from_cache() {
        let mut engine = factory();
        let cube = engine.find(Kind::Object, "Cube").unwrap();
        let modifier = engine.create_modifier(cube, "DYNAMIC_PAINT", "Wet map").unwrap();
        engine.depsgraph_update().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let mut files = super::super::files::DirectFiles;
        let mut ctx = NativeContext { engine: &mut engine, files: &mut files };
        let expected = ctx.engine.warnings().iter()
            .find(|warning| warning.contains("'Wet map' (DYNAMIC_PAINT)"))
            .expect("the evaluator reports the ignored stack").clone();
        for ext in ["glb", "gltf", "fbx", "obj", "stl", "ply", "usda"] {
            let params = json!({"path":directory.path().join(format!("cube.{ext}"))});
            let report = asset_export(&mut ctx, &params).unwrap();
            let warnings = report["warnings"].as_array().unwrap();
            assert_eq!(warnings.iter().filter(|warning| warning.as_str() == Some(&expected)).count(), 1, "{ext}");
        }
        let params = json!({"path":directory.path().join("qa.glb")});
        for frame in [ctx.engine.frame(), ctx.engine.frame() + 1] {
            ctx.engine.frame_set(frame).unwrap();
            let report = export_glb(&mut ctx, &params).unwrap();
            assert_eq!(report["triangles"], 12);
            assert_eq!(report["warnings"], json!([expected]));
        }
        ctx.engine.remove_modifier(cube, modifier).unwrap();
        let report = export_glb(&mut ctx, &params).unwrap();
        assert!(report.get("warnings").is_none());
    }

    #[test]
    fn parity_f_static_glb_names_animation_export_option() {
        let mut engine = factory();
        let cube = engine.find(Kind::Object, "Cube").unwrap();
        let directory = tempfile::tempdir().unwrap();
        let mut files = super::super::files::DirectFiles;
        let mut ctx = NativeContext { engine: &mut engine, files: &mut files };
        let params = json!({"path":directory.path().join("cube.glb")});
        assert!(export_glb(&mut ctx, &params).unwrap().get("warnings").is_none());
        ctx.engine.keyframe_insert(cube, "location", 0, Some(1.0)).unwrap();
        let report = export_glb(&mut ctx, &params).unwrap();
        assert_eq!(report["warnings"], json!([ba_core::blend_bridge::STATIC_GLB_ANIMATION_WARNING]));
    }
}
