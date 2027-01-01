//! glTF 2.0: read a .glb or .gltf into a [`Model`], measure a written file,
//! resize its textures, and split a GLB into .gltf + .bin.
use super::{
    ktx2,
    model::{
        ArmatureMotion, BoneKeys, BoneMotion, Camera, Joint, Light, LightKind, Material, Mesh, Model,
        MorphMotion, MorphTarget, Motion, Projection, Skin, Target, Texture, UvTransform,
        VariantMapping, rows,
        normal_transform, normalize_import_normal, take_frames, transform_normal, y_up_to_z_up,
    },
};
use ba_imaging::texture_cap::{TextureUse, cap_texture};
use base64::Engine;
use glam::{DMat3, Mat4, Vec3};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashSet},
    io::{BufRead, Cursor, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::Path,
};

use super::gltf_decode::{self, SUPPORTED_REQUIRED_EXTENSIONS};

pub(super) fn add_extension_used(json: &mut Value, extension: &str) {
    let used = &mut json["extensionsUsed"];
    if let Some(list) = used.as_array_mut() {
        if !list.iter().any(|item| item.as_str() == Some(extension)) {
            list.push(json!(extension));
        }
    } else {
        *used = json!([extension]);
    }
}

pub struct Container {
    pub json: Value,
    pub bin: Option<Vec<u8>>,
}

fn le32(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// A .glb's JSON and binary chunks, or a .gltf's JSON.
pub fn container(bytes: &[u8]) -> Result<Container, String> {
    let (json, bin) = container_view(bytes)?;
    Ok(Container { json, bin: bin.map(<[u8]>::to_vec) })
}

pub(super) fn container_view(bytes: &[u8]) -> Result<(Value, Option<&[u8]>), String> {
    if !bytes.starts_with(b"glTF") {
        let json = serde_json::from_slice(bytes).map_err(|e| format!("invalid glTF JSON: {e}"))?;
        return Ok((json, None));
    }
    let (json, bin) = glb_index(Cursor::new(bytes), bytes.len() as u64)?;
    Ok((json, bin.map(|range| &bytes[range])))
}

pub(super) fn read_bin(mut file: &std::fs::File, range: Range<usize>) -> Result<Vec<u8>, String> {
    file.seek(SeekFrom::Start(range.start as u64)).map_err(|e| e.to_string())?;
    let mut data = vec![0; range.len()];
    file.read_exact(&mut data).map_err(|e| e.to_string())?;
    Ok(data)
}

fn glb_index(mut file: impl BufRead + Seek, file_len: u64) -> Result<(Value, Option<Range<usize>>), String> {
    let truncated = || "truncated GLB".to_string();
    let mut header = [0; 12];
    file.read_exact(&mut header[..8]).map_err(|_| "unsupported GLB version".to_string())?;
    if header[..4] != *b"glTF" || le32(&header, 4) != Some(2) {
        return Err("unsupported GLB version".into());
    }
    file.read_exact(&mut header[8..]).map_err(|_| truncated())?;
    // The length a reader trusts is the header's: it must be the file's.
    let total = le32(&header, 8).unwrap() as u64;
    if total != file_len {
        return Err("the GLB header's length is not the file's".into());
    }
    let (mut at, mut json, mut bin) = (12, None, None);
    while at + 8 <= total {
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk).map_err(|_| truncated())?;
        let len = le32(&chunk, 0).unwrap();
        at += 8 + len as u64;
        if at > total {
            return Err(truncated());
        }
        match &chunk[4..] {
            b"JSON" if json.is_none() => {
                let buf = file.fill_buf().map_err(|_| truncated())?;
                let json_error = |e| format!("invalid GLB JSON: {e}");
                if let Some(data) = buf.get(..len) {
                    json = Some(serde_json::from_slice(data).map_err(json_error)?);
                    file.consume(len);
                } else {
                    let mut data = vec![0; len];
                    file.read_exact(&mut data).map_err(|_| truncated())?;
                    json = Some(serde_json::from_slice(&data).map_err(json_error)?);
                }
            }
            b"BIN\0" if bin.is_none() => {
                bin = Some(at as usize - len..at as usize);
                file.seek_relative(len as i64).map_err(|_| truncated())?;
            }
            _ => file.seek_relative(len as i64).map_err(|_| truncated())?,
        }
    }
    Ok((json.ok_or("GLB has no JSON chunk")?, bin))
}

fn percent_decode(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| uri.get(i + 1..i + 3))
            .flatten()
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resource(uri: &str, load: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
    if let Some(rest) = uri.strip_prefix("data:") {
        let (_, data) = rest
            .split_once(";base64,")
            .ok_or("only base64 data URIs are supported")?;
        return base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|e| format!("invalid base64 data URI: {e}"));
    }
    if uri.contains("://") {
        return Err(format!("'{uri}' is not a local file"));
    }
    load(&percent_decode(uri))
}

