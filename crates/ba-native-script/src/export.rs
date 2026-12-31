//! Export a document to Blender and binary glTF containers.

use crate::{Document, Light, Object, Transform};
use anyhow::Result;
use anyhow::ensure;
#[cfg(test)]
use ba_blend::Compression;
use ba_blend::{
    Blend, Endian,
    writer::{Geometry as BlendGeometry, MeshObject, PreparedGeometry, Scene, Shader, Transform as BlendTransform},
};
use glam::{DVec3, Mat4, Quat, Vec3};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, OnceLock},
};

const MAX_MESH_EXPORT_BYTES: usize = 32 << 20;
const MAX_MESH_EXPORT_ENTRIES: usize = 4;

#[derive(Debug)]
struct MeshVariants<K, V: ?Sized> {
    entries: VecDeque<(K, Arc<V>, usize)>,
    bytes: usize,
}

impl<K, V: ?Sized> Default for MeshVariants<K, V> {
    fn default() -> Self {
        Self { entries: VecDeque::new(), bytes: 0 }
    }
}

impl<K, V: ?Sized> MeshVariants<K, V> {
    fn get(&self, key: impl Fn(&K) -> bool) -> Option<Arc<V>> {
        self.entries.iter().find(|(old, _, _)| key(old)).map(|(_, data, _)| data.clone())
    }

    fn insert(&mut self, key: K, data: Arc<V>, bytes: usize) -> Arc<V> {
        if bytes <= MAX_MESH_EXPORT_BYTES {
            while self.entries.len() >= MAX_MESH_EXPORT_ENTRIES || self.bytes > MAX_MESH_EXPORT_BYTES - bytes {
                self.bytes -= self.entries.pop_front().unwrap().2;
            }
            self.entries.push_back((key, data.clone(), bytes));
            self.bytes += bytes;
        }
        data
    }
}

#[derive(Debug)]
struct BlendKey {
    uv: crate::studio::Uv,
    slot: Option<usize>,
    material_count: usize,
    faces: Option<Value>,
    polygon_uv: Option<Value>,
}

#[derive(Debug, Default)]
pub(crate) struct MeshExportCache {
    normals: MeshVariants<u32, [[f32; 3]]>,
    glb: MeshVariants<crate::graph::MeshKey, ba_scene_graph::Mesh>,
    blend: MeshVariants<BlendKey, OnceLock<PreparedGeometry>>,
    sharp: MeshVariants<u32, [u8]>,
}

pub(crate) fn split_normals_cached(mesh: &crate::mesh::Mesh, angle: u32) -> Result<Arc<[[f32; 3]]>> {
    if let Some(cached) = mesh.derived().export.lock().unwrap().normals.get(|key| *key == angle) {
        return Ok(cached);
    }
    let built: Arc<[[f32; 3]]> = crate::graph::split_normals(mesh, f32::from_bits(angle))?.into();
    let bytes = size_of_val(built.as_ref());
    let mut cache = mesh.derived().export.lock().unwrap();
    Ok(cache.normals.get(|key| *key == angle).unwrap_or_else(|| cache.normals.insert(angle, built, bytes)))
}

pub(crate) fn model_mesh(
    mesh: &crate::mesh::Mesh,
    mut key: crate::graph::MeshKey,
    record: Option<&Value>,
) -> Result<Arc<ba_scene_graph::Mesh>> {
    if let Some(uv) = authored_triangle_uvs(mesh, record)? {
        // These UVs belong to the object record, not the shared geometry.
        key.uv = crate::studio::Uv::None;
        let mut built = key.build(mesh, Vec::new())?;
        built.uv = uv.into();
        return Ok(Arc::new(built));
    }
    if let Some(cached) = mesh.derived().export.lock().unwrap().glb.get(|previous| *previous == key) {
        return Ok(cached);
    }
    let built = Arc::new(key.build(mesh, Vec::new())?);
    let bytes = built.positions.len().saturating_mul(12)
        .saturating_add(built.indices.len().saturating_mul(12 + 4 + 1))
        .saturating_add(built.uv.len().saturating_mul(8))
        .saturating_add(built.normals.len().saturating_mul(12));
    let mut cache = mesh.derived().export.lock().unwrap();
    Ok(cache.glb.get(|previous| *previous == key).unwrap_or_else(|| cache.glb.insert(key, built, bytes)))
}

