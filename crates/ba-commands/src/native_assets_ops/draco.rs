//! KHR_draco_mesh_compression: compress exclusively owned triangle meshes.
type Result<T> = std::result::Result<T, String>;
use draco_core::{DataType, EncodedMeshInfo, EncoderBuffer, EncoderOptions, GeometryAttributeType as Semantic, Mesh, MeshEncoder, PointAttribute};
use draco_gltf::{ComponentType, CompressionOptions, QuantizationBits};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
const EXTENSION: &str = "KHR_draco_mesh_compression";
const TYPES: [&str; 4] = ["SCALAR", "VEC2", "VEC3", "VEC4"];
type Read<'a> = (usize, usize, ComponentType, bool, &'a [u8]);
/// The Draco bit depths and encoder level the export settings ask for.
fn compression_options(settings: &Value) -> CompressionOptions {
    let bits = |key: &str, default: u8| -> Option<u8> {
        match settings.get(key) {
            None | Some(Value::Null) => Some(default),
            Some(value) => value
                .as_u64()
                .map(|bits| bits.min(30) as u8)
                .filter(|bits| *bits > 0),
        }
    };
    let level = settings["export_draco_mesh_compression_level"]
        .as_u64()
        .unwrap_or(6)
        .min(10) as u8;
    let mut options = CompressionOptions::default();
    options.quantization = QuantizationBits {
        position: bits("export_draco_position_quantization", 14),
        normal: bits("export_draco_normal_quantization", 10),
        tex_coord: bits("export_draco_texcoord_quantization", 12),
        color: bits("export_draco_color_quantization", 10),
        generic: bits("export_draco_generic_quantization", 12),
    };
    // Blender's level 0 is fastest and 10 compresses hardest; Draco's speed is the inverse.
    options.encoding_speed = 10 - level;
    options.decoding_speed = options.encoding_speed;
    options
}

/// Compresses every exclusively owned triangle primitive, without fallback.
pub fn compress(root: &mut Value, bin: &mut Vec<u8>, settings: &Value) -> Result<()> {
    let options = compression_options(settings);
    let mut dropped = HashSet::new();
    for mesh in 0..len(&root["meshes"]) {
        for primitive in 0..len(&root["meshes"][mesh]["primitives"]) {
            let value = root["meshes"][mesh]["primitives"][primitive].clone();
            if value["mode"].as_u64().unwrap_or(4) != 4 {
                continue;
            }
            let mut attrs = attrs(&value).ok_or("invalid attributes")?;
            // Accessors are emitted in Blender's semantic order; JSON objects
            // are maps and would visit e.g. COLOR before POSITION.
            attrs.sort_unstable_by_key(|&(_, index)| index);
            let index = u64_at(&value, "indices").ok_or("missing indices")?;
            let morphs = len(&value["targets"]) != 0;
            let (output, info) = encode(root, bin, &attrs, index, morphs, &options)
                .map_err(|e| format!("Draco mesh {mesh}, primitive {primitive}: {e}"))?;
            let bytes = output.data();
            let index_count = info.num_encoded_faces * 3;
            let mut attributes = BTreeMap::new();
            for row in &info.attributes {
                let (semantic, accessor) = attrs[row.source_attribute_id as usize];
                let target = &mut root["accessors"][accessor];
                dropped.extend(u64_at(target, "bufferView"));
                let object = target.as_object_mut().ok_or("invalid attribute accessor")?;
                object.remove("bufferView");
                object.remove("byteOffset");
                object.insert("count".into(), json!(info.num_encoded_points));
                if let (Some(min), Some(max)) = (&row.position_min, &row.position_max) {
                    object.insert("min".into(), json!(min));
                    object.insert("max".into(), json!(max));
                }
                attributes.insert(semantic, row.unique_id);
            }
            dropped.extend(u64_at(&root["accessors"][index], "bufferView"));
            root["accessors"][index] = json!({
                "count": index_count, "componentType": 5125, "type": "SCALAR"
            });
            bin.resize(bin.len().div_ceil(4) * 4, 0);
            let offset = bin.len();
            bin.extend_from_slice(bytes);
            let views = root["bufferViews"].as_array_mut().ok_or("no bufferViews")?;
            let view = views.len();
            views.push(json!({"buffer": 0, "byteLength": bytes.len(), "byteOffset": offset}));
            let target = &mut root["meshes"][mesh]["primitives"][primitive];
            target["extensions"][EXTENSION] = json!({"bufferView": view, "attributes": attributes});
            target["mode"] = Value::from(4);
        }
    }
    if dropped.is_empty() {
        return Ok(());
    }
    compact(root, bin, &dropped)?;
    let object = root.as_object_mut().expect("glTF root is an object");
    for key in ["extensionsUsed", "extensionsRequired"] {
        let list = object.entry(key).or_insert_with(|| json!([]));
        let list = list.as_array_mut().expect("extensions list is an array");
        if !list.iter().any(|name| name.as_str() == Some(EXTENSION)) {
            list.push(Value::from(EXTENSION));
        }
    }
    Ok(())
}