/// The attribute accessors this reader decodes must have the types glTF gives
/// them: the accessor iterators assume it.
pub(super) fn check_primitives(json: &Value) -> Result<(), String> {
    let accessors = json["accessors"].as_array().map_or(&[][..], Vec::as_slice);
    let shape = |index: &Value, kinds: &[&str], components: &[u64], what: &str| {
        let Some(index) = index.as_u64() else {
            return Ok(());
        };
        let accessor = accessors
            .get(index as usize)
            .ok_or_else(|| format!("{what} names a missing accessor"))?;
        let kind = accessor["type"].as_str().unwrap_or("");
        let component = accessor["componentType"].as_u64().unwrap_or(0);
        if !kinds.contains(&kind) || !components.contains(&component) {
            return Err(format!("{what} accessor {index} has an invalid type"));
        }
        Ok(())
    };
    for mesh in json["meshes"].as_array().into_iter().flatten() {
        for primitive in mesh["primitives"].as_array().into_iter().flatten() {
            let attributes = &primitive["attributes"];
            shape(
                &primitive["indices"],
                &["SCALAR"],
                &[5121, 5123, 5125],
                "indices",
            )?;
            // Every spelling a reader takes for an attribute: it parses the
            // number after TEXCOORD_, so TEXCOORD_00 is set 0 too.
            for (key, accessor) in attributes.as_object().into_iter().flatten() {
                match key.as_str() {
                    "POSITION" | "NORMAL" => shape(accessor, &["VEC3"], &[5126], key)?,
                    key if key.starts_with("TEXCOORD_") => {
                        shape(accessor, &["VEC2"], &[5121, 5123, 5126], key)?
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

/// Every accessor must lie inside its view, and every view inside its buffer:
/// the document validator checks indices, not byte ranges.
pub(super) fn check_ranges(json: &Value, buffers: &[&[u8]]) -> Result<(), String> {
    let list = |key: &str| json[key].as_array().map_or(&[][..], Vec::as_slice);
    let number = |value: &Value| value.as_u64().unwrap_or(0);
    let views = list("bufferViews");
    for (index, view) in views.iter().enumerate() {
        let buffer = buffers
            .get(number(&view["buffer"]) as usize)
            .ok_or_else(|| format!("bufferView {index} names a missing buffer"))?;
        let end = number(&view["byteOffset"]).checked_add(number(&view["byteLength"]));
        if end.is_none_or(|end| end > buffer.len() as u64) {
            return Err(format!("bufferView {index} lies outside its buffer"));
        }
    }
    let fits = |view: &Value, offset: u64, count: u64, size: u64, index: usize, part: &str| {
        let what = || format!("accessor {index}{part}");
        let view = view
            .as_u64()
            .and_then(|v| views.get(v as usize))
            .ok_or_else(|| format!("{} names a missing bufferView", what()))?;
        // The accessor iterators assume at least one element, each a whole stride.
        if count == 0 {
            return Err(format!("{} has no elements", what()));
        }
        let stride = match number(&view["byteStride"]) {
            0 => size,
            stride if stride < size => {
                return Err(format!("{} has a byteStride smaller than its elements", what()));
            }
            stride => stride,
        };
        let needed = stride
            .checked_mul(count - 1)
            .and_then(|span| span.checked_add(size))
            .and_then(|span| span.checked_add(offset));
        if needed.is_none_or(|needed| needed > number(&view["byteLength"])) {
            return Err(format!("{} lies outside its bufferView", what()));
        }
        Ok(())
    };
    let component = |code: u64| match code {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        _ => 4,
    };
    for (index, accessor) in list("accessors").iter().enumerate() {
        let width = match accessor["type"].as_str().unwrap_or("") {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" | "MAT2" => 4,
            "MAT3" => 9,
            _ => 16,
        };
        let size = width * component(number(&accessor["componentType"]));
        let count = number(&accessor["count"]);
        if !accessor["bufferView"].is_null() {
            fits(
                &accessor["bufferView"],
                number(&accessor["byteOffset"]),
                count,
                size,
                index,
                "",
            )?;
        }
        if count == 0 {
            return Err(format!("accessor {index} has no elements"));
        }
        let sparse = &accessor["sparse"];
        if sparse.is_object() {
            let n = number(&sparse["count"]);
            if n == 0 || n > count {
                return Err(format!(
                    "accessor {index} has more sparse items than elements"
                ));
            }
            fits(
                &sparse["indices"]["bufferView"],
                number(&sparse["indices"]["byteOffset"]),
                n,
                component(number(&sparse["indices"]["componentType"])),
                index,
                " sparse indices",
            )?;
            fits(
                &sparse["values"]["bufferView"],
                number(&sparse["values"]["byteOffset"]),
                n,
                size,
                index,
                " sparse values",
            )?;
        }
    }
    Ok(())
}

/// The checks a reader needs before it iterates accessors: byte ranges
/// against the binary chunk, attribute types, and mesh indices in range.
pub fn precheck(bytes: &[u8]) -> Result<(), String> {
    let (json, bin) = container_view(bytes)?;
    // A loader hands the binary chunk to whatever the file calls a buffer.
    if let Some(bin) = bin {
        let buffers = json["buffers"].as_array().map_or(0, Vec::len);
        check_ranges(&json, &vec![bin; buffers])?;
    }
    check_primitives(&json)?;
    // An index a reader would truncate into range is no index.
    let meshes = json["meshes"].as_array().map_or(0, Vec::len) as u64;
    for node in json["nodes"].as_array().into_iter().flatten() {
        if node["mesh"].as_u64().is_some_and(|mesh| mesh >= meshes) {
            return Err("a node names a missing mesh".into());
        }
    }
    Ok(())
}

fn total(counts: &mut dyn Iterator<Item = u64>) -> u64 {
    counts.fold(0, u64::saturating_add)
}

fn image_name(image: &Value, index: usize) -> String {
    image["name"]
        .as_str()
        .or_else(|| {
            image["uri"]
                .as_str()
                .filter(|uri| !uri.starts_with("data:"))
                .and_then(|uri| uri.rsplit('/').next())
        })
        .filter(|name| !name.is_empty())
        .map(percent_decode)
        .unwrap_or_else(|| format!("Image_{index}"))
}

/// Read a glTF scene. `load` returns a resource by its path relative to the file.
pub fn read(bytes: &[u8], load: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> Result<Model, String> {
    read_at(bytes, load, 24.)
}

/// [`read`], with the frame rate the file's animation is baked at.
pub fn read_at(
    bytes: &[u8],
    load: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    fps: f32,
) -> Result<Model, String> {
    // The accessor iterators assert on what the checks below are there to
    // rule out; whatever they still find wrong is an error like any other.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode(bytes, load, fps)))
        .unwrap_or_else(|_| Err("the glTF file is malformed".into()))
}

/// A nonsparse accessor's checked, stride-aware byte range. The last row
/// need not include the padding between rows.
fn accessor_bytes<'a>(
    accessor: &gltf::Accessor<'_>,
    buffers: &'a [Cow<'_, [u8]>],
) -> Option<(&'a [u8], usize)> {
    let view = accessor.view()?;
    let width = accessor.size();
    let stride = view.stride().unwrap_or(width);
    if accessor.sparse().is_some() || stride < width {
        return None;
    }
    let buffer = buffers.get(view.buffer().index())?.as_ref();
    let view_bytes = buffer.get(view.offset()..view.offset().checked_add(view.length())?)?;
    let start = accessor.offset();
    let len = accessor.count().checked_sub(1)?.checked_mul(stride)?.checked_add(width)?;
    Some((view_bytes.get(start..start.checked_add(len)?)?, stride))
}

enum AccessorRows<'a, T> {
    Packed(&'a [T]),
    Strided(&'a [u8], usize),
    Owned(Vec<T>),
}

impl<'a, T: gltf::accessor::Item + bytemuck::Pod> AccessorRows<'a, T> {
    fn read(accessor: gltf::Accessor<'_>, buffers: &'a [Cow<'_, [u8]>]) -> Option<Self> {
        let size = std::mem::size_of::<T>();
        if accessor.size() == size
            && let Some((bytes, stride)) = accessor_bytes(&accessor, buffers)
        {
            if cfg!(target_endian = "little") && stride == size
                && let Ok(rows) = bytemuck::try_cast_slice(bytes)
            {
                return Some(Self::Packed(rows));
            }
            return Some(Self::Strided(bytes, stride));
        }
        gltf::accessor::Iter::new(accessor, |buffer| buffers.get(buffer.index()).map(Cow::as_ref))
            .map(|it| Self::Owned(it.collect()))
    }

    fn get(&self, index: usize) -> Option<T> {
        match self {
            Self::Packed(rows) => rows.get(index).copied(),
            Self::Owned(rows) => rows.get(index).copied(),
            Self::Strided(bytes, stride) => {
                let start = index * stride;
                bytes.get(start..start + std::mem::size_of::<T>()).map(T::from_slice)
            }
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Packed(rows) => rows.len(),
            Self::Owned(rows) => rows.len(),
            Self::Strided(bytes, stride) => bytes.len().div_ceil(*stride),
        }
    }

    fn append_mapped(self, output: &mut Vec<T>, mut transform: impl FnMut(T) -> T) {
        match self {
            Self::Packed(rows) => output.extend(rows.iter().copied().map(transform)),
            Self::Strided(bytes, stride) => output.extend(bytes.chunks(stride).map(T::from_slice).map(transform)),
            Self::Owned(mut rows) if output.is_empty() => {
                for row in &mut rows {
                    *row = transform(*row);
                }
                *output = rows;
            }
            Self::Owned(rows) => output.extend(rows.into_iter().map(transform)),
        }
    }

    fn into_column(self) -> Cow<'a, [T]> {
        match self {
            Self::Packed(rows) => Cow::Borrowed(rows),
            Self::Strided(bytes, stride) => Cow::Owned(bytes.chunks(stride).map(T::from_slice).collect()),
            Self::Owned(rows) => Cow::Owned(rows),
        }
    }

    fn make_owned(&mut self) -> &mut Vec<T> {
        if !matches!(self, Self::Owned(_)) {
            let mut rows = Vec::new();
            std::mem::replace(self, Self::Packed(&[])).append_mapped(&mut rows, |row| row);
            *self = Self::Owned(rows);
        }
        match self {
            Self::Owned(rows) => rows,
            _ => unreachable!(),
        }
    }
}

fn uv_rows<'a>(
    primitive: &gltf::Primitive<'_>, set: u32, buffers: &'a [Cow<'_, [u8]>],
) -> Option<AccessorRows<'a, [f32; 2]>> {
    let accessor = primitive.get(&gltf::Semantic::TexCoords(set))?;
    if accessor.data_type() == gltf::accessor::DataType::F32 {
        AccessorRows::read(accessor, buffers)
    } else {
        primitive.reader(|buffer| buffers.get(buffer.index()).map(Cow::as_ref))
            .read_tex_coords(set).map(|rows| AccessorRows::Owned(rows.into_f32().collect()))
    }
}

/// Borrow packed/strided indices, including the common U16 case. The only index
/// stream we need to materialize is a sparse accessor.
enum IndexColumn<'a> {
    Sequential(usize),
    Bytes { bytes: &'a [u8], stride: usize, width: usize, len: usize },
    Sparse(Vec<u32>),
}

impl IndexColumn<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Sequential(len) | Self::Bytes { len, .. } => *len,
            Self::Sparse(rows) => rows.len(),
        }
    }

    fn at(&self, i: usize) -> u32 {
        match self {
            Self::Sequential(_) => i as u32,
            Self::Sparse(rows) => rows[i],
            Self::Bytes { bytes, stride, width, .. } => {
                let start = i * stride;
                match width {
                    1 => u32::from(bytes[start]),
                    2 => u32::from(u16::from_le_bytes(bytes[start..][..2].try_into().unwrap())),
                    4 => u32::from_le_bytes(bytes[start..][..4].try_into().unwrap()),
                    _ => unreachable!(),
                }
            }
        }
    }

    fn fits(&self, count: u32) -> bool {
        match self {
            Self::Sequential(_) => true,
            Self::Bytes { width: 1, .. } if count > u32::from(u8::MAX) => true,
            Self::Bytes { width: 2, .. } if count > u32::from(u16::MAX) => true,
            Self::Bytes { bytes, stride: 2, width: 2, .. } => bytes.as_chunks::<2>().0.iter()
                .all(|&row| u32::from(u16::from_le_bytes(row)) < count),
            Self::Bytes { bytes, stride: 4, width: 4, .. } => bytes.as_chunks::<4>().0.iter()
                .all(|&row| u32::from_le_bytes(row) < count),
            _ => (0..self.len()).all(|i| self.at(i) < count),
        }
    }
}

fn index_column<'a>(
    primitive: &gltf::Primitive<'_>, buffers: &'a [Cow<'_, [u8]>], count: u32,
) -> IndexColumn<'a> {
    let Some(accessor) = primitive.indices() else {
        return IndexColumn::Sequential(count as usize);
    };
    if let Some((bytes, stride)) = accessor_bytes(&accessor, buffers) {
        return IndexColumn::Bytes { bytes, stride, width: accessor.size(), len: accessor.count() };
    }
    match primitive.reader(|buffer| buffers.get(buffer.index()).map(Cow::as_ref)).read_indices() {
        Some(indices) => IndexColumn::Sparse(indices.into_u32().collect()),
        None => IndexColumn::Sequential(count as usize),
    }
}

fn triangle_count(mode: gltf::mesh::Mode, indices: usize) -> usize {
    use gltf::mesh::Mode;
    match mode {
        Mode::Triangles => indices / 3,
        Mode::TriangleStrip | Mode::TriangleFan => indices.saturating_sub(2),
        _ => 0,
    }
}

fn decode(
    bytes: &[u8],
    load: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    fps: f32,
) -> Result<Model, String> {
    let (mut json, bin) = container_view(bytes)?;
    let mut model = Model::default();
    let used: Vec<String> = json["extensionsUsed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|name| name.as_str().map(str::to_owned))
        .collect();
    let required: Vec<String> = json["extensionsRequired"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|name| name.as_str().map(str::to_owned))
        .collect();
    for name in &required {
        if !used.iter().any(|u| u == name) {
            return Err(format!(
                "required extension {name} is not listed in extensionsUsed"
            ));
        }
        if !SUPPORTED_REQUIRED_EXTENSIONS.contains(&name.as_str()) {
            return Err(format!(
                "the file requires {name}, which the native reader does not decode; re-export it without that extension"
            ));
        }
    }
    // Expand Draco, Meshopt, KHR_mesh_quantization and strip KHR_animation_pointer channels
    // before handing the document to `gltf::Document::from_json`.
    let (buffers, pointer_channels) = gltf_decode::expand(&mut json, bin.map(Cow::Borrowed), load)?;
    if !pointer_channels.is_empty() {
        model.warnings.push(format!(
            "{} KHR_animation_pointer channel(s) are not imported",
            pointer_channels.len()
        ));
    }
    // The validator refuses required extensions it does not know by name.
    if let Some(root) = json.as_object_mut() {
        root.remove("extensionsRequired");
    }
    // `scene.nodes` is optional in glTF; gltf-json requires the array.
    for scene in json.get_mut("scenes").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(scene) = scene.as_object_mut() {
            scene.entry("nodes").or_insert_with(|| json!([]));
        }
    }
    // The validator indexes what a primitive names before it has checked it.
    check_primitives(&json)?;
    check_ranges(
        &json,
        &buffers.iter().map(Cow::as_ref).collect::<Vec<_>>(),
    )?;
    let root: gltf::json::Root =
        serde::Deserialize::deserialize(&json).map_err(|e: serde_json::Error| format!("invalid glTF: {e}"))?;
    let validated = std::panic::catch_unwind(|| gltf::Document::from_json(root));
    let document = validated
        .map_err(|_| "invalid glTF: the document does not validate".to_string())?
        .map_err(|e| format!("invalid glTF: {e}"))?;

    // Images, by file index; None when the image could not be decoded.
    let mut images: Vec<Option<usize>> = Vec::new();
    for (index, image) in json["images"].as_array().into_iter().flatten().enumerate() {
        let name = image_name(image, index);
        let data = match image["bufferView"].as_u64() {
            Some(view) => {
                let view = &json["bufferViews"][view as usize];
                let start = view["byteOffset"].as_u64().unwrap_or(0) as usize;
                let len = view["byteLength"].as_u64().unwrap_or(0) as usize;
                buffers
                    .get(view["buffer"].as_u64().unwrap_or(0) as usize)
                    .and_then(|buffer| buffer.get(start..start + len))
                    .map(Cow::Borrowed)
                    .ok_or_else(|| "image data lies outside its buffer".to_string())
            }
            None => match image["uri"].as_str() {
                Some(uri) => resource(uri, load).map(Cow::Owned),
                None => Err("image has neither a bufferView nor a uri".into()),
            },
        };
        let decoded = data.and_then(|data| {
            if ktx2::is_ktx2(&data) {
                ktx2::to_png(&data).map_err(|e| format!("KTX2: {e}"))
            } else if super::image::is_tiff(&data) {
                super::image::tiff_to_png(&data)
            } else if matches!(
                image::guess_format(&data),
                Ok(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
            ) {
                Ok(data.into_owned())
            } else {
                Err("not a PNG, JPEG, WebP, TIFF or KTX2 image".into())
            }
        });
        images.push(match decoded {
            Ok(bytes) => {
                let slot = model.textures.len();
                if let Some(extras) = image["extras"].as_object() {
                    model.gltf.image_extras.insert(slot, extras.clone());
                }
                model.textures.push(Texture { name, bytes });
                Some(slot)
            }
            Err(reason) => {
                model
                    .warnings
                    .push(format!("image '{name}' not imported: {reason}"));
                None
            }
        });
    }
    let image_at = |image: u64| usize::try_from(image).ok()
        .and_then(|index| images.get(index)).copied().flatten();
    let mut texture_images = Vec::new();
    for (index, texture) in json["textures"].as_array().into_iter().flatten().enumerate() {
        let mut failed_source = None;
        let mut selected = None;
        for (extension, codec) in [("KHR_texture_basisu", "KTX2"), ("EXT_texture_webp", "WebP")] {
            let Some(image) = texture["extensions"][extension]["source"].as_u64() else {
                continue;
            };
            if let Some(image) = image_at(image) {
                selected.get_or_insert(image);
            } else if required.iter().any(|name| name == extension) {
                return Err(format!("texture {index}: required {codec} ({extension}) image {image} could not be decoded"));
            } else if selected.is_none() {
                failed_source.get_or_insert(codec);
            }
        }
        let selected = selected.or_else(|| texture["source"].as_u64().and_then(image_at));
        if let (Some(codec), Some(_)) = (failed_source, selected) {
            model.warnings.push(format!("texture {index}: using fallback image because its {codec} source could not be imported"));
        }
        texture_images.push(selected);
    }
    let texture_image = |texture: usize| texture_images.get(texture).copied().flatten();

    // Parse KHR_materials_variants root variant names if present.
    if let Some(vars) = json["extensions"]["KHR_materials_variants"]["variants"].as_array() {
        for (vi, v) in vars.iter().enumerate() {
            let name = v["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Variant_{vi}"));
            model.variants.push(name);
        }
    }

    let parse_tex_info = |info_val: &Value,
                          slot_key: &str,
                          uv_transforms: &mut BTreeMap<String, UvTransform>,
                          tex_coords: &mut BTreeMap<String, u32>|
     -> Option<usize> {
        let tex_idx = info_val["index"].as_u64()? as usize;
        let tc = info_val["texCoord"].as_u64().unwrap_or(0) as u32;
        if tc > 0 {
            tex_coords.insert(slot_key.to_owned(), tc);
        }
        if let Some(xt) = info_val["extensions"]["KHR_texture_transform"].as_object() {
            let mut tr = UvTransform::default();
            if let Some(off) = xt.get("offset").and_then(Value::as_array)
                && off.len() >= 2
            {
                tr.offset = [
                    off[0].as_f64().unwrap_or(0.0) as f32,
                    off[1].as_f64().unwrap_or(0.0) as f32,
                ];
            }
            if let Some(rot) = xt.get("rotation").and_then(Value::as_f64) {
                tr.rotation = rot as f32;
            }
            if let Some(sc) = xt.get("scale").and_then(Value::as_array)
                && sc.len() >= 2
            {
                tr.scale = [
                    sc[0].as_f64().unwrap_or(1.0) as f32,
                    sc[1].as_f64().unwrap_or(1.0) as f32,
                ];
            }
            if let Some(ov_tc) = xt.get("texCoord").and_then(Value::as_u64) {
                tex_coords.insert(slot_key.to_owned(), ov_tc as u32);
            }
            uv_transforms.insert(slot_key.to_owned(), tr);
        }
        texture_image(tex_idx)
    };

    for (index, material) in document.materials().enumerate() {
        let Some(material_index) = material.index() else {
            continue;
        };
        let mat_json = &json["materials"][material_index];
        let exts = &mat_json["extensions"];
        let pbr = material.pbr_metallic_roughness();
        let mut out = Material::named(
            material
                .name()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Material_{index}")),
        );
        out.base_color = pbr.base_color_factor();
        out.metallic = pbr.metallic_factor();
        out.roughness = pbr.roughness_factor();
        out.double_sided = material.double_sided();
        out.alpha_mode = match material.alpha_mode() {
            gltf::material::AlphaMode::Opaque => "OPAQUE".into(),
            gltf::material::AlphaMode::Mask => "MASK".into(),
            gltf::material::AlphaMode::Blend => "BLEND".into(),
        };
        out.alpha_cutoff = material.alpha_cutoff().unwrap_or(0.5);
        out.alpha_texture = material.alpha_mode() != gltf::material::AlphaMode::Opaque;

        let strength = exts["KHR_materials_emissive_strength"]["emissiveStrength"]
            .as_f64()
            .unwrap_or(1.0) as f32;
        out.emissive = material.emissive_factor().map(|c| c * strength);

        out.texture = parse_tex_info(
            &mat_json["pbrMetallicRoughness"]["baseColorTexture"],
            "base_color",
            &mut out.uv_transforms,
            &mut out.tex_coords,
        );
        out.metallic_roughness_texture = parse_tex_info(
            &mat_json["pbrMetallicRoughness"]["metallicRoughnessTexture"],
            "metallic_roughness",
            &mut out.uv_transforms,
            &mut out.tex_coords,
        );
        if let Some(normal) = material.normal_texture() {
            out.normal_texture = parse_tex_info(
                &mat_json["normalTexture"],
                "normal",
                &mut out.uv_transforms,
                &mut out.tex_coords,
            );
            out.normal_scale = normal.scale();
        }
        if let Some(occ) = material.occlusion_texture() {
            out.occlusion_texture = parse_tex_info(
                &mat_json["occlusionTexture"],
                "occlusion",
                &mut out.uv_transforms,
                &mut out.tex_coords,
            );
            out.occlusion_strength = occ.strength();
        }
        out.emissive_texture = parse_tex_info(
            &mat_json["emissiveTexture"],
            "emissive",
            &mut out.uv_transforms,
            &mut out.tex_coords,
        );

        // KHR_materials_unlit
        if exts["KHR_materials_unlit"].is_object() {
            out.unlit = true;
        }
        // KHR_materials_pbrSpecularGlossiness (map diffuse/glossiness to metallic-roughness)
        if let Some(sg) = exts["KHR_materials_pbrSpecularGlossiness"].as_object() {
            if let Some(df) = sg.get("diffuseFactor").and_then(Value::as_array)
                && df.len() == 4
            {
                out.base_color = [
                    df[0].as_f64().unwrap_or(1.0) as f32,
                    df[1].as_f64().unwrap_or(1.0) as f32,
                    df[2].as_f64().unwrap_or(1.0) as f32,
                    df[3].as_f64().unwrap_or(1.0) as f32,
                ];
            }
            if let Some(dt) = sg.get("diffuseTexture") {
                out.texture = parse_tex_info(dt, "base_color", &mut out.uv_transforms, &mut out.tex_coords);
            }
            if let Some(gloss) = sg.get("glossinessFactor").and_then(Value::as_f64) {
                out.roughness = (1.0 - gloss as f32).clamp(0.0, 1.0);
            }
            if let Some(sf) = sg.get("specularFactor").and_then(Value::as_array)
                && sf.len() >= 3
            {
                out.specular_color = Some([
                    sf[0].as_f64().unwrap_or(1.0) as f32,
                    sf[1].as_f64().unwrap_or(1.0) as f32,
                    sf[2].as_f64().unwrap_or(1.0) as f32,
                ]);
            }
        }
        // KHR_materials_ior
        if let Some(ior) = exts["KHR_materials_ior"]["ior"].as_f64() {
            out.ior = Some(ior as f32);
        }
        // KHR_materials_clearcoat
        if let Some(cc) = exts["KHR_materials_clearcoat"].as_object() {
            out.clearcoat_factor = Some(
                cc.get("clearcoatFactor")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as f32,
            );
            out.clearcoat_roughness = Some(
                cc.get("clearcoatRoughnessFactor")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as f32,
            );
            if let Some(t) = cc.get("clearcoatTexture") {
                out.clearcoat_texture =
                    parse_tex_info(t, "clearcoat", &mut out.uv_transforms, &mut out.tex_coords);
            }
            if let Some(t) = cc.get("clearcoatRoughnessTexture") {
                out.clearcoat_roughness_texture = parse_tex_info(
                    t,
                    "clearcoat_roughness",
                    &mut out.uv_transforms,
                    &mut out.tex_coords,
                );
            }
            if let Some(t) = cc.get("clearcoatNormalTexture") {
                out.clearcoat_normal_texture = parse_tex_info(
                    t,
                    "clearcoat_normal",
                    &mut out.uv_transforms,
                    &mut out.tex_coords,
                );
            }
        }
        // KHR_materials_transmission
        if let Some(tr) = exts["KHR_materials_transmission"].as_object() {
            out.transmission_factor = Some(
                tr.get("transmissionFactor")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as f32,
            );
            if let Some(t) = tr.get("transmissionTexture") {
                out.transmission_texture =
                    parse_tex_info(t, "transmission", &mut out.uv_transforms, &mut out.tex_coords);
            }
        }
        // KHR_materials_sheen
        if let Some(sh) = exts["KHR_materials_sheen"].as_object() {
            if let Some(sc) = sh.get("sheenColorFactor").and_then(Value::as_array)
                && sc.len() >= 3
            {
                out.sheen_color = Some([
                    sc[0].as_f64().unwrap_or(0.0) as f32,
                    sc[1].as_f64().unwrap_or(0.0) as f32,
                    sc[2].as_f64().unwrap_or(0.0) as f32,
                ]);
            }
            out.sheen_roughness = Some(
                sh.get("sheenRoughnessFactor")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as f32,
            );
            if let Some(t) = sh.get("sheenColorTexture") {
                out.sheen_color_texture =
                    parse_tex_info(t, "sheen_color", &mut out.uv_transforms, &mut out.tex_coords);
            }
            if let Some(t) = sh.get("sheenRoughnessTexture") {
                out.sheen_roughness_texture = parse_tex_info(
                    t,
                    "sheen_roughness",
                    &mut out.uv_transforms,
                    &mut out.tex_coords,
                );
            }
        }
        // KHR_materials_specular
        if let Some(sp) = exts["KHR_materials_specular"].as_object() {
            if let Some(f) = sp.get("specularFactor").and_then(Value::as_f64) {
                out.specular_factor = Some(f as f32);
            }
            if let Some(sc) = sp.get("specularColorFactor").and_then(Value::as_array)
                && sc.len() >= 3
            {
                out.specular_color = Some([
                    sc[0].as_f64().unwrap_or(1.0) as f32,
                    sc[1].as_f64().unwrap_or(1.0) as f32,
                    sc[2].as_f64().unwrap_or(1.0) as f32,
                ]);
            }
            if let Some(t) = sp.get("specularTexture") {
                out.specular_texture =
                    parse_tex_info(t, "specular", &mut out.uv_transforms, &mut out.tex_coords);
            }
            if let Some(t) = sp.get("specularColorTexture") {
                out.specular_color_texture = parse_tex_info(
                    t,
                    "specular_color",
                    &mut out.uv_transforms,
                    &mut out.tex_coords,
                );
            }
        }
        // KHR_materials_volume
        if let Some(vol) = exts["KHR_materials_volume"].as_object() {
            if let Some(t) = vol.get("thicknessFactor").and_then(Value::as_f64) {
                out.volume_thickness = Some(t as f32);
            }
            if let Some(d) = vol.get("attenuationDistance").and_then(Value::as_f64) {
                out.volume_attenuation_distance = Some(d as f32);
            }
            if let Some(c) = vol.get("attenuationColor").and_then(Value::as_array)
                && c.len() >= 3
            {
                out.volume_attenuation_color = Some([
                    c[0].as_f64().unwrap_or(1.0) as f32,
                    c[1].as_f64().unwrap_or(1.0) as f32,
                    c[2].as_f64().unwrap_or(1.0) as f32,
                ]);
            }
        }
        // KHR_materials_anisotropy
        if let Some(an) = exts["KHR_materials_anisotropy"].as_object() {
            if let Some(s) = an.get("anisotropyStrength").and_then(Value::as_f64) {
                out.anisotropy_strength = Some(s as f32);
            }
            if let Some(r) = an.get("anisotropyRotation").and_then(Value::as_f64) {
                out.anisotropy_rotation = Some(r as f32);
            }
        }
        // KHR_materials_iridescence
        if let Some(ir) = exts["KHR_materials_iridescence"].as_object() {
            if let Some(f) = ir.get("iridescenceFactor").and_then(Value::as_f64) {
                out.iridescence_factor = Some(f as f32);
            }
            if let Some(ior) = ir.get("iridescenceIor").and_then(Value::as_f64) {
                out.iridescence_ior = Some(ior as f32);
            }
            if let Some(min) = ir.get("iridescenceThicknessMinimum").and_then(Value::as_f64) {
                out.iridescence_thickness_min = Some(min as f32);
            }
            if let Some(max) = ir.get("iridescenceThicknessMaximum").and_then(Value::as_f64) {
                out.iridescence_thickness_max = Some(max as f32);
            }
        }
        // KHR_materials_dispersion
        if let Some(d) = exts["KHR_materials_dispersion"]["dispersion"].as_f64() {
            out.dispersion = Some(d as f32);
        }

        if let Some(extras) = mat_json["extras"].as_object() {
            model.gltf.material_extras.insert(model.materials.len(), extras.clone());
        }
        model.materials.push(out);
    }

    // The typed document now owns the standard schema. Keep only the raw
    // extras and extensions still read during node and mesh installation.
    let gpu_instances = json["nodes"].as_array().into_iter().flatten().any(|node|
        node["extensions"]["EXT_mesh_gpu_instancing"]["attributes"].is_object());
    if let Some(root) = json.as_object_mut() {
        root.retain(|key, _| match key.as_str() {
            "nodes" | "meshes" => true,
            "accessors" | "bufferViews" => gpu_instances,
            _ => false,
        });
    }

    let scene = document
        .default_scene()
        .or_else(|| document.scenes().next());
    let mut stack: Vec<(gltf::Node<'_>, Mat4)> = match &scene {
        Some(scene) => scene.nodes().map(|node| (node, Mat4::IDENTITY)).collect(),
        // A file without scenes draws its root nodes.
        None => {
            let children: BTreeSet<usize> = document
                .nodes()
                .flat_map(|node| node.children().map(|child| child.index()))
                .collect();
            document
                .nodes()
                .filter(|node| !children.contains(&node.index()))
                .map(|node| (node, Mat4::IDENTITY))
                .collect()
        }
    };
    // A selected scene can reference joints outside its own root list.
    let nodes: Vec<_> = document.nodes().collect();
    let mut parents = vec![None; nodes.len()];
    for node in &nodes {
        for child in node.children() {
            if parents[child.index()].replace(node.index()).is_some() {
                return Err(format!("glTF node {} has multiple parents", child.index()));
            }
        }
    }
    let mut order = Vec::with_capacity(nodes.len());
    let mut pending: Vec<_> = nodes.iter().filter(|node| parents[node.index()].is_none()).collect();
    let local: Vec<_> = nodes.iter().map(|node| Mat4::from_cols_array_2d(&node.transform().matrix())).collect();
    while let Some(node) = pending.pop() {
        order.push(node.index());
        pending.extend(node.children().map(|child| &nodes[child.index()]));
    }
    if order.len() != nodes.len() {
        return Err("glTF nodes have a parent cycle".into());
    }
    // The model's skin of each glTF skin read so far, with its bound matrices.
    let mut skins_read: Vec<(usize, usize, Vec<Mat4>)> = Vec::new();
    // Mapping from each model skin to its armature node and all its bone nodes.
    let mut skin_nodes = Vec::new();
    let mut import_parents = BTreeMap::new();
    // (node_idx, model_mesh_idx) for morph target weight animation import.
    let mut morphed_nodes: Vec<(usize, usize)> = Vec::new();
    // The node each object came from, for the animation to find it by.
    let mut placed: Vec<(usize, Target)> = Vec::new();
    let up = y_up_to_z_up();
    let mut visited = BTreeSet::new();
    let (variant_count, material_count) = (model.variants.len(), model.materials.len());
    // The fixed basis rotation preserves handedness, so there is no winding change.
    let normal_up = normal_transform(DMat3::from_mat4(up.as_dmat4()), false);
    let normalize = |normal| {
        // Keep both rounding steps of transform + model sanitization, but do
        // them once per source row instead of once per referencing corner.
        let transformed = transform_normal(normal_up, normal);
        if transformed.into_iter().all(f32::is_finite) {
            normalize_import_normal(transformed)
        } else {
            transformed
        }
    };
    let decode_mesh = |node: &gltf::Node<'_>, source: &gltf::Mesh<'_>, bound: Option<&[Mat4]>|
        -> Result<(Mesh, usize), String>
    {
        let mut loose = 0;
        let mut mesh = Mesh::named(
            node.name()
                .or(source.name())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Mesh_{}", source.index())),
        );
        // Faces whose primitive carried no normals, and whether any carried UVs.
        let mut unlit = Vec::new();
        let mut any_uvs = false;
        let (mut has_normals, mut has_uvs, mut max_uv_sets) = (false, false, 0);
        let mut color_sets = BTreeSet::new();
        let mut custom_attr_names = BTreeSet::new();
        let (mut points, mut faces) = (0usize, 0usize);
        for primitive in source.primitives() {
            let mut positions = 0;
            for (semantic, accessor) in primitive.attributes() {
                match semantic {
                    gltf::Semantic::Positions => positions = accessor.count(),
                    gltf::Semantic::Normals => has_normals = true,
                    gltf::Semantic::TexCoords(0) => has_uvs = true,
                    gltf::Semantic::TexCoords(set) => max_uv_sets = max_uv_sets.max(set as usize),
                    gltf::Semantic::Colors(set) => { color_sets.insert(set); }
                    gltf::Semantic::Extras(name) if name.starts_with('_') => { custom_attr_names.insert(name); }
                    _ => {}
                }
            }
            if positions != 0 {
                points = points.saturating_add(positions);
                faces = faces.saturating_add(triangle_count(primitive.mode(),
                    primitive.indices().map_or(positions, |a| a.count())));
            }
        }
        // Multiple primitives append into one authored column. Reserve once
        // instead of copying every preceding primitive whenever it grows.
        if points <= i32::MAX as usize && faces <= i32::MAX as usize / 3 {
            mesh.positions.reserve_exact(points);
            if faces != 0 {
                mesh.face_offsets.reserve_exact(faces + 1);
                mesh.face_slots.reserve_exact(faces);
                mesh.corners.reserve_exact(faces * 3);
                if has_normals { mesh.normals.reserve_exact(faces * 3); }
                if has_uvs { mesh.uvs.reserve_exact(faces * 3); }
            }
        }
        let color_set_list: Vec<u32> = color_sets.into_iter().collect();
        let custom_attr_list: Vec<String> = custom_attr_names.into_iter().collect();
        let mut extra_uv_bufs: Vec<Vec<[f32; 2]>> = vec![Vec::new(); max_uv_sets];
        let mut color_bufs: Vec<Vec<[f32; 4]>> = vec![Vec::new(); color_set_list.len()];
        let mut custom_bufs: Vec<(String, usize, Vec<f32>)> = Vec::new();
        for cname in &custom_attr_list {
            let width = source
                .primitives()
                .find_map(|p| {
                    p.get(&gltf::Semantic::Extras(cname.clone())).map(|acc| {
                        match acc.dimensions() {
                            gltf::accessor::Dimensions::Scalar => 1,
                            gltf::accessor::Dimensions::Vec2 => 2,
                            gltf::accessor::Dimensions::Vec3 => 3,
                            gltf::accessor::Dimensions::Vec4 => 4,
                            _ => 1,
                        }
                    })
                })
                .unwrap_or(1);
            custom_bufs.push((cname.clone(), width, Vec::new()));
        }

        // Discover morph target count & names from mesh.extras.targetNames + mesh/node weights.
        let morph_count = source
            .primitives()
            .map(|p| p.morph_targets().len())
            .max()
            .unwrap_or(0);
        let mesh_json = &json["meshes"][source.index()];
        let target_names: Vec<String> = mesh_json["extras"]["targetNames"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .map(|(i, v)| {
                        v.as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("Key_{i}"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let default_weights: Vec<f32> = node
            .weights()
            .or_else(|| source.weights())
            .map(|w| w.to_vec())
            .unwrap_or_default();
        let mut morph_deltas: Vec<Vec<[f32; 3]>> = vec![Vec::new(); morph_count];
        let mut pending_up = Vec::new();
        let mut transformed_normals = Vec::new();
        for (prim_idx, primitive) in source.primitives().enumerate() {
            let reader = primitive.reader(|buffer| buffers.get(buffer.index()).map(Cow::as_ref));
            let Some(positions) = primitive.get(&gltf::Semantic::Positions)
                .and_then(|accessor| AccessorRows::<[f32; 3]>::read(accessor, &buffers)) else {
                continue;
            };
            // A mesh indexes its vertices in 32 bits.
            let too_many = || format!("mesh '{}' has more vertices than it can index", mesh.name);
            let base = u32::try_from(mesh.positions.len()).map_err(|_| too_many())?;
            let vert_count = positions.len();
            let mut normals = primitive.get(&gltf::Semantic::Normals)
                .and_then(|accessor| AccessorRows::<[f32; 3]>::read(accessor, &buffers));
            // A synthesized face normal uses the original coordinates before
            // rotating both columns. Reordering its arithmetic changes bits.
            let needs_face_normals = has_normals && normals.is_none();
            if needs_face_normals {
                pending_up.push(base as usize..base as usize + vert_count);
            }
            let to_z_up = |p: [f32; 3]| {
                if needs_face_normals { p } else { up.transform_point3(p.into()).to_array() }
            };
            let mut vertex_blends: Vec<Mat4> = Vec::new();
            if let Some(bound) = bound {
                // Read ALL JOINTS_n / WEIGHTS_n sets (0, 1, 2, ...), not only set 0!
                type WeightSet = (Vec<[u16; 4]>, Vec<[f32; 4]>);
                let mut sets: Vec<WeightSet> = Vec::new();
                for set in 0u32.. {
                    let Some(j_iter) = reader.read_joints(set) else {
                        break;
                    };
                    let Some(w_iter) = reader.read_weights(set) else {
                        break;
                    };
                    let j: Vec<[u16; 4]> = j_iter.into_u16().collect();
                    let w: Vec<[f32; 4]> = w_iter.into_f32().collect();
                    if j.len() != vert_count || w.len() != vert_count {
                        return Err(format!(
                            "mesh '{}' has a vertex without joints or weights in set {set}",
                            mesh.name
                        ));
                    }
                    sets.push((j, w));
                }
                if sets.is_empty() {
                    return Err(format!(
                        "mesh '{}' has a vertex without joints or weights",
                        mesh.name
                    ));
                }
                if morph_count != 0 {
                    vertex_blends.reserve(vert_count);
                }
                let mut normal_values = normals.as_mut().map(AccessorRows::make_owned);
                mesh.weights.reserve(vert_count);
                for vertex in 0..vert_count {
                    let mut held: Vec<(u32, f32)> = Vec::new();
                    let mut blend = Mat4::ZERO;
                    let mut total = 0.0_f32;
                    for (joints_set, weights_set) in &sets {
                        for (&joint, &weight) in
                            joints_set[vertex].iter().zip(&weights_set[vertex])
                        {
                            if !(weight.is_finite() && weight > 0.) {
                                continue;
                            }
                            let matrix = bound.get(joint as usize).ok_or_else(|| {
                                format!(
                                    "mesh '{}' names joint {joint}, which its skin has not got",
                                    mesh.name
                                )
                            })?;
                            blend += *matrix * weight;
                            total += weight;
                            if let Some((_, existing)) =
                                held.iter_mut().find(|(j, _)| *j == u32::from(joint))
                            {
                                *existing += weight;
                            } else {
                                held.push((u32::from(joint), weight));
                            }
                        }
                    }
                    let blend = if total > 0. {
                        for (_, weight) in &mut held {
                            *weight = (*weight / total).min(1.);
                        }
                        blend * (1. / total)
                    } else {
                        // Match Blender's recovery for a vertex with no positive influences.
                        let joint = usize::from(sets[0].0[vertex][0]);
                        let blend = *bound.get(joint).ok_or_else(|| {
                            format!("mesh '{}' names missing joint {joint}", mesh.name)
                        })?;
                        held.push((joint as u32, 1.));
                        blend
                    };
                    let position = positions.get(vertex).expect("accessor row in range");
                    mesh.positions.push(to_z_up(blend.transform_point3(position.into()).to_array()));
                    if let Some(normals) = &mut normal_values
                        && let Some(normal) = normals.get_mut(vertex)
                    {
                        *normal = blend
                            .transform_vector3((*normal).into())
                            .normalize_or_zero()
                            .to_array();
                    }
                    if morph_count != 0 {
                        vertex_blends.push(blend);
                    }
                    mesh.weights.push(held);
                }
            } else {
                positions.append_mapped(&mut mesh.positions, to_z_up);
            }
            // Read morph target position deltas for this primitive (transformed into bind pose if skinned).
            if morph_count > 0 {
                let mut prim_targets: Vec<Option<Vec<[f32; 3]>>> = reader
                    .read_morph_targets()
                    .map(|(pos, _, _)| pos.map(Iterator::collect))
                    .collect();
                prim_targets.resize(morph_count, None);
                for (t_idx, deltas) in prim_targets.into_iter().enumerate() {
                    if let Some(mut d) = deltas {
                        if d.len() == vert_count {
                            if !vertex_blends.is_empty() {
                                for (v, delta) in d.iter_mut().enumerate() {
                                    *delta = vertex_blends[v]
                                        .transform_vector3((*delta).into())
                                        .to_array();
                                }
                            }
                            morph_deltas[t_idx].extend(d);
                        } else {
                            morph_deltas[t_idx].extend(std::iter::repeat_n([0.0; 3], vert_count));
                        }
                    } else {
                        morph_deltas[t_idx].extend(std::iter::repeat_n([0.0; 3], vert_count));
                    }
                }
            }

            let count = u32::try_from(mesh.positions.len()).map_err(|_| too_many())? - base;
            let uvs = uv_rows(&primitive, 0, &buffers);
            let prim_extra_uvs: Vec<_> = (1..=max_uv_sets)
                .map(|set| uv_rows(&primitive, set as u32, &buffers))
                .collect();
            let prim_colors: Vec<Option<Vec<[f32; 4]>>> = color_set_list
                .iter()
                .map(|&set| reader.read_colors(set).map(|c| c.into_rgba_f32().collect()))
                .collect();
            // Read custom _... float attributes directly from buffers using accessor layout.
            let prim_customs: Vec<Option<Vec<f32>>> = custom_bufs
                .iter()
                .map(|(cname, width, _)| {
                    let acc = primitive.get(&gltf::Semantic::Extras(cname.clone()))?;
                    read_accessor_floats(&acc, &buffers, *width)
                })
                .collect();

            use gltf::mesh::Mode;
            let indices = index_column(&primitive, &buffers, count);
            if !indices.fits(count) {
                return Err(format!(
                    "mesh '{}' indexes a vertex it has not got",
                    mesh.name
                ));
            }
            let mode = primitive.mode();
            let mut edge = |i, j| {
                let (a, b) = (indices.at(i), indices.at(j));
                if a != b {
                    mesh.edges.push([a + base, b + base]);
                }
            };
            match mode {
                Mode::Lines => {
                    for i in 0..indices.len() / 2 { edge(i * 2, i * 2 + 1); }
                }
                Mode::LineStrip | Mode::LineLoop => {
                    for i in 1..indices.len() { edge(i - 1, i); }
                    if mode == Mode::LineLoop && indices.len() >= 2 {
                        edge(indices.len() - 1, 0);
                    }
                }
                Mode::Points => loose += 1,
                _ => {}
            }
            let triangles = triangle_count(mode, indices.len());
            transformed_normals.clear();
            let normal_rows = normals.as_ref().filter(|rows| triangles > rows.len() / 3);
            if let Some(rows) = normal_rows {
                transformed_normals.reserve(rows.len());
                transformed_normals.extend((0..rows.len())
                    .filter_map(|i| rows.get(i))
                    .map(normalize));
            }
            let slot = mesh.slots.len() as u32;
            mesh.slots.push(primitive.material().index());
            // Keep explicit mappings, including ones that name the default material.
            if let Some(mappings) = mesh_json["primitives"][prim_idx]["extensions"]
                ["KHR_materials_variants"]["mappings"]
                .as_array()
            {
                for mapping in mappings {
                    let variants: Vec<_> = mapping["variants"].as_array().into_iter().flatten()
                        .filter_map(Value::as_u64)
                        .filter_map(|index| usize::try_from(index).ok())
                        .filter(|&index| index < variant_count)
                        .collect();
                    if !variants.is_empty() {
                        mesh.variant_materials.push(VariantMapping {
                            slot: slot as usize,
                            material: mapping["material"].as_u64()
                                .and_then(|index| usize::try_from(index).ok())
                                .filter(|&index| index < material_count),
                            variants,
                        });
                    }
                }
            }
            any_uvs |= uvs.is_some();
            mesh.face_offsets.reserve(triangles + usize::from(mesh.face_offsets.is_empty()));
            mesh.face_slots.reserve(triangles);
            let corners = triangles * 3;
            mesh.corners.reserve(corners);
            if has_normals { mesh.normals.reserve(corners); }
            if has_uvs { mesh.uvs.reserve(corners); }
            for column in extra_uv_bufs.iter_mut() { column.reserve(corners); }
            for column in color_bufs.iter_mut() { column.reserve(corners); }
            for (_, width, column) in custom_bufs.iter_mut() { column.reserve(corners * *width); }
            if mode == Mode::Triangles && normal_rows.is_some()
                && !has_uvs && extra_uv_bufs.is_empty() && color_bufs.is_empty() && custom_bufs.is_empty()
            {
                let start = mesh.corners.len();
                if mesh.face_offsets.is_empty() && triangles != 0 {
                    mesh.face_offsets.push(0);
                }
                mesh.face_offsets.extend((1..=triangles).map(|face| (start + 3 * face) as u32));
                mesh.face_slots.extend(std::iter::repeat_n(slot, triangles));
                for index in 0..corners {
                    let vertex = indices.at(index);
                    mesh.corners.push(base + vertex);
                    mesh.normals.push(transformed_normals.get(vertex as usize).copied().unwrap_or_default());
                }
                continue;
            }
            for i in 0..triangles {
                let triangle = match mode {
                    Mode::Triangles => [i * 3, i * 3 + 1, i * 3 + 2],
                    Mode::TriangleStrip if i % 2 == 0 => [i, i + 1, i + 2],
                    Mode::TriangleStrip => [i + 1, i, i + 2],
                    Mode::TriangleFan => [0, i + 1, i + 2],
                    _ => unreachable!(),
                }.map(|i| indices.at(i));
                if has_normals && normals.is_none() {
                    unlit.push(mesh.face_count());
                }
                mesh.push_face(&triangle.map(|i| i + base));
                mesh.face_slots.push(slot);
                for i in triangle {
                    if has_normals {
                        let normal = if normal_rows.is_some() {
                            transformed_normals.get(i as usize).copied()
                        } else {
                            normals.as_ref().and_then(|rows| rows.get(i as usize)).map(normalize)
                        };
                        mesh.normals.push(normal.unwrap_or([0.; 3]));
                    }
                    if has_uvs {
                        // glTF's v axis points down.
                        let uv = uvs.as_ref().and_then(|uv| uv.get(i as usize));
                        mesh.uvs.push(uv.map(|uv| [uv[0], 1.0 - uv[1]]).unwrap_or_default());
                    }
                    for (ei, e_uv) in prim_extra_uvs.iter().enumerate() {
                        let v = e_uv
                            .as_ref()
                            .and_then(|u| u.get(i as usize))
                            .map(|u| [u[0], 1.0 - u[1]])
                            .unwrap_or_default();
                        extra_uv_bufs[ei].push(v);
                    }
                    for (ci, c_arr) in prim_colors.iter().enumerate() {
                        let c = c_arr
                            .as_ref()
                            .and_then(|arr| arr.get(i as usize))
                            .copied()
                            .unwrap_or([1.0, 1.0, 1.0, 1.0]);
                        color_bufs[ci].push(c);
                    }
                    for (ai, c_vals) in prim_customs.iter().enumerate() {
                        let w = custom_bufs[ai].1;
                        if let Some(vals) = c_vals
                            && let Some(slice) = vals.get(i as usize * w..(i as usize + 1) * w)
                        {
                            custom_bufs[ai].2.extend_from_slice(slice);
                        } else {
                            custom_bufs[ai].2.extend(std::iter::repeat_n(0.0, w));
                        }
                    }
                }
            }
        }
        // Attach secondary UVs, vertex colors, custom attributes, morph targets, and variants.
        for (ei, buf) in extra_uv_bufs.into_iter().enumerate() {
            if !buf.is_empty() && buf.len() == mesh.corners.len() {
                mesh.extra_uvs
                    .push((format!("UVMap.{:03}", ei + 1), buf));
            }
        }
        for (ci, buf) in color_set_list.into_iter().zip(color_bufs) {
            if !buf.is_empty() && buf.len() == mesh.corners.len() {
                let name = if ci == 0 {
                    "Color".to_owned()
                } else {
                    format!("Color.{ci:03}")
                };
                mesh.colors.push((name, buf));
            }
        }
        for (cname, width, buf) in custom_bufs {
            if !buf.is_empty() && buf.len() == mesh.corners.len() * width {
                mesh.custom_attrs.push((cname, width, buf));
            }
        }
        for (ti, mut deltas) in morph_deltas.into_iter().enumerate() {
            if deltas.len() == mesh.positions.len() {
                for delta in &mut deltas {
                    *delta = up.transform_vector3((*delta).into()).to_array();
                }
                let tname = target_names
                    .get(ti)
                    .cloned()
                    .unwrap_or_else(|| format!("Key_{ti}"));
                let w = default_weights.get(ti).copied().unwrap_or(0.0);
                mesh.morph_targets.push(MorphTarget {
                    name: tname,
                    deltas,
                    default_weight: w,
                });
            }
        }
        // A primitive without normals is flat; one without UVs maps to the origin.
        if !has_normals || unlit.len() == mesh.face_count() {
            mesh.normals.clear();
        } else {
            for face in unlit {
                let corners = face * 3..face * 3 + 3;
                let normal = normalize(mesh.face_normal(corners.clone()).to_array());
                mesh.normals[corners].fill(normal);
            }
        }
        for range in pending_up {
            for p in &mut mesh.positions[range] {
                *p = up.transform_point3((*p).into()).to_array();
            }
        }
        if !any_uvs {
            mesh.uvs.clear();
        }
        if mesh.slots.iter().all(Option::is_none) {
            mesh.slots.clear();
            mesh.face_slots.clear();
        }
        Ok((mesh, loose))
    };

    // Decode independent mesh columns in parallel. Consume the results in
    // traversal order so warnings, errors, and imported ID order are unchanged.
    let mut jobs = Vec::new();
    let mut queued = vec![false; nodes.len()];
    let mut roots: Vec<_> = stack.iter().map(|(node, _)| node.clone()).collect();
    while let Some(node) = roots.pop() {
        if std::mem::replace(&mut queued[node.index()], true) {
            continue;
        }
        roots.extend(node.children());
        if node.skin().is_none() && let Some(mesh) = node.mesh() {
            jobs.push((node, mesh));
        }
    }
    let mut decoded = if jobs.len() > 1 {
        use rayon::prelude::*;
        // Dispatch the heavy multi-primitive meshes early. This order is
        // only for decoding; the node walk still installs every result.
        jobs.sort_unstable_by_key(|(_, mesh)| std::cmp::Reverse(mesh.primitives().len()));
        jobs.into_par_iter().map(|(node, mesh)| {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode_mesh(&node, &mesh, None)))
                .unwrap_or_else(|_| Err("the glTF file is malformed".into()));
            (node.index(), result)
        }).collect::<rustc_hash::FxHashMap<_, _>>()
    } else {
        rustc_hash::FxHashMap::default()
    };

    let (mut skins, mut loose) = (0usize, 0usize);
    while let Some((node, parent)) = stack.pop() {
        if !visited.insert(node.index()) {
            return Err("a node is reachable more than once".into());
        }
        let world = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
        if !world.is_finite() {
            return Err(format!("node {} has a non-finite transform", node.index()));
        }
        stack.extend(node.children().map(|child| (child, world)));
        // A camera or light keeps its own axes: only the world turns Z up.
        let named = |own: Option<&str>, fallback: &str| {
            node.name()
                .or(own)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{fallback}_{}", node.index()))
        };
        let first_optic = placed.len();
        if let Some(camera) = node.camera() {
            use gltf::camera::Projection as Source;
            let (projection, near, far) = match camera.projection() {
                Source::Perspective(p) => (
                    Projection::Perspective { yfov: p.yfov() },
                    p.znear(),
                    p.zfar(),
                ),
                Source::Orthographic(o) => (
                    Projection::Orthographic {
                        xmag: o.xmag(),
                        ymag: o.ymag(),
                    },
                    o.znear(),
                    Some(o.zfar()),
                ),
            };
            placed.push((node.index(), Target::Camera(model.cameras.len())));
            model.cameras.push(Camera {
                name: named(camera.name(), "Camera"),
                transform: rows(up * world),
                projection,
                near,
                far,
            });
        }
        if let Some(light) = node.light() {
            use gltf::khr_lights_punctual::Kind;
            placed.push((node.index(), Target::Light(model.lights.len())));
            model.lights.push(Light {
                name: named(light.name(), "Light"),
                transform: rows(up * world),
                kind: match light.kind() {
                    Kind::Directional => LightKind::Sun,
                    Kind::Point => LightKind::Point,
                    Kind::Spot {
                        inner_cone_angle,
                        outer_cone_angle,
                    } => LightKind::Spot {
                        inner: inner_cone_angle,
                        outer: outer_cone_angle,
                    },
                },
                color: light.color(),
                intensity: light.intensity(),
                range: light.range(),
            });
        }
        let Some(source) = node.mesh() else { continue };
        let skin = match node.skin() {
            Some(skin) if source.primitives().all(|primitive| {
                primitive.get(&gltf::Semantic::Joints(0)).is_some()
                    && primitive.get(&gltf::Semantic::Weights(0)).is_some()
            }) => {
                let known = skins_read
                    .iter()
                    .position(|(index, _, _)| *index == skin.index());
                Some(match known {
                    Some(known) => known,
                    None => {
                        let (read, bound, associations) =
                            read_skin(&skin, &buffers, &nodes, &local, &parents, false)?;
                        let model_skin_idx = install_skin(
                            &mut model, &mut import_parents, read, &associations,
                            &nodes, &local, &parents, &json, up,
                        );
                        skin_nodes.push(associations);
                        skins_read.push((skin.index(), model_skin_idx, bound));
                        skins_read.len() - 1
                    }
                })
            }
            Some(_) => {
                skins += 1;
                None
            }
            None => None,
        };
        let (mut mesh, points) = match decoded.remove(&node.index()) {
            Some(result) => result?,
            None => decode_mesh(&node, &source, skin.map(|skin| skins_read[skin].2.as_slice()))?,
        };
        loose += points;
        if mesh.positions.is_empty() {
            continue;
        }

        // Handle EXT_mesh_gpu_instancing: emit one mesh instance per GPU instance TRS!
        let gpu_instances = read_gpu_instances(&json["nodes"][node.index()], &json, &buffers)?;
        if !gpu_instances.is_empty() {
            if skin.is_some() || !mesh.morph_targets.is_empty() {
                return Err(format!(
                    "mesh '{}' combines GPU instancing with skinning or morph targets",
                    mesh.name
                ));
            }
            let base_name = mesh.name.clone();
            let last = gpu_instances.len() - 1;
            for (inst_idx, &inst_local) in gpu_instances[..last].iter().enumerate() {
                let mut copy = mesh.clone();
                copy.name = format!("{base_name}_{inst_idx}");
                copy.set_matrix(up * (world * inst_local) * up.transpose());
                model.meshes.push(copy);
            }
            mesh.name = format!("{base_name}_{last}");
            mesh.set_matrix(up * (world * gpu_instances[last]) * up.transpose());
            model.meshes.push(mesh);
        } else {
            let model_mesh_idx = model.meshes.len();
            for (_, optic) in placed.drain(first_optic..) {
                model.gltf.optic_parents.insert(optic, model_mesh_idx);
            }
            if let Some(extras) = json["nodes"][node.index()]["extras"].as_object() {
                model.gltf.node_extras.insert(Target::Mesh(model_mesh_idx), extras.clone());
            }
            if let Some(extras) = json["meshes"][source.index()]["extras"].as_object() {
                let mut extras = extras.clone();
                extras.remove("targetNames");
                model.gltf.mesh_extras.insert(model_mesh_idx, extras);
            }
            if !mesh.morph_targets.is_empty() {
                morphed_nodes.push((node.index(), model_mesh_idx));
            }
            match skin {
                // The joints place the mesh in armature space, not its node.
                Some(skin) => mesh.skin = Some(skins_read[skin].1),
                None => {
                    mesh.set_matrix(up * world * up.transpose());
                    placed.push((node.index(), Target::Mesh(model_mesh_idx)));
                }
            }
            model.meshes.push(mesh);
        }
    }
    // A clip library declares joints in a skin but has no mesh node to use it.
    // Do not install unrelated skins when importing a scene with meshes.
    if model.meshes.is_empty() {
        for skin in document.skins() {
            if !skin.joints().any(|joint| visited.contains(&joint.index())) {
                continue;
            }
            let (read, _, associations) =
                read_skin(&skin, &buffers, &nodes, &local, &parents, true)?;
            install_skin(
                &mut model, &mut import_parents, read, &associations,
                &nodes, &local, &parents, &json, up,
            );
            skin_nodes.push(associations);
        }
    }
    if model.meshes.is_empty() && model.cameras.is_empty() && model.lights.is_empty()
        && model.skins.is_empty()
    {
        return Err("the glTF scene has no mesh, camera, light or armature".into());
    }
    drop(json);
    let mut bake_nodes = BakeNodes {
        order: &order,
        parents: &parents,
        local: &local,
        rest: None,
    };
    for animation in document.animations() {
        #[cfg(feature = "script")]
        if crate::native_script_ops::budget_expired() {
            return Err("import timed out (timeout_ms budget exceeded)".into());
        }
        if !(fps.is_finite() && fps > 0.) {
            return Err("the frame rate to bake the animation at is not positive".into());
        }
        bake(
            &document,
            &animation,
            &buffers,
            &placed,
            &skin_nodes,
            &import_parents,
            &morphed_nodes,
            &mut bake_nodes,
            fps,
            &mut model,
        )?;
    }
    drop(buffers);
    for (count, what) in [
        (skins, "mesh(es) have a skin but lack joint weights on one or more primitives"),
        (
            loose,
            "point or line primitive(s) imported as loose vertices",
        ),
    ] {
        if count > 0 {
            model.warnings.push(format!("{count} {what}"));
        }
    }
    model.sanitize_with_normalized_normals()?;
    // COLOR_0 multiplies the base colour only if every mesh using that material
    // has the attribute. Include variant assignments as well as active slots.
    let mut color_usage = vec![[false; 2]; model.materials.len()];
    for mesh in &model.meshes {
        let has_color = mesh.colors.iter().any(|(name, _)| name == "Color");
        let materials = mesh.slots.iter().copied().flatten()
            .chain(mesh.variant_materials.iter().filter_map(|mapping| mapping.material));
        for index in materials {
            color_usage[index][usize::from(has_color)] = true;
        }
    }
    for (material, [unpainted, painted]) in model.materials.iter_mut().zip(color_usage) {
        if painted && !unpainted {
            material.vertex_color = Some("Color".into());
        }
    }
    Ok(model)
}

/// What the written file makes a renderer draw and hold: `asset.export`'s
/// `gltf` receipt, with the contributors requested by the budget kept separately.
pub(super) type Contributors = BTreeMap<&'static str, Vec<Value>>;

pub(super) fn measure<'a>(
    json: &Value, mut image_bytes: impl FnMut(Range<usize>) -> Result<Cow<'a, [u8]>, String>,
    budget: Option<&serde_json::Map<String, Value>>,
) -> Result<(Value, Contributors), String> {
    let mut contributors = BTreeMap::new();
    let mut record = |limit, name: &str, value| {
        if budget.is_some_and(|limits| limits.contains_key(limit)) {
            *contributors.entry(limit).or_insert_with(BTreeMap::new)
                .entry(name.to_owned()).or_insert(0u64) += value;
        }
    };
    let count = |accessor: &Value| -> u64 {
        accessor
            .as_u64()
            .and_then(|i| json["accessors"][i as usize]["count"].as_u64())
            .unwrap_or(0)
    };
    let meshes = json["meshes"].as_array().map(Vec::as_slice).unwrap_or_default();
    let per_mesh: Vec<(u64, u64)> = meshes
        .iter()
        .map(|mesh| {
            let primitives = mesh["primitives"].as_array().map(Vec::as_slice).unwrap_or_default();
            let triangles = primitives
                .iter()
                .map(|p| {
                    let n = if p["indices"].is_null() {
                        count(&p["attributes"]["POSITION"])
                    } else {
                        count(&p["indices"])
                    };
                    match p["mode"].as_u64().unwrap_or(4) {
                        4 => n / 3,
                        5 | 6 => n.saturating_sub(2),
                        _ => 0,
                    }
                })
                .fold(0u64, u64::saturating_add);
            (triangles, primitives.len() as u64)
        })
        .collect();
    let mut instances = vec![0u64; meshes.len()];
    let mut stack: Vec<u64> = match json["scenes"].as_array() {
        Some(scenes) if !scenes.is_empty() => scenes
            .get(json["scene"].as_u64().unwrap_or(0) as usize)
            .and_then(|scene| scene["nodes"].as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect(),
        _ => (0..json["nodes"].as_array().map_or(0, Vec::len) as u64).collect(),
    };
    let mut seen = BTreeSet::new();
    while let Some(index) = stack.pop() {
        if !seen.insert(index) {
            continue;
        }
        let node = &json["nodes"][index as usize];
        if let Some(slot) = node["mesh"]
            .as_u64()
            .and_then(|m| instances.get_mut(m as usize))
        {
            let inst_count = node["extensions"]["EXT_mesh_gpu_instancing"]["attributes"]
                .as_object()
                .and_then(|attrs| attrs.values().next())
                .map(count)
                .filter(|&n| n > 0)
                .unwrap_or(1);
            *slot += inst_count;
        }
        stack.extend(
            node["children"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64),
        );
    }
    for ((mesh, (triangles, primitives)), n) in meshes.iter().zip(&per_mesh).zip(&instances) {
        let name = mesh["name"].as_str().unwrap_or("Mesh");
        record("triangles", name, triangles.saturating_mul(*n));
        record("primitives", name, primitives.saturating_mul(*n));
    }
    for material in json["materials"].as_array().into_iter().flatten() {
        record("materials", material["name"].as_str().unwrap_or("Material"), 1);
    }
    // The images materials sample, each once.
    let mut sampled = BTreeSet::new();
    fn texture_indices(value: &Value, out: &mut BTreeSet<u64>) {
        match value {
            Value::Object(map) => {
                for (key, item) in map {
                    match item["index"].as_u64() {
                        Some(index) if key.ends_with("Texture") => {
                            out.insert(index);
                        }
                        _ => texture_indices(item, out),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| texture_indices(item, out)),
            _ => {}
        }
    }
    let mut textures = BTreeSet::new();
    texture_indices(&json["materials"], &mut textures);
    for texture in textures {
        let texture = &json["textures"][texture as usize];
        // An extension's image is what a renderer holds, over its fallback.
        let extensions = &texture["extensions"];
        if let Some(image) = extensions["KHR_texture_basisu"]["source"]
            .as_u64()
            .or(extensions["EXT_texture_webp"]["source"].as_u64())
            .or(texture["source"].as_u64())
        {
            sampled.insert(image);
        }
    }
    let (mut texture_bytes, mut max_edge) = (0u64, 0u32);
    for &image in &sampled {
        let view = &json["bufferViews"][json["images"][image as usize]["bufferView"]
            .as_u64()
            .ok_or_else(|| format!("image {image} is not embedded"))?
            as usize];
        let start = view["byteOffset"].as_u64().unwrap_or(0) as usize;
        let len = view["byteLength"].as_u64().unwrap_or(0) as usize;
        let end = start.checked_add(len)
            .ok_or_else(|| format!("image {image} lies outside the binary chunk"))?;
        let data = image_bytes(start..end)?;
        let data = data.as_ref();
        // PNG, JPEG and WebP decode to RGBA8 with a full mip chain; a KTX2
        // image is held as its format and level count say.
        let (width, height, resident) = if ktx2::is_ktx2(data) {
            let header = ktx2::header(data)?;
            (header.width, header.height.max(1), header.resident_bytes())
        } else {
            let (width, height) = ba_imaging::texture_cap::encoded_dimensions(data)
                .map_err(|e| format!("image {image}: {e}"))?;
            (
                width,
                height,
                ktx2::level_bytes(width, height, 0, (1, 1), 1, 4),
            )
        };
        let edge = width.max(height);
        let image = &json["images"][image as usize];
        let name = image["name"].as_str().unwrap_or("Image");
        record("textures", name, 1);
        record("max_texture_edge", name, u64::from(edge));
        record("texture_bytes", name, resident);
        texture_bytes = texture_bytes.saturating_add(resident);
        max_edge = max_edge.max(edge);
    }
    let contributors = contributors.into_iter().map(|(limit, values)| {
        let mut values: Vec<_> = values.into_iter().filter(|(_, value)| *value > 0).collect();
        values.sort_unstable_by(|(a, x), (b, y)| y.cmp(x).then_with(|| a.cmp(b)));
        let top = values.into_iter().take(5).map(|(name, value)| json!({"name":name, "value":value})).collect();
        (limit, top)
    }).collect();
    Ok((json!({
        "triangles": total(&mut per_mesh.iter().zip(&instances).map(|((t, _), n)| t.saturating_mul(*n))),
        "unique_triangles": total(&mut per_mesh.iter().map(|m| m.0)),
        "primitives": total(&mut per_mesh.iter().zip(&instances).map(|((_, p), n)| p.saturating_mul(*n))),
        "materials": json["materials"].as_array().map_or(0, Vec::len),
        "textures": sampled.len(),
        "max_texture_edge": max_edge,
        "texture_bytes": texture_bytes,
        "extensions_required": json["extensionsRequired"].as_array().cloned().unwrap_or_default(),
    }), contributors))
}

pub(super) struct SeparateFiles {
    pub text: Vec<u8>,
    pub bin: Vec<u8>,
    pub images: Vec<(String, Vec<u8>)>,
}

fn file_uri(name: &str) -> String {
    name.bytes().map(|byte| match byte {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => char::from(byte).to_string(),
        _ => format!("%{byte:02X}"),
    }).collect()
}

fn take_images(
    json: &mut Value,
    bin: &mut Vec<u8>,
    bin_name: &str,
    json_name: &str,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let image_count = json["images"].as_array().map_or(0, Vec::len);
    let mut names = HashSet::from([bin_name.to_lowercase(), json_name.to_lowercase()]);
    let mut removed = HashSet::new();
    let mut images = Vec::new();
    for i in 0..image_count {
        let image = &json["images"][i];
        let Some(view) = image["bufferView"].as_u64().map(|v| v as usize) else { continue };
        let extension = match image["mimeType"].as_str() {
            Some("image/png") => "png",
            Some("image/jpeg") => "jpg",
            Some("image/webp") => "webp",
            Some("image/ktx2") => "ktx2",
            _ => return Err(format!("Image {i} has no supported MIME type")),
        };
        let name = image["name"].as_str().unwrap_or("Image");
        let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let clean: String = name.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
        let clean = clean.trim_matches([' ', '.']);
        let base = clean.strip_suffix(&format!(".{extension}")).unwrap_or(clean);
        let base = if base.is_empty() { "Image" } else { base };
        let mut name = format!("{base}.{extension}");
        let mut number = 1;
        while !names.insert(name.to_lowercase()) {
            name = format!("{base}_{number}.{extension}");
            number += 1;
        }
        let range = &json["bufferViews"][view];
        let start = range["byteOffset"].as_u64().unwrap_or(0) as usize;
        let len = range["byteLength"].as_u64().ok_or("Image view has no byteLength")? as usize;
        let data = start.checked_add(len).and_then(|end| bin.get(start..end))
            .ok_or("Image view is outside the binary chunk")?;
        removed.insert(view);
        json["images"][i].as_object_mut().unwrap().remove("bufferView");
        json["images"][i].as_object_mut().unwrap().remove("mimeType");
        json["images"][i]["uri"] = json!(file_uri(&name));
        images.push((name, data.to_vec()));
    }
    if !removed.is_empty() {
        super::draco::compact(json, bin, &removed)?;
        bin.resize(bin.len().next_multiple_of(4), 0);
    }
    Ok(images)
}

/// Write JSON and its buffer, extracting images only for the explicit separate format.
pub(super) fn split(
    mut json: Value,
    mut bin: Vec<u8>,
    bin_name: &str,
    image_sidecars: Option<&str>,
) -> Result<SeparateFiles, String> {
    let images = match image_sidecars {
        Some(json_name) => take_images(&mut json, &mut bin, bin_name, json_name)?,
        None => Vec::new(),
    };
    match json["buffers"].as_array_mut().and_then(|b| b.first_mut()) {
        Some(buffer) => {
            buffer["uri"] = json!(file_uri(bin_name));
            buffer["byteLength"] = json!(bin.len());
        }
        None if bin.is_empty() => {}
        None => return Err("the GLB has a binary chunk but no buffer".into()),
    }
    let text = serde_json::to_vec(&json).map_err(|e| e.to_string())?;
    Ok(SeparateFiles { text, bin, images })
}

struct SkinNodes {
    armature: Option<usize>,
    standalone: bool,
    /// glTF joint slots first (the indices used by JOINTS_n), intermediary nodes last.
    bones: Vec<usize>,
}
#[allow(clippy::too_many_arguments)]
fn install_skin(
    model: &mut Model,
    import_parents: &mut BTreeMap<usize, usize>,
    mut skin: Skin,
    links: &SkinNodes,
    nodes: &[gltf::Node<'_>],
    local: &[Mat4],
    parents: &[Option<usize>],
    json: &Value,
    up: Mat4,
) -> usize {
    if let Some(parent) = links.armature.and_then(|node| parents[node]) {
        skin.parent = Some(model.import_parent(parent, import_parents, |node| {
            let name = nodes[node].name().filter(|name| !name.is_empty())
                .map(str::to_owned).unwrap_or_else(|| format!("Node_{node}"));
            (name, up * local[node] * up.transpose(), parents[node])
        }));
    }
    let index = model.skins.len();
    if let Some(extras) = links.armature.and_then(|node| json["nodes"][node]["extras"].as_object()) {
        model.gltf.armature_extras.insert(index, extras.clone());
    }
    for (joint, &node) in links.bones.iter().enumerate() {
        if let Some(extras) = json["nodes"][node]["extras"].as_object() {
            model.gltf.bone_extras.entry(index).or_default().insert(joint, extras.clone());
        }
    }
    model.skins.push(skin);
    index
}


/// The change of basis a joint's parent-relative pose takes: only a root
/// joint turns Y up into Z up.
fn joint_basis(parent: Option<usize>, up: Mat4) -> Mat4 {
    parent.map_or(up, |_| Mat4::IDENTITY)
}

/// Blender's default bind pose: rigid joint locals, recovered from inverse
/// binds when the parent bind is also known. Pose locals retain source scale.
fn read_skin(
    skin: &gltf::Skin<'_>,
    buffers: &[Cow<'_, [u8]>],
    nodes: &[gltf::Node<'_>],
    local: &[Mat4],
    parents: &[Option<usize>],
    standalone: bool,
) -> Result<(Skin, Vec<Mat4>, SkinNodes), String> {
    let up = y_up_to_z_up();
    let down = up.transpose();
    let fail = || format!("skin {} has an invalid bind pose", skin.index());
    let mut bones: Vec<_> = skin.joints().map(|joint| joint.index()).collect();
    let joint_count = bones.len();
    if joint_count == 0 {
        return Err(fail());
    }
    let mut slots: BTreeMap<_, _> = bones.iter().copied().enumerate()
        .map(|(slot, node)| (node, slot)).collect();
    if slots.len() != joint_count {
        return Err(fail());
    }
    let skeleton = skin.skeleton().map(|n| n.index());
    let path = |node| {
        let mut out: Vec<usize> = std::iter::successors(Some(node), |&n| parents[n]).collect();
        out.reverse();
        out
    };
    let mut common = path(bones[0]);
    for other in bones.iter().skip(1).copied().chain(skeleton) {
        let p = path(other);
        common.truncate(common.iter().zip(&p).take_while(|(a, b)| a == b).count());
    }
    let armature = match common.last().copied() {
        Some(node) if slots.contains_key(&node) => parents[node],
        other => other,
    };
    for slot in 0..joint_count {
        let mut node = parents[bones[slot]];
        while let Some(ancestor) = node.filter(|n| Some(*n) != armature) {
            if slots.contains_key(&ancestor) {
                break;
            }
            slots.insert(ancestor, bones.len());
            bones.push(ancestor);
            node = parents[ancestor];
        }
    }
    let transform = armature.map_or(Mat4::IDENTITY, |n| up * local[n] * down);
    let bone_parents: Vec<_> = bones.iter()
        .map(|&n| parents[n].and_then(|p| slots.get(&p).copied()))
        .collect();
    let reader = skin.reader(|buffer| buffers.get(buffer.index()).map(Cow::as_ref));
    let inverse = reader.read_inverse_bind_matrices().map(|matrices| {
        matrices.map(|m| Mat4::from_cols_array_2d(&m)).collect::<Vec<_>>()
    });
    if let Some(inverse) = &inverse
        && (inverse.len() != joint_count
            || inverse.iter().any(|m| !m.is_finite() || !m.inverse().is_finite()))
    {
        return Err(fail());
    }
    let skeleton_parent = skeleton.and_then(|n| if slots.get(&n).is_some_and(|&s| s < joint_count) {
        parents[n]
    } else {
        Some(n)
    });
    let mut bind_local = Vec::with_capacity(bones.len());
    for (slot, &node) in bones.iter().enumerate() {
        let mut source = local[node];
        if let Some(ibm) = &inverse
            && let Some(child) = ibm.get(slot)
        {
            let parent = match parents[node] {
                None => Some(Mat4::IDENTITY),
                Some(p) => slots.get(&p).and_then(|&i| ibm.get(i)).copied()
                    .or_else(|| (Some(p) == skeleton_parent).then_some(Mat4::IDENTITY)),
            };
            if let Some(parent) = parent {
                source = parent * child.inverse();
            }
        }
        let (_, rotation, translation) = source.to_scale_rotation_translation();
        if !rotation.is_finite() || !translation.is_finite() {
            return Err(fail());
        }
        bind_local.push(Mat4::from_rotation_translation(rotation.normalize(), translation));
    }
    let mut children = vec![Vec::new(); bones.len()];
    let mut pending = Vec::new();
    for (slot, &parent) in bone_parents.iter().enumerate() {
        if let Some(parent) = parent {
            children[parent].push(slot);
        } else {
            pending.push(slot);
        }
    }
    let mut bind = vec![Mat4::IDENTITY; bones.len()];
    let mut lengths = vec![1.; bones.len()];
    while let Some(slot) = pending.pop() {
        let parent = bone_parents[slot];
        let local = bind_local[slot];
        bind[slot] = parent.map_or(local, |p| bind[p] * local);
        lengths[slot] = children[slot].iter()
            .map(|&child| bind_local[child].w_axis.truncate().length())
            .filter(|&length| length > 0.004)
            .reduce(f32::min)
            .or_else(|| parent.map(|p| lengths[p]))
            .unwrap_or_else(|| {
                let length = local.w_axis.truncate().length();
                if length > 0.004 { length } else { 1. }
            });
        pending.extend(children[slot].iter().copied());
    }
    let length_scale = if standalone {
        let (scale, _, _) = transform.to_scale_rotation_translation();
        let largest = scale.max_element();
        if !largest.is_finite() || largest <= 0. {
            return Err(fail());
        }
        largest
    } else {
        1.
    };
    let joints = bones.iter().enumerate().map(|(slot, &node)| {
        let parent = bone_parents[slot];
        let name = nodes[node].name().filter(|name| !name.is_empty())
            .map(str::to_owned).unwrap_or_else(|| {
                let prefix = if standalone { "Node" } else { "Bone" };
                format!("{prefix}_{node}")
            });
        let pose_local = joint_basis(parent, up) * local[node];
        let rest = up * bind[slot];
        let mut joint=Joint::from_rest(name,parent,rest,lengths[slot] / length_scale,pose_local);
        // Use the source joint's bind axes in armature space for script poses.
        joint.axes = Some(joint.rest_rotation.normalize().to_array());
        joint
    }).collect();
    let bound = if standalone {
        Vec::new()
    } else {
        (0..joint_count).map(|slot| {
            bind[slot] * inverse.as_ref().map_or(Mat4::IDENTITY, |ibm| ibm[slot])
        }).collect()
    };
    let node_name = standalone.then(|| armature.and_then(|n| nodes[n].name())).flatten();
    let name = node_name.filter(|name| !name.is_empty())
        .or_else(|| skin.name().filter(|name| !name.is_empty()))
        .map(str::to_owned).unwrap_or_else(|| {
            if standalone { "Armature".into() } else { format!("Armature_{}", skin.index()) }
        });
    Ok((Skin { name, joints, transform, parent: None, motions: Vec::new() },bound,SkinNodes { armature, bones, standalone }))
}
/// One animated property of a node.
struct Curve<'a> {
    node: usize,
    property: gltf::animation::Property,
    interpolation: gltf::animation::Interpolation,
    times: Cow<'a, [f32]>,
    values: CurveValues<'a>,
}

/// Store the original width; only pad sampled translation/scale rows.
enum CurveValues<'a> {
    Vector(Cow<'a, [[f32; 3]]>),
    Rotation(Cow<'a, [[f32; 4]]>),
}

impl CurveValues<'_> {
    fn row(&self, i: usize) -> [f32; 4] {
        match self {
            Self::Vector(values) => {
                let [x, y, z] = values[i];
                [x, y, z, 0.]
            }
            Self::Rotation(values) => values[i],
        }
    }
}

impl Curve<'_> {
    fn sample(&self, time: f32, next: &mut usize) -> [f32; 4] {
        use gltf::animation::{Interpolation, Property};
        let cubic = self.interpolation == Interpolation::CubicSpline;
        let value = |key: usize| self.values.row(if cubic { key * 3 + 1 } else { key });
        let last = self.times.len() - 1;
        let rotation = self.property == Property::Rotation;
        let unit = |v: [f32; 4]| {
            if rotation {
                glam::Quat::from_array(v).normalize().to_array()
            } else {
                v
            }
        };
        if time <= self.times[0] {
            return unit(value(0));
        }
        if time >= self.times[last] {
            return unit(value(last));
        }
        if time >= self.times[*next - 1] {
            while *next < last && self.times[*next] <= time {
                *next += 1;
            }
        } else {
            // A snapped STEP boundary may sample before the previous time.
            *next = self.times.partition_point(|at| *at <= time).clamp(1, last);
        }
        let next = *next;
        let (t0, t1) = (self.times[next - 1], self.times[next]);
        let span = t1 - t0;
        let s = if span > 0. { (time - t0) / span } else { 0. };
        let (a, b) = (value(next - 1), value(next));
        match self.interpolation {
            Interpolation::Step => unit(a),
            // Blender keys quaternion components linearly and normalizes the result.
            Interpolation::Linear if rotation => glam::Quat::from_array(a)
                .normalize()
                .lerp(glam::Quat::from_array(b).normalize(), s)
                .to_array(),
            Interpolation::Linear => std::array::from_fn(|i| a[i] + (b[i] - a[i]) * s),
            Interpolation::CubicSpline => {
                let out = self.values.row((next - 1) * 3 + 2);
                let into = self.values.row(next * 3);
                let (s2, s3) = (s * s, s * s * s);
                unit(std::array::from_fn(|i| {
                    (2. * s3 - 3. * s2 + 1.) * a[i]
                        + (s3 - 2. * s2 + s) * span * out[i]
                        + (-2. * s3 + 3. * s2) * b[i]
                        + (s3 - s2) * span * into[i]
                }))
            }
        }
    }
}

fn read_accessor_floats(
    acc: &gltf::Accessor<'_>,
    buffers: &[Cow<'_, [u8]>],
    width: usize,
) -> Option<Vec<f32>> {
    let view = acc.view()?;
    let buf = buffers.get(view.buffer().index())?;
    let start = view.offset() + acc.offset();
    let comp_sz = acc.data_type().size();
    let elem_sz = comp_sz * width;
    let stride = view.stride().unwrap_or(elem_sz);
    let count = acc.count();
    let normalized = acc.normalized();
    let mut out = Vec::with_capacity(count * width);
    for i in 0..count {
        let base = start + i * stride;
        if base + elem_sz > buf.len() {
            return None;
        }
        for c in 0..width {
            let s = base + c * comp_sz;
            let raw = match acc.data_type() {
                gltf::accessor::DataType::I8 => f32::from(buf[s] as i8),
                gltf::accessor::DataType::U8 => f32::from(buf[s]),
                gltf::accessor::DataType::I16 => {
                    f32::from(i16::from_le_bytes([buf[s], buf[s + 1]]))
                }
                gltf::accessor::DataType::U16 => {
                    f32::from(u16::from_le_bytes([buf[s], buf[s + 1]]))
                }
                gltf::accessor::DataType::U32 => {
                    u32::from_le_bytes([buf[s], buf[s + 1], buf[s + 2], buf[s + 3]]) as f32
                }
                gltf::accessor::DataType::F32 => {
                    f32::from_le_bytes([buf[s], buf[s + 1], buf[s + 2], buf[s + 3]])
                }
            };
            let v = if normalized {
                match acc.data_type() {
                    gltf::accessor::DataType::I8 => (raw / 127.0).max(-1.0),
                    gltf::accessor::DataType::U8 => raw / 255.0,
                    gltf::accessor::DataType::I16 => (raw / 32767.0).max(-1.0),
                    gltf::accessor::DataType::U16 => raw / 65535.0,
                    _ => raw,
                }
            } else {
                raw
            };
            out.push(v);
        }
    }
    Some(out)
}

/// Read EXT_mesh_gpu_instancing TRS transforms for a node, if present.
fn read_gpu_instances(
    node_json: &Value,
    root: &Value,
    buffers: &[Cow<'_, [u8]>],
) -> Result<Vec<Mat4>, String> {
    let Some(attrs) = node_json["extensions"]["EXT_mesh_gpu_instancing"]["attributes"].as_object()
    else {
        return Ok(Vec::new());
    };
    let read_acc = |key: &str, width: usize| -> Result<Option<Vec<f32>>, String> {
        let Some(idx) = attrs.get(key).and_then(Value::as_u64) else {
            return Ok(None);
        };
        let acc = &root["accessors"][idx as usize];
        let count = acc["count"].as_u64().unwrap_or(0) as usize;
        let view_idx = acc["bufferView"]
            .as_u64()
            .ok_or_else(|| format!("EXT_mesh_gpu_instancing {key} missing bufferView"))?
            as usize;
        let view = &root["bufferViews"][view_idx];
        let buf = buffers
            .get(view["buffer"].as_u64().unwrap_or(0) as usize)
            .ok_or("EXT_mesh_gpu_instancing missing buffer")?;
        let base = view["byteOffset"].as_u64().unwrap_or(0) as usize
            + acc["byteOffset"].as_u64().unwrap_or(0) as usize;
        let comp = acc["componentType"].as_u64().unwrap_or(5126);
        let csz = match comp {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            _ => 4,
        };
        let esz = width * csz;
        let stride = view["byteStride"].as_u64().unwrap_or(esz as u64) as usize;
        let norm = acc["normalized"].as_bool().unwrap_or(false);
        let mut out = Vec::with_capacity(count * width);
        for i in 0..count {
            let off = base + i * stride;
            if off + esz > buf.len() {
                return Err("EXT_mesh_gpu_instancing accessor out of bounds".into());
            }
            for c in 0..width {
                let s = off + c * csz;
                let raw = match comp {
                    5120 => f32::from(buf[s] as i8),
                    5121 => f32::from(buf[s]),
                    5122 => f32::from(i16::from_le_bytes([buf[s], buf[s + 1]])),
                    5123 => f32::from(u16::from_le_bytes([buf[s], buf[s + 1]])),
                    _ => f32::from_le_bytes([buf[s], buf[s + 1], buf[s + 2], buf[s + 3]]),
                };
                let val = if norm {
                    match comp {
                        5120 => (raw / 127.0).max(-1.0),
                        5121 => raw / 255.0,
                        5122 => (raw / 32767.0).max(-1.0),
                        5123 => raw / 65535.0,
                        _ => raw,
                    }
                } else {
                    raw
                };
                out.push(val);
            }
        }
        Ok(Some(out))
    };
    let trans = read_acc("TRANSLATION", 3)?;
    let rots = read_acc("ROTATION", 4)?;
    let scales = read_acc("SCALE", 3)?;
    let count = trans
        .as_ref()
        .map(|v| v.len() / 3)
        .or_else(|| rots.as_ref().map(|v| v.len() / 4))
        .or_else(|| scales.as_ref().map(|v| v.len() / 3))
        .unwrap_or(0);
    let mut mats = Vec::with_capacity(count);
    for i in 0..count {
        let t = trans
            .as_ref()
            .map(|v| glam::Vec3::new(v[i * 3], v[i * 3 + 1], v[i * 3 + 2]))
            .unwrap_or(glam::Vec3::ZERO);
        let r = rots
            .as_ref()
            .map(|v| {
                glam::Quat::from_xyzw(v[i * 4], v[i * 4 + 1], v[i * 4 + 2], v[i * 4 + 3])
                    .normalize()
            })
            .unwrap_or(glam::Quat::IDENTITY);
        let s = scales
            .as_ref()
            .map(|v| glam::Vec3::new(v[i * 3], v[i * 3 + 1], v[i * 3 + 2]))
            .unwrap_or(glam::Vec3::ONE);
        mats.push(Mat4::from_scale_rotation_translation(s, r, t));
    }
    Ok(mats)
}

/// One morph weight animation curve for a node.
struct MorphCurve<'a> {
    node: usize,
    target_count: usize,
    interpolation: gltf::animation::Interpolation,
    times: Cow<'a, [f32]>,
    values: Cow<'a, [f32]>,
}

impl MorphCurve<'_> {
    fn sample(&self, time: f32, target: usize) -> f32 {
        use gltf::animation::Interpolation;
        let k = self.target_count;
        let cubic = self.interpolation == Interpolation::CubicSpline;
        let value = |key: usize| {
            let stride = if cubic { 3 * k } else { k };
            let off = if cubic {
                key * stride + k + target
            } else {
                key * stride + target
            };
            self.values.get(off).copied().unwrap_or(0.0)
        };
        let last = self.times.len() - 1;
        if time <= self.times[0] {
            return value(0);
        }
        if time >= self.times[last] {
            return value(last);
        }
        let next = self.times.partition_point(|at| *at <= time).clamp(1, last);
        let (t0, t1) = (self.times[next - 1], self.times[next]);
        let span = t1 - t0;
        let s = if span > 0. { (time - t0) / span } else { 0. };
        let (a, b) = (value(next - 1), value(next));
        match self.interpolation {
            Interpolation::Step => a,
            Interpolation::Linear => a + (b - a) * s,
            Interpolation::CubicSpline => {
                let out = self
                    .values
                    .get((next - 1) * 3 * k + 2 * k + target)
                    .copied()
                    .unwrap_or(0.0);
                let into = self
                    .values
                    .get(next * 3 * k + target)
                    .copied()
                    .unwrap_or(0.0);
                let (s2, s3) = (s * s, s * s * s);
                (2. * s3 - 3. * s2 + 1.) * a
                    + (s3 - 2. * s2 + s) * span * out
                    + (-2. * s3 + 3. * s2) * b
                    + (s3 - s2) * span * into
            }
        }
    }
}

type Trs = ([f32; 3], [f32; 4], [f32; 3]);

struct BakeNodes<'a> {
    order: &'a [usize],
    parents: &'a [Option<usize>],
    local: &'a [Mat4],
    rest: Option<(Vec<Trs>, Vec<Mat4>)>,
}

/// Bake the animation into each placed object's world transform, skin joint poses,
/// and morph target weights at whole frames. A frame is its number of frame times after time zero.
#[allow(clippy::too_many_arguments)]
fn bake(
    document: &gltf::Document,
    animation: &gltf::Animation<'_>,
    buffers: &[Cow<'_, [u8]>],
    placed: &[(usize, Target)],
    skin_nodes: &[SkinNodes],
    import_parents: &BTreeMap<usize, usize>,
    morphed_nodes: &[(usize, usize)],
    nodes: &mut BakeNodes<'_>,
    fps: f32,
    model: &mut Model,
) -> Result<(), String> {
    use gltf::animation::{Property, util::ReadOutputs};
    let standalone = skin_nodes.iter().any(|skin| skin.standalone);
    let mut label = animation
        .name()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let prefix = if standalone { "Anim" } else { "Animation" };
            format!("{prefix}_{}", animation.index())
        });
    if standalone && model.animations.contains(&label) {
        let base = label.clone();
        for i in 1.. {
            label = format!("{base}.{i:03}");
            if !model.animations.contains(&label) {
                break;
            }
        }
    }
    let index = model.animations.len();
    model.animations.push(label.clone());
    let mut curves = Vec::new();
    let mut morph_curves = Vec::new();
    let mut first_input = None;
    let mut shared_input = true;
    for channel in animation.channels() {
        let reader = channel.reader(|buffer| buffers.get(buffer.index()).map(Cow::as_ref));
        let bad = || format!("{label}: channel {} has no readable keys", channel.index());
        let sampler = channel.sampler();
        let input = sampler.input();
        shared_input &= *first_input.get_or_insert(input.index()) == input.index();
        let times = AccessorRows::<f32>::read(input, buffers)
            .ok_or_else(bad)?.into_column();
        let interpolation = sampler.interpolation();
        let per_key = if interpolation == gltf::animation::Interpolation::CubicSpline {
            3
        } else {
            1
        };
        let rising = times.windows(2).all(|pair| pair[0] < pair[1]);
        if times.is_empty() || !rising || times.iter().any(|t| !t.is_finite()) {
            return Err(bad());
        }
        match reader.read_outputs().ok_or_else(bad)? {
            ReadOutputs::Translations(_) | ReadOutputs::Scales(_) => {
                let values = AccessorRows::<[f32; 3]>::read(sampler.output(), buffers)
                    .ok_or_else(bad)?.into_column();
                if values.len() != times.len() * per_key
                    || values.iter().flatten().any(|v| !v.is_finite())
                {
                    return Err(bad());
                }
                curves.push(Curve {
                    node: channel.target().node().index(),
                    property: channel.target().property(),
                    interpolation,
                    times,
                    values: CurveValues::Vector(values),
                });
            }
            ReadOutputs::Rotations(values) => {
                let values = match values {
                    gltf::animation::util::Rotations::F32(_) => {
                        AccessorRows::<[f32; 4]>::read(sampler.output(), buffers)
                            .ok_or_else(bad)?.into_column()
                    }
                    values => Cow::Owned(values.into_f32().collect()),
                };
                if values.len() != times.len() * per_key
                    || values.iter().flatten().any(|v| !v.is_finite())
                {
                    return Err(bad());
                }
                curves.push(Curve {
                    node: channel.target().node().index(),
                    property: channel.target().property(),
                    interpolation,
                    times,
                    values: CurveValues::Rotation(values),
                });
            }
            ReadOutputs::MorphTargetWeights(values) => {
                let values = match values {
                    gltf::animation::util::MorphTargetWeights::F32(_) => {
                        AccessorRows::<f32>::read(sampler.output(), buffers)
                            .ok_or_else(bad)?.into_column()
                    }
                    values => Cow::Owned(values.into_f32().collect()),
                };
                let denom = times.len() * per_key;
                if denom == 0 || !values.len().is_multiple_of(denom) || values.is_empty() {
                    return Err(bad());
                }
                let target_count = values.len() / denom;
                if values.iter().any(|v| !v.is_finite()) {
                    return Err(bad());
                }
                morph_curves.push(MorphCurve {
                    node: channel.target().node().index(),
                    target_count,
                    interpolation,
                    times,
                    values,
                });
            }
        }
    }
    if curves.is_empty() && morph_curves.is_empty() {
        model.import_frames.push(Vec::new());
        return Ok(());
    }
    let times = || curves.iter().map(|t| t.times.as_ref()).chain(morph_curves.iter().map(|t| t.times.as_ref()))
        .take(if shared_input { 1 } else { usize::MAX })
        .flatten().copied().map(|time| f64::from(time) * f64::from(fps));
    let (first, last) = times().fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), t| (min.min(t), max.max(t)));
    let mut frames = take_frames(first, last, times()).map_err(|e| format!("{label}: {e}"))?;
    let authored_frame = |time: f32| {
        let frame = time * fps;
        if frame == 0. { 0. } else { frame }
    };
    if standalone {
        // The shared bake also snaps near-integer frames. Keep the unsnapped
        // keys as well for channels that can be written without resampling.
        frames.extend(curves.iter().flat_map(|curve| curve.times.iter().copied().map(authored_frame)));
        frames.sort_unstable_by(f32::total_cmp);
        frames.dedup_by(|a, b| a.total_cmp(b).is_eq());
    }
    use gltf::animation::Interpolation::{CubicSpline, Step};
    // Duplicate the left limit at the preceding representable frame so a
    // baked linear FCurve doesn't ramp across a source STEP discontinuity.
    let mut steps = BTreeMap::new();
    let step_times = curves.iter().filter(|t| t.interpolation == Step).map(|t| &t.times)
        .chain(morph_curves.iter().filter(|t| t.interpolation == Step).map(|t| &t.times));
    for &time in step_times.flat_map(|times| times.iter().skip(1)) {
        let mut frame = if standalone { authored_frame(time) } else { time * fps };
        if !standalone && (frame - frame.round()).abs() < 2e-5 {
            frame = frame.round();
        }
        steps.insert(frame.to_bits(), time);
    }
    for &frame in &frames {
        if let Some(&time) = steps.get(&frame.to_bits()) {
            steps.entry(frame.next_down().to_bits()).or_insert(time.next_down());
        }
    }
    if !steps.is_empty() || standalone {
        frames.extend(steps.keys().copied().map(f32::from_bits));
        frames.sort_unstable_by(f32::total_cmp);
        frames.dedup();
    }
    let time_at = |frame: f32| steps.get(&frame.to_bits()).copied().unwrap_or(frame / fps);
    let first_frame = frames[0].floor() as i32;
    if !curves.is_empty() {
        let BakeNodes {order, parents, local: local_matrices, rest} = nodes;
        let mut keyed = vec![false; local_matrices.len()];
        for curve in &curves {
            keyed[curve.node] = true;
        }
        let mut moving = keyed.clone();
        let mut moving_order = Vec::new();
        for &node in *order {
            moving[node] |= parents[node].is_some_and(|parent| moving[parent]);
            if moving[node] {
                moving_order.push(node);
            }
        }
        let (rest, fixed_world) = rest.get_or_insert_with(|| {
            let rest = document.nodes().map(|node| node.transform().decomposed()).collect();
            let mut world = vec![Mat4::IDENTITY; local_matrices.len()];
            for &node in *order {
                let matrix = local_matrices[node];
                world[node] = parents[node].map_or(matrix, |parent| world[parent] * matrix);
            }
            (rest, world)
        });
        let up = y_up_to_z_up();
        let inverse_up = up.transpose();
        let moving_targets: Vec<_> = placed.iter().copied().filter(|(node, _)| moving[*node]).collect();
        let mut motions: Vec<Motion> = moving_targets
            .iter()
            .map(|(_, target)| Motion {
                animation: index,
                target: *target,
                first_frame,
                transforms: Vec::with_capacity(frames.len()),
            })
            .collect();
        let moving_joints: Vec<_> = skin_nodes.iter().enumerate().flat_map(|(skin, links)| {
            links.bones.iter().copied().enumerate().map(move |(joint, node)| (node, skin, joint))
        }).filter(|(node, _, _)| keyed[*node]).collect();
        for &(node, skin, joint) in &moving_joints {
            let properties = [Property::Translation, Property::Rotation, Property::Scale];
            let channels = properties.map(|property| curves.iter().find(|curve| curve.node == node && curve.property == property));
            model.gltf.bone_channels.insert((index, skin, joint), channels.map(|curve| curve.is_some()));
            if skin_nodes[skin].standalone {
                let keys = channels.map(|curve| {
                    let curve = curve.filter(|curve| curve.interpolation != CubicSpline)?;
                    let samples = curve.times.iter().map(|&time| {
                        frames.binary_search_by(|candidate| candidate.total_cmp(&authored_frame(time)))
                            .map_err(|_| format!("{label}: an authored key is missing from the bake"))
                    }).collect::<Result<Vec<_>, _>>();
                    Some(samples.map(|mut samples| {
                        samples.dedup();
                        BoneKeys { samples, step: curve.interpolation == Step }
                    }))
                });
                let [location, rotation, scale] = keys;
                model.gltf.bone_keys.insert((index, skin, joint), [
                    location.transpose()?, rotation.transpose()?, scale.transpose()?,
                ]);
            }
            if let Some(curve) = curves.iter().find(|curve| {
                curve.node == node && curve.property == Property::Translation && curve.interpolation == CubicSpline
            }) {
                let axes = joint_basis(model.skins[skin].joints[joint].parent, up);
                let vector = |v: [f32; 3]| axes.transform_vector3(glam::Vec3::from_array(v));
                let CurveValues::Vector(values) = &curve.values else { unreachable!() };
                let keys = curve.times.iter().zip(values.as_chunks::<3>().0).map(|(&time, &[incoming, value, outgoing])| {
                    (time * fps, [(vector(incoming) / fps).to_array(), vector(value).to_array(), (vector(outgoing) / fps).to_array()])
                }).collect();
                model.gltf.cubic_bone_locations.insert((index, skin, joint), keys);
            }
        }
        if curves.iter().any(|curve| curve.interpolation == CubicSpline
            && (curve.property != Property::Translation || placed.iter().any(|(node, _)| *node == curve.node)
                || !moving_joints.iter().any(|&(node, _, _)| node == curve.node)))
            || morph_curves.iter().any(|curve| curve.interpolation == CubicSpline)
        {
            model.warnings.push(format!("{label}: glTF cubic channels requiring transform sampling are baked to linear keys"));
        }
        let mut armature_motions: Vec<_> = skin_nodes.iter().enumerate().filter_map(|(skin, links)| {
            let node = links.armature.filter(|&node| keyed[node])?;
            Some((node, skin, ArmatureMotion { animation: index, first_frame, transforms: Vec::with_capacity(frames.len()) }))
        }).collect();
        let mut parent_motions: Vec<_> = import_parents.iter().filter_map(|(&node, &parent)| {
            keyed[node].then_some((node, parent, ArmatureMotion {
                animation: index, first_frame, transforms: Vec::with_capacity(frames.len()),
            }))
        }).collect();
        let joint_bases: Vec<_> = moving_joints.iter().map(|&(_, skin, joint)| {
            joint_basis(model.skins[skin].joints[joint].parent, up)
        }).collect();
        let mut bone_motions: Vec<BoneMotion> = moving_joints
            .iter()
            .map(|&(_, skin, joint)| BoneMotion {
                animation: index,
                skin,
                joint,
                first_frame,
                transforms: Vec::with_capacity(frames.len()),
            })
            .collect();
        let mut world = fixed_world.clone();
        let mut sampled = local_matrices.to_vec();
        let mut local = rest.clone();
        let keyed_order: Vec<_> = moving_order.iter().copied().filter(|&node| keyed[node]).collect();
        let mut needs_world = vec![false; keyed.len()];
        for &(node, _) in &moving_targets {
            let mut node = node;
            while moving[node] && !std::mem::replace(&mut needs_world[node], true) {
                let Some(parent) = parents[node] else { break };
                node = parent;
            }
        }
        moving_order.retain(|&node| needs_world[node]);
        let mut next_keys = vec![1; curves.len()];
        for (_sample, &frame) in frames.iter().enumerate() {
            #[cfg(feature = "script")]
            if _sample % 16 == 0 && crate::native_script_ops::budget_expired() {
                return Err("import timed out (timeout_ms budget exceeded)".into());
            }
            let time = time_at(frame);
            for &node in &keyed_order {
                local[node] = rest[node];
            }
            for (curve, next) in curves.iter().zip(&mut next_keys) {
                let value = curve.sample(time, next);
                let (translation, rotation, scale) = &mut local[curve.node];
                match curve.property {
                    Property::Translation => translation.copy_from_slice(&value[..3]),
                    Property::Rotation => *rotation = value,
                    Property::Scale => scale.copy_from_slice(&value[..3]),
                    Property::MorphTargetWeights => {}
                }
            }
            for &node in &keyed_order {
                let (translation, rotation, scale) = local[node];
                sampled[node] = Mat4::from_scale_rotation_translation(
                    scale.into(),
                    glam::Quat::from_array(rotation),
                    translation.into(),
                );
            }
            for &node in &moving_order {
                let matrix = sampled[node];
                world[node] = parents[node].map_or(matrix, |parent| world[parent] * matrix);
            }
            for ((node, target), motion) in moving_targets.iter().zip(&mut motions) {
                let world = world[*node];
                if !world.is_finite() {
                    return Err(format!("{label}: node {node} has a non-finite transform"));
                }
                let transform = match target {
                    Target::Mesh(_) => up * world * inverse_up,
                    Target::Camera(_) | Target::Light(_) => up * world,
                };
                motion.transforms.push(rows(transform));
            }
            for (node, _, motion) in armature_motions.iter_mut().chain(&mut parent_motions) {
                motion.transforms.push(rows(up * sampled[*node] * inverse_up));
            }
            for ((motion, &(node, _, _)), basis) in bone_motions.iter_mut().zip(&moving_joints).zip(&joint_bases) {
                let local = *basis * sampled[node];
                if !local.is_finite() {
                    return Err(format!("{label}: joint node {node} has a non-finite transform"));
                }
                motion.transforms.push(rows(local));
            }
        }
        model.motions.extend(motions);
        model.bone_motions.extend(bone_motions);
        for (_, skin, motion) in armature_motions {
            model.skins[skin].motions.push(motion);
        }
        for (_, parent, motion) in parent_motions {
            model.import_parents[parent].motions.push(motion);
        }
    }

    for mc in &morph_curves {
        for &(node_idx, mesh_idx) in morphed_nodes {
            if node_idx != mc.node {
                continue;
            }
            let max_targets = model
                .meshes
                .get(mesh_idx)
                .map_or(0, |m| m.morph_targets.len())
                .min(mc.target_count);
            for target_idx in 0..max_targets {
                let weights = frames.iter().map(|&frame| mc.sample(time_at(frame), target_idx)).collect();
                model.morph_motions.push(MorphMotion {
                    animation: index,
                    mesh: mesh_idx,
                    target: target_idx,
                    first_frame,
                    weights,
                });
            }
        }
    }
    model.import_frames.push(frames);
    Ok(())
}
struct GlbChunks {
    text: Vec<u8>,
    bin_len: usize,
    total: u32,
}

impl GlbChunks {
    fn new(json: &Value, bin_len: usize) -> Result<Self, String> {
        Self::from_text(serde_json::to_vec(json).map_err(|e| e.to_string())?, bin_len)
    }

    fn from_text(mut text: Vec<u8>, bin_len: usize) -> Result<Self, String> {
        text.resize(text.len().next_multiple_of(4), b' ');
        let chunk = if bin_len == 0 { 0 } else { 8 + bin_len.next_multiple_of(4) };
        let total = u32::try_from(12 + 8 + text.len() + chunk)
            .map_err(|_| "the GLB would exceed 4 GiB".to_string())?;
        Ok(Self { text, bin_len, total })
    }

    fn write<W: Write>(&self, mut out: W, bin: impl FnOnce(&mut W) -> std::io::Result<()>) -> std::io::Result<()> {
        out.write_all(b"glTF\x02\0\0\0")?;
        out.write_all(&self.total.to_le_bytes())?;
        out.write_all(&(self.text.len() as u32).to_le_bytes())?;
        out.write_all(b"JSON")?;
        out.write_all(&self.text)?;
        if self.bin_len > 0 {
            let aligned = self.bin_len.next_multiple_of(4);
            out.write_all(&(aligned as u32).to_le_bytes())?;
            out.write_all(b"BIN\0")?;
            bin(&mut out)?;
            out.write_all(&[0; 3][..aligned - self.bin_len])?;
        }
        Ok(())
    }
}

/// A GLB file of the document and its binary chunk.
pub fn pack(json: &Value, bin: &[u8]) -> Result<Vec<u8>, String> {
    let chunks = GlbChunks::new(json, bin.len())?;
    let mut out = Vec::with_capacity(chunks.total as usize);
    chunks.write(&mut out, |out| out.write_all(bin)).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Write the staged container once. Its existing BIN stays on disk unless
/// compression or texture resizing required a replacement.
pub(super) fn write_staged_glb(
    path: &Path, text: Vec<u8>, mut base: &std::fs::File, base_len: usize, bin: &[u8],
) -> Result<u64, String> {
    let chunks = GlbChunks::from_text(text, base_len + bin.len())?;
    let mut out = std::fs::File::create(path).map_err(|e| e.to_string())?;
    chunks.write(&mut out, |out| {
        if base_len > 0 {
            base.rewind()?;
            if std::io::copy(&mut base.take(base_len as u64), out)? != base_len as u64 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
        }
        out.write_all(bin)
    }).map_err(|e| e.to_string())?;
    Ok(u64::from(chunks.total))
}

/// How a material slot (`baseColorTexture`, `normalTexture`, ...) reads its image.
fn slot_use(key: &str) -> TextureUse {
    let key = key.to_ascii_lowercase();
    if key.contains("normal") {
        TextureUse::Normal
    } else if ["color", "emissive", "diffuse", "specularglossiness"]
        .iter()
        .any(|k| key.contains(k))
    {
        TextureUse::Colour
    } else {
        TextureUse::Data
    }
}

/// Every texture the materials sample, with how: any `...Texture` object
/// holding an index, core and extension slots alike.
fn texture_slots(value: &Value, key: Option<&str>, out: &mut Vec<(usize, TextureUse)>) {
    match value {
        Value::Object(map) => {
            if let (Some(key), Some(index)) = (key, map.get("index").and_then(Value::as_u64))
                && key.ends_with("Texture")
            {
                out.push((index as usize, slot_use(key)));
            }
            for (k, v) in map {
                texture_slots(v, Some(k), out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| texture_slots(v, None, out)),
        _ => {}
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;
    use crate::native_assets_ops::{model::matrix, scene};
    use ba_core::dom::NativeEngine;
    use glam::Vec3;

    #[test]
    fn gltf_chunk_streaming_preserves_container_layout() {
        let fixture = b"glTF\x02\0\0\0\x24\0\0\0\x04\0\0\0JSON{}  \x04\0\0\0BIN\0\x01\x02\x03\0";
        let stream = std::io::BufReader::with_capacity(3, Cursor::new(fixture));
        let (json, range) = glb_index(stream, fixture.len() as u64).unwrap();
        assert_eq!(json, json!({}));
        let range = range.unwrap();
        assert_eq!(fixture[range.clone()], [1, 2, 3, 0]);
        assert_eq!(pack(&json, &[1, 2, 3]).unwrap(), fixture);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("staged.glb");
        let mut base = tempfile::tempfile_in(dir.path()).unwrap();
        base.write_all(&fixture[range]).unwrap();
        let json = json!({"buffers":[{"byteLength":7}]});
        let text = serde_json::to_vec(&json).unwrap();
        write_staged_glb(&path, text, &base, 4, &[4, 5, 6]).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            pack(&json, &[1, 2, 3, 0, 4, 5, 6]).unwrap()
        );
    }

    #[test]
    fn interleaved_import_matches_packed_save_and_defers_evaluation() {
        use crate::native_core_ops::testkit::Harness;
        use ba_core::dom::{Kind, eval::bsg_lower_calls};

        let glb = |interleaved: bool| {
            let rows = [
                [0f32, 0., 0., 0., 0., 1., 0., 0.25],
                [1., 0., 0., 0., 0., 1., 1., 0.5],
                [0., 1., 0., 0., 0.6, 0.8, 0., 1.],
            ];
            let mut bin = Vec::new();
            let mut views = Vec::new();
            let mut accessors = Vec::new();
            for (column, (start, width, ty)) in [(0, 3, "VEC3"), (3, 3, "VEC3"), (6, 2, "VEC2")].into_iter().enumerate() {
                if !interleaved {
                    views.push(json!({"buffer": 0, "byteOffset": bin.len(), "byteLength": rows.len() * width * 4}));
                    for row in &rows {
                        bin.extend(row[start..start + width].iter().flat_map(|&v| v.to_le_bytes()));
                    }
                }
                let mut accessor = json!({
                    "bufferView": if interleaved { 0 } else { column },
                    "byteOffset": if interleaved { start * 4 } else { 0 },
                    "componentType": 5126, "count": rows.len(), "type": ty,
                });
                if column == 0 {
                    accessor["min"] = json!([0., 0., 0.]);
                    accessor["max"] = json!([1., 1., 0.]);
                }
                accessors.push(accessor);
            }
            if interleaved {
                bin.extend(rows.into_iter().flatten().flat_map(f32::to_le_bytes));
                views.push(json!({"buffer": 0, "byteLength": bin.len(), "byteStride": 32}));
            }
            accessors.push(json!({"bufferView": views.len(), "componentType": 5125, "count": 3, "type": "SCALAR"}));
            views.push(json!({"buffer": 0, "byteOffset": bin.len(), "byteLength": 12, "target": 34963}));
            bin.extend([0u32, 1, 2].into_iter().flat_map(u32::to_le_bytes));
            accessors.push(json!({"bufferView": views.len(), "componentType": 5126, "count": 3, "type": "SCALAR",
                "min": [0.], "max": [2.]}));
            views.push(json!({"buffer": 0, "byteOffset": bin.len(), "byteLength": 12}));
            bin.extend([0f32, 1., 2.].into_iter().flat_map(f32::to_le_bytes));
            let primitive = json!({"attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2, "COLOR_0": 1},
                "indices": 3});
            pack(&json!({
                "asset": {"version": "2.0"}, "buffers": [{"byteLength": bin.len()}],
                "bufferViews": views, "accessors": accessors,
                "meshes": [{"primitives": [primitive]}],
                "nodes": [{"mesh": 0, "name": "First"}, {"mesh": 0, "name": "Second"}],
                "animations": [{"samplers": [{"input": 4, "output": 0}],
                    "channels": [{"sampler": 0, "target": {"node": 0, "path": "translation"}}]}],
                "scenes": [{"nodes": [0, 1]}], "scene": 0,
            }), &bin).unwrap()
        };
        let base = NativeEngine::new().unwrap();
        let install = |interleaved| {
            let mut h = Harness::empty();
            h.engine = NativeEngine::from_bytes(base.exact_save()).unwrap();
            let file = h.path("scene.glb");
            std::fs::write(&file, glb(interleaved)).unwrap();
            let lowers = bsg_lower_calls();
            let receipt = crate::HandlerRegistry::shared().dispatch(
                "asset.import", &json!({"path": file}), &mut h.engine, &mut h.state,
                &mut h.config, &h.specs,
            ).unwrap();
            assert_eq!(receipt["datablocks"]["objects"], json!(["Second", "First"]));
            assert_eq!(bsg_lower_calls(), lowers);
            assert!(h.engine.has_deferred_eval());
            for mesh in h.engine.items(Kind::Mesh) {
                assert_eq!(h.engine.value(mesh).unwrap().int("id.us"), 1);
            }
            let first = h.engine.find(Kind::Object, "First").unwrap();
            let checkpoint = h.engine.checkpoint();
            h.engine.set_object_selected(first, false).unwrap();
            h.engine.validate_command_edits(&checkpoint).unwrap();
            assert!(!h.engine.object_selected(first).unwrap());
            assert_eq!(bsg_lower_calls(), lowers);

            let authored = h.engine.exact_save().to_vec();
            h.engine.flush_deferred_eval().unwrap();
            assert_eq!(h.engine.exact_save(), authored.as_slice());
            authored
        };
        assert_eq!(install(false), install(true));
    }

    #[test]
    fn parity_library_gltf_rolled_skin_with_fractional_keys_and_morph() {
        let bytes = include_bytes!("gltf_import_skin.glb");
        let mut model = read(bytes, &|uri| Err(format!("unexpected resource '{uri}'"))).unwrap();
        let mut scene = NativeEngine::new().unwrap();
        scene::build(
            &mut scene,
            &mut model,
            &scene::BuildOptions { merge_vertices: false, merge_material_slots: false },
        ).unwrap();

        // Stock Blender 5.3.1, default bind guessing, no bone display meshes.
        let frames = [
            [[0.5, 0., 0.], [2.5, 0., 3.], [0.5, 0., 4.5]],
            [[0.6666667, 0., 0.], [2.6666665, 0.0833333, 3.], [0.75, 0.0833333, 4.5]],
            [[1., 0., 0.], [3., 0.25, 3.], [1.25, 0.25, 4.5]],
            [[1.3333333, 0., 0.], [3.3333333, 0.4166666, 3.], [1.75, 0.4166666, 4.5]],
            [[1.5, 0., 0.], [3.5, 0.5, 3.], [2., 0.5, 4.5]],
        ];
        for (frame, expected) in (1..).zip(frames) {
            scene.frame_set(frame).unwrap();
            let mesh = scene.evaluated_mesh_named("SkinBox").unwrap();
            let world = matrix(&mesh.transform);
            assert_eq!(mesh.positions.len(), 3);
            for (point, expected) in mesh.positions.iter().zip(expected) {
                let point = world.transform_point3(Vec3::from_array(*point));
                assert!(point.distance(expected.into()) < 1e-5, "frame {frame}: {point} != {expected:?}");
            }
        }
    }
}

/// JPEG quality of a resized texture.
const IMAGE_QUALITY: u8 = 75;

/// Bring every embedded image's longest side down to `max_edge` and pack the
/// binary chunk again, every view 4-byte aligned in its original order.
/// Returns the number of images resized.
pub fn cap_textures(json: &mut Value, bin: &mut Vec<u8>, max_edge: u32) -> Result<usize, String> {
    let mut slots = Vec::new();
    texture_slots(&json["materials"], None, &mut slots);
    // An image read two ways is resized as data: no transfer, no renormalising.
    let mut uses: BTreeMap<usize, TextureUse> = BTreeMap::new();
    for (texture, usage) in slots {
        let texture = &json["textures"][texture];
        let sources = ["KHR_texture_basisu", "EXT_texture_webp", "EXT_texture_avif"]
            .iter()
            .filter_map(|name| texture["extensions"][name]["source"].as_u64())
            .chain(texture["source"].as_u64());
        for image in sources {
            uses.entry(image as usize)
                .and_modify(|previous| {
                    if *previous != usage {
                        *previous = TextureUse::Data;
                    }
                })
                .or_insert(usage);
        }
    }
    let view_bytes = |json: &Value, bin: &[u8], view: usize| -> Result<Vec<u8>, String> {
        let view = &json["bufferViews"][view];
        let start = view["byteOffset"].as_u64().unwrap_or(0) as usize;
        let len = view["byteLength"].as_u64().unwrap_or(0) as usize;
        if view["buffer"].as_u64().unwrap_or(0) != 0 {
            return Err("a view lies outside the binary chunk".into());
        }
        start
            .checked_add(len)
            .and_then(|end| bin.get(start..end))
            .map(<[u8]>::to_vec)
            .ok_or_else(|| "a view lies outside the binary chunk".to_string())
    };
    let mut replaced: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    for (index, image) in json["images"].as_array().into_iter().flatten().enumerate() {
        let name = image_name(image, index);
        let Some(view) = image["bufferView"].as_u64() else {
            return Err(format!("image '{name}' is not embedded in the file"));
        };
        let bytes = view_bytes(json, bin, view as usize)?;
        if ktx2::is_ktx2(&bytes) {
            let header = ktx2::header(&bytes).map_err(|e| format!("image '{name}': {e}"))?;
            if header.width.max(header.height.max(1)) <= max_edge {
                continue;
            }
            return Err(format!(
                "image '{name}' is KTX2 ({}x{}), which max_texture_edge ({max_edge}) cannot resize after encoding",
                header.width, header.height
            ));
        }
        let usage = uses.get(&index).copied().unwrap_or(TextureUse::Data);
        if let Some(smaller) = cap_texture(&bytes, max_edge, usage, IMAGE_QUALITY)
            .map_err(|e| format!("image '{name}': {e}"))?
        {
            replaced.insert(view as usize, smaller);
        }
    }
    if replaced.is_empty() {
        return Ok(0);
    }
    // Its extension addresses buffer ranges of its own, which moving views would break.
    let used = |name: &str| {
        json["extensionsUsed"]
            .as_array()
            .is_some_and(|list| list.iter().any(|entry| entry == name))
    };
    if used("EXT_meshopt_compression") {
        return Err(
            "max_texture_edge cannot repack a file that uses EXT_meshopt_compression".into(),
        );
    }
    let resized = replaced.len();
    let count = json["bufferViews"].as_array().map_or(0, Vec::len);
    let mut order: Vec<usize> = (0..count)
        .filter(|&view| json["bufferViews"][view]["buffer"].as_u64().unwrap_or(0) == 0)
        .collect();
    order.sort_by_key(|&view| {
        json["bufferViews"][view]["byteOffset"]
            .as_u64()
            .unwrap_or(0)
    });
    let mut packed = Vec::new();
    for view in order {
        let bytes = match replaced.remove(&view) {
            Some(bytes) => bytes,
            None => view_bytes(json, bin, view)?,
        };
        packed.resize(packed.len().next_multiple_of(4), 0);
        json["bufferViews"][view]["byteOffset"] = json!(packed.len());
        json["bufferViews"][view]["byteLength"] = json!(bytes.len());
        packed.extend_from_slice(&bytes);
    }
    packed.resize(packed.len().next_multiple_of(4), 0);
    json["buffers"][0]["byteLength"] = json!(packed.len());
    *bin = packed;
    Ok(resized)
}