pub(crate) fn sharp_flags_cached(
    mesh: &crate::mesh::Mesh, angle: u32, run: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Arc<[u8]>> {
    if let Some(cached) = mesh.derived().export.lock().unwrap().sharp.get(|key| *key == angle) {
        return Ok(cached);
    }
    let flags = run()?;
    let built: Arc<[u8]> = if flags.contains(&1) { flags.into() } else { Arc::default() };
    let bytes = built.len();
    let mut cache = mesh.derived().export.lock().unwrap();
    Ok(cache.sharp.get(|key| *key == angle).unwrap_or_else(|| cache.sharp.insert(angle, built, bytes)))
}

// Keep the compact BANS2/3 material layout intact. The studio record
// carries optional sockets for both native BSG1 and .blend checkpoints.
pub(crate) fn shader(m: &crate::Material, raw: Option<&Value>) -> Result<Shader> {
    let mut shader = Shader {
        name: m.name.clone(),
        base_color: m.base_color,
        roughness: m.roughness,
        metallic: m.metallic,
        bump_strength: m.bump_strength,
        noise_scale: m.noise_scale,
        ..Default::default()
    };
    if let Some(raw) = raw {
        if let Some(v) = raw.get("emission_color") {
            shader.emission_color = serde_json::from_value(v.clone())?;
        }
        if let Some(v) = raw.get("emission_strength") {
            shader.emission_strength = serde_json::from_value(v.clone())?;
            if shader.emission_strength > 0. && raw.get("emission_color").is_none() {
                shader.emission_color = [1.; 3];
            }
        }
        if let Some(v) = raw.get("transmission") {
            shader.transmission = serde_json::from_value(v.clone())?;
        }
        ensure!(
            shader
                .emission_color
                .into_iter()
                .chain([shader.emission_strength])
                .all(|x| x.is_finite() && x >= 0.),
            "invalid emission"
        );
        ensure!(
            (0.0..=1.0).contains(&shader.transmission),
            "invalid transmission weight"
        );
    }
    Ok(shader)
}

pub(crate) fn blend_stats(doc: &Document, bytes: usize) -> Value {
    let triangles: usize = doc.meshes.iter().map(|mesh| mesh.geometry.indices.len()).sum();
    json!({ "bytes": bytes, "objects": doc.meshes.len(), "triangles": triangles })
}

#[cfg(test)]
pub(crate) fn blend(doc: &Document, compression: Compression) -> Result<Vec<u8>> {
    Ok(blend_document(doc)?.0.into_bytes(compression)?)
}

/// Build a checkpoint with the authored cage and any retained modifier stack.
pub(crate) fn blend_document(doc: &Document) -> Result<(Blend<'static>, Value)> {
    let prepared = crate::studio::for_blend(doc)?;
    let file = crate::modifiers::write_stacks(encode_blend_document(&prepared)?, doc)?;
    let mut report = blend_stats(&prepared, file.as_bytes().len());
    if !prepared.warnings.is_empty() {
        report["warnings"] = json!(prepared.warnings);
    }
    Ok((file, report))
}

/// Encode already prepared geometry; render and export use this to avoid evaluating a stack twice.
pub(crate) fn encode_blend_document(doc: &Document) -> Result<Blend<'static>> {
    if !crate::shape::blend_import::is_rich(doc) {
        return blend_base(doc);
    }
    let mut base = doc.clone();
    let imported = doc.studio["objects"].as_array().into_iter().flatten()
        .filter(|o| o["shape_import"].is_object())
        .filter_map(|o| o["name"].as_str()).collect::<std::collections::HashSet<_>>();
    base.meshes.retain(|m| !imported.contains(m.name.as_str()));
    let base_studio = Arc::make_mut(&mut base.studio);
    if let Some(objects) = base_studio["objects"].as_array_mut() {
        objects.retain(|o| !o["shape_import"].is_object());
    }
    let objects = crate::studio::index(&doc.studio["objects"]);
    let referenced: std::collections::HashSet<_> = doc.meshes.iter().filter_map(|m| {
        let name = m.material.as_deref()?;
        let original = objects.get(m.name.as_str()).and_then(|r| r["material_slots"].get(0)).and_then(Value::as_str);
        (!imported.contains(m.name.as_str()) || original != Some(name)).then_some(name)
    }).collect();
    let preview = crate::studio::index(&doc.studio["materials"]);
    base.materials.retain(|m| referenced.contains(m.name.as_str()) ||
        !preview.get(m.name.as_str()).is_some_and(|r| r["shape_import_preview"].is_string()));
    // Source actions travel with their owners; newly authored curves are
    // added after restoring those owners and can then target them by name.
    base_studio["curves"] = Value::Null;
    let file = crate::shape_blend::restore_imports(blend_base(&base)?, doc)?;
    crate::action_blocks::write(file, &doc.studio["curves"])
}

fn blend_base(doc: &Document) -> Result<Blend<'static>> {
    let material_meta = crate::studio::index(&doc.studio["materials"]);
    let objects = crate::studio::index(&doc.studio["objects"]);
    let materials: Vec<Shader> = doc
        .materials
        .iter()
        .map(|m| shader(m, material_meta.get(m.name.as_str()).copied()))
        .collect::<Result<_>>()?;
    let slots: HashMap<&str, usize> = doc
        .materials
        .iter()
        .enumerate()
        .map(|(index, material)| (material.name.as_str(), index))
        .collect();
    let mut meshes = Vec::with_capacity(doc.meshes.len());
    let mut mesh_data = Vec::with_capacity(doc.meshes.len());
    let mut prepared = Vec::with_capacity(doc.meshes.len());
    let mut shared_slots: HashMap<&str, Option<usize>> = HashMap::new();
    for object in &doc.meshes {
        let slot = match object.material.as_deref() {
            Some(name) => match slots.get(name) {
                Some(&index) => Some(index),
                None => anyhow::bail!(crate::FallbackRequired {
                    reason: format!("unknown material: {name}"),
                }),
            },
            None => None,
        };
        let record = objects.get(object.name.as_str()).copied();
        let data_name = crate::studio::mesh_data_name(record, &object.name);
        let key = match shared_slots.get(data_name) {
            Some(&canonical) if canonical == slot => data_name,
            Some(_) => &object.name,
            None => {
                shared_slots.insert(data_name, slot);
                data_name
            }
        };
        mesh_data.push(Some(key.to_owned()));
        let uv = crate::studio::Uv::mode(record, &object.geometry);
        let cache = blend_mesh_cache(object, record, uv, slot, materials.len());
        let hit = cache.as_ref().is_some_and(|cache| cache.get().is_some());
        let mut geometry = if hit { BlendGeometry::default() } else { blend_geometry(object, slot)? };
        if !hit {
            let authored = polygon_uv_record(record);
            if let Some(faces) = crate::polygons::object_faces(&object.geometry, record)? {
                geometry.face_offsets.clear();
                geometry.face_offsets.push(0);
                geometry.corner_verts.clear();
                geometry.material_indices.truncate(faces.len());
                geometry.uvs = polygon_uvs(&faces, authored, uv != crate::studio::Uv::None)?;
                for face in faces {
                    for i in face {
                        geometry.corner_verts.push(i32::try_from(i)?);
                    }
                    geometry.face_offsets.push(i32::try_from(geometry.corner_verts.len())?);
                }
            } else if let Some(explicit) = authored.filter(|v| v.as_array().is_some_and(|a| a.len() == geometry.corner_verts.len())) {
                geometry.uvs = serde::Deserialize::deserialize(explicit)?;
            } else {
                geometry.uvs = uv.get(&object.geometry).to_vec();
            }
        }
        prepared.push(cache);
        meshes.push(MeshObject {
            name: object.name.clone(),
            transform: blend_transform(&object.transform),
            geometry,
        });
    }

    let extras = crate::extra::reserve(&doc.studio, &mut meshes)?;
    let defaults = Scene::default();
    let (camera, lens) = match &doc.camera {
        Some(camera) => (blend_transform(&camera.transform), camera.lens),
        None => (defaults.camera, defaults.lens),
    };
    let (light, energy, light_color) = match &doc.light {
        Some(light) => (blend_transform(&light.transform), light.energy, light.color),
        None => (defaults.light, defaults.energy, defaults.light_color),
    };
    let scene = Scene {
        materials,
        meshes,
        camera,
        lens,
        light,
        energy,
        light_color,
        world_color: defaults.world_color,
    };
    let file = crate::extra::expand(scene.encode_shared_document(&mesh_data, &prepared)?, &extras)?;

    drop(scene);
    // shape_blend pairs document meshes with emitted ME records by index.
    // When material variants split a shared mesh into later ME blocks, hide
    // the records whose names cannot align so only matching shapes are written.
    let mut unique_names = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for key in mesh_data.iter().flatten() {
        if seen.insert(key.clone()) {
            unique_names.push(key.clone());
        }
    }
    let mut shape_doc = None;
    if unique_names
        .iter()
        .enumerate()
        .any(|(i, name)| doc.meshes.get(i).is_some_and(|object| &object.name != name))
    {
        let mut adjusted = doc.clone();
        for (i, name) in unique_names.iter().enumerate() {
            if let Some(object) = adjusted.meshes.get(i)
                && &object.name != name
                && let Some(record) = std::sync::Arc::make_mut(&mut adjusted.studio)
                    .get_mut("objects")
                    .and_then(Value::as_array_mut)
                    .and_then(|objects| {
                        objects.iter_mut().find(|record| record["name"] == object.name)
                    })
            {
                record["shape"] = Value::Bool(false);
            }
        }
        shape_doc = Some(adjusted);
    }
    let mut file = crate::shape_blend::write(file, shape_doc.as_ref().unwrap_or(doc))?;
    if let Some(light) = &doc.light {
        patch_light(&mut file, light)?;
    }
    crate::fixed::write(&mut file, &doc.studio)?;
    crate::studio::visibility(&mut file, &doc.studio)?;
    let mut file = ba_core::dom::init_studio_cycles(file, &doc.studio["scene"]["cycles"])?;
    if let Some(raw) = crate::action_blocks::nodes::write(&file, &doc.studio)? {
        file = Blend::from_raw(raw)?;
    }
    file = crate::action_blocks::rig::write(file, &doc.studio)?;
    crate::action_blocks::write(file, &doc.studio["curves"])
}