fn encode(
    doc: &Value,
    bin: &[u8],
    attrs: &[(&str, usize)],
    index: usize,
    morphs: bool,
    options: &CompressionOptions,
) -> Result<(EncoderBuffer, EncodedMeshInfo)> {
    let position = attrs.iter().find(|&&(name, _)| name == "POSITION").ok_or("missing POSITION")?.1;
    let (points, _, _, _, _) = read(doc, bin, position).ok_or("invalid POSITION view")?;
    let mut geometry = Mesh::new();
    geometry.set_num_points(points);
    let mut opts = EncoderOptions::new();
    opts.set_global_int("encoding_speed", i32::from(options.encoding_speed));
    opts.set_global_int("decoding_speed", i32::from(options.decoding_speed));
    if morphs {
        opts.set_encoding_method(0);
    }
    for &(name, index) in attrs {
        let (n, width, component, normalized, bytes) = read(doc, bin, index).ok_or("invalid attribute view")?;
        if n != points {
            return Err(format!("{name} has {n} elements, expected {points}"));
        }
        let q = &options.quantization;
        let (semantic, bits) = match name {
            "POSITION" => (Semantic::Position, q.position),
            "NORMAL" => (Semantic::Normal, q.normal),
            _ if name.starts_with("TEXCOORD_") => (Semantic::TexCoord, q.tex_coord),
            _ if name.starts_with("COLOR_") => (Semantic::Color, q.color),
            _ => (Semantic::Generic, q.generic),
        };
        let storage = match component {
            ComponentType::I8 => DataType::Int8,
            ComponentType::U8 => DataType::Uint8,
            ComponentType::I16 => DataType::Int16,
            ComponentType::U16 => DataType::Uint16,
            ComponentType::I32 => DataType::Int32,
            ComponentType::U32 => DataType::Uint32,
            ComponentType::F32 => DataType::Float32,
            ComponentType::F64 => DataType::Float64,
            ComponentType::I64 => DataType::Int64,
            ComponentType::U64 => DataType::Uint64,
            ComponentType::F16 => return Err("Draco has no half-float attribute type".into()),
        };
        // Blender adds identity-mapped attributes. Do not finalize the mesh
        // as triangle soup: that welds separate vertices across attribute seams.
        let mut attribute = PointAttribute::new();
        attribute.try_init(semantic, width as u8, storage, normalized, n).map_err(|e| e.to_string())?;
        if !attribute.buffer_mut().try_write(0, bytes) {
            return Err("invalid attribute buffer length".into());
        }
        let id = geometry.add_attribute(attribute);
        if let Some(bits) = bits {
            opts.set_attribute_int(id, "quantization_bits", i32::from(bits));
        }
    }
    let (count, width, component, _, bytes) = read(doc, bin, index).ok_or("invalid index view")?;
    if width != 1 || count % 3 != 0 {
        return Err("Draco requires a complete triangle index list".into());
    }
    let index: fn(&[u8]) -> u32 = match component {
        ComponentType::U8 => |b| u32::from(b[0]),
        ComponentType::U16 => |b| u32::from(u16::from_le_bytes(b.try_into().unwrap())),
        ComponentType::U32 => |b| u32::from_le_bytes(b.try_into().unwrap()),
        _ => return Err("invalid Draco index component type".into()),
    };
    geometry.try_set_num_faces(count / 3).map_err(|e| e.to_string())?;
    let row = component.byte_width();
    for (face, bytes) in bytes.chunks_exact(row * 3).enumerate() {
        let ids = [index(&bytes[..row]), index(&bytes[row..row * 2]), index(&bytes[row * 2..])];
        if ids.iter().any(|&id| id as usize >= points) {
            return Err("Draco index outside POSITION".into());
        }
        geometry.set_face_from_indices(face, ids);
    }
    let mut encoder = MeshEncoder::new();
    encoder.set_mesh(geometry);
    let mut output = EncoderBuffer::new();
    let info = encoder.encode_with_info(&opts, &mut output).map_err(|e| e.to_string())?;
    if morphs && info.num_encoded_points != points {
        return Err("Draco changed the morph point count".into());
    }
    Ok((output, info))
}

