//! The document's objects as a [`Model`], and a [`Model`] as new objects.
use super::{animation::Frame, deform::Deformations};
use super::model::{
    Camera, Light, LightKind, Material, Mesh, Model, Motion, Projection, Skin, Target, Texture,
    matrix,
};
use ba_core::dom::{
    Handle, Kind, MeshPublish, NativeEngine, Result as DomResult, ShimError, StorageField, WrittenMesh,
    mesh::{ImportGeometry, MeshGeometry},
};
use ba_protocol::{CommandError, ErrorCode};
use glam::{EulerRot, Mat3, Mat4, Quat, Vec3};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::{BTreeMap, HashMap, HashSet}};

/// `Entity::AUTHORED_HIDDEN`: a real object whose render rays are all off.
const AUTHORED_HIDDEN: u32 = 1;
/// `NODE_LINK_MUTED`: a link that carries nothing.
const LINK_MUTED: i64 = 1 << 4;
pub struct Selection {
    pub objects: Vec<String>,
    pub selected_only: bool,
    pub apply_modifiers: bool,
}

/// A BSG1 string resource: a count of one, a length, then UTF-8.
pub(crate) fn resource_name(bytes: Option<&[u8]>) -> Option<String> {
    let bytes = bytes?;
    let len = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
    String::from_utf8(bytes.get(8..8usize.checked_add(len)?)?.to_vec()).ok()
}

/// Index once per export, using the same local-first and first-in-file
/// precedence as the authoring API's name lookup.
pub(super) struct ObjectIndex(HashMap<String, (bool, Handle)>);

impl ObjectIndex {
    pub(super) fn new(engine: &NativeEngine) -> Self {
        let mut objects = HashMap::new();
        for handle in engine.items(Kind::Object) {
            let Ok(object) = engine.value(handle) else { continue };
            let linked = object.ptr("id.lib") != 0;
            let entry = objects.entry(object.id_name().to_owned()).or_insert((linked, handle));
            if entry.0 && !linked {
                *entry = (false, handle);
            }
        }
        Self(objects)
    }

    pub(super) fn get(&self, name: &str) -> Option<Handle> {
        self.0.get(name).map(|&(_, handle)| handle)
    }
}

/// The objects of the evaluated scene. A data-block no scene uses is not one.
pub(super) fn object_names(engine: &NativeEngine) -> Vec<String> {
    let snapshot = engine.snapshot();
    ba_core::scene::entities(&snapshot)
        .filter(|entity| entity.name != ba_scene_graph::NULL)
        .filter_map(|entity| resource_name(snapshot.bytes(entity.name)))
        .collect()
}

/// The object names a selection keeps; `None` keeps the whole scene. A name the
/// scene has not got is refused before anything is written.
pub fn wanted(
    engine: &NativeEngine,
    selection: &Selection,
) -> Result<Option<HashSet<String>>, CommandError> {
    if !selection.objects.is_empty() {
        let available = object_names(engine);
        let missing: Vec<&String> = selection
            .objects
            .iter()
            .filter(|name| !available.contains(name))
            .collect();
        if !missing.is_empty() {
            let list = missing.iter().map(|s| s.as_str()).collect::<Vec<_>>();
            return Err(CommandError::new(
                ErrorCode::NotFound,
                format!("Objects not found: {}", list.join(", ")),
            )
            .with_hint("Use scene.inspect to list exact object names, or omit 'objects' to export the whole scene.")
            .with_details(json!({"missing": missing, "available_count": available.len()})));
        }
        return Ok(Some(selection.objects.iter().cloned().collect()));
    }
    if selection.selected_only {
        let mut names = HashSet::new();
        for handle in engine.selected_objects()? {
            names.insert(engine.value(handle)?.id_name().to_owned());
        }
        return Ok(Some(names));
    }
    Ok(None)
}

pub(super) fn append_warnings(
    warnings: &mut Vec<String>,
    more: impl IntoIterator<Item = impl AsRef<str>>,
) {
    for warning in more {
        let warning = warning.as_ref();
        if !warnings.iter().any(|existing| existing == warning) {
            warnings.push(warning.to_owned());
        }
    }
}

pub(super) fn socket_value(engine: &NativeEngine, node: Handle, name: &str) -> Option<Value> {
    let socket = engine.find_socket(node, name).ok()?;
    engine.get_json(socket, "default_value").ok()
}

pub(super) fn floats<const N: usize>(value: Option<Value>) -> Option<[f32; N]> {
    let list = value?;
    let list = list.as_array()?;
    let mut out = [0.0; N];
    for (slot, item) in out.iter_mut().zip(list) {
        *slot = item.as_f64()? as f32;
    }
    (list.len() >= N).then_some(out)
}

/// The node feeding an input, with the identifier of the output it leaves by.
pub(super) fn source_of(
    engine: &NativeEngine,
    tree: Handle,
    node: Handle,
    input: &str,
) -> Option<(Handle, String)> {
    let socket = engine.find_socket(node, input).ok()?;
    let (from, output) = engine.links(tree).ok()?.into_iter().find_map(|link| {
        let link = engine.value(link).ok()?;
        (link.ptr("tosock") == socket.old() && link.int("flag") & LINK_MUTED == 0)
            .then(|| (link.ptr("fromnode"), link.ptr("fromsock")))
    })?;
    let source = engine
        .nodes(tree)
        .ok()?
        .into_iter()
        .find(|n| n.old() == from)?;
    let output = engine
        .outputs(source)
        .ok()?
        .into_iter()
        .find(|s| s.old() == output)?;
    let identifier = engine.value(output).ok()?.string("identifier").to_owned();
    Some((source, identifier))
}

pub(super) fn kind_of(engine: &NativeEngine, node: Handle) -> String {
    engine
        .value(node)
        .map(|v| v.string("idname").to_owned())
        .unwrap_or_default()
}

/// The image a Principled input is fed by, when that is an Image Texture node.
fn linked_image(engine: &NativeEngine, tree: Handle, node: Handle, input: &str) -> Option<(Handle, Handle)> {
    let (source, output) = source_of(engine, tree, node, input)?;
    if kind_of(engine, source) != "ShaderNodeTexImage" || output != "Color" {
        return None;
    }
    Some((source, engine.ptr(source, "image").ok()??))
}

/// The image whose `channel` a Principled input reads through a Separate Color node.
fn separated_image(
    engine: &NativeEngine,
    tree: Handle,
    node: Handle,
    input: &str,
    channel: &str,
) -> Option<Handle> {
    let (separate, output) = source_of(engine, tree, node, input)?;
    if kind_of(engine, separate) != "ShaderNodeSeparateColor" || output != channel {
        return None;
    }
    linked_image(engine, tree, separate, "Color").map(|(_, image)| image)
}

/// The image and strength of the Normal Map node feeding the Normal input.
fn normal_image(engine: &NativeEngine, tree: Handle, node: Handle) -> Option<(Handle, Handle, f32)> {
    let (map, _) = source_of(engine, tree, node, "Normal")?;
    if kind_of(engine, map) != "ShaderNodeNormalMap" {
        return None;
    }
    // NodeShaderNormalMap.space 0 is tangent space, the one glTF and FBX hold.
    let tangent = engine
        .value(map)
        .ok()?
        .follow("storage")
        .is_none_or(|storage| storage.int("space") == 0);
    let strength = socket_value(engine, map, "Strength")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0) as f32;
    tangent
        .then(|| linked_image(engine, tree, map, "Color"))
        .flatten()
        .map(|(node, image)| (node, image, strength))
}

fn read_material_with(
    engine: &NativeEngine,
    handle: Handle,
    model: &mut Model,
    fbx: bool,
    texture: &dyn Fn(Handle, &mut Model) -> DomResult<Option<usize>>,
) -> DomResult<Material> {
    let value = engine.value(handle)?;
    let mut material = Material::named(value.id_name());
    material.base_color = [
        value.float("r"),
        value.float("g"),
        value.float("b"),
        value.float("a"),
    ];
    material.metallic = value.float("metallic");
    material.roughness = value.float("roughness");
    let Some(tree) = engine.node_tree(handle)? else {
        return Ok(material);
    };
    let Some(node) = engine.nodes(tree)?.into_iter().find(|&node| {
        engine
            .value(node)
            .is_ok_and(|v| v.string("idname") == "ShaderNodeBsdfPrincipled")
    }) else {
        return Ok(material);
    };
    if let Some(color) = floats::<4>(socket_value(engine, node, "Base Color")) {
        material.base_color = color;
    }
    if let Some(alpha) = socket_value(engine, node, "Alpha").and_then(|v| v.as_f64()) {
        material.base_color[3] = alpha as f32;
    }
    for (name, slot) in [
        ("Metallic", &mut material.metallic),
        ("Roughness", &mut material.roughness),
    ] {
        if let Some(v) = socket_value(engine, node, name).and_then(|v| v.as_f64()) {
            *slot = v as f32;
        }
    }
    let strength = socket_value(engine, node, "Emission Strength")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as f32;
    if let Some(color) = floats::<3>(socket_value(engine, node, "Emission Color")) {
        material.emissive = color.map(|c| c * strength);
    }
    let mut mapping = |slot, image_node| {
        if fbx
            && let Some((source, _)) = source_of(engine, tree, image_node, "Vector")
            && kind_of(engine, source) == "ShaderNodeMapping"
        {
            let value = |name, default| floats::<3>(socket_value(engine, source, name)).unwrap_or(default);
            material.fbx_texture_mapping.insert(slot, [
                value("Location", [0.; 3]),
                value("Rotation", [0.; 3]),
                value("Scale", [1.; 3]),
            ]);
        }
    };
    if let Some((source, image)) = linked_image(engine, tree, node, "Base Color") {
        material.texture = texture(image, model)?;
        mapping("DiffuseColor", source);
    }
    // One image holds both: roughness in green, metallic in blue.
    let roughness = separated_image(engine, tree, node, "Roughness", "Green");
    if roughness.is_some() && roughness == separated_image(engine, tree, node, "Metallic", "Blue") {
        if let Some(image) = roughness {
            material.metallic_roughness_texture = texture(image, model)?;
        }
    }
    if let Some((source, image, strength)) = normal_image(engine, tree, node) {
        material.normal_texture = texture(image, model)?;
        material.normal_scale = strength;
        mapping("NormalMap", source);
    }
    if let Some((source, image)) = linked_image(engine, tree, node, "Emission Color") {
        material.emissive_texture = texture(image, model)?;
        material.emissive = [strength; 3];
        mapping("EmissiveColor", source);
    }
    Ok(material)
}

fn normal_of(n: &[f32; 3]) -> Vec3 {
    Vec3::from_array(*n)
}

struct ExportMesh<'a> {
    name: &'a str,
    positions: Cow<'a, [[f32; 3]]>,
    triangles: Cow<'a, [[u32; 3]]>,
    normals: Cow<'a, [[f32; 3]]>,
    corner_normals: bool,
    uvs: Cow<'a, [[f32; 2]]>,
    tri_material: Cow<'a, [u32]>,
}

/// The scene graph stores little-endian arrays; borrow them when the host
/// byte order and the slab's alignment agree. The decoder is the same on
/// other hosts and when a field starts at an unaligned offset.
fn evaluated_array<I: bytemuck::NoUninit, O: bytemuck::AnyBitPattern>(
    rows: &[I],
    decode: impl FnMut(&I) -> O,
) -> Cow<'_, [O]> {
    if cfg!(target_endian = "little") && let Ok(native) = bytemuck::try_cast_slice(rows) {
        return Cow::Borrowed(native);
    }
    Cow::Owned(rows.iter().map(decode).collect())
}

/// Corner normals for polygons from the evaluated triangles, which follow the
/// faces in order with a fan each.
fn evaluated_normals(mesh: &Mesh, em: &ExportMesh<'_>) -> Option<Vec<[f32; 3]>> {
    if em.normals.is_empty() {
        return None;
    }
    if !em.corner_normals {
        return (em.normals.len() == mesh.positions.len()).then(|| {
            mesh.corners
                .iter()
                .map(|&v| em.normals[v as usize])
                .collect()
        });
    }
    fan_corners(mesh, em, &em.normals)
}

/// A value per polygon corner from one per evaluated triangle corner. The
/// triangles follow the faces in order with a fan each.
fn fan_corners<T: Copy>(mesh: &Mesh, em: &ExportMesh<'_>, values: &[T]) -> Option<Vec<T>> {
    if values.len() != em.triangles.len() * 3 || em.triangles.len() != mesh.triangle_count() {
        return None;
    }
    let mut out: Vec<Option<T>> = vec![None; mesh.corners.len()];
    let mut triangle = 0;
    for face in mesh.faces() {
        for _ in 0..face.len().saturating_sub(2) {
            for (k, vertex) in em.triangles[triangle].iter().enumerate() {
                let corner = face
                    .clone()
                    .find(|&corner| mesh.corners[corner] == *vertex)?;
                out[corner] = Some(values[triangle * 3 + k]);
            }
            triangle += 1;
        }
    }
    out.into_iter().collect()
}

/// Face normals for sharp faces, the average of the faces around a vertex otherwise.
fn shaded_normals(mesh: &Mesh, sharp_face: &[bool]) -> Vec<[f32; 3]> {
    let faces: Vec<Vec3> = mesh.faces().map(|face| mesh.face_normal(face)).collect();
    let mut vertex = vec![Vec3::ZERO; mesh.positions.len()];
    for (index, face) in mesh.faces().enumerate() {
        for corner in face {
            vertex[mesh.corners[corner] as usize] += faces[index];
        }
    }
    let mut out = Vec::with_capacity(mesh.corners.len());
    for (index, face) in mesh.faces().enumerate() {
        let flat = sharp_face.get(index).copied().unwrap_or(false);
        for corner in face {
            let n = if flat {
                faces[index]
            } else {
                vertex[mesh.corners[corner] as usize].normalize_or_zero()
            };
            out.push(n.to_array());
        }
    }
    out
}

/// Whether the evaluated triangles are the polygons' own fans: face after
/// face, each triangle on its face's vertices in the face's winding.
fn fans(mesh: &Mesh, em: &ExportMesh<'_>) -> bool {
    if em.triangles.len() != mesh.triangle_count() {
        return false;
    }
    let mut triangle = 0;
    for (index, face) in mesh.faces().enumerate() {
        let ring = &mesh.corners[face.clone()];
        for _ in 0..face.len() - 2 {
            let at = em.triangles[triangle].map(|v| ring.iter().position(|&r| r == v));
            let [Some(a), Some(b), Some(c)] = at else {
                return false;
            };
            if !((a < b && b < c) || (b < c && c < a) || (c < a && a < b)) {
                return false;
            }
            // Evaluation may also have moved a face to another material.
            if em
                .tri_material
                .get(triangle)
                .is_some_and(|&slot| slot != mesh.slot_of(index))
            {
                return false;
            }
            triangle += 1;
        }
    }
    true
}