fn polygon_uv_record(record: Option<&Value>) -> Option<&Value> {
    record.and_then(|r| r.get("uv")).filter(|uv| uv.is_array())
}

fn polygon_uvs(faces: &[Vec<u32>], authored: Option<&Value>, generated: bool) -> Result<Vec<[f32; 2]>> {
    let loops = faces.iter().map(Vec::len).sum::<usize>();
    if let Some(uv) = authored.filter(|v| v.as_array().is_some_and(|a| a.len() == loops)) {
        return Ok(serde::Deserialize::deserialize(uv)?);
    }
    if !generated {
        return Ok(Vec::new());
    }
    let mut uv = Vec::with_capacity(loops);
    for face in faces {
        match face.len() {
            3 => uv.extend([[0., 0.], [1., 0.], [1., 1.]]),
            4 => uv.extend([[0., 0.], [1., 0.], [1., 1.], [0., 1.]]),
            n => uv.extend((0..n).map(|i| {
                let (y, x) = (std::f32::consts::TAU * i as f32 / n as f32).sin_cos();
                [x.mul_add(0.5, 0.5), y.mul_add(0.5, 0.5)]
            })),
        }
    }
    Ok(uv)
}

fn authored_triangle_uvs(mesh: &crate::Geometry, record: Option<&Value>) -> Result<Option<Vec<[f32; 2]>>> {
    let Some(authored) = polygon_uv_record(record) else { return Ok(None); };
    let count = authored.as_array().unwrap().len();
    if count == 0 { return Ok(None); }
    let Some(faces) = crate::polygons::object_faces(mesh, record)? else {
        if count == mesh.indices.len().saturating_mul(3) {
            return Ok(Some(serde::Deserialize::deserialize(authored)?));
        }
        return Ok(None);
    };
    if count != faces.iter().map(Vec::len).sum::<usize>() {
        return Ok(None);
    }
    let polygon_uvs: Vec<[f32; 2]> = serde::Deserialize::deserialize(authored)?;
    let mut uv = Vec::with_capacity(mesh.indices.len() * 3);
    let mut triangles = mesh.indices.iter();
    let mut corner = 0;
    for face in faces {
        let polygon = &polygon_uvs[corner..corner + face.len()];
        for triangle in triangles.by_ref().take(face.len() - 2) {
            for vertex in triangle {
                let j = face.iter().position(|v| v == vertex)
                    .ok_or_else(|| anyhow::anyhow!("triangle does not match its authored polygon"))?;
                uv.push(polygon[j]);
            }
        }
        corner += face.len();
    }
    Ok(Some(uv))
}

#[test]
fn parity_session_polygon_uvs_keep_authored_loops() -> Result<()> {
    let faces = vec![vec![0, 1, 2, 3], vec![3, 2, 4]];
    let original = [[0.2, 0.1], [0.3, 0.1], [0.3, 0.2], [0.2, 0.2], [0.5, 0.5], [0.6, 0.5], [0.6, 0.6]];
    assert_eq!(polygon_uvs(&faces, Some(&json!(original)), true)?, original);
    let generated = polygon_uvs(&faces, Some(&json!(original[..4])), true)?;
    assert_eq!(generated, [[0., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 0.], [1., 0.], [1., 1.]]);
    let mesh = crate::Geometry {
        positions: vec![[0.; 3]; 5],
        indices: vec![[0, 1, 2], [0, 2, 3], [3, 2, 4]],
    };
    let object = json!({"faces": faces, "uv": original});
    assert_eq!(authored_triangle_uvs(&mesh, Some(&object))?.unwrap(),
        [0, 1, 2, 0, 2, 3, 4, 5, 6].map(|i| original[i]));
    Ok(())
}