#[test]
fn parity_files_draco_does_not_weld_disconnected_identical_triangles() {
    let triangle = [0.0f32, 0., 0., 1., 0., 0., 0., 1., 0.];
    let mut bytes: Vec<_> = triangle.iter().chain(&triangle).flat_map(|&v| v.to_le_bytes()).collect();
    bytes.extend([0, 1, 2, 3, 4, 5]);
    let doc = json!({
        "bufferViews": [{"byteLength": 72}, {"byteOffset": 72, "byteLength": 6}],
        "accessors": [
            {"bufferView": 0, "count": 6, "type": "VEC3", "componentType": 5126},
            {"bufferView": 1, "count": 6, "type": "SCALAR", "componentType": 5121}
        ]
    });
    let (encoded, _) = encode(&doc, &bytes, &[("POSITION", 0)], 1, false, &compression_options(&Value::Null)).unwrap();
    let mut decoded = Mesh::new();
    draco_core::MeshDecoder::new().decode(&mut draco_core::DecoderBuffer::new(encoded.data()), &mut decoded).unwrap();
    let [first, second] = decoded.faces() else { panic!("expected two faces"); };
    assert!(first.iter().all(|i| !second.contains(i)));
}

fn read<'a>(doc: &Value, bin: &'a [u8], index: usize) -> Option<Read<'a>> {
    let accessor = doc["accessors"].as_array()?.get(index)?;
    let count = accessor["count"].as_u64()? as usize;
    let components = TYPES
        .iter()
        .position(|kind| Some(*kind) == accessor["type"].as_str())?
        + 1;
    let kind = ComponentType::from_gltf(accessor["componentType"].as_u64()?)?;
    let view = doc["bufferViews"]
        .as_array()?
        .get(u64_at(accessor, "bufferView")?)?;
    let element = components * kind.byte_width();
    if accessor.get("sparse").is_some()
        || view["buffer"].as_u64().unwrap_or(0) != 0
        || view["byteStride"]
            .as_u64()
            .is_some_and(|s| s as usize != element)
    {
        return None;
    }
    let start =
        u64_at(view, "byteOffset").unwrap_or(0) + u64_at(accessor, "byteOffset").unwrap_or(0);
    let end = start.checked_add(count.checked_mul(element)?)?;
    let normalized = accessor["normalized"].as_bool().unwrap_or(false);
    Some((
        count,
        components,
        kind,
        normalized,
        bin.get(start..end)?,
    ))
}
/// Drops the removed views and re-packs the surviving ranges at the front of `bin`.
pub(super) fn compact(root: &mut Value, bin: &mut Vec<u8>, drop: &HashSet<usize>) -> Result<()> {
    fn relocate(range: &mut Value, bin: &[u8], packed: &mut Vec<u8>) -> Result<()> {
        let start = u64_at(range, "byteOffset").unwrap_or(0);
        let length = range["byteLength"].as_u64().ok_or("no byteLength")? as usize;
        let end = start.checked_add(length).filter(|end| *end <= bin.len()).ok_or("view range")?;
        packed.resize(packed.len().next_multiple_of(4), 0);
        range["byteOffset"] = json!(packed.len());
        packed.extend_from_slice(&bin[start..end]);
        Ok(())
    }
    let views = root["bufferViews"].as_array_mut().ok_or("no bufferViews")?;
    let mut packed = Vec::new();
    let mut remap = vec![None; views.len()];
    let mut next = 0;
    for (index, view) in views.iter_mut().enumerate() {
        if drop.contains(&index) {
            continue;
        }
        remap[index] = Some(next);
        next += 1;
        if view["buffer"].as_u64().unwrap_or(0) == 0 {
            relocate(view, bin, &mut packed)?;
        }
        if let Some(codec) = view.get_mut("extensions").and_then(|e| e.get_mut("EXT_meshopt_compression"))
            && codec["buffer"].as_u64() == Some(0)
        {
            relocate(codec, bin, &mut packed)?;
        }
    }
    let mut index = 0;
    views.retain(|_| {
        let keep = remap[index].is_some();
        index += 1;
        keep
    });
    remap_views(root, &remap)?;
    *bin = packed;
    Ok(())
}
fn attrs(primitive: &Value) -> Option<Vec<(&str, usize)>> {
    let attributes = primitive["attributes"].as_object()?;
    let mut values = Vec::with_capacity(attributes.len());
    for (semantic, accessor) in attributes {
        values.push((semantic.as_str(), usize::try_from(accessor.as_u64()?).ok()?));
    }
    Some(values)
}
fn len(value: &Value) -> usize {
    value.as_array().map_or(0, Vec::len)
}
// Update every defined glTF reference to a buffer view, and nothing else.
//
// Walking the whole document for a `"bufferView"` key would also rewrite `extras` payloads a
// user property happens to name `bufferView` with the same spelling. Only the fields glTF
// defines as view references are remapped, each range-checked, and an unknown reference is an
// error rather than an unchecked index.
fn remap_views(root: &mut Value, remap: &[Option<usize>]) -> Result<()> {
    fn remap_one(value: &mut Value, remap: &[Option<usize>]) -> Result<()> {
        if value.is_null() {
            return Ok(());
        }
        let view = value
            .as_u64()
            .and_then(|view| usize::try_from(view).ok())
            .ok_or("invalid bufferView reference")?;
        let mapped = remap
            .get(view)
            .copied()
            .flatten()
            .ok_or("reference to a discarded Draco buffer view")?;
        *value = json!(mapped);
        Ok(())
    }

    if let Some(accessors) = root.get_mut("accessors").and_then(Value::as_array_mut) {
        for accessor in accessors {
            if let Some(view) = accessor.get_mut("bufferView") {
                remap_one(view, remap)?;
            }
            let Some(sparse) = accessor.get_mut("sparse").filter(|s| s.is_object()) else {
                continue;
            };
            for key in ["indices", "values"] {
                if let Some(view) = sparse.get_mut(key).and_then(|v| v.get_mut("bufferView")) {
                    remap_one(view, remap)?;
                }
            }
        }
    }
    if let Some(images) = root.get_mut("images").and_then(Value::as_array_mut) {
        for image in images {
            if let Some(view) = image.get_mut("bufferView") {
                remap_one(view, remap)?;
            }
        }
    }
    if let Some(meshes) = root.get_mut("meshes").and_then(Value::as_array_mut) {
        for mesh in meshes {
            let Some(primitives) = mesh.get_mut("primitives").and_then(Value::as_array_mut) else {
                continue;
            };
            for primitive in primitives {
                let Some(extensions) = primitive
                    .get_mut("extensions")
                    .and_then(Value::as_object_mut)
                else {
                    continue;
                };
                for name in ["KHR_draco_mesh_compression", "EXT_meshopt_compression"] {
                    if let Some(view) = extensions
                        .get_mut(name)
                        .and_then(|e| e.get_mut("bufferView"))
                    {
                        remap_one(view, remap)?;
                    }
                }
            }
        }
    }
    if let Some(views) = root.get_mut("bufferViews").and_then(Value::as_array_mut) {
        for view in views {
            let Some(extensions) = view.get_mut("extensions").and_then(Value::as_object_mut) else {
                continue;
            };
            for name in ["EXT_meshopt_compression", "KHR_meshopt_compression"] {
                if let Some(buffer) = extensions.get_mut(name).and_then(|e| e.get_mut("buffer")) {
                    // `buffer` here names a buffer, not a view: keep it, but never let an
                    // unknown key shape pass silently.
                    if buffer.as_u64().is_none() {
                        return Err("invalid meshopt buffer reference".into());
                    }
                }
            }
        }
    }
    Ok(())
}
fn u64_at(value: &Value, key: &str) -> Option<usize> {
    value[key].as_u64().map(|value| value as usize)
}