/// The authored polygons: the base mesh, or with `apply_modifiers` only when
/// they are exactly what the object evaluates to.
fn polygons(
    engine: &NativeEngine,
    object: Handle,
    em: &ExportMesh<'_>,
    geometry: &mut ba_blend::mesh::Mesh,
    apply_modifiers: bool,
    preserve_skin: bool,
) -> Option<Mesh> {
    if geometry.face_offsets.len() < 2 {
        return None;
    }
    // A modifier may change faces without moving a vertex: with any on the
    // object, applied geometry is the evaluated triangles.
    let modified = engine.modifiers(object).is_ok_and(|modifiers| {
        modifiers.iter().any(|&modifier| {
            !preserve_skin || !engine.modifier_kind(modifier).is_ok_and(|kind| kind == "ARMATURE")
        })
    });
    let same_points = geometry.positions.as_slice() == em.positions.as_ref();
    if apply_modifiers && (modified || !same_points) {
        return None;
    }
    polygon_geometry(em, geometry, apply_modifiers, preserve_skin, !modified && same_points)
}

fn polygon_geometry(
    em: &ExportMesh<'_>,
    geometry: &mut ba_blend::mesh::Mesh,
    apply_modifiers: bool,
    preserve_skin: bool,
    evaluated: bool,
) -> Option<Mesh> {
    let mut mesh = Mesh::named(em.name);
    mesh.positions = std::mem::take(&mut geometry.positions).into_vec();
    mesh.face_offsets = geometry.face_offsets.iter().map(|&o| o as u32).collect();
    mesh.corners = geometry.corner_verts.iter().map(|&v| v as u32).collect();
    if geometry.uvs.len() == mesh.corners.len() {
        mesh.uvs = geometry.uvs.to_vec();
    }
    // The base mesh of a file is indexed before it is trusted.
    let corners = mesh.corners.len();
    let whole = mesh.face_offsets.first() == Some(&0)
        && mesh
            .face_offsets
            .last()
            .is_some_and(|&end| end as usize == corners)
        && mesh
            .face_offsets
            .windows(2)
            .all(|pair| pair[1] >= pair[0].saturating_add(3))
        && mesh
            .corners
            .iter()
            .all(|&v| (v as usize) < mesh.positions.len())
        && matches!(geometry.material_indices.len(), 0)
            | (geometry.material_indices.len() == mesh.face_count());
    if !whole {
        return None;
    }
    if geometry.material_indices.iter().any(|&slot| slot != 0) {
        mesh.face_slots = geometry
            .material_indices
            .iter()
            .map(|&slot| slot.max(0) as u32)
            .collect();
    }
    // What a modifier did to normals or UVs is not the base mesh's.
    let evaluated = evaluated && fans(&mesh, em);
    if apply_modifiers && !evaluated && !preserve_skin {
        return None;
    }
    // UVs the evaluation made, where the base mesh has none.
    if evaluated
        && mesh.uvs.is_empty()
        && em.uvs.len() == em.triangles.len() * 3
        && let Some(uvs) = fan_corners(&mesh, em, &em.uvs)
    {
        mesh.uvs = uvs;
    }
    mesh.normals = evaluated
        .then(|| evaluated_normals(&mesh, em))
        .flatten()
        .unwrap_or_else(|| shaded_normals(&mesh, &geometry.sharp_face));
    Some(mesh)
}

fn triangles(em: &mut ExportMesh<'_>) -> Mesh {
    let mut mesh = Mesh::named(em.name);
    mesh.positions = std::mem::take(&mut em.positions).into_owned();
    mesh.corners = em.triangles.iter().flatten().copied().collect();
    mesh.face_offsets = (0..=em.triangles.len()).map(|i| (i * 3) as u32).collect();
    let corners = mesh.corners.len();
    if em.normals.len() == corners && em.corner_normals {
        mesh.normals = std::mem::take(&mut em.normals).into_owned();
    } else if em.normals.len() == mesh.positions.len() {
        mesh.normals = mesh
            .corners
            .iter()
            .map(|&v| em.normals[v as usize])
            .collect();
    }
    if em.uvs.len() == corners {
        mesh.uvs = std::mem::take(&mut em.uvs).into_owned();
    } else if !em.uvs.is_empty() && em.uvs.len() == mesh.positions.len() {
        mesh.uvs = mesh.corners.iter().map(|&v| em.uvs[v as usize]).collect();
    }
    if em.tri_material.iter().any(|&slot| slot != 0) {
        mesh.face_slots = std::mem::take(&mut em.tri_material).into_owned();
    }
    mesh
}

/// Every mesh the selection draws at the current frame, in object space with
/// its world transform, and the names of the objects it came from.
pub fn collect(
    engine: &NativeEngine,
    selection: &Selection,
) -> Result<(Model, Vec<String>), CommandError> {
    let wanted = wanted(engine, selection)?;
    collect_deformed(engine, selection, wanted.as_ref(), &mut Deformations::default(), &super::files::DirectFiles, false)
}

pub(super) fn collect_deformed(
    engine: &NativeEngine,
    selection: &Selection,
    wanted: Option<&HashSet<String>>,
    deform: &mut Deformations,
    files: &dyn super::files::FileHost,
    fbx: bool,
) -> Result<(Model, Vec<String>), CommandError> {
    let mut model = Model::default();
    append_warnings(&mut model.warnings, engine.warnings());
    let mut names = Vec::new();
    let mut materials: HashMap<u64, usize> = HashMap::new();
    let snapshot = engine.snapshot();
    for entity in ba_core::scene::entities(&snapshot) {
        let exportable = entity.visibility != 0 || entity.flags & AUTHORED_HIDDEN != 0;
        if !exportable || entity.geometry == [0; 16] {
            continue;
        }
        let name = resource_name(snapshot.bytes(entity.name)).unwrap_or_default();
        if wanted.is_some_and(|w| !w.contains(&name)) {
            continue;
        }
        let Some(view) = snapshot.mesh_view(entity.geometry) else {
            continue;
        };
        let object = engine.find(Kind::Object, &name).ok();
        let mut deformation = deform.meshes.get_mut(&entity.id);
        let mut em = if let Some(bind) = deformation.as_mut().and_then(|d| d.bind.take()) {
            ExportMesh {
                name: &name,
                positions: Cow::Owned(bind.positions.into_vec()),
                triangles: Cow::Owned(bind.indices.into_vec()),
                normals: Cow::Owned(bind.normals.into_vec()),
                corner_normals: bind.corner_normals,
                uvs: Cow::Owned(bind.uv.into_vec()),
                tri_material: Cow::Owned(bind.tri_material.into_vec()),
            }
        } else {
            let vec3 = |b: &[u8; 12]| b.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(f32::from_le_bytes);
            ExportMesh {
                name: &name,
                positions: evaluated_array(view.positions, vec3),
                triangles: evaluated_array(view.indices, |b| {
                    b.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(u32::from_le_bytes)
                }),
                normals: evaluated_array(view.normals.unwrap_or_default(), vec3),
                corner_normals: view.record.flags & 1 != 0,
                uvs: evaluated_array(view.uv.unwrap_or_default(), |b| {
                    b.as_chunks::<4>().0.first_chunk::<2>().unwrap().map(f32::from_le_bytes)
                }),
                tri_material: evaluated_array(view.tri_material, |&b| u32::from_le_bytes(b)),
            }
        };
        let preserve_skin = deformation.as_ref().is_some_and(|d| d.rig.is_some());
        let mut authored_mesh = object.and_then(|object| engine.mesh_read(object).ok());
        let authored = object.and_then(|object| {
            authored_mesh.as_mut().and_then(|geometry| {
                polygons(engine, object, &em, geometry, selection.apply_modifiers, preserve_skin)
            }).or_else(|| {
                if !fbx || !selection.apply_modifiers || preserve_skin {
                    return None;
                }
                let mut geometry = engine.evaluated_polygon_mesh(object, &mut model.warnings).ok()??;
                polygon_geometry(&em, &mut geometry, false, false, true)
            })
        });
        // Unapplied, a mesh object is its base mesh: exported even when its
        // modifiers leave nothing, and absent when the base has no faces.
        let base = deformation.is_none() && !selection.apply_modifiers
            && object.is_some_and(|object| engine.mesh_geometry(object).is_ok());
        let mut mesh = match authored {
            Some(mesh) => mesh,
            None if base || em.triangles.is_empty() => continue,
            None => triangles(&mut em),
        };
        mesh.transform = entity.transform;
        if let Some(deformation) = deformation {
            mesh.rig = deformation.rig;
            mesh.weights = std::mem::take(&mut deformation.weights);
            mesh.morphs = std::mem::take(&mut deformation.morphs);
        }
        let slots = match object {
            Some(object) => engine.material_slots(object)?,
            None => Vec::new(),
        };
        for slot in slots {
            let index = match slot {
                None => None,
                Some(handle) => Some(match materials.get(&handle.old()) {
                    Some(&index) => index,
                    None => {
                        let material = read_material_with(engine, handle, &mut model, fbx, &|image, model| {
                            let name = engine.value(image)?.id_name().to_owned();
                            if let Some(index) = model.textures.iter().position(|t| t.name == name) {
                                return Ok(Some(index));
                            }
                            let bytes = super::export::portable_image(engine, files, image)
                                .map_err(|error| ShimError::value(format!("texture '{name}': {}", error.message)))?;
                            model.textures.push(Texture { name, bytes });
                            Ok(Some(model.textures.len() - 1))
                        })?;
                        model.materials.push(material);
                        materials.insert(handle.old(), model.materials.len() - 1);
                        model.materials.len() - 1
                    }
                }),
            };
            mesh.slots.push(index);
        }
        if let Some(authored_mesh) = authored_mesh.as_ref()
            && (authored_mesh.uv_maps.len() > 1 || !authored_mesh.colors.is_empty())
        {
            let identical = mesh.corners.len() == authored_mesh.corner_verts.len()
                && mesh.corners.iter().zip(&authored_mesh.corner_verts).all(|(&a, &b)| a == b as u32)
                && mesh.face_offsets.iter().map(|&i| i as i32).eq(authored_mesh.face_offsets.iter().copied());
            let corner_map = if identical {
                None
            } else {
                super::export::authored_corner_map(authored_mesh, &em.triangles)
                    .filter(|map| mesh.corners.len() == map.len())
            };
            if identical || corner_map.is_some() {
                let indices = mesh.corners.iter().enumerate().map(|(i, &v)| {
                    corner_map.as_ref().map_or((i, v as usize), |map| {
                        let (corner, _, vertex) = map[i];
                        (corner, vertex)
                    })
                });
                use ba_blend::mesh::MeshDomain::{Corner, Point};
                for layer in authored_mesh.uv_maps.iter().skip(1) {
                    if layer.domain == Corner
                        && let Some(values) = indices.clone().map(|(c, _)| layer.values.get(c).copied()).collect::<Option<Vec<_>>>()
                    {
                        mesh.extra_uvs.push((layer.name.clone(), values));
                    }
                }
                for layer in &authored_mesh.colors {
                    let values = match layer.domain {
                        Corner => indices.clone().map(|(c, _)| layer.values.get(c).copied()).collect::<Option<Vec<_>>>(),
                        Point => indices.clone().map(|(_, v)| layer.values.get(v).copied()).collect::<Option<Vec<_>>>(),
                        _ => None,
                    };
                    if let Some(values) = values {
                        mesh.colors.push((layer.name.clone(), values));
                    }
                }
            }
        }
        names.push(name);
        model.meshes.push(mesh);
    }
    model.rigs = std::mem::take(&mut deform.rigs);
    model.rig_frames = deform.frames;
    Ok((model, names))
}