fn blend_mesh_cache(
    object: &Object, record: Option<&Value>, uv: crate::studio::Uv,
    slot: Option<usize>, material_count: usize,
) -> Option<Arc<OnceLock<PreparedGeometry>>> {
    let mesh = &object.geometry;
    let faces = record.and_then(|record| record.get("faces")).filter(|faces| !faces.is_null());
    let polygon_uv = polygon_uv_record(record);
    let mut cache = mesh.derived().export.lock().unwrap();
    if let Some(payload) = cache.blend.get(|key| {
        (key.uv, key.slot, key.material_count, key.faces.as_ref(), key.polygon_uv.as_ref())
            == (uv, slot, material_count, faces, polygon_uv)
    }) {
        return Some(payload);
    }
    let mut bytes = mesh.positions.len().saturating_mul(12)
        .saturating_add(mesh.indices.len().saturating_mul(3 * (8 + 4 + 4 + 8) + 8));
    if let Some(faces) = faces {
        let faces = faces.as_array()?;
        bytes = bytes.saturating_add(faces.len().saturating_mul(size_of::<Value>()));
        for face in faces {
            let face = face.as_array()?;
            bytes = bytes.saturating_add(face.len().saturating_mul(size_of::<Value>()));
            if bytes > MAX_MESH_EXPORT_BYTES || face.iter().any(|i| !i.is_number()) {
                return None;
            }
        }
    }
    if let Some(uv) = polygon_uv.and_then(Value::as_array) {
        bytes = bytes.saturating_add(uv.len().saturating_mul(3 * size_of::<Value>()));
    }
    if bytes > MAX_MESH_EXPORT_BYTES {
        return None;
    }
    let key = BlendKey { uv, slot, material_count, faces: faces.cloned(), polygon_uv: polygon_uv.cloned() };
    Some(cache.blend.insert(key, Arc::new(OnceLock::new()), bytes))
}

pub(crate) fn blend_transform(transform: &Transform) -> BlendTransform {
    BlendTransform {
        location: transform.location,
        rotation: transform.rotation,
        scale: transform.scale,
    }
}

fn blend_geometry(object: &Object, slot: Option<usize>) -> Result<BlendGeometry> {
    let geometry = &object.geometry;
    let name = object.name.as_str();
    if geometry
        .positions
        .iter()
        .any(|position| position.iter().any(|value| !value.is_finite()))
    {
        anyhow::bail!(crate::FallbackRequired {
            reason: format!("mesh '{name}' has non-finite positions"),
        });
    }
    let face_count = geometry.indices.len();
    let mut face_offsets = Vec::new();
    let mut corner_verts = Vec::new();
    if face_count != 0 {
        let capacity = face_count.checked_mul(3).ok_or(crate::FallbackRequired {
            reason: "mesh too large".into(),
        })?;
        face_offsets.reserve_exact(face_count + 1);
        corner_verts.reserve_exact(capacity);
        face_offsets.push(0);
        for triangle in &geometry.indices {
            for &index in triangle {
                if index as usize >= geometry.positions.len() {
                    anyhow::bail!(crate::FallbackRequired {
                        reason: format!("mesh '{name}' has an out-of-range index"),
                    });
                }
                corner_verts.push(i32::try_from(index).map_err(|_| crate::FallbackRequired {
                    reason: "mesh too large".into(),
                })?);
            }
            face_offsets.push(i32::try_from(corner_verts.len()).map_err(|_| {
                crate::FallbackRequired {
                    reason: "mesh too large".into(),
                }
            })?);
        }
    }
    let material_indices = match slot {
        Some(slot) if face_count != 0 => {
            vec![
                i32::try_from(slot).map_err(|_| crate::FallbackRequired {
                    reason: "too many material slots".into(),
                })?;
                face_count
            ]
        }
        _ => Vec::new(),
    };
    Ok(BlendGeometry {
        positions: geometry.positions.clone().into(),
        edges: Default::default(),
        face_offsets: face_offsets.into(),
        corner_verts: corner_verts.into(),
        uvs: Vec::new(),
        material_indices: material_indices.into(),
    })
}

fn patch_light(file: &mut Blend<'_>, light: &Light) -> Result<()> {
    let kind = light.kind.trim().to_ascii_uppercase();
    let kind_name = light.kind.as_str();
    let raw_type: i16 = match kind.as_str() {
        "POINT" => 0,
        "SUN" => 1,
        "AREA" => 4,
        _ => anyhow::bail!(crate::FallbackRequired {
            reason: format!("unsupported light kind: {kind_name}"),
        }),
    };
    if !light.size.is_finite() || light.size < 0.0 {
        anyhow::bail!(crate::FallbackRequired {
            reason: "invalid light size".into(),
        });
    }
    let endian = file.header().endian;
    let (old, type_offset, type_size, float_fields) = {
        let value = file.ids("LA").next().ok_or(crate::FallbackRequired {
            reason: "missing light block".into(),
        })?;
        if value.ty() != "Lamp" {
            anyhow::bail!(crate::FallbackRequired {
                reason: "unexpected light block".into(),
            });
        }
        let field = value.field("type").ok_or(crate::FallbackRequired {
            reason: "missing light type field".into(),
        })?;
        let names: &[&str] = match kind.as_str() {
            "AREA" => &["area_size", "area_sizey", "area_sizez"],
            "SUN" => &["sun_angle"],
            _ => &["radius"],
        };
        let mut float_fields = Vec::with_capacity(names.len());
        for name in names {
            if let Some(field) = value.field(name)
                && field.bytes().len() == 4
            {
                float_fields.push(field.offset());
            }
        }
        (
            value.old(),
            field.offset(),
            field.bytes().len(),
            float_fields,
        )
    };
    if type_size != 2 {
        anyhow::bail!(crate::FallbackRequired {
            reason: "unexpected light type field size".into(),
        });
    }
    let dest = file
        .data_mut(old)?
        .get_mut(type_offset..type_offset + type_size)
        .ok_or(crate::FallbackRequired {
            reason: "light type field outside block".into(),
        })?;
    match endian {
        Endian::Little => dest.copy_from_slice(&raw_type.to_le_bytes()),
        Endian::Big => dest.copy_from_slice(&raw_type.to_be_bytes()),
    }
    for offset in float_fields {
        file.patch_f32(old, offset, &[light.size])?;
    }
    Ok(())
}

fn axis_conversion() -> Mat4 {
    Mat4::from_cols_array(&[
        1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ])
}

fn align4(bytes: &mut Vec<u8>) {
    let pad = (4 - (bytes.len() & 3)) & 3;
    bytes.resize(bytes.len() + pad, 0);
}

fn reserve(bytes: &mut Vec<u8>, len: usize) -> Result<()> {
    if bytes.try_reserve_exact(len).is_err() {
        anyhow::bail!(crate::FallbackRequired {
            reason: "mesh buffer too large".into(),
        });
    }
    Ok(())
}

fn apply_transform(node: &mut Value, transform: &Transform) -> Result<()> {
    let c = axis_conversion();
    // Mesh vertices were already converted to Y up. Cameras and lights
    // look along local -Z in both Blender and glTF.
    let mut matrix = c * transform.matrix();
    if node.get("mesh").is_some() {
        matrix *= c.transpose();
    }
    let (scale, rotation, translation) = matrix.to_scale_rotation_translation();
    if !translation.is_finite() || !rotation.is_finite() || !scale.is_finite() {
        anyhow::bail!(crate::FallbackRequired {
            reason: "non-finite transform".into(),
        });
    }
    let t = translation.to_array();
    if t != [0.0, 0.0, 0.0] {
        node["translation"] = json!(t);
    }
    let r = rotation.to_array();
    if r != [0.0, 0.0, 0.0, 1.0] {
        node["rotation"] = json!(r);
    }
    let s = scale.to_array();
    if s != [1.0, 1.0, 1.0] {
        node["scale"] = json!(s);
    }
    Ok(())
}

pub(crate) fn glb_model(doc: &Document, path: &Path) -> Result<(Vec<u8>, Value)> {
    if crate::shape::blend_import::is_rich(doc) {
        let file = encode_blend_document(doc)?;
        let mut engine = ba_core::dom::NativeEngine::from_bytes(file.as_bytes())?;
        for name in ["Camera", "Light"] {
            let authored = crate::studio::named(&doc.studio["objects"], name)
                .is_some_and(|o| o["linked"] == true && matches!(o["type"].as_str(), Some("CAMERA" | "LIGHT")));
            if !authored && let Ok(handle) = engine.find(ba_core::dom::Kind::Object, name) {
                engine.remove_object_unlinking(handle)?;
            }
        }
        for record in doc.studio["objects"].as_array().into_iter().flatten() {
            if record["studioRig"] == true
                && let Some(name) = record["name"].as_str()
                && let Ok(handle) = engine.find(ba_core::dom::Kind::Object, name)
            {
                engine.remove_object_unlinking(handle)?;
            }
        }
        let scene = ba_core::scene::rebuild(&engine.snapshot())?;
        let (bytes, mut report) = ba_core::glb::export_shared(&scene, &Default::default(), path)?;
        // The script-level model export is a current-frame export. The
        // checkpoint asset writer supplies authored hierarchy and animation.
        let mut warnings = engine.warnings().to_vec();
        warnings.push("script GLB does not carry Blender collection membership or authored parenting; use .blend for collections and asset.export for a glTF hierarchy".into());
        if engine.document().ids("AR").next().is_some() || engine.document().ids("KE").next().is_some()
            || engine.document().ids("AC").next().is_some()
        {
            warnings.push("script GLB exports the current frame; use asset.export for skins, shape keys and actions".into());
        }
        if !warnings.is_empty() {
            report["warnings"] = json!(warnings);
        }
        return Ok((bytes, report));
    }
    let (scene, meshes) = crate::graph::model_shared(doc)?;
    ba_core::glb::export_shared(&scene, &meshes, path)
}