/// The selection's cameras and lights, where the evaluated frame puts them.
pub fn collect_optics(
    engine: &NativeEngine,
    selection: &Selection,
    model: &mut Model,
    names: &mut Vec<String>,
) -> Result<(), CommandError> {
    let wanted = wanted(engine, selection)?;
    let snapshot = engine.snapshot();
    let scene = engine.active_scene()?;
    let number = |handle: Handle, key: &str, fallback: f64| {
        let stored = engine.get_json(handle, key).ok();
        stored.and_then(|v| v.as_f64()).unwrap_or(fallback)
    };
    let word = |handle: Handle, key: &str| {
        let stored = engine.get_json(handle, key).ok();
        stored
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    // The frame's width over its height, in square pixels.
    let aspect = (number(scene, "render.resolution_x", 1920.)
        * number(scene, "render.pixel_aspect_x", 1.))
        / (number(scene, "render.resolution_y", 1080.)
            * number(scene, "render.pixel_aspect_y", 1.));
    let aspect = if aspect.is_finite() && aspect > 0. {
        aspect
    } else {
        1.
    };
    for object in engine.items(Kind::Object) {
        let name = engine.value(object)?.id_name().to_owned();
        if wanted.as_ref().is_some_and(|w| !w.contains(&name)) {
            continue;
        }
        let (Some(entity), Ok(Some(data))) = (
            engine.object_entity_id(&name).and_then(|id| snapshot.entity(id)),
            engine.ptr(object, "data"),
        ) else {
            continue;
        };
        let transform = entity.transform;
        match engine.value(data)?.ty() {
            "Camera" => {
                let wide = match word(data, "sensor_fit").as_str() {
                    "VERTICAL" => false,
                    "HORIZONTAL" => true,
                    _ => aspect >= 1.,
                };
                let projection = if word(data, "type") == "ORTHO" {
                    let half = number(data, "ortho_scale", 6.) / 2.;
                    let (xmag, ymag) = if wide {
                        (half, half / aspect)
                    } else {
                        (half * aspect, half)
                    };
                    Projection::Orthographic {
                        xmag: xmag as f32,
                        ymag: ymag as f32,
                    }
                } else {
                    let lens = number(data, "lens", 50.);
                    // A fit other than vertical measures the sensor's width
                    // against the fitted side of the frame.
                    let tangent = if word(data, "sensor_fit") == "VERTICAL" {
                        number(data, "sensor_height", 24.) / (2. * lens)
                    } else {
                        let across = number(data, "sensor_width", 36.) / (2. * lens);
                        if wide { across / aspect } else { across }
                    };
                    Projection::Perspective {
                        yfov: (2. * tangent.atan()) as f32,
                    }
                };
                model.cameras.push(Camera {
                    name: name.clone(),
                    transform,
                    projection,
                    near: number(data, "clip_start", 0.1) as f32,
                    far: Some(number(data, "clip_end", 100.) as f32),
                });
            }
            "Lamp" | "Light" => {
                let kind = match word(data, "type").as_str() {
                    "SUN" => LightKind::Sun,
                    "SPOT" => {
                        let outer = number(data, "spot_size", std::f64::consts::FRAC_PI_4) / 2.;
                        LightKind::Spot {
                            inner: (outer * (1. - number(data, "spot_blend", 0.15))) as f32,
                            outer: outer as f32,
                        }
                    }
                    "AREA" => LightKind::Area,
                    _ => LightKind::Point,
                };
                let sphere = if kind == LightKind::Sun {
                    1.
                } else {
                    4. * std::f64::consts::PI
                };
                let color: Option<[f32; 3]> = engine
                    .get_json(data, "color")
                    .ok()
                    .and_then(|v| serde_json::from_value(v).ok());
                model.lights.push(Light {
                    name: name.clone(),
                    transform,
                    kind,
                    color: color.unwrap_or([1.; 3]),
                    intensity: (number(data, "energy", 10.) * 683. / sphere) as f32,
                    range: None,
                });
            }
            _ => continue,
        }
        names.push(name);
    }
    Ok(())
}

/// The motion of the model's objects over a frame range, as one animation.
/// `mesh_names` names the object of each mesh. Returns whether anything moves.
pub(super) fn collect_motions(
    model: &mut Model,
    mesh_names: &[String],
    engine: &NativeEngine,
    samples: &[Frame],
    first_frame: i32,
) -> bool {
    let targets = (mesh_names
        .iter()
        .enumerate()
        .filter(|(i, _)| model.meshes[*i].rig.is_none())
        .map(|(i, name)| (Target::Mesh(i), name)))
    .chain(
        model
            .cameras
            .iter()
            .enumerate()
            .map(|(i, c)| (Target::Camera(i), &c.name)),
    )
    .chain(
        model
            .lights
            .iter()
            .enumerate()
            .map(|(i, l)| (Target::Light(i), &l.name)),
    );
    let mut motions = Vec::new();
    for (target, name) in targets {
        let Some(id) = engine.object_entity_id(name) else {
            continue;
        };
        let Some(transforms) = samples
            .iter()
            .map(|sample| sample.transforms.get(&id).copied())
            .collect::<Option<Vec<[f32; 12]>>>()
        else {
            continue;
        };
        let still = transforms.windows(2).all(|pair| {
            pair[0]
                .iter()
                .zip(pair[1])
                .all(|(a, b)| (a - b).abs() <= 1e-6 * a.abs().max(1.))
        });
        if !still {
            motions.push(Motion {
                animation: 0,
                target,
                first_frame,
                transforms,
            });
        }
    }
    let moving = !motions.is_empty();
    if moving {
        model.animations = vec!["Animation".to_owned()];
        model.motions = motions;
    }
    moving
}
pub struct BuildOptions {
    pub merge_vertices: bool,
    /// Keep one slot per distinct material.
    pub merge_material_slots: bool,
}

#[derive(Default)]
pub struct Built {
    pub objects: Vec<String>,
    /// The bones of every skin, one for each of its joints.
    pub bones: Vec<Vec<String>>,
    pub datablocks: BTreeMap<String, Vec<String>>,
    pub warnings: Vec<String>,
}

/// Location, XYZ Euler rotation and scale, when they reproduce the matrix
/// (including mirrored transforms where determinant < 0).
pub(super) fn decompose(m: Mat4) -> Option<([f32; 3], [f32; 3], [f32; 3])> {
    // In doubles: a scale of 1e20 has a determinant no float holds.
    let m = m.as_dmat4();
    let det = m.determinant();
    if !m.is_finite() || !det.is_finite() || det.abs() < 1e-18 {
        return None;
    }
    // Rotation and scale reproduce the matrix only when its axes are perpendicular.
    let axes = [m.x_axis, m.y_axis, m.z_axis].map(|axis| axis.truncate());
    let lens = axes.map(|a| a.length());
    if lens.iter().any(|&l| !l.is_finite() || l < 1e-12) {
        return None;
    }
    for (a, b) in [(0, 1), (1, 2), (0, 2)] {
        if axes[a].dot(axes[b]).abs() > 1e-5 * lens[a] * lens[b] {
            return None;
        }
    }
    let sign = if det < 0.0 { -1.0 } else { 1.0 };
    let rot_mat = glam::DMat3::from_cols(
        axes[0] * (sign / lens[0]),
        axes[1] * (sign / lens[1]),
        axes[2] * (sign / lens[2]),
    );
    let rotation = glam::DQuat::from_mat3(&rot_mat).normalize();
    let (z, y, x) = rotation.to_euler(EulerRot::ZYX);
    let translation = m.w_axis.truncate();
    let scale = [
        (lens[0] * sign) as f32,
        (lens[1] * sign) as f32,
        (lens[2] * sign) as f32,
    ];
    let location = translation.as_vec3().to_array();
    let rot_euler = [x as f32, y as f32, z as f32];
    let usable = location.iter().chain(&rot_euler).all(|v| v.is_finite())
        && scale.iter().all(|v| v.is_finite() && v.abs() > 0.);
    usable.then_some((location, rot_euler, scale))
}

pub(super) fn unroll_euler(rotation: &mut [f32; 3], previous: &mut Option<[f32; 3]>) {
    if let Some(previous) = *previous {
        for (angle, before) in rotation.iter_mut().zip(previous) {
            let turns = ((*angle - before) / std::f32::consts::TAU).round();
            *angle -= turns * std::f32::consts::TAU;
        }
    }
    *previous = Some(*rotation);
}

/// Weld only vertices with the same position, skin influences and morph deltas.
/// Normals and UVs remain per corner.
fn weld(
    mesh: &mut Mesh,
    point_weld: &mut rustc_hash::FxHashMap<[u32; 3], u32>,
    remap: &mut Vec<u32>,
) {
    type WeldKey = ([u32; 3], Vec<(u32, u32)>, Vec<[u32; 3]>);
    let has_weights = mesh.weights.len() == mesh.positions.len();
    let bits = |v: f32| if v == 0. { 0 } else { v.to_bits() };
    remap.clear();
    let mut new_len = 0;
    let mut next = || {
        let index = new_len;
        new_len += 1;
        index as u32
    };
    if !has_weights && mesh.morph_targets.is_empty() {
        point_weld.clear();
        point_weld.reserve(mesh.positions.len());
        remap.extend(mesh.positions.iter().map(|p| *point_weld.entry(p.map(bits)).or_insert_with(&mut next)));
    } else {
        let mut seen = rustc_hash::FxHashMap::<WeldKey, u32>::with_capacity_and_hasher(
            mesh.positions.len(), Default::default(),
        );
        remap.extend(mesh.positions.iter().enumerate().map(|(idx, p)| {
            let mut w_key = if has_weights {
                mesh.weights[idx].iter().map(|&(j, w)| (j, bits(w))).collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            w_key.sort_unstable();
            let morph_key = mesh.morph_targets.iter()
                .filter_map(|target| target.deltas.get(idx).map(|delta| delta.map(bits)))
                .collect();
            *seen.entry((p.map(bits), w_key, morph_key)).or_insert_with(&mut next)
        }));
    }
    if new_len == mesh.positions.len() {
        return;
    }
    let mut first = 0;
    for (old, &dst) in remap.iter().enumerate() {
        if dst as usize != first {
            continue;
        }
        if first != old {
            mesh.positions[first] = mesh.positions[old];
            if has_weights {
                mesh.weights.swap(first, old);
            }
            for target in &mut mesh.morph_targets {
                if target.deltas.len() == remap.len() {
                    target.deltas[first] = target.deltas[old];
                }
            }
        }
        first += 1;
    }
    mesh.positions.truncate(new_len);
    if has_weights {
        mesh.weights.truncate(new_len);
    }
    for target in &mut mesh.morph_targets {
        if target.deltas.len() == remap.len() {
            target.deltas.truncate(new_len);
        }
    }
    for corner in &mut mesh.corners {
        *corner = remap[*corner as usize];
    }
    for edge in &mut mesh.edges {
        edge[0] = remap[edge[0] as usize];
        edge[1] = remap[edge[1] as usize];
    }
}

struct ImportedRig {
    object: Handle,
    names: Vec<String>,
    channels: Vec<Handle>,
    inverse_rest_local: Vec<Mat4>,
}

/// Recover the roll against the same zero-roll basis the Bone stores.
fn joint_roll(joint: &super::model::Joint) -> f32 {
    let axis = Vec3::from_array(joint.tail) - Vec3::from_array(joint.head);
    let zero = Mat3::from_cols_array(&NativeEngine::bone_rest_matrix(axis.to_array(), 0.));
    let z = zero.transpose() * (joint.rest_rotation * Vec3::Z);
    z.x.atan2(z.z)
}

struct PoseKey {
    values: [f32; 4],
    width: usize,
}

impl PoseKey {
    fn xyz([x, y, z]: [f32; 3]) -> Self {
        Self { values: [x, y, z, 0.], width: 3 }
    }

    fn quaternion(rotation: Quat) -> Self {
        Self { values: [rotation.w, rotation.x, rotation.y, rotation.z], width: 4 }
    }
}

impl AsRef<[f32]> for PoseKey {
    fn as_ref(&self) -> &[f32] {
        &self.values[..self.width]
    }
}

fn pose_trs(basis: Mat4, name: &str) -> DomResult<(Vec3, Quat, Vec3)> {
    if !basis.is_finite() || basis.determinant().abs() < 1e-20 {
        return Err(ShimError::value(format!("bone '{name}' has a singular pose")));
    }
    let (scale, rotation, translation) = basis.to_scale_rotation_translation();
    if !scale.is_finite() || !rotation.is_finite() || !translation.is_finite() {
        return Err(ShimError::value(format!("bone '{name}' has a singular pose")));
    }
    let rotation = rotation.normalize();
    let reconstructed = Mat4::from_scale_rotation_translation(scale, rotation, translation);
    if basis.to_cols_array().iter().zip(reconstructed.to_cols_array())
        .any(|(&a, b)| (a - b).abs() > 2e-5 * a.abs().max(1.))
    {
        return Err(ShimError::value(format!("bone '{name}' has unrepresentable pose shear")));
    }
    Ok((translation, rotation, scale))
}

fn place_rig_node(engine: &mut NativeEngine, object: Handle, matrix: Mat4, name: &str) -> DomResult<()> {
    let (location, rotation, scale) = decompose(matrix).ok_or_else(|| {
        ShimError::value(format!("rig node '{name}' has an unrepresentable transform"))
    })?;
    engine.set_vec(object, "location", &location)?;
    engine.set_vec(object, "rotation_euler", &rotation)?;
    engine.set_vec(object, "scale", &scale)
}

fn create_armature(
    engine: &mut NativeEngine,
    skin: &Skin,
    extras: Option<&HashMap<usize, serde_json::Map<String, Value>>>,
) -> DomResult<ImportedRig> {
    let name = id_name(engine, &skin.name, "Armature");
    let armature = engine.create(Kind::Armature, &name)?;
    let object = engine.create_object(&name, Some(armature))?;
    place_rig_node(engine, object, skin.transform, &name)?;
    let mut bones: Vec<Option<Handle>> = vec![None; skin.joints.len()];
    // A bone needs its parent first; a cycle leaves joints that never come up.
    let mut pending: Vec<usize> = (0..skin.joints.len()).collect();
    while !pending.is_empty() {
        let before = pending.len();
        let mut waiting = Vec::new();
        for index in pending {
            let joint = &skin.joints[index];
            let parent = match joint.parent {
                Some(parent) => match bones.get(parent).copied().flatten() {
                    Some(parent) => Some(parent),
                    None => {
                        waiting.push(index);
                        continue;
                    }
                },
                None => None,
            };
            let label = if joint.name.is_empty() {
                "Bone"
            } else {
                &joint.name
            };
            let label = id_name(engine, label, "Bone");
            let bone=engine.create_bone_with_roll(
                armature, &label, joint.head, joint.tail, parent, joint_roll(joint),
            )?;
            if let Some(values)=extras.and_then(|extras|extras.get(&index)) {
                for (key,value) in values { engine.idprop_set(bone,key,value.clone())?; }
            }
            bones[index]=Some(bone);
        }
        if waiting.len() == before {
            return Err(ShimError::value(format!(
                "skin '{}' has joints that parent each other",
                skin.name
            )));
        }
        pending = waiting;
    }
    let pose = engine.ensure_object_pose(object)?.ok_or_else(|| ShimError::missing("armature pose"))?;
    let mut handles = HashMap::new();
    for channel in engine.collection_items(pose, "bones")? {
        handles.insert(engine.value(channel)?.string("name").to_owned(), channel);
    }
    let mut names = Vec::with_capacity(bones.len());
    let mut channels = Vec::with_capacity(bones.len());
    let mut rest = Vec::with_capacity(bones.len());
    for bone in bones.into_iter().flatten() {
        let value = engine.value(bone)?;
        let name = value.string("name");
        names.push(name.to_owned());
        channels.push(*handles.get(name).ok_or_else(|| ShimError::missing("pose bone"))?);
        rest.push(Mat4::from_cols_array(&value.floats::<16>("arm_mat")));
    }
    let mut inverse_rest_local = Vec::with_capacity(rest.len());
    for (index, joint) in skin.joints.iter().enumerate() {
        let inverse = rest[index].inverse() * joint.parent.map_or(Mat4::IDENTITY, |p| rest[p]);
        let channel = channels[index];
        let (loc, rot, scale) = pose_trs(inverse * joint.pose_local, &names[index])?;
        engine.set_vec(channel, "location", &loc.to_array())?;
        engine.set_vec(channel, "rotation_quaternion", &[rot.w, rot.x, rot.y, rot.z])?;
        engine.set_vec(channel, "scale", &scale.to_array())?;
        inverse_rest_local.push(inverse);
    }
    Ok(ImportedRig { object, names, channels, inverse_rest_local })
}

/// Give the mesh object a vertex group per joint that holds a vertex, and an
/// Armature modifier bound to the armature object.
fn bind_skin(
    engine: &mut NativeEngine,
    object: Handle,
    weights: &[Vec<(u32, f32)>],
    armature: Handle,
    bones: &[String],
) -> DomResult<()> {
    let mut groups: BTreeMap<u32, (Vec<i32>, Vec<f32>)> = BTreeMap::new();
    for (vertex, held) in weights.iter().enumerate() {
        for &(joint, weight) in held {
            let (indices, values) = groups.entry(joint).or_default();
            indices.push(vertex as i32);
            values.push(weight.clamp(0., 1.));
        }
    }
    let mut batch: Vec<(String, Vec<i32>, Vec<f32>)> = Vec::with_capacity(groups.len());
    for (joint, (indices, values)) in groups {
        let bone = bones
            .get(joint as usize)
            .ok_or_else(|| ShimError::value("a vertex names a joint its skin has not got"))?;
        batch.push((bone.clone(), indices, values));
    }
    #[cfg(feature = "script")]
    if crate::native_script_ops::budget_expired() {
        return Err(ShimError::invalid("import timed out (timeout_ms budget exceeded)"));
    }
    engine.vertex_groups_assign_batch(object, &batch)?;
    let modifier = engine.create_modifier(object, "ARMATURE", "Armature")?;
    engine.set_ptr(modifier, "object", Some(armature))
}

/// Shading flags from corner normals: a face whose corners all carry its own
/// normal is flat, and an edge whose two faces disagree at a vertex is sharp.
#[derive(Default)]
struct ShadingEdges {
    by_vertices: rustc_hash::FxHashMap<u64, u32>,
    first_corners: Vec<[u32; 2]>,
}

fn shading(mesh: &Mesh, edges: &mut ShadingEdges) -> (Vec<bool>, Vec<bool>) {
    if mesh.normals.is_empty() {
        return (vec![true; mesh.face_count()], Vec::new());
    }
    use std::collections::hash_map::Entry;

    let near = |a: Vec3, b: Vec3| a.dot(b) > 1.0 - 1e-4;
    let mut sharp_face = Vec::with_capacity(mesh.face_count());
    // A closed triangle mesh has half as many edges as corners.
    let ShadingEdges { by_vertices, first_corners } = edges;
    by_vertices.clear();
    first_corners.clear();
    let capacity = (mesh.corners.len() / 2).min(mesh.positions.len().saturating_mul(3));
    by_vertices.reserve(capacity);
    first_corners.reserve(capacity);
    let mut sharp_edge = Vec::with_capacity(capacity);
    for face in mesh.faces() {
        if face.is_empty() {
            sharp_face.push(true);
            continue;
        }
        let own = mesh.face_normal(face.clone());
        let mut flat = true;
        let first = normal_of(&mesh.normals[face.start]);
        let mut na = first;
        for corner in face.clone() {
            let next = if corner + 1 == face.end {
                face.start
            } else {
                corner + 1
            };
            let (a, b) = (mesh.corners[corner], mesh.corners[next]);
            let nb = if next == face.start { first } else { normal_of(&mesh.normals[next]) };
            flat = flat && near(na, own);
            // Keep the first pair in edge insertion order; every later face
            // compares with that pair, even when more than two meet here.
            let edge = (u64::from(a.min(b)) << 32) | u64::from(a.max(b));
            match by_vertices.entry(edge) {
                Entry::Vacant(slot) => {
                    let pair = [corner as u32, next as u32];
                    slot.insert(first_corners.len() as u32);
                    first_corners.push(if a < b { pair } else { [pair[1], pair[0]] });
                    sharp_edge.push(false);
                }
                Entry::Occupied(slot) => {
                    let index = *slot.get() as usize;
                    if !sharp_edge[index] {
                        let [i, j] = first_corners[index];
                        // Compare in the first face's endpoint order, including nonmanifold edges.
                        let (lo, hi) = if a < b { (na, nb) } else { (nb, na) };
                        sharp_edge[index] = !near(normal_of(&mesh.normals[i as usize]), lo)
                            || !near(normal_of(&mesh.normals[j as usize]), hi);
                    }
                }
            }
            na = nb;
        }
        sharp_face.push(flat);
    }
    if !sharp_edge.contains(&true) {
        sharp_edge.clear();
    }
    (sharp_face, sharp_edge)
}

type Placement = ([f32; 3], [f32; 3], [f32; 3]);
type Shading = (Vec<bool>, Vec<bool>);

#[derive(Default)]
struct PrepareScratch {
    point_weld: rustc_hash::FxHashMap<[u32; 3], u32>,
    remap: Vec<u32>,
    shading_edges: ShadingEdges,
}

/// What installing a mesh works out from the mesh alone, in parallel with
/// other meshes in the same batch and without touching the document.
fn prepare(
    mesh: &mut Mesh, merge_vertices: bool, point_normals: bool, scratch: &mut PrepareScratch,
) -> Result<(Placement, Option<Shading>), String> {
    let placement = decompose(mesh.matrix()).unwrap_or_else(|| {
        mesh.bake();
        ([0.; 3], [0.; 3], [1.; 3])
    });
    if merge_vertices {
        weld(mesh, &mut scratch.point_weld, &mut scratch.remap);
        // Welding can fold a face onto one vertex.
        mesh.sanitize()?;
    }
    let shading = (mesh.sharp_faces.is_none() && !point_normals)
        .then(|| shading(mesh, &mut scratch.shading_edges));
    Ok((placement, shading))
}

fn prepare_material_slots(
    mesh: &mut Mesh, materials: &[Handle], merge_slots: bool,
) -> (Vec<Option<Handle>>, Vec<i32>) {
    // Variants address slots, so even duplicate or empty slots must keep
    // their ordinal positions.
    let variants = !mesh.variant_materials.is_empty();
    let mut slots = Vec::new();
    let mut slot_map = Vec::new();
    if variants || mesh.slots.iter().any(Option::is_some) {
        slot_map.reserve(mesh.slots.len());
        for slot in std::mem::take(&mut mesh.slots) {
            let material = slot.map(|index| materials[index]);
            let slot = if merge_slots && !variants {
                slots.iter().position(|&other| other == material)
            } else {
                None
            }.unwrap_or_else(|| {
                let slot = slots.len();
                slots.push(material);
                slot
            });
            slot_map.push(slot as i32);
        }
    }
    let face_slots = std::mem::take(&mut mesh.face_slots);
    let indices = if slots.is_empty() {
        Vec::new()
    } else {
        face_slots.into_iter().map(|slot| slot_map.get(slot as usize).copied().unwrap_or(0)).collect()
    };
    (slots, indices)
}

fn prepare_import_geometry(
    mesh: &mut Mesh,
    shading: Option<(Vec<bool>, Vec<bool>)>,
    material_indices: Vec<i32>,
    slots: usize,
) -> DomResult<ImportGeometry> {
    let (sharp_face, mut sharp_edge) = mesh.sharp_faces.take()
        .map_or_else(|| shading.unwrap_or_default(), |sharp| (sharp, Vec::new()));
    let mut edges: Vec<[i32; 2]> = bytemuck::allocation::cast_vec(std::mem::take(&mut mesh.edges));
    if !sharp_edge.is_empty() && !edges.is_empty() {
        let explicit = std::mem::take(&mut edges);
        let reserved = sharp_edge.len() + explicit.len();
        let mut seen = rustc_hash::FxHashSet::with_capacity_and_hasher(reserved, Default::default());
        edges.reserve(reserved);
        for face in mesh.face_offsets.windows(2) {
            let ring = &mesh.corners[face[0] as usize..face[1] as usize];
            for (&a, &b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                let edge = [a.min(b) as i32, a.max(b) as i32];
                if seen.insert(edge) { edges.push(edge); }
            }
        }
        for [a, b] in explicit {
            let edge = [a.min(b), a.max(b)];
            if seen.insert(edge) { edges.push(edge); }
        }
    }
    if !edges.is_empty() && !sharp_edge.is_empty() { sharp_edge.resize(edges.len(), false); }
    ImportGeometry::prepare(MeshGeometry {
        positions: std::mem::take(&mut mesh.positions),
        edges,
        face_offsets: bytemuck::allocation::cast_vec(std::mem::take(&mut mesh.face_offsets)),
        corner_verts: bytemuck::allocation::cast_vec(std::mem::take(&mut mesh.corners)),
        uvs: std::mem::take(&mut mesh.uvs),
        material_indices,
        sharp_face,
        sharp_edge,
    }, slots)
}

/// A name an ID of this document can carry: no NUL, never empty, and no
/// longer than the file's own `ID.name` holds after its two-letter code.
pub(super) fn id_name(engine: &NativeEngine, name: &str, fallback: &str) -> String {
    let dna = engine.document().dna();
    let limit = dna
        .find("ID")
        .and_then(|id| dna.field(id, "name"))
        .map_or(63, |field| field.size.saturating_sub(3));
    let mut out: String = name.chars().filter(|c| *c != '\0').collect();
    while out.len() > limit {
        out.pop();
    }
    if out.is_empty() {
        out.push_str(fallback);
    }
    out
}

/// An Image Texture node reading `image`: the node, its Color and its Alpha output.
pub(super) fn image_node(
    engine: &mut NativeEngine,
    tree: Handle,
    image: Handle,
    location: [f32; 2],
) -> DomResult<[Handle; 3]> {
    let node = engine.create_node_at(tree, "ShaderNodeTexImage", "Image Texture", location)?;
    engine.create_input_socket(node, "NodeSocketVector", "Vector", "Vector")?;
    let color = engine.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
    let alpha = engine.create_output_socket(node, "NodeSocketFloat", "Alpha", "Alpha")?;
    let identity = Mat4::IDENTITY.to_cols_array();
    engine.set_node_storage(
        node,
        "NodeTexImage",
        &[
            StorageField::Floats("base.tex_mapping.size", &[1.; 3]),
            StorageField::Floats("base.tex_mapping.max", &[1.; 3]),
            StorageField::Int("base.tex_mapping.projx", 1),
            StorageField::Int("base.tex_mapping.projy", 2),
            StorageField::Int("base.tex_mapping.projz", 3),
            StorageField::Floats("base.tex_mapping.mat", &identity),
            StorageField::Int("iuser.frames", 1),
            StorageField::Int("iuser.sfra", 1),
        ],
    )?;
    engine.set_ptr(node, "image", Some(image))?;
    Ok([node, color, alpha])
}

/// Multiply a colour attribute of the mesh into a colour input, on top of what is there.
fn wire_vertex_color(
    engine: &mut NativeEngine,
    tree: Handle,
    node: Handle,
    input: Handle,
    color: [f32; 4],
    name: &str,
) -> DomResult<()> {
    let attribute = engine.create_node_at(tree, "ShaderNodeAttribute", "Color Attribute", [-600., 480.])?;
    let painted = engine.create_output_socket(attribute, "NodeSocketColor", "Color", "Color")?;
    engine.set_str(attribute, "attribute_name", name)?;
    let link = (engine.links(tree)?.into_iter())
        .find(|&link| engine.value(link).is_ok_and(|v| v.ptr("tosock") == input.old()));
    if link.is_none() && color[..3] == [1.; 3] {
        engine.create_link(tree, attribute, painted, node, input)?;
        return Ok(());
    }
    let mix = engine.create_node_at(tree, "ShaderNodeMix", "Color Multiply", [-120., 420.])?;
    // Readers go by the position of a socket, so all of them have to be there.
    let mut inputs = [input; 8];
    for (socket, (kind, id)) in inputs.iter_mut().zip([
        ("Float", "Factor_Float"),
        ("Vector", "Factor_Vector"),
        ("Float", "A_Float"),
        ("Float", "B_Float"),
        ("Vector", "A_Vector"),
        ("Vector", "B_Vector"),
        ("Color", "A_Color"),
        ("Color", "B_Color"),
    ]) {
        let label = id.split('_').next().unwrap_or(id);
        *socket = engine.create_input_socket(mix, &format!("NodeSocket{kind}"), id, label)?;
    }
    let (factor, a, b) = (inputs[0], inputs[6], inputs[7]);
    for kind in ["Float", "Vector"] {
        let id = format!("Result_{kind}");
        engine.create_output_socket(mix, &format!("NodeSocket{kind}"), &id, "Result")?;
    }
    let result = engine.create_output_socket(mix, "NodeSocketColor", "Result_Color", "Result")?;
    engine.set_node_storage(
        mix,
        "NodeShaderMix",
        &[
            StorageField::Int("data_type", 2),  // SOCK_RGBA
            StorageField::Int("blend_type", 2), // MA_RAMP_MULT
            StorageField::Int("clamp_factor", 1),
        ],
    )?;
    engine.set_socket_float(factor, 1.)?;
    engine.set_socket_color(a, color)?;
    if let Some(link) = link {
        let value = engine.value(link)?;
        let (from, socket) = (value.ptr("fromnode"), value.ptr("fromsock"));
        let from = (engine.nodes(tree)?.into_iter())
            .find(|node| node.old() == from)
            .ok_or_else(|| ShimError::missing("the node of a link"))?;
        let socket = (engine.outputs(from)?.into_iter())
            .find(|output| output.old() == socket)
            .ok_or_else(|| ShimError::missing("the socket of a link"))?;
        engine.remove_link(tree, link)?;
        engine.create_link(tree, from, socket, mix, a)?;
    }
    engine.create_link(tree, attribute, painted, mix, b)?;
    engine.create_link(tree, mix, result, node, input)?;
    Ok(())
}

/// Wire the material's images into its Principled BSDF the way Blender's glTF
/// importer lays them out, with explicit USD channel selection when present.
fn image_channel(
    engine: &mut NativeEngine, tree: Handle, node: Handle, color: Handle, alpha: Handle,
    channel: Option<&str>, location: [f32; 2],
) -> DomResult<[Handle; 2]> {
    let name = match channel {
        Some("a") => return Ok([node, alpha]),
        Some("r") => "Red",
        Some("g") => "Green",
        Some("b") => "Blue",
        _ => return Ok([node, color]),
    };
    let separate = engine.create_node_at(tree, "ShaderNodeSeparateColor", "Separate Color", location)?;
    let socket = engine.create_input_socket(separate, "NodeSocketColor", "Color", "Color")?;
    let mut output = None;
    for channel in ["Red", "Green", "Blue"] {
        let current = engine.create_output_socket(separate, "NodeSocketFloat", channel, channel)?;
        if channel == name { output = Some(current); }
    }
    engine.set_node_storage(separate, "NodeCombSepColor", &[])?;
    engine.create_link(tree, node, color, separate, socket)?;
    Ok([separate, output.expect("known color channel")])
}

/// Wire UVMap (for texCoord > 0) and/or ShaderNodeMapping (for KHR_texture_transform)
/// into an Image Texture node's Vector input.
fn wire_uv_and_transform(
    engine: &mut NativeEngine,
    tree: Handle,
    tex_node: Handle,
    slot_key: &str,
    material: &Material,
    loc: [f32; 2],
) -> DomResult<()> {
    if let Some(wrap) = material.uv_wrap.get(slot_key) {
        engine.set_json(tex_node, "extension", json!(wrap))?;
    }
    let tc = material.tex_coords.get(slot_key).copied().unwrap_or(0);
    let tr = material.uv_transforms.get(slot_key).copied();
    let explicit_uv = material.uv_names.get(slot_key);
    if tc == 0 && tr.is_none() && explicit_uv.is_none() {
        return Ok(());
    }
    let vec_in = engine.find_socket(tex_node, "Vector")?;
    let (mut src_node, mut src_out) = if tc > 0 || explicit_uv.is_some() {
        let uv_node =
            engine.create_node_at(tree, "ShaderNodeUVMap", "UV Map", [loc[0] - 450., loc[1]])?;
        let uv_out = engine.create_output_socket(uv_node, "NodeSocketVector", "UV", "UV")?;
        let fallback = || format!("UVMap.{tc:03}");
        let uv_name = explicit_uv.cloned().unwrap_or_else(fallback);
        engine.set_json(uv_node, "uv_map", json!(uv_name))?;
        (uv_node, uv_out)
    } else {
        let coord = engine.create_node_at(
            tree,
            "ShaderNodeTexCoord",
            "Texture Coordinate",
            [loc[0] - 450., loc[1]],
        )?;
        let uv_out = engine.create_output_socket(coord, "NodeSocketVector", "UV", "UV")?;
        (coord, uv_out)
    };
    if let Some(tr) = tr {
        let map = engine.create_node_at(
            tree,
            "ShaderNodeMapping",
            "Mapping",
            [loc[0] - 220., loc[1]],
        )?;
        let v_in = engine.create_input_socket(map, "NodeSocketVector", "Vector", "Vector")?;
        let loc_in = engine.create_input_socket(map, "NodeSocketVector", "Location", "Location")?;
        let rot_in = engine.create_input_socket(map, "NodeSocketVector", "Rotation", "Rotation")?;
        let scl_in = engine.create_input_socket(map, "NodeSocketVector", "Scale", "Scale")?;
        let v_out = engine.create_output_socket(map, "NodeSocketVector", "Vector", "Vector")?;
        // Convert glTF top-left UV transform back into Blender bottom-left UV Mapping.
        let (sin, cos) = tr.rotation.sin_cos();
        let bl_off = [
            tr.offset[0] + tr.scale[1] * sin,
            1.0 - tr.offset[1] - tr.scale[1] * cos,
            0.0,
        ];
        engine.set_socket_vector(loc_in, bl_off)?;
        engine.set_socket_vector(rot_in, [0.0, 0.0, tr.rotation])?;
        engine.set_socket_vector(scl_in, [tr.scale[0], tr.scale[1], 1.0])?;
        engine.create_link(tree, src_node, src_out, map, v_in)?;
        src_node = map;
        src_out = v_out;
    }
    engine.create_link(tree, src_node, src_out, tex_node, vec_in)?;
    Ok(())
}

/// Resolve an image for a Non-Color data role without mutating an sRGB image's colorspace.
fn resolve_non_color_image(
    engine: &mut NativeEngine,
    tex_index: usize,
    images: &[Handle],
    srgb_used: &HashSet<usize>,
    non_color_clones: &mut HashMap<usize, Handle>,
    model_textures: &[super::model::Texture],
) -> DomResult<Option<Handle>> {
    let Some(&base) = images.get(tex_index) else {
        return Ok(None);
    };
    if srgb_used.contains(&tex_index) {
        if let Some(&cloned) = non_color_clones.get(&tex_index) {
            return Ok(Some(cloned));
        }
        let tex = &model_textures[tex_index];
        let clone_name = id_name(engine, &format!("{}_NonColor", tex.name), "Image_NonColor");
        let cloned = engine.create_packed_image(&clone_name, "", &tex.bytes)?;
        engine.set_json(cloned, "colorspace_settings.name", json!("Non-Color"))?;
        non_color_clones.insert(tex_index, cloned);
        return Ok(Some(cloned));
    }
    engine.set_json(base, "colorspace_settings.name", json!("Non-Color"))?;
    Ok(Some(base))
}

/// Wire the material's images into its Principled BSDF (and glTF Settings / Volume nodes).
#[allow(clippy::too_many_arguments)]
fn wire_textures(
    engine: &mut NativeEngine,
    tree: Handle,
    principled: Handle,
    material: &Material,
    images: &[Handle],
    model_textures: &[super::model::Texture],
    srgb_used: &HashSet<usize>,
    non_color_clones: &mut HashMap<usize, Handle>,
    warnings: &mut Vec<String>,
) -> DomResult<()> {
    let srgb_image = |index: Option<usize>| index.and_then(|index| images.get(index).copied());
    let link = |engine: &mut NativeEngine, from: [Handle; 2], to: Handle, input: &str| {
        let socket = engine.find_socket(to, input)?;
        engine
            .create_link(tree, from[0], from[1], to, socket)
            .map(drop)
    };
    let scaled = |what: &str, warnings: &mut Vec<String>| {
        warnings.push(format!(
            "material '{}': the {what} factor is not multiplied into its texture",
            material.name
        ));
    };
    if let Some(base) = srgb_image(material.texture) {
        let [node, color, alpha] = image_node(engine, tree, base, [-300., 300.])?;
        wire_uv_and_transform(engine, tree, node, "base_color", material, [-300., 300.])?;
        link(engine, [node, color], principled, "Base Color")?;
        if material.alpha_texture {
            if material.alpha_mode == "MASK" {
                let math = engine.create_node_at(tree, "ShaderNodeMath", "Alpha Cutoff", [-100., 220.])?;
                let _ = engine.set_json(math, "operation", json!("GREATER_THAN"));
                let v0 = engine.create_input_socket(math, "NodeSocketFloat", "Value", "Value")?;
                let v1 = engine.create_input_socket(math, "NodeSocketFloat", "Value", "Value_001")?;
                let out = engine.create_output_socket(math, "NodeSocketFloat", "Value", "Value")?;
                engine.set_socket_float(v1, material.alpha_cutoff.clamp(0.0, 1.0))?;
                engine.create_link(tree, node, alpha, math, v0)?;
                link(engine, [math, out], principled, "Alpha")?;
            } else {
                link(engine, [node, alpha], principled, "Alpha")?;
            }
        }
        if material.base_color != [1.; 4] {
            scaled("base colour", warnings);
        }
    }
    let mut mr_separate: Option<(Handle, Handle, usize)> = None;
    if let Some(packed_idx) = material.metallic_roughness_texture
        && let Some(packed) = resolve_non_color_image(
            engine,
            packed_idx,
            images,
            srgb_used,
            non_color_clones,
            model_textures,
        )?
    {
        let [node, color, _] = image_node(engine, tree, packed, [-600., 0.])?;
        wire_uv_and_transform(
            engine,
            tree,
            node,
            "metallic_roughness",
            material,
            [-600., 0.],
        )?;
        let separate = engine.create_node_at(
            tree,
            "ShaderNodeSeparateColor",
            "Separate Color",
            [-300., 0.],
        )?;
        let input = engine.create_input_socket(separate, "NodeSocketColor", "Color", "Color")?;
        let mut channels = Vec::new();
        for name in ["Red", "Green", "Blue"] {
            channels.push(engine.create_output_socket(separate, "NodeSocketFloat", name, name)?);
        }
        engine.set_node_storage(separate, "NodeCombSepColor", &[])?;
        engine.create_link(tree, node, color, separate, input)?;
        link(engine, [separate, channels[1]], principled, "Roughness")?;
        link(engine, [separate, channels[2]], principled, "Metallic")?;
        mr_separate = Some((separate, channels[0], packed_idx));
        if material.metallic != 1. || material.roughness != 1. {
            scaled("metallic or roughness", warnings);
        }
    }
    // Standalone roughness / metallic / alpha textures (OBJ .mtl / FBX)
    if material.metallic_roughness_texture.is_none() {
        if let Some(r_idx) = material.roughness_texture
            && let Some(r_img) = resolve_non_color_image(
                engine,
                r_idx,
                images,
                srgb_used,
                non_color_clones,
                model_textures,
            )?
        {
            let [node, color, alpha] = image_node(engine, tree, r_img, [-300., 80.])?;
            wire_uv_and_transform(engine, tree, node, "roughness", material, [-300., 80.])?;
            let from = image_channel(engine, tree, node, color, alpha, material.image_channels.get("roughness").copied(), [-100., 80.])?;
            link(engine, from, principled, "Roughness")?;
        }
        if let Some(m_idx) = material.metallic_texture
            && let Some(m_img) = resolve_non_color_image(
                engine,
                m_idx,
                images,
                srgb_used,
                non_color_clones,
                model_textures,
            )?
        {
            let [node, color, alpha] = image_node(engine, tree, m_img, [-300., -40.])?;
            wire_uv_and_transform(engine, tree, node, "metallic", material, [-300., -40.])?;
            let from = image_channel(engine, tree, node, color, alpha, material.image_channels.get("metallic").copied(), [-100., -40.])?;
            link(engine, from, principled, "Metallic")?;
        }
    }
    if let Some(a_idx) = material.alpha_map_texture
        && let Some(a_img) = resolve_non_color_image(
            engine,
            a_idx,
            images,
            srgb_used,
            non_color_clones,
            model_textures,
        )?
    {
        let [node, color, alpha] = image_node(engine, tree, a_img, [-300., 180.])?;
        wire_uv_and_transform(engine, tree, node, "alpha", material, [-300., 180.])?;
        let from = image_channel(engine, tree, node, color, alpha, material.image_channels.get("alpha").copied(), [-100., 180.])?;
        if material.alpha_mode == "MASK" {
            let math = engine.create_node_at(tree, "ShaderNodeMath", "Alpha Cutoff", [20., 180.])?;
            engine.set_json(math, "operation", json!("GREATER_THAN"))?;
            let input = engine.create_input_socket(math, "NodeSocketFloat", "Value", "Value")?;
            let cutoff = engine.create_input_socket(math, "NodeSocketFloat", "Value", "Value_001")?;
            let output = engine.create_output_socket(math, "NodeSocketFloat", "Value", "Value")?;
            engine.set_socket_float(cutoff, material.alpha_cutoff.clamp(0., 1.))?;
            engine.create_link(tree, from[0], from[1], math, input)?;
            link(engine, [math, output], principled, "Alpha")?;
        } else {
            link(engine, from, principled, "Alpha")?;
        }
    }
    // Occlusion texture via glTF Settings node group (matching stock Blender glTF importer)
    if let Some(occ_idx) = material.occlusion_texture {
        let gltf_group = engine
            .items(Kind::ShaderNodeTree)
            .into_iter()
            .find(|&t| engine.value(t).is_ok_and(|v| v.id_name() == "glTF Settings"))
            .map(Ok)
            .unwrap_or_else(|| engine.create_node_group("glTF Settings", "ShaderNodeTree"))?;
        let group_node =
            engine.create_node_at(tree, "ShaderNodeGroup", "glTF Settings", [100., -450.])?;
        let _ = engine.set_ptr(group_node, "node_tree", Some(gltf_group));
        let occ_in =
            engine.create_input_socket(group_node, "NodeSocketFloat", "Occlusion", "Occlusion")?;
        if let Some((sep, red_ch, packed_idx)) = mr_separate
            && packed_idx == occ_idx
            && material.image_channels.get("occlusion").is_none_or(|&channel| channel == "r")
            && material.uv_names.get("occlusion") == material.uv_names.get("metallic_roughness")
            && material.uv_transforms.get("occlusion") == material.uv_transforms.get("metallic_roughness")
            && material.uv_wrap.get("occlusion") == material.uv_wrap.get("metallic_roughness")
        {
            engine.create_link(tree, sep, red_ch, group_node, occ_in)?;
        } else if let Some(occ_img) = resolve_non_color_image(
            engine,
            occ_idx,
            images,
            srgb_used,
            non_color_clones,
            model_textures,
        )? {
            let [node, color, alpha] = image_node(engine, tree, occ_img, [-300., -450.])?;
            wire_uv_and_transform(engine, tree, node, "occlusion", material, [-300., -450.])?;
            let [node, output] = image_channel(engine, tree, node, color, alpha, material.image_channels.get("occlusion").copied(), [-100., -450.])?;
            engine.create_link(tree, node, output, group_node, occ_in)?;
        }
    }
    if let Some(norm_idx) = material.normal_texture
        && let Some(normal) = resolve_non_color_image(
            engine,
            norm_idx,
            images,
            srgb_used,
            non_color_clones,
            model_textures,
        )?
    {
        let [node, color, _] = image_node(engine, tree, normal, [-600., -300.])?;
        wire_uv_and_transform(engine, tree, node, "normal", material, [-600., -300.])?;
        let map =
            engine.create_node_at(tree, "ShaderNodeNormalMap", "Normal Map", [-300., -300.])?;
        let strength =
            engine.create_input_socket(map, "NodeSocketFloat", "Strength", "Strength")?;
        let input = engine.create_input_socket(map, "NodeSocketColor", "Color", "Color")?;
        let output = engine.create_output_socket(map, "NodeSocketVector", "Normal", "Normal")?;
        engine.set_node_storage(map, "NodeShaderNormalMap", &[])?;
        let scale = if material.normal_scale.is_finite() {
            material.normal_scale.clamp(0., 10.)
        } else {
            1.
        };
        engine.set_socket_float(strength, scale)?;
        engine.set_socket_color(input, [0.5, 0.5, 1., 1.])?;
        engine.create_link(tree, node, color, map, input)?;
        link(engine, [map, output], principled, "Normal")?;
    } else if let Some(bump_idx) = material.bump_texture
        && let Some(bump_img) = resolve_non_color_image(
            engine,
            bump_idx,
            images,
            srgb_used,
            non_color_clones,
            model_textures,
        )?
    {
        let [node, color, _] = image_node(engine, tree, bump_img, [-600., -300.])?;
        let bump = engine.create_node_at(tree, "ShaderNodeBump", "Bump", [-300., -300.])?;
        let height = engine.create_input_socket(bump, "NodeSocketFloat", "Height", "Height")?;
        let output = engine.create_output_socket(bump, "NodeSocketVector", "Normal", "Normal")?;
        engine.create_link(tree, node, color, bump, height)?;
        link(engine, [bump, output], principled, "Normal")?;
    }
    if let Some(emissive) = srgb_image(material.emissive_texture) {
        let [node, color, _] = image_node(engine, tree, emissive, [-300., -600.])?;
        wire_uv_and_transform(engine, tree, node, "emissive", material, [-300., -600.])?;
        link(engine, [node, color], principled, "Emission Color")?;
        let [r, g, b] = material.emissive;
        if r != g || g != b {
            scaled("emissive", warnings);
        }
    }
    // KHR_materials_* extension textures
    for (opt_idx, slot_key, bsdf_in, is_srgb, y) in [
        (material.clearcoat_texture, "clearcoat", "Coat Weight", false, -750.),
        (material.clearcoat_roughness_texture, "clearcoat_roughness", "Coat Roughness", false, -850.),
        (material.transmission_texture, "transmission", "Transmission Weight", false, -950.),
        (material.sheen_color_texture, "sheen_color", "Sheen Tint", true, -1050.),
        (material.sheen_roughness_texture, "sheen_roughness", "Sheen Roughness", false, -1150.),
        (material.specular_texture, "specular", "Specular IOR Level", false, -1250.),
        (material.specular_color_texture, "specular_color", "Specular Tint", true, -1350.),
    ] {
        let Some(idx) = opt_idx else { continue };
        let img = if is_srgb {
            srgb_image(Some(idx))
        } else {
            resolve_non_color_image(engine, idx, images, srgb_used, non_color_clones, model_textures)?
        };
        if let Some(img) = img
            && let Ok(sock) = engine.find_socket(principled, bsdf_in)
        {
            let [node, color, _] = image_node(engine, tree, img, [-300., y])?;
            wire_uv_and_transform(engine, tree, node, slot_key, material, [-300., y])?;
            engine.create_link(tree, node, color, principled, sock)?;
        }
    }
    Ok(())
}

fn create_material(
    engine: &mut NativeEngine,
    material: &Material,
    images: &[Handle],
    model_textures: &[super::model::Texture],
    srgb_used: &HashSet<usize>,
    non_color_clones: &mut HashMap<usize, Handle>,
    warnings: &mut Vec<String>,
) -> DomResult<Handle> {
    let handle = engine.create(Kind::Material, &id_name(engine, &material.name, "Material"))?;
    if engine
        .set_json(handle, "use_backface_culling", json!(!material.double_sided))
        .is_err()
    {
        let _ = engine.idprop_set(handle, "gltf_double_sided", json!(material.double_sided));
    }
    let bl_blend = match material.alpha_mode.as_str() {
        "MASK" => "CLIP",
        "BLEND" => "BLEND",
        _ => "OPAQUE",
    };
    if engine.set_json(handle, "blend_method", json!(bl_blend)).is_err() {
        let _ = engine.idprop_set(handle, "gltf_alpha_mode", json!(material.alpha_mode));
    }
    if material.alpha_mode == "MASK"
        && engine
            .set_json(handle, "alpha_threshold", json!(material.alpha_cutoff))
            .is_err()
    {
        let _ = engine.idprop_set(handle, "gltf_alpha_cutoff", json!(material.alpha_cutoff));
    }
    engine.enable_nodes(handle)?;
    let tree = engine
        .node_tree(handle)?
        .ok_or_else(|| ShimError::missing("material node tree"))?;
    let node = engine
        .nodes(tree)?
        .into_iter()
        .find(|&node| {
            engine
                .value(node)
                .is_ok_and(|v| v.string("idname") == "ShaderNodeBsdfPrincipled")
        })
        .ok_or_else(|| ShimError::missing("Principled BSDF"))?;
    let finite = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
    let color = material.base_color.map(|c| finite(c, 0.8).clamp(0., 1.));
    engine.set_socket_color(engine.find_socket(node, "Base Color")?, color)?;
    // A mask without a texture has a constant, binary coverage value.
    let alpha = if material.alpha_mode == "MASK"
        && material.texture.is_none()
        && material.alpha_map_texture.is_none()
        && material.vertex_color.is_none()
    {
        f32::from(u8::from(color[3] >= material.alpha_cutoff))
    } else {
        color[3]
    };
    for (name, value) in [
        ("Metallic", material.metallic),
        ("Roughness", material.roughness),
        ("Alpha", alpha),
    ] {
        engine.set_socket_float(
            engine.find_socket(node, name)?,
            finite(value, 0.5).clamp(0., 1.),
        )?;
    }
    let emissive = material.emissive.map(|c| finite(c, 0.).clamp(0., 1e6));
    let strength = emissive.iter().fold(0.0_f32, |max, &c| max.max(c));
    if strength > 0. {
        let [r, g, b] = emissive.map(|c| c / strength.max(1.));
        engine.set_socket_color(engine.find_socket(node, "Emission Color")?, [r, g, b, 1.])?;
        engine.set_socket_float(
            engine.find_socket(node, "Emission Strength")?,
            strength.max(1.),
        )?;
    }
    // Apply KHR_materials_* scalar/color parameters onto Principled BSDF
    let set_opt_f = |engine: &mut NativeEngine, names: &[&str], val: Option<f32>| {
        if let Some(v) = val
            && v.is_finite()
        {
            for &n in names {
                if let Ok(sock) = engine.find_socket(node, n) {
                    let _ = engine.set_socket_float(sock, v);
                    break;
                }
            }
        }
    };
    set_opt_f(engine, &["IOR"], material.ior);
    set_opt_f(engine, &["Coat Weight", "Clearcoat"], material.clearcoat_factor);
    set_opt_f(
        engine,
        &["Coat Roughness", "Clearcoat Roughness"],
        material.clearcoat_roughness,
    );
    set_opt_f(
        engine,
        &["Transmission Weight", "Transmission"],
        material.transmission_factor,
    );
    if let Some(sc) = material.sheen_color {
        let peak = sc.iter().copied().fold(0.0_f32, f32::max);
        if peak > 0.0 {
            set_opt_f(engine, &["Sheen Weight", "Sheen"], Some(peak.clamp(0.0, 1.0)));
            if let Ok(sock) = engine.find_socket(node, "Sheen Tint") {
                let norm = sc.map(|c| (c / peak).clamp(0.0, 1.0));
                let _ = engine.set_socket_color(sock, [norm[0], norm[1], norm[2], 1.0]);
            }
        }
    }
    set_opt_f(engine, &["Sheen Roughness"], material.sheen_roughness);
    set_opt_f(
        engine,
        &["Specular IOR Level", "Specular"],
        material.specular_factor.map(|f| (f * 0.5).clamp(0.0, 1.0)),
    );
    if let Some(sc) = material.specular_color
        && let Ok(sock) = engine.find_socket(node, "Specular Tint")
    {
        let _ = engine.set_socket_color(sock, [sc[0], sc[1], sc[2], 1.0]);
    }
    set_opt_f(engine, &["Anisotropic"], material.anisotropy_strength);
    set_opt_f(
        engine,
        &["Anisotropic Rotation"],
        material.anisotropy_rotation.map(|r| r / std::f32::consts::TAU),
    );
    set_opt_f(engine, &["Dispersion"], material.dispersion);

    // KHR_materials_volume -> ShaderNodeVolumeAbsorption wired to Material Output Volume
    if (material.volume_attenuation_distance.is_some() || material.volume_attenuation_color.is_some())
        && let Some(mat_out) = engine.nodes(tree)?.into_iter().find(|&n| {
            engine
                .value(n)
                .is_ok_and(|v| v.string("idname") == "ShaderNodeOutputMaterial")
        })
        && let Ok(vol_in) = engine.find_socket(mat_out, "Volume")
    {
        let vol = engine.create_node_at(
            tree,
            "ShaderNodeVolumeAbsorption",
            "Volume Absorption",
            [100., -200.],
        )?;
        let c_in = engine.create_input_socket(vol, "NodeSocketColor", "Color", "Color")?;
        let d_in = engine.create_input_socket(vol, "NodeSocketFloat", "Density", "Density")?;
        let v_out = engine.create_output_socket(vol, "NodeSocketShader", "Volume", "Volume")?;
        let c = material.volume_attenuation_color.unwrap_or([1.0, 1.0, 1.0]);
        engine.set_socket_color(c_in, [c[0], c[1], c[2], 1.0])?;
        let dist = material.volume_attenuation_distance.unwrap_or(1.0).max(1e-6);
        engine.set_socket_float(d_in, 1.0 / dist)?;
        engine.create_link(tree, vol, v_out, mat_out, vol_in)?;
    }

    // KHR_materials_unlit -> wire Background shader to Material Output Surface
    if material.unlit
        && let Some(mat_out) = engine.nodes(tree)?.into_iter().find(|&n| {
            engine
                .value(n)
                .is_ok_and(|v| v.string("idname") == "ShaderNodeOutputMaterial")
        })
        && let Ok(surf_in) = engine.find_socket(mat_out, "Surface")
    {
        let bg = engine.create_node_at(tree, "ShaderNodeBackground", "Background", [100., 250.])?;
        let c_in = engine.create_input_socket(bg, "NodeSocketColor", "Color", "Color")?;
        let s_in = engine.create_input_socket(bg, "NodeSocketFloat", "Strength", "Strength")?;
        let b_out = engine.create_output_socket(bg, "NodeSocketShader", "Background", "Background")?;
        engine.set_socket_color(c_in, color)?;
        engine.set_socket_float(s_in, 1.0)?;
        if let Some(base) = material.texture.and_then(|i| images.get(i).copied()) {
            let [img_n, img_c, _] = image_node(engine, tree, base, [-200., 250.])?;
            engine.create_link(tree, img_n, img_c, bg, c_in)?;
        }
        // Remove existing link to Surface and connect Background
        for link_h in engine.links(tree)? {
            if engine.value(link_h).is_ok_and(|v| v.ptr("tosock") == surf_in.old()) {
                let _ = engine.remove_link(tree, link_h);
            }
        }
        engine.create_link(tree, bg, b_out, mat_out, surf_in)?;
    }

    wire_textures(
        engine,
        tree,
        node,
        material,
        images,
        model_textures,
        srgb_used,
        non_color_clones,
        warnings,
    )?;
    if let Some(name) = &material.vertex_color {
        let input = engine.find_socket(node, "Base Color")?;
        wire_vertex_color(engine, tree, node, input, color, name)?;
    }
    Ok(handle)
}

/// Add the model's meshes, materials and images to the scene and select the
/// new objects. A failure leaves the document as it was.
pub fn build(
    engine: &mut NativeEngine,
    model: &mut Model,
    options: &BuildOptions,
) -> Result<Built, CommandError> {
    let _phase = ba_core::dom::file_phase("model.install");
    let plain = model.obj.curves.is_empty() && model.obj.point_normals.iter().all(Option::is_none)
        && model.skins.is_empty() && model.cameras.is_empty()
        && model.lights.is_empty() && model.import_parents.is_empty() && model.animations.is_empty()
        && model.meshes.iter().all(|mesh| mesh.morph_targets.is_empty()
            && (mesh.normals.is_empty() || mesh.sharp_faces.is_none())
            && mesh.colors.is_empty() && mesh.extra_uvs.is_empty() && mesh.custom_attrs.is_empty());
    let mut write = |engine: &mut NativeEngine| engine.defer_edit_no_flush(|engine| {
        let mut built = Built::default();
        let mut written = Vec::new();
        let variant_indices = super::variants::register_scene(engine, &model.variants)?;
        if let Some(rate) = model.import_fps {
            let scene = engine.active_scene()?;
            engine.set_json(scene, "render.fps", json!(rate.round() as i32))?;
            engine.set_json(scene, "render.fps_base", json!(rate.round() / rate))?;
        }
        let name_of = |engine: &NativeEngine, handle: Handle| -> DomResult<String> {
            Ok(engine.value(handle)?.id_name().to_owned())
        };
        let mut images = Vec::new();
        let mut image_handles = Vec::new();
        let mut pending_image_bytes: Vec<(Handle, usize)> = Vec::with_capacity(model.textures.len());
        for (tex_idx, texture) in model.textures.iter().enumerate() {
            let name = id_name(engine, &texture.name, "Image");
            let handle = engine.create(Kind::Image, &name)?;
            if let Some(extras)=model.gltf.image_extras.get(&tex_idx) {
                for (key,value) in extras { engine.idprop_set(handle,key,value.clone())?; }
            }
            images.push(name_of(engine, handle)?);
            image_handles.push(handle);
            pending_image_bytes.push((handle, tex_idx));
        }
        // Track which textures are sampled in sRGB color roles so a shared Non-Color
        // data role (metallicRoughness / normal / occlusion) clones its own Image instead
        // of mutating the sRGB Image datablock to "Non-Color".
        let mut srgb_used: HashSet<usize> = HashSet::new();
        for mat in &model.materials {
            for idx in [mat.texture, mat.emissive_texture, mat.sheen_color_texture, mat.specular_color_texture]
                .into_iter()
                .flatten()
            {
                srgb_used.insert(idx);
            }
        }
        let mut non_color_clones: HashMap<usize, Handle> = HashMap::new();
        let mut materials = Vec::with_capacity(model.materials.len());
        let mut mtl_images = HashMap::new();
        for (index,material) in model.materials.iter().enumerate() {
            if let Some(mtl) = &material.mtl {
                let existing = mtl.reuse_existing.then(|| engine.find(Kind::Material, &material.name).ok()).flatten();
                let handle = match existing {
                    Some(handle) => handle,
                    None => super::obj_material::create(engine, &material.name, mtl, &mut mtl_images)?,
                };
                materials.push(handle);
                continue;
            }
            let handle=create_material(
                engine,
                material,
                &image_handles,
                &model.textures,
                &srgb_used,
                &mut non_color_clones,
                &mut built.warnings,
            )?;
            if let Some(extras)=model.gltf.material_extras.get(&index) {
                for (key,value) in extras { engine.idprop_set(handle,key,value.clone())?; }
            }
            materials.push(handle);
        }
        for cloned in non_color_clones.values() {
            images.push(name_of(engine, *cloned)?);
        }
        for image in mtl_images.values() {
            images.push(name_of(engine, *image)?);
        }
        let mut objects = Vec::new();
        let mut meshes = Vec::new();
        let mut armatures = Vec::new();
        let mut parent_objects = Vec::with_capacity(model.import_parents.len());
        for source in &model.import_parents {
            let name = id_name(engine, &source.name, "Node");
            let object = engine.create_object(&name, None)?;
            place_rig_node(engine, object, source.transform, &name)?;
            if let Some(parent) = source.parent {
                engine.set_ptr(object, "parent", Some(parent_objects[parent]))?;
            }
            parent_objects.push(object);
        }
        let mut rigs = Vec::with_capacity(model.skins.len());
        for (index,skin) in model.skins.iter().enumerate() {
            let rig=create_armature(engine,skin,model.gltf.bone_extras.get(&index))?;
            if let Some(extras)=model.gltf.armature_extras.get(&index) {
                for (key,value) in extras { engine.idprop_set(rig.object,key,value.clone())?; }
            }
            if let Some(parent) = skin.parent {
                engine.set_ptr(rig.object, "parent", Some(parent_objects[parent]))?;
            }
            armatures.push(name_of(engine, rig.object)?);
            rigs.push(rig);
        }
        let before: HashSet<Handle> = engine.items(Kind::Action).into_iter().collect();
        let mut mesh_keys = Vec::with_capacity(model.meshes.len());
        let mut normals = model.obj.point_normals.iter_mut();
        let mut source = std::mem::take(&mut model.meshes).into_iter().enumerate();
        let batch_size = 4 * rayon::current_num_threads();
        let prepared = std::iter::from_fn(|| {
            // Do not retain every mesh's derived shading and post-weld buffers
            // alongside the input columns until the first write can start.
            let mut batch: Vec<_> = source.by_ref().take(batch_size)
                .map(|(index, mesh)| (index, mesh, normals.next().and_then(Option::take)))
                .collect();
            if batch.is_empty() {
                return None;
            }
            let placements: Vec<_> = batch.par_iter_mut().map_init(PrepareScratch::default, |scratch, (_, mesh, point_normals)| {
                let (placement, shading) = prepare(mesh, options.merge_vertices, point_normals.is_some(), scratch)?;
                let (slots, indices) = prepare_material_slots(mesh, &materials, options.merge_material_slots);
                let blender_normals = mesh.sharp_faces.is_some();
                let base_positions = (!mesh.morph_targets.is_empty()).then(|| mesh.positions.clone());
                let corner_count = mesh.corners.len();
                let geometry = prepare_import_geometry(mesh, shading, indices, slots.len());
                Ok::<_, String>((placement, slots, blender_normals, base_positions, corner_count, geometry))
            }).collect();
            Some(batch.into_iter().zip(placements))
        }).flatten();
        for ((index, mut mesh, point_normals), prepared) in prepared {
            let ((location, rotation, scale), used, blender_normals, base_positions, corner_count, geometry) =
                prepared.map_err(ShimError::value)?;
            let name = id_name(engine, &mesh.name, "Mesh");
            let (data, object) = engine.create_mesh_object(&name)?;
            let skin_weights = std::mem::take(&mut mesh.weights);
            let extra_uvs = std::mem::take(&mut mesh.extra_uvs);
            let colors = std::mem::take(&mut mesh.colors);
            let custom_attrs = std::mem::take(&mut mesh.custom_attrs);
            let morph_targets = std::mem::take(&mut mesh.morph_targets);
            let variant_materials = std::mem::take(&mut mesh.variant_materials);
            let typed = engine.mesh_install_import(data, object, geometry?, &used)?
                && point_normals.is_none() && (!blender_normals || mesh.normals.is_empty())
                && extra_uvs.is_empty() && colors.is_empty() && custom_attrs.is_empty();
            if plain || typed {
                // Float split normals validate shape and finiteness, and do
                // not change the topology or invalidate the typed cage proof.
                written.push(WrittenMesh { mesh: data, typed, new: true });
            }
            use ba_core::dom::{MeshAttributeDomain, MeshAttributeType};
            // Write secondary UV layers (TEXCOORD_1+)
            for (uv_name, uv_vals) in extra_uvs {
                if uv_vals.len() == corner_count && corner_count > 0 {
                    let _ = engine.mesh_attribute_set_owned_floats(
                        data,
                        &uv_name,
                        MeshAttributeDomain::Corner,
                        MeshAttributeType::Float2,
                        bytemuck::allocation::cast_vec(uv_vals),
                    );
                }
            }
            // Write vertex colors (COLOR_0+)
            for (col_name, col_vals) in colors {
                if col_vals.len() == corner_count && corner_count > 0 {
                    let _ = engine.mesh_attribute_set_owned_floats(
                        data,
                        &col_name,
                        MeshAttributeDomain::Corner,
                        MeshAttributeType::FloatColor,
                        bytemuck::allocation::cast_vec(col_vals),
                    );
                }
            }
            // Write custom attributes (_...)
            for (attr_name, width, vals) in custom_attrs {
                let dtype = match width {
                    1 => MeshAttributeType::Float,
                    2 => MeshAttributeType::Float2,
                    3 => MeshAttributeType::FloatVector,
                    4 => MeshAttributeType::FloatColor,
                    _ => continue,
                };
                if vals.len() == corner_count * width && corner_count > 0 {
                    let _ = engine.mesh_attribute_set_owned_floats(
                        data,
                        &attr_name,
                        MeshAttributeDomain::Corner,
                        dtype,
                        vals,
                    );
                }
            }
            // Write exact split corner normals when present
            if let Some(normals) = point_normals {
                engine.api_mesh_set_custom_normals(data, &normals, true)?;
            } else if blender_normals && !mesh.normals.is_empty() && mesh.normals.len() == corner_count {
                engine.api_mesh_set_custom_normals(data, &mesh.normals, false)?;
            } else if !mesh.normals.is_empty() && mesh.normals.len() == corner_count {
                let _ = engine.mesh_attribute_set_owned_floats(
                    data,
                    "custom_normal",
                    MeshAttributeDomain::Corner,
                    MeshAttributeType::FloatVector,
                    bytemuck::allocation::cast_vec(mesh.normals),
                );
            }
            // Keep the actual KeyBlock handles; names can be truncated or disambiguated.
            let mut targets = Vec::new();
            if let Some(base_positions) = base_positions {
                engine.shape_key_add(object, "Basis", false)?;
                targets.reserve(morph_targets.len());
                for target in &morph_targets {
                    if target.deltas.len() != base_positions.len() {
                        return Err(ShimError::value(format!(
                            "shape key '{}' has the wrong vertex count", target.name
                        )));
                    }
                    let name = id_name(engine, &target.name, "Key");
                    let kb = engine.shape_key_add(object, &name, false)?;
                    let mut deformed = Vec::with_capacity(base_positions.len() * 3);
                    for (p, d) in base_positions.iter().zip(&target.deltas) {
                        deformed.extend([p[0] + d[0], p[1] + d[1], p[2] + d[2]]);
                    }
                    engine.key_block_set_points_flat(kb, &deformed)?;
                    engine.set_json(kb, "value", json!(target.default_weight))?;
                    targets.push(kb);
                }
            }
            mesh_keys.push(targets);
            super::variants::store_mesh(engine, data, &variant_materials, &variant_indices, &used, &materials)?;
            engine.set_vec(object, "location", &location)?;
            engine.set_vec(object, "rotation_euler", &rotation)?;
            engine.set_vec(object, "scale", &scale)?;
            if let Some(rig) = mesh.skin.and_then(|skin| rigs.get(skin)) {
                engine.set_ptr(object, "parent", Some(rig.object))?;
                bind_skin(engine, object, &skin_weights, rig.object, &rig.names)?;
            } else if let Some(&parent) = model.fbx_parents.get(&Target::Mesh(index)) {
                engine.set_ptr(object, "parent", Some(parent_objects[parent]))?;
            }
            if let Some(extras) = model.gltf.node_extras.get(&Target::Mesh(index)) {
                for (key, value) in extras { engine.idprop_set(object, key, value.clone())?; }
            }
            if let Some(extras) = model.gltf.mesh_extras.get(&index) {
                for (key, value) in extras { engine.idprop_set(data, key, value.clone())?; }
            }
            objects.push(object);
            meshes.push(name_of(engine, data)?);
        }
        let mesh_objects = objects.clone();
        let mut curves = Vec::with_capacity(model.obj.curves.len());
        for src in std::mem::take(&mut model.obj.curves) {
            use ba_core::dom::LegacySplineGeometry;
            let name = id_name(engine, &src.name, "Curve");
            let data = engine.legacy_curve_new(&name, "CURVE")?;
            engine.set_json(data, "dimensions", json!("3D"))?;
            let points = u16::try_from(src.points.len()).map_err(|_| ShimError::range("too many OBJ curve points"))?;
            let spline = engine.legacy_spline_append(data, LegacySplineGeometry::Nurbs {
                points: &src.points, dimensions: [points, 1], orders: [src.order; 2],
                flags: [src.flags & 7, 0], radius_and_softbody_weight: 1.0,
            }, false)?;
            if !src.knots.is_empty() { engine.legacy_spline_custom_knots(spline, &src.knots)?; }
            let object = engine.create_object(&name, Some(data))?;
            let (location, rotation, scale) = decompose(src.transform)
                .ok_or_else(|| ShimError::value("invalid OBJ curve transform"))?;
            engine.set_vec(object, "location", &location)?;
            engine.set_vec(object, "rotation_euler", &rotation)?;
            engine.set_vec(object, "scale", &scale)?;
            curves.push(name_of(engine, data)?);
            objects.push(object);
        }
        objects.extend(rigs.iter().map(|rig| rig.object));
        objects.extend(&parent_objects);
        let place = |engine: &mut NativeEngine,
                     object: Handle,
                     transform: &[f32; 12],
                     warnings: &mut Vec<String>|
         -> DomResult<()> {
            let m = matrix(transform);
            let (location, rotation, scale) = decompose(m).unwrap_or_else(|| {
                warnings.push(format!(
                    "'{}': its sheared transform is imported as a position only",
                    engine
                        .value(object)
                        .map(|v| v.id_name().to_owned())
                        .unwrap_or_default()
                ));
                (m.w_axis.truncate().to_array(), [0.; 3], [1.; 3])
            });
            engine.set_vec(object, "location", &location)?;
            engine.set_vec(object, "rotation_euler", &rotation)?;
            engine.set_vec(object, "scale", &scale)
        };
        let mut cameras = Vec::new();
        let (mut camera_objects, mut light_objects) = (Vec::new(), Vec::new());
        for (index, camera) in model.cameras.iter().enumerate() {
            let name = id_name(engine, &camera.name, "Camera");
            let data = engine.create(Kind::Camera, &name)?;
            let finite = |v: f32, fallback: f32| if v.is_finite() && v > 0. { v } else { fallback };
            engine.set_json(data, "clip_start", json!(finite(camera.near, 0.1)))?;
            engine.set_json(
                data,
                "clip_end",
                json!(finite(camera.far.unwrap_or(1e12), 1e12)),
            )?;
            match camera.projection {
                Projection::Orthographic { xmag, ymag } => {
                    engine.set_json(data, "type", json!("ORTHO"))?;
                    engine.set_json(
                        data,
                        "ortho_scale",
                        json!(2. * finite(xmag, 1.).max(finite(ymag, 1.))),
                    )?;
                }
                Projection::Perspective { yfov } => {
                    // The field of view is the frame's height: fit the sensor to it.
                    engine.set_json(data, "sensor_fit", json!("VERTICAL"))?;
                    let sensor = engine
                        .get_json(data, "sensor_height")?
                        .as_f64()
                        .unwrap_or(24.);
                    let half = f64::from(finite(yfov, 0.8)).min(3.1) * 0.5;
                    engine.set_json(data, "lens", json!((sensor * 0.5 / half.tan()).max(1.)))?;
                }
            }
            if let Some(optics) = model.fbx_camera_optics.get(index) {
                engine.set_json(data, "lens", json!(optics.lens))?;
                engine.set_json(data, "sensor_width", json!(optics.sensor[0]))?;
                engine.set_json(data, "sensor_height", json!(optics.sensor[1]))?;
                engine.set_json(data, "sensor_fit", json!("AUTO"))?;
            }
            let object = engine.create_object(&name, Some(data))?;
            if let Some(&parent) = model.gltf.optic_parents.get(&Target::Camera(index)) {
                engine.set_ptr(object, "parent", Some(mesh_objects[parent]))?;
                engine.set_vec(object, "rotation_euler", &[std::f32::consts::FRAC_PI_2, 0., 0.])?;
            } else {
                if let Some(&parent) = model.fbx_parents.get(&Target::Camera(index)) {
                    engine.set_ptr(object, "parent", Some(parent_objects[parent]))?;
                }
                place(engine, object, &camera.transform, &mut built.warnings)?;
            }
            objects.push(object);
            camera_objects.push(object);
            cameras.push(name_of(engine, data)?);
        }
        let mut lights = Vec::new();
        for (index, light) in model.lights.iter().enumerate() {
            let name = id_name(engine, &light.name, "Light");
            let data = engine.create(Kind::Light, &name)?;
            let (kind, sphere) = match light.kind {
                LightKind::Sun => ("SUN", 1.),
                LightKind::Point => ("POINT", 4. * std::f64::consts::PI),
                LightKind::Area => ("AREA", 4. * std::f64::consts::PI),
                LightKind::Spot { .. } => ("SPOT", 4. * std::f64::consts::PI),
            };
            engine.set_json(data, "type", json!(kind))?;
            // Candela or lux at 683 lm/W, as the exporter writes them.
            let intensity = if light.intensity.is_finite() {
                f64::from(light.intensity.max(0.))
            } else {
                1.
            };
            engine.set_json(data, "energy", json!(intensity * sphere / 683.))?;
            let color = light
                .color
                .map(|c| if c.is_finite() { c.max(0.) } else { 1. });
            engine.set_json(data, "color", json!(color))?;
            if let LightKind::Spot { inner, outer } = light.kind {
                if !(outer > 0. && inner < outer) {
                    return Err(ShimError::value(format!(
                        "light '{}' has an invalid spot cone",
                        light.name
                    )));
                }
                let size = f64::from(outer * 2.).min(std::f64::consts::PI);
                engine.set_json(data, "spot_size", json!(size))?;
                engine.set_json(
                    data,
                    "spot_blend",
                    json!((1. - inner.max(0.) / outer).clamp(0., 1.)),
                )?;
            }
            if let Some(range) = light.range
                && range.is_finite()
                && range > 0.0
                && (engine.set_json(data, "use_custom_distance", json!(true)).is_err()
                    || engine.set_json(data, "cutoff_distance", json!(range)).is_err())
            {
                let _ = engine.idprop_set(data, "gltf_light_range", json!(range));
            }
            let object = engine.create_object(&name, Some(data))?;
            if let Some(&parent) = model.gltf.optic_parents.get(&Target::Light(index)) {
                engine.set_ptr(object, "parent", Some(mesh_objects[parent]))?;
                engine.set_vec(object, "rotation_euler", &[std::f32::consts::FRAC_PI_2, 0., 0.])?;
            } else {
                if let Some(&parent) = model.fbx_parents.get(&Target::Light(index)) {
                    engine.set_ptr(object, "parent", Some(parent_objects[parent]))?;
                }
                place(engine, object, &light.transform, &mut built.warnings)?;
            }
            objects.push(object);
            light_objects.push(object);
            lights.push(name_of(engine, data)?);
        }
        // Each animation is an action of its own per object it moves. The
        // first stays bound; the rest are kept for the user to assign.
        let mut playing: HashMap<Handle, Option<ba_core::dom::BoundAction>> = HashMap::new();
        for motion in std::mem::take(&mut model.motions) {
            let object = match motion.target {
                Target::Mesh(index) => mesh_objects.get(index),
                Target::Camera(index) => camera_objects.get(index),
                Target::Light(index) => light_objects.get(index),
            };
            let Some(&object) = object else { continue };
            let name = name_of(engine, object)?;
            let mut channels = std::array::from_fn::<_, 3, _>(|_| Vec::with_capacity(motion.transforms.len()));
            let mut previous = None;
            let ready = motion.transforms.into_iter().enumerate().all(|(index, transform)| {
                let Some((location, mut rotation, scale)) = decompose(matrix(&transform)) else {
                    return false;
                };
                unroll_euler(&mut rotation, &mut previous);
                let frame = model.motion_frame(motion.animation, motion.first_frame, index);
                for (channel, value) in channels.iter_mut().zip([location, rotation, scale]) {
                    channel.push((frame, value));
                }
                true
            });
            if !ready {
                built.warnings.push(format!(
                    "'{name}': its animation shears and is not imported"
                ));
                continue;
            }
            let [locations, rotations, scales] = channels;
            let bound = engine.bound_action(object)?;
            playing.entry(object).or_insert(bound);
            if bound.is_some() {
                engine.bind_action(object, None)?;
            }
            #[cfg(feature = "script")]
            if crate::native_script_ops::budget_expired() {
                return Err(ShimError::invalid("import timed out (timeout_ms budget exceeded)"));
            }
            engine.keyframes_insert_batch(
                object,
                &[
                    ("location".to_owned(), locations),
                    ("rotation_euler".to_owned(), rotations),
                    ("scale".to_owned(), scales),
                ],
            )?;
            let Some((action, slot)) = engine.bound_action(object)? else {
                continue;
            };
            let label = model
                .animations
                .get(motion.animation)
                .map_or("Animation", String::as_str);
            let title = id_name(engine, &format!("{label}_{name}"), "Action");
            engine.set_json(action, "name", json!(title))?;
            if motion.animation == 0 {
                playing.insert(object, Some((action, slot)));
            } else {
                // Nothing plays it: it is kept through a save by its fake user.
                engine.set_json(action, "use_fake_user", json!(true))?;
            }
        }
        // One action per armature and take; object motion and pose channels share it.
        let mut skin_actions: BTreeMap<_, (Option<&super::model::ArmatureMotion>, Vec<_>)> =
            BTreeMap::new();
        for motion in &model.bone_motions {
            skin_actions.entry((motion.animation, motion.skin)).or_default().1.push(motion);
        }
        for (skin, source) in model.skins.iter().enumerate() {
            for motion in &source.motions {
                skin_actions.entry((motion.animation, skin)).or_default().0 = Some(motion);
            }
        }
        for (index, parent) in model.import_parents.iter().enumerate() {
            for motion in &parent.motions {
                skin_actions.entry((motion.animation, rigs.len() + index)).or_default().0 = Some(motion);
            }
        }
        for ((animation, owner), (armature_motion, joints)) in skin_actions {
            #[cfg(feature = "script")]
            if crate::native_script_ops::budget_expired() {
                return Err(ShimError::invalid("import timed out (timeout_ms budget exceeded)"));
            }
            let object = if owner < rigs.len() { rigs[owner].object } else { parent_objects[owner - rigs.len()] };
            let mut batch = Vec::with_capacity(3 + joints.len() * 3);
            let bound = engine.bound_action(object)?;
            playing.entry(object).or_insert(bound);
            if bound.is_some() {
                engine.bind_action(object, None)?;
            }
            if let Some(motion) = armature_motion {
                let mut channels = [Vec::new(), Vec::new(), Vec::new()];
                let mut previous = None;
                let name = name_of(engine, object)?;
                for (i, transform) in motion.transforms.iter().enumerate() {
                    let (location, mut rotation, scale) = decompose(matrix(transform)).ok_or_else(|| {
                        ShimError::value(format!("armature '{name}' has unrepresentable animated shear"))
                    })?;
                    unroll_euler(&mut rotation, &mut previous);
                    let frame = model.motion_frame(animation, motion.first_frame, i);
                    for (channel, value) in channels.iter_mut().zip([location, rotation, scale]) {
                        channel.push((frame, PoseKey::xyz(value)));
                    }
                }
                batch.extend(["location", "rotation_euler", "scale"].into_iter().zip(channels)
                    .map(|(path, keys)| (path.to_owned(), keys)));
            }
            let mut exact_curves = Vec::new();
            let exact_bag = if joints.iter().any(|motion| {
                model.gltf.bone_keys.contains_key(&(animation, owner, motion.joint))
            }) {
                let action = engine.create(Kind::Action, "Action")?;
                let layer = engine.action_layer_new(action, "layer0")?;
                let strip = engine.action_strip_new(layer, "KEYFRAME")?;
                let name = name_of(engine, object)?;
                let slot = engine.action_slot_new(action, "OBJECT", &name)?;
                let slot_index = engine.value(slot)?.int("handle") as i32;
                let bag = engine.action_channelbag(strip, slot, true)?
                    .ok_or_else(|| ShimError::missing("channelbag"))?;
                engine.animation_data_create(object)?;
                engine.bind_action(object, Some((action, slot_index)))?;
                Some(bag)
            } else {
                None
            };
            for motion in joints {
                #[cfg(feature = "script")]
                if crate::native_script_ops::budget_expired() {
                    return Err(ShimError::invalid("import timed out (timeout_ms budget exceeded)"));
                }
                let rig = &rigs[owner];
                let joint = motion.joint;
                let channel = rig.channels[joint];
                let mut locations = Vec::with_capacity(motion.transforms.len());
                let mut rotations = Vec::with_capacity(motion.transforms.len());
                let mut scales = Vec::with_capacity(motion.transforms.len());
                let mut previous = None;
                for (index, local) in motion.transforms.iter().enumerate() {
                    let basis = rig.inverse_rest_local[joint] * matrix(local);
                    let (location, mut rotation, scale) = pose_trs(basis, &rig.names[joint])?;
                    if previous.is_some_and(|q| rotation.dot(q) < 0.) {
                        rotation = -rotation;
                    }
                    previous = Some(rotation);
                    let frame = model.motion_frame(animation, motion.first_frame, index);
                    locations.push((frame, PoseKey::xyz(location.to_array())));
                    rotations.push((frame, PoseKey::quaternion(rotation)));
                    scales.push((frame, PoseKey::xyz(scale.to_array())));
                }
                let id = (animation, owner, joint);
                let [translate, rotate, scale] = model.gltf.bone_channels.get(&id).copied().unwrap_or([true; 3]);
                let nondefault = |keys: &[(f64, PoseKey)], default: &[f32]| {
                    keys.iter().any(|(_, values)| values.as_ref().iter().zip(default).any(|(a, b)| (a - b).abs() > 1e-5))
                };
                let name = rig.names[joint].replace('\\', r"\\").replace('"', r#"\""#);
                let path = |property| format!(r#"pose.bones["{name}"].{property}"#);
                let cubic_location = model.gltf.cubic_bone_locations.get(&id);
                if let Some(keys) = cubic_location {
                    let local = rig.inverse_rest_local[joint];
                    let keys: Vec<_> = keys.iter().map(|&(frame, [incoming, value, outgoing])| {
                        (frame, [
                            local.transform_vector3(incoming.into()).to_array(),
                            local.transform_point3(value.into()).to_array(),
                            local.transform_vector3(outgoing.into()).to_array(),
                        ])
                    }).collect();
                    engine.cubic_vector_keys(channel, "location", &keys)?;
                }
                if let Some(keys) = model.gltf.bone_keys.get(&id) {
                    for (i, (property, values, active)) in [
                        ("location", locations, translate && cubic_location.is_none()),
                        ("rotation_quaternion", rotations, rotate),
                        ("scale", scales, scale),
                    ].into_iter().enumerate() {
                        if let Some(keys) = &keys[i] {
                            let property = path(property);
                            for component in 0..values[0].1.as_ref().len() {
                                let points = keys.samples.iter().map(|&sample| {
                                    let (frame, value) = &values[sample];
                                    [*frame as f32, value.as_ref()[component]]
                                }).collect();
                                exact_curves.push((property.clone(), component as i32,
                                    rig.names[joint].clone(), u8::from(!keys.step), points));
                            }
                        } else if active {
                            batch.push((path(property), values));
                        }
                    }
                } else {
                    if cubic_location.is_none() && (translate || nondefault(&locations, &[0., 0., 0.])) {
                        batch.push((path("location"), locations));
                    }
                    if rotate || nondefault(&rotations, &[1., 0., 0., 0.]) {
                        batch.push((path("rotation_quaternion"), rotations));
                    }
                    if scale || nondefault(&scales, &[1., 1., 1.]) {
                        batch.push((path("scale"), scales));
                    }
                }
            }
            engine.keyframes_insert_batch(object, &batch)?;
            if let Some(bag) = exact_bag {
                engine.action_channelbag_fcurves_bake(bag, &exact_curves)?;
            }
            if let Some((action, slot)) = engine.bound_action(object)? {
                let label = model.animations.get(animation).map_or("Animation", String::as_str);
                let name = name_of(engine, object)?;
                let title = id_name(engine, &format!("{label}_{name}"), "Action");
                engine.set_json(action, "name", json!(title))?;
                if animation == 0 {
                    playing.insert(object, Some((action, slot)));
                } else {
                    engine.set_json(action, "use_fake_user", json!(true))?;
                }
            }
        }

        // Morph weight animations belong to the mesh's Key ID, not the object.
        if !model.morph_motions.is_empty() {
            let mut by_anim_mesh: BTreeMap<(usize, usize), Vec<&super::model::MorphMotion>> =
                BTreeMap::new();
            for mm in &model.morph_motions {
                by_anim_mesh
                    .entry((mm.animation, mm.mesh))
                    .or_default()
                    .push(mm);
            }
            for ((anim_idx, mesh_idx), motions) in by_anim_mesh {
                let Some(&mesh_obj) = mesh_objects.get(mesh_idx) else {
                    continue;
                };
                let Some(mesh_data) = engine.ptr(mesh_obj, "data")? else {
                    continue;
                };
                let Some(key_handle) = engine.ptr(mesh_data, "key")? else {
                    continue;
                };
                let bound = engine.bound_action(key_handle)?;
                playing.entry(key_handle).or_insert(bound);
                if bound.is_some() {
                    engine.bind_action(key_handle, None)?;
                }
                #[cfg(feature = "script")]
                if crate::native_script_ops::budget_expired() {
                    return Err(ShimError::invalid("import timed out (timeout_ms budget exceeded)"));
                }
                let mut morph_channels = Vec::with_capacity(motions.len());
                for mm in &motions {
                    let target = mesh_keys[mesh_idx][mm.target];
                    let keys: Vec<_> = mm
                        .weights
                        .iter()
                        .enumerate()
                        .map(|(fi, &w)| (model.motion_frame(anim_idx, mm.first_frame, fi), [w]))
                        .collect();
                    let escaped = engine.value(target)?.string("name").replace('\\', r"\\").replace('"', r#"\""#);
                    morph_channels.push((format!(r#"key_blocks["{escaped}"].value"#), keys));
                }
                if !morph_channels.is_empty() {
                    engine.keyframes_insert_batch(key_handle, &morph_channels)?;
                }
                if let Some((action, slot)) = engine.bound_action(key_handle)? {
                    let label = model
                        .animations
                        .get(anim_idx)
                        .map_or("Animation", String::as_str);
                    let mname = name_of(engine, mesh_obj)?;
                    let title = id_name(engine, &format!("{label}_{mname}_Key"), "Action");
                    engine.set_json(action, "name", json!(title))?;
                    if anim_idx == 0 {
                        playing.insert(key_handle, Some((action, slot)));
                    } else {
                        engine.set_json(action, "use_fake_user", json!(true))?;
                    }
                }
            }
        }

        for (object, action) in playing {
            if engine.bound_action(object)? != action {
                engine.bind_action(object, action)?;
            }
        }
        // Pack texture bytes at the very end so earlier armature/mesh/weight/animation
        // edits never copy/re-serialize megabytes of image payloads.
        for (handle, tex_idx) in pending_image_bytes {
            #[cfg(feature = "script")]
            if crate::native_script_ops::budget_expired() {
                return Err(ShimError::invalid("import timed out (timeout_ms budget exceeded)"));
            }
            if let Some(tex) = model.textures.get_mut(tex_idx) {
                engine.set_image_packed_bytes_owned(handle, std::mem::take(&mut tex.bytes))?;
            }
        }
        built.bones = rigs.into_iter().map(|rig| rig.names).collect();
        let mut actions = Vec::new();
        for action in engine.items(Kind::Action) {
            if !before.contains(&action) {
                actions.push(name_of(engine, action)?);
            }
        }
        if !objects.is_empty() {
            engine.select(&objects, objects.first().copied())?;
        }
        for object in &objects {
            built.objects.push(name_of(engine, *object)?);
        }
        let mut material_names = Vec::new();
        for material in &materials {
            material_names.push(name_of(engine, *material)?);
        }
        for (plural, names) in [
            ("objects", built.objects.clone()),
            ("meshes", meshes),
            ("curves", curves),
            ("materials", material_names),
            ("images", images),
            ("cameras", cameras),
            ("lights", lights),
            ("armatures", armatures),
            ("actions", actions),
        ] {
            if !names.is_empty() {
                built.datablocks.insert(plural.to_owned(), names);
            }
        }
        Ok(MeshPublish { value: built, meshes: written, objects })
    });
    // Retain the writer's column proof across placement and selection so the
    // command boundary doesn't tessellate these static meshes again.
    engine.transaction(|engine| {
        if plain {
            engine.publish_meshes(write)
        } else {
            let published = write(engine)?;
            engine.record_imported_meshes(published.meshes);
            Ok(published.value)
        }
    }).map_err(Into::into)
}