pub(crate) fn glb(doc: &Document) -> Result<Vec<u8>> {
    let mut bin = Vec::new();
    let mut accessors = Vec::new();
    let mut views = Vec::new();
    let mut meshes = Vec::new();
    let mut nodes = Vec::new();
    let mut materials = Vec::with_capacity(doc.materials.len());
    let mut material_index = HashMap::with_capacity(doc.materials.len());
    for material in &doc.materials {
        let name = material.name.as_str();
        let scalars = [
            material.roughness,
            material.metallic,
            material.bump_strength,
            material.noise_scale,
        ];
        if material.base_color.iter().any(|value| !value.is_finite())
            || scalars.iter().any(|value| !value.is_finite())
        {
            anyhow::bail!(crate::FallbackRequired {
                reason: format!("material '{name}' has non-finite values"),
            });
        }
        material_index.insert(name, materials.len());
        let mut entry = json!({
            "name": name,
            "pbrMetallicRoughness": {
                "baseColorFactor": material.base_color,
                "metallicFactor": material.metallic,
                "roughnessFactor": material.roughness,
            },
        });
        if material.bump_strength != 0.0 || material.noise_scale != 0.0 {
            entry["extras"] = json!({
                "bump_strength": material.bump_strength,
                "noise_scale": material.noise_scale,
            });
        }
        materials.push(entry);
    }

    for object in &doc.meshes {
        let geometry = &object.geometry;
        let name = object.name.as_str();
        let vertex_count = geometry.positions.len();
        let face_count = geometry.indices.len();
        if vertex_count == 0 || face_count == 0 {
            anyhow::bail!(crate::FallbackRequired {
                reason: format!("mesh '{name}' has no triangles"),
            });
        }
        if geometry
            .positions
            .iter()
            .any(|position| position.iter().any(|value| !value.is_finite()))
        {
            anyhow::bail!(crate::FallbackRequired {
                reason: format!("mesh '{name}' has non-finite positions"),
            });
        }
        let mut max_index = 0u32;
        for triangle in &geometry.indices {
            for &index in triangle {
                if index as usize >= vertex_count {
                    anyhow::bail!(crate::FallbackRequired {
                        reason: format!("mesh '{name}' has an out-of-range index"),
                    });
                }
                max_index = max_index.max(index);
            }
        }

        align4(&mut bin);
        let position_offset = bin.len();
        let byte_len = vertex_count
            .checked_mul(12)
            .ok_or(crate::FallbackRequired {
                reason: "mesh too large".into(),
            })?;
        reserve(&mut bin, byte_len)?;
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for position in &geometry.positions {
            let converted = [position[0], position[2], -position[1]];
            for (axis, &value) in converted.iter().enumerate() {
                min[axis] = min[axis].min(value);
                max[axis] = max[axis].max(value);
                bin.extend_from_slice(&value.to_le_bytes());
            }
        }
        let position_accessor = accessors.len();
        let accessor = json!({
            "bufferView": views.len(),
            "componentType": 5126,
            "count": vertex_count,
            "type": "VEC3",
            "min": min,
            "max": max,
        });
        views.push(
            json!({"buffer":0,"byteOffset":position_offset,"byteLength":byte_len,"target":34962}),
        );
        accessors.push(accessor);

        let index_count = face_count.checked_mul(3).ok_or(crate::FallbackRequired {
            reason: "mesh too large".into(),
        })?;
        align4(&mut bin);
        let index_offset = bin.len();
        let (component_type, index_bytes) = if max_index < u16::MAX as u32 {
            (5123u32, index_count.checked_mul(2))
        } else {
            (5125u32, index_count.checked_mul(4))
        };
        let index_bytes = index_bytes.ok_or(crate::FallbackRequired {
            reason: "mesh too large".into(),
        })?;
        reserve(&mut bin, index_bytes)?;
        if component_type == 5123 {
            for triangle in &geometry.indices {
                for &index in triangle {
                    bin.extend_from_slice(&(index as u16).to_le_bytes());
                }
            }
        } else {
            for triangle in &geometry.indices {
                for &index in triangle {
                    bin.extend_from_slice(&index.to_le_bytes());
                }
            }
        }
        let index_accessor = accessors.len();
        let accessor = json!({
            "bufferView": views.len(),
            "componentType": component_type,
            "count": index_count,
            "type": "SCALAR",
        });
        views.push(
            json!({"buffer":0,"byteOffset":index_offset,"byteLength":index_bytes,"target":34963}),
        );
        accessors.push(accessor);

        let material = match object.material.as_deref() {
            Some(name) => match material_index.get(name) {
                Some(&index) => Some(index),
                None => anyhow::bail!(crate::FallbackRequired {
                    reason: format!("unknown material: {name}"),
                }),
            },
            None => None,
        };
        let mut primitive = json!({
            "attributes": { "POSITION": position_accessor },
            "indices": index_accessor,
        });
        if let Some(material) = material {
            primitive["material"] = json!(material);
        }
        let mesh_index = meshes.len();
        meshes.push(json!({
            "name": object.name.as_str(),
            "primitives": [primitive],
        }));
        let mut node = json!({
            "name": object.name.as_str(),
            "mesh": mesh_index,
        });
        apply_transform(&mut node, &object.transform)?;
        nodes.push(node);
    }
    align4(&mut bin);

    let mut cameras = Vec::new();
    if let Some(camera) = &doc.camera {
        if !camera.lens.is_finite() || camera.lens <= 0.0 {
            anyhow::bail!(crate::FallbackRequired {
                reason: "invalid camera lens".into(),
            });
        }
        let aspect = 16.0f32 / 9.0;
        let yfov = 2.0 * ((36.0f32 / aspect) / (2.0 * camera.lens)).atan();
        cameras.push(json!({
            "type": "perspective",
            "perspective": {
                "aspectRatio": aspect,
                "yfov": yfov,
                "znear": 0.1,
                "zfar": 1000.0,
            },
        }));
        let mut node = json!({ "name": "Camera", "camera": 0 });
        apply_transform(&mut node, &camera.transform)?;
        nodes.push(node);
    }

    let mut punctual = None;
    let skip_studio_area = doc.light.as_ref().is_some_and(|l| {
        l.kind.trim().eq_ignore_ascii_case("AREA")
            && doc.studio["objects"]
                .as_array()
                .is_some_and(|objs| objs.iter().any(|o| o["type"] == "LIGHT" && o["studioRig"] == true))
    });
    if let Some(light) = &doc.light
        && !skip_studio_area
    {
        let kind = light.kind.trim().to_ascii_uppercase();
        let kind_name = light.kind.as_str();
        let light_type = match kind.as_str() {
            "POINT" => "point",
            "SUN" => "directional",
            "AREA" => anyhow::bail!(crate::FallbackRequired {
                reason: "AREA lights are not supported by KHR_lights_punctual".into(),
            }),
            _ => anyhow::bail!(crate::FallbackRequired {
                reason: format!("unsupported light kind: {kind_name}"),
            }),
        };
        if !light.energy.is_finite()
            || light.energy < 0.0
            || !light.size.is_finite()
            || light.size < 0.0
            || light.color.iter().any(|value| !value.is_finite())
        {
            anyhow::bail!(crate::FallbackRequired {
                reason: "invalid light parameters".into(),
            });
        }
        punctual = Some(json!({
            "lights": [{
                "name": "Light",
                "type": light_type,
                "color": light.color,
                "intensity": light.energy,
            }],
        }));
        let mut node = json!({
            "name": "Light",
            "extensions": { "KHR_lights_punctual": { "light": 0 } },
        });
        apply_transform(&mut node, &light.transform)?;
        nodes.push(node);
    }

    let mut scene = json!({});
    if !nodes.is_empty() {
        scene["nodes"] = json!((0..nodes.len()).collect::<Vec<_>>());
    }
    let mut root = json!({
        "asset": { "version": "2.0", "generator": "ba-native-script" },
        "scene": 0,
        "scenes": [scene],
    });
    if !nodes.is_empty() {
        root["nodes"] = json!(nodes);
    }
    if !meshes.is_empty() {
        root["meshes"] = json!(meshes);
    }
    if !materials.is_empty() {
        root["materials"] = json!(materials);
    }
    if !cameras.is_empty() {
        root["cameras"] = json!(cameras);
    }
    if !accessors.is_empty() {
        root["accessors"] = json!(accessors);
        root["bufferViews"] = json!(views);
        root["buffers"] = json!([{ "byteLength": bin.len() }]);
    }
    if let Some(punctual) = punctual {
        root["extensionsUsed"] = json!(["KHR_lights_punctual"]);
        root["extensions"] = json!({ "KHR_lights_punctual": punctual });
    }

    let json_bytes = serde_json::to_vec(&root)?;
    let json_pad = (4 - (json_bytes.len() & 3)) & 3;
    let bin_chunk = if bin.is_empty() { 0 } else { 8 + bin.len() };
    let total = 12 + 8 + json_bytes.len() + json_pad + bin_chunk;
    let total = u32::try_from(total).map_err(|_| crate::FallbackRequired {
        reason: "glb too large".into(),
    })?;
    let json_len =
        u32::try_from(json_bytes.len() + json_pad).map_err(|_| crate::FallbackRequired {
            reason: "glb json too large".into(),
        })?;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&0x4654_6C67u32.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&json_len.to_le_bytes());
    out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    out.extend_from_slice(&json_bytes);
    out.resize(out.len() + json_pad, b' ');
    if !bin.is_empty() {
        let bin_len = u32::try_from(bin.len()).map_err(|_| crate::FallbackRequired {
            reason: "glb buffer too large".into(),
        })?;
        out.extend_from_slice(&bin_len.to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        out.extend_from_slice(&bin);
    }
    Ok(out)
}

fn degenerate_face(a: DVec3, b: DVec3, c: DVec3) -> bool {
    let (ab, ac, bc) = (b - a, c - a, c - b);
    let scale = ab
        .length_squared()
        .max(ac.length_squared())
        .max(bc.length_squared());
    ab.cross(ac).length() <= 64. * f64::EPSILON * scale
}

pub(crate) fn glb_stats(doc: &Document, path: &Path, bytes: usize) -> Result<Value> {
    let c = axis_conversion();
    let (mut min, mut max) = (DVec3::INFINITY, DVec3::NEG_INFINITY);
    let (mut objects, mut vertices, mut triangles, mut degenerate, mut non_manifold) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    for object in &doc.meshes {
        let g = &object.geometry;
        if g.indices.is_empty() {
            continue;
        }
        let matrix = c * object.transform.matrix() * c.transpose();
        let (scale, rotation, translation) = matrix.to_scale_rotation_translation();
        let t = if translation.to_array() == [0.0, 0.0, 0.0] {
            Vec3::ZERO
        } else {
            translation
        };
        let r = if rotation.to_array() == [0.0, 0.0, 0.0, 1.0] {
            Quat::IDENTITY
        } else {
            rotation.normalize()
        };
        let s = if scale.to_array() == [1.0, 1.0, 1.0] {
            Vec3::ONE
        } else {
            scale
        };
        let world = Mat4::from_scale_rotation_translation(s, r, t).as_dmat4();
        let origin = world.w_axis.truncate();
        let mut welded = HashMap::new();
        let mut edges = HashMap::new();
        let mut points = Vec::with_capacity(g.positions.len());
        for p in &g.positions {
            let yup = DVec3::new(f64::from(p[0]), f64::from(p[2]), f64::from(-p[1]));
            let local = world.transform_vector3(yup);
            let world_p = origin + local;
            ensure!(world_p.is_finite(), "non-finite GLB position");
            min = min.min(world_p);
            max = max.max(world_p);
            let key = local
                .to_array()
                .map(|v| if v == 0. { 0 } else { v.to_bits() });
            let next = welded.len();
            points.push((local, *welded.entry(key).or_insert(next)));
        }
        vertices += points.len();
        triangles += g.indices.len();
        for &[i, j, k] in &g.indices {
            let (a, u) = points[i as usize];
            let (b, v) = points[j as usize];
            let (c_pt, w) = points[k as usize];
            if degenerate_face(a, b, c_pt) {
                degenerate += 1;
            }
            let mut sides = [(u, v), (v, w), (w, u)].map(|(x, y)| (x.min(y), x.max(y)));
            sides.sort_unstable();
            for (idx, &side) in sides.iter().enumerate() {
                if side.0 != side.1 && (idx == 0 || sides[idx - 1] != side) {
                    *edges.entry(side).or_insert(0usize) += 1;
                }
            }
        }
        objects += 1;
        non_manifold += edges.values().filter(|&&uses| uses != 2).count();
    }
    ensure!(triangles > 0, "no triangles in exported scene");
    Ok(json!({
        "path": path,
        "bytes": bytes,
        "objects": objects,
        "vertices": vertices,
        "triangles": triangles,
        "bounds_yup": {
            "min": min.to_array(),
            "max": max.to_array(),
            "size": (max - min).to_array(),
        },
        "degenerate_tris": degenerate,
        "non_manifold_edges": non_manifold,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Camera, Geometry, Material};
    use ba_blend::Blend;
    use serde_json::Value;

    fn sample(light_kind: &str) -> Document {
        Document {
            warnings: Vec::new(),
            studio: serde_json::Value::Null.into(),
            bulk: Default::default(),
            active: None,
            revision: 1,
            meshes: vec![Object {
                name: "Triangle".into(),
                transform: Transform {
                    location: [1.0, 2.0, 3.0],
                    rotation: [0.0, 0.0, 0.0],
                    scale: [1.0, 2.0, 1.0],
                },
                geometry: Geometry {
                    positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                    indices: vec![[0, 1, 2]],
                }.into(),
                material: Some("Paint".into()),
            }],
            materials: vec![Material {
                name: "Paint".into(),
                base_color: [0.25, 0.5, 0.75, 1.0],
                roughness: 0.5,
                metallic: 0.25,
                bump_strength: 0.5,
                noise_scale: 4.0,
            }],
            camera: Some(Camera {
                transform: Transform {
                    location: [0.0, -5.0, 2.0],
                    rotation: [0.5, 0.0, 0.0],
                    scale: [1.0, 1.0, 1.0],
                },
                lens: 35.0,
            }),
            light: Some(Light {
                transform: Transform {
                    location: [3.0, -2.0, 4.0],
                    rotation: [-0.5, 0.2, 0.3],
                    scale: [1.0, 1.0, 1.0],
                },
                kind: light_kind.into(),
                color: [1.0, 0.75, 0.5],
                energy: 250.0,
                size: 1.5,
            }),
        }
    }

    #[test]
    fn cached_model_preserves_authored_smooth_angle_and_uvs() -> Result<()> {
        let mut doc = sample("AREA");
        let object = &mut doc.meshes[0];
        object.geometry.positions.clear();
        object.geometry.indices.clear();
        for i in 0..512 {
            let x = (i * 2) as f32;
            let n = object.geometry.positions.len() as u32;
            object.geometry.positions.extend([[x, 0., -0.], [x + 1., 0., 0.], [x, 1., 0.], [x, 0., 1.]]);
            object.geometry.indices.extend([[n, n + 1, n + 2], [n, n + 3, n + 1]]);
        }
        let mut instance = object.clone();
        instance.name = "Instance".into();
        instance.transform.location[0] += 3.;
        let mut without_uv = object.clone();
        without_uv.name = "Without UV".into();
        without_uv.material = None;
        doc.meshes.extend([instance, without_uv]);
        doc.studio = json!({"objects":[
            {"name":"Triangle","type":"MESH","shape":true,"smooth":true,"angle":0.6,"data":"Triangle"},
            {"name":"Instance","type":"MESH","shape":true,"smooth":true,"angle":0.6,"data":"Triangle"},
            {"name":"Without UV","type":"MESH","smooth":true,"angle":2.0}
        ]}).into();
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("model.glb");
        let expected = ba_core::glb::export(&crate::graph::model(&doc)?, &path, true)?;
        let original = std::fs::read(&path)?;
        let blend_bytes = blend(&doc, Compression::Raw)?;
        for _ in 0..2 {
            let (bytes, report) = glb_model(&doc, &path)?;
            assert_eq!(expected, report);
            assert!(bytes == original);
            assert!(blend(&doc, Compression::Raw)? == blend_bytes);
        }
        Ok(())
    }

    #[test]
    fn blend_roundtrip() {
        let doc = sample("AREA");
        let bytes = blend(&doc, Compression::Zstd).expect("blend export");
        let file = Blend::parse(&bytes).expect("blend parse");
        let lights: Vec<_> = file.lights().collect();
        assert_eq!(lights.len(), 1);
        assert_eq!(lights[0].kind, "AREA");
        assert!((lights[0].area_size - 1.5).abs() < 1e-6);
        assert!((lights[0].energy - 250.0).abs() < 1e-6);
        assert_eq!(lights[0].color, [1.0, 0.75, 0.5]);
        let camera = file.cameras().next().expect("camera");
        assert!((camera.lens - 35.0).abs() < 1e-6);
        let material = file.materials().next().expect("material");
        assert_eq!(material.name, "Paint");
        for (actual, expected) in material.base_color.iter().zip(doc.materials[0].base_color) {
            assert!((*actual - expected).abs() < 1e-6);
        }
        let mesh = file.meshes().next().expect("mesh").expect("mesh decode");
        assert_eq!(mesh.name, "Triangle");
        assert_eq!(mesh.positions, doc.meshes[0].geometry.positions);
        assert_eq!(mesh.corner_verts, vec![0, 1, 2]);
    }

    #[test]
    fn glb_roundtrip() {
        let doc = sample("SUN");
        let bytes = glb(&doc).expect("glb export");
        assert_eq!(&bytes[..4], b"glTF");
        let total = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        assert_eq!(total, bytes.len());
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        assert_eq!(&bytes[16..20], b"JSON");
        let root: Value = serde_json::from_slice(&bytes[20..20 + json_len]).expect("glb json");
        assert_eq!(root["asset"]["version"], "2.0");
        let nodes = root["nodes"].as_array().expect("nodes");
        let mesh_node = nodes
            .iter()
            .find(|node| node["name"] == "Triangle")
            .expect("mesh node");
        assert_eq!(mesh_node["translation"], json!([1.0, 3.0, -2.0]));
        assert_eq!(mesh_node["scale"], json!([1.0, 1.0, 2.0]));
        assert_eq!(mesh_node["mesh"], 0);
        assert_eq!(root["meshes"][0]["primitives"][0]["material"], 0);
        assert_eq!(
            root["materials"][0]["pbrMetallicRoughness"]["baseColorFactor"],
            json!([0.25, 0.5, 0.75, 1.0])
        );
        assert_eq!(root["cameras"][0]["type"], "perspective");
        assert_eq!(
            root["extensions"]["KHR_lights_punctual"]["lights"][0]["type"],
            "directional"
        );
        assert_eq!(root["accessors"][0]["componentType"], 5126);
        assert_eq!(root["accessors"][1]["componentType"], 5123);

        let bin_header = 20 + json_len;
        assert_eq!(&bytes[bin_header + 4..bin_header + 8], b"BIN\0");
        let bin_len =
            u32::from_le_bytes(bytes[bin_header..bin_header + 4].try_into().unwrap()) as usize;
        assert_eq!(bin_len, bytes.len() - bin_header - 8);
        let bin = &bytes[bin_header + 8..];
        let positions: Vec<f32> = bin[..36]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        assert_eq!(
            positions,
            vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, -1.0]
        );
        let index_offset = root["bufferViews"][1]["byteOffset"].as_u64().unwrap_or(0) as usize;
        let indices: Vec<u16> = bin[index_offset..index_offset + 6]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| u16::from_le_bytes(*chunk))
            .collect();
        assert_eq!(indices, vec![0, 1, 2]);

        let err = glb(&sample("AREA")).expect_err("area light fallback");
        assert!(err.downcast_ref::<crate::FallbackRequired>().is_some());
    }

    #[test]
    fn blend_exports_all_camera_dof_fields_and_focus_target() {
        let dir = tempfile::tempdir().unwrap();
        crate::execute(
            dir.path(),
            "script.run",
            &json!({"root": dir.path(), "code": r#"
                ba.shape.box(0.5, {at:[0,0,3]}).put("FocusTarget");
                const data = D.cameras.new("CamData");
                const cam = D.objects.new("Cam", data);
                C.scene.collection.objects.link(cam);
                C.scene.camera = cam;
                data.dof.use_dof = true;
                data.dof.focus_distance = 2.5;
                data.dof.aperture_fstop = 4.0;
                data.dof.aperture_blades = 6;
                data.dof.aperture_rotation = 0.25;
                data.dof.aperture_ratio = 1.5;
                data.dof.focus_object = D.objects.get("FocusTarget");
                ba.session.save({path: "dof.blend"});
            "#}),
        )
        .unwrap();
        let bytes = std::fs::read(dir.path().join("dof.blend")).unwrap();
        let file = Blend::parse(&bytes).unwrap();
        let camera = file.cameras().next().expect("camera");
        assert!(camera.use_dof);
        assert!((camera.focus_distance - 2.5).abs() < 1e-6);
        assert!((camera.aperture_fstop - 4.0).abs() < 1e-6);
        assert_eq!(camera.aperture_blades, 6);
        assert!((camera.aperture_rotation - 0.25).abs() < 1e-6);
        assert!((camera.aperture_ratio - 1.5).abs() < 1e-6);
        assert_eq!(camera.focus_object_name.as_deref(), Some("FocusTarget"));
        assert!(camera.focus_object.is_some());
    }
}
