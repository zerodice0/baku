//! Blender's USD mesh writer: points, faces, creases, normals, primvars and
//! material bindings of the evaluated mesh, or of the rest mesh when skinned.
use super::layer::Value;
use super::{Out, State, names, skel};
use crate::native_assets_ops::mesh_export::{FaceMap, triangulated, triangulated_faces};
use ba_blend::mesh::{AttributeValues, CustomNormals, GenericAttribute, Mesh, MeshDomain};
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError};
use serde_json::Value as Json;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

/// The subdivision scheme of a control mesh.
#[derive(Clone, Copy, Debug)]
pub(super) struct Subdivision {
    face_varying: &'static str,
    boundary: &'static str,
}

impl Subdivision {
    pub fn read(engine: &NativeEngine, modifier: Handle) -> DomResult<Self> {
        let value = engine.value(modifier)?;
        Ok(Self {
            face_varying: match value.int("uv_smooth") {
                0 => "all",
                1 => "cornersOnly",
                2 => "cornersPlus1",
                3 => "cornersPlus2",
                4 => "boundaries",
                _ => "none",
            },
            boundary: if value.int("boundary_smooth") == 1 { "edgeAndCorner" } else { "edgeOnly" },
        })
    }
}

/// Shape keys written as blend shapes and their weights per sample.
pub(super) struct Shapes {
    pub names: Vec<String>,
    pub samples: Vec<(Option<f64>, Vec<f32>)>,
}

pub(super) struct MeshState {
    scheme: Option<Subdivision>,
    /// The armature object a skinned mesh follows.
    pub skin: Option<Handle>,
    pub skin_bind: Option<glam::DMat4>,
    pub shapes: Option<Shapes>,
    written: bool,
}

impl MeshState {
    pub fn new(scheme: Option<Subdivision>) -> Self {
        Self { scheme, skin: None, skin_bind: None, shapes: None, written: false }
    }
}

fn invalid(error: ba_blend::Error) -> ShimError {
    ShimError::invalid(error.to_string())
}

/// The armature object of the first enabled Armature modifier.
fn armature_of(engine: &NativeEngine, object: Handle) -> DomResult<Option<Handle>> {
    for modifier in engine.modifiers(object)? {
        if engine.modifier_kind(modifier)? == "ARMATURE" && engine.get_json(modifier, "show_viewport")?.as_bool() == Some(true) {
            return Ok(engine.ptr(modifier, "object")?.filter(|&a| {
                engine.value(a).is_ok_and(|v| v.follow("data").is_some_and(|d| d.ty() == "bArmature"))
            }));
        }
    }
    Ok(None)
}

/// `path` is the mesh prim's own path.
pub(super) fn write(
    engine: &NativeEngine,
    state: &mut State,
    object: Handle,
    path: &str,
    out: &mut Out,
    mesh_state: &mut MeshState,
    time: Option<f64>,
    frame: Option<i64>,
    world: glam::DMat4,
) -> DomResult<()> {
    // A skinned or blend-shape mesh is written once, in its rest shape.
    if mesh_state.written && (mesh_state.skin.is_some() || mesh_state.shapes.is_some()) {
        if frame == Some(1)
            && let Some(armature) = mesh_state.skin
        {
            mesh_state.skin_bind = Some(super::matrix_world(engine, armature)?.inverse() * world);
        }
        if let Some(shapes) = &mut mesh_state.shapes {
            shapes.samples.push((time, shape_values(engine, state, object)?));
        }
        return Ok(());
    }
    let value = engine.value(object)?;
    let name = value.id_name();
    let is_mesh = value.int("type") == 1;
    let keys = match (is_mesh && state.options.shapekeys, engine.ptr(object, "data")?) {
        (true, Some(data)) => ba_blend::shape::shape_keys(engine.value(data)?)
            .map_err(invalid)?
            .filter(|keys| keys.relative && !keys.blocks.is_empty()),
        _ => None,
    };
    if !mesh_state.written && state.options.armatures && is_mesh {
        mesh_state.skin = armature_of(engine, object)?;
        if let Some(armature) = mesh_state.skin {
            mesh_state.skin_bind = Some(super::matrix_world(engine, armature)?.inverse() * world);
        }
    }
    mesh_state.written = true;
    let mesh_time = if mesh_state.skin.is_some() || keys.is_some() { None } else { time };

    let mut warnings = Vec::new();
    let read = if let Some(keys) = &keys {
        let mut mesh = engine.mesh_read(object)?;
        match keys.blocks.get(keys.basis) {
            Some(basis) if basis.positions.len() == mesh.positions.len() => {
                mesh.positions = basis.positions.clone().into();
            }
            _ => state.warn(format!("'{name}': its basis shape key does not match the mesh")),
        }
        Some((std::sync::Arc::new(mesh), true))
    } else if mesh_state.skin.is_some() {
        Some((std::sync::Arc::new(engine.mesh_read(object)?), true))
    } else {
        engine.object_polygon_mesh_in(object, true, &mut warnings, None)?
            .map(|read| (read.mesh, read.authored))
    };
    for warning in warnings {
        state.warn(warning);
    }
    let Some((mesh, authored_topology)) = read else {
        state.warn(format!("'{name}': no evaluated mesh to export"));
        return Ok(());
    };

    out.prim.active = Some(
        value.field("duplicator_visibility_flag").is_none() || value.int("duplicator_visibility_flag") & 2 != 0,
    );
    let original = (is_mesh && !authored_topology).then(|| engine.mesh_read(object).ok()).flatten();
    let split = state.options.triangulate.then(|| {
        triangulated_faces(&mesh, 4, &state.options.quad_method, state.options.ngon_method == "BEAUTY")
    }).flatten();
    let primitive = if let Some(map) = &split {
        let packed = super::super::super::mesh_export::source_corner_normal_pairs(engine.document(), &mesh)?;
        std::sync::Arc::new(triangulated(&mesh, map, packed.as_deref()))
    } else {
        mesh.clone()
    };
    let authored = if authored_topology { Some(mesh.as_ref()) } else { original.as_ref() };
    let mut skip = HashSet::new();
    if state.options.armatures
        && let Some(armature) = armature_of(engine, object)?
    {
        skip.extend(skel::bone_names(engine, armature, false)?);
    }
    let mut attributes = match authored {
        Some(mesh) => engine.document().generic_attributes(mesh).map_err(invalid)?.0,
        None => Vec::new(),
    };
    let mut velocities = Vec::new();
    if authored.is_some_and(|mesh| mesh.positions.len() == primitive.positions.len()) {
        attributes.retain_mut(|attribute| {
            if attribute.name == "velocity"
                && attribute.domain == MeshDomain::Point
                && let AttributeValues::Vector(values) = &mut attribute.values
            {
                velocities.push(expand(std::mem::take(values), attribute.single, primitive.positions.len()));
                false
            } else {
                true
            }
        });
    }
    primvars(engine, state, &primitive, authored.map(|mesh| (mesh, attributes)), authored_topology.then_some(split.as_ref()).flatten(), &skip, out, mesh_time, time)?;
    materials(engine, state, object, &primitive, out, mesh_time)?;
    if let Some(armature) = mesh_state.skin {
        skel::influences(engine, state, object, armature, &mesh, out, None)?;
    }
    if let Some(keys) = keys {
        let names = blend_shapes(state, &keys, path, mesh.positions.len(), out);
        if mesh_state.skin.is_none() {
            // Some applications only deform bound meshes.
            let count = mesh.positions.len();
            let attribute = out.attr(None, "primvars:skel:jointIndices", "int[]", Value::Ints(Cow::Owned(vec![0; count])), None);
            attribute.interpolation = Some("vertex");
            attribute.element_size = Some(1);
            let attribute = out.attr(None, "primvars:skel:jointWeights", "float[]", Value::Floats(Cow::Owned(vec![1.; count])), None);
            attribute.interpolation = Some("vertex");
            attribute.element_size = Some(1);
        }
        let mut shapes = Shapes { names, samples: Vec::new() };
        shapes.samples.push((time, shape_values(engine, state, object)?));
        mesh_state.shapes = Some(shapes);
    }
    geometry(state, &primitive, mesh_state.scheme, velocities, out, mesh_time)?;
    drop(mesh);
    let (indices, points) = std::sync::Arc::try_unwrap(primitive).map_or_else(
        |mesh| (mesh.corner_verts.to_vec(), mesh.positions.to_vec()),
        |mesh| (mesh.corner_verts.into_vec(), mesh.positions.into_vec()),
    );
    out.attr(None, "faceVertexIndices", "int[]", Value::Ints(Cow::Owned(indices)), mesh_time);
    out.attr(None, "points", "point3f[]", Value::Float3s(Cow::Owned(points)), mesh_time);
    Ok(())
}

/// The current influences of every key but the basis.
fn shape_values(engine: &NativeEngine, state: &mut State, object: Handle) -> DomResult<Vec<f32>> {
    let Some(data) = engine.ptr(object, "data")? else {
        return Ok(Vec::new());
    };
    let Some(keys) = ba_blend::shape::shape_key_metadata(engine.value(data)?).map_err(invalid)? else {
        return Ok(Vec::new());
    };
    let mut warnings = Vec::new();
    let mut values = engine.evaluated_shape_key_values(&keys, &mut warnings)?;
    for warning in warnings {
        state.warn(warning);
    }
    if keys.basis < values.len() {
        values.remove(keys.basis);
    }
    Ok(values)
}

/// `BlendShape` children holding each key's offsets from the basis.
fn blend_shapes(
    state: &mut State,
    keys: &ba_blend::shape::ShapeKeys,
    path: &str,
    count: usize,
    out: &mut Out,
) -> Vec<String> {
    let mut used = HashSet::new();
    let mut names = Vec::new();
    let mut paths = Vec::new();
    let Some(basis) = keys.blocks.get(keys.basis) else {
        return names;
    };
    for (index, block) in keys.blocks.iter().enumerate() {
        if index == keys.basis {
            continue;
        }
        let name = names::unique(state.safe(&block.name), &mut used);
        let offsets: Vec<[f32; 3]> = block
            .positions
            .iter()
            .zip(&basis.positions)
            .take(count)
            .map(|(a, b)| [a[0] - b[0], a[1] - b[1], a[2] - b[2]])
            .collect();
        let indices: Vec<i32> = (0..offsets.len() as i32).collect();
        out.child(&name, "BlendShape");
        out.attr(Some(&name), "offsets", "vector3f[]", Value::Float3s(Cow::Owned(offsets)), None).uniform = true;
        out.attr(Some(&name), "pointIndices", "int[]", Value::Ints(Cow::Owned(indices)), None).uniform = true;
        paths.push(format!("{path}/{name}"));
        names.push(name);
    }
    out.prim.api("SkelBindingAPI");
    out.attr(None, "skel:blendShapes", "token[]", Value::Tokens(names.clone()), None).uniform = true;
    out.prim.relate("skel:blendShapeTargets", paths);
    names
}

/// Face normals by Newell's method.
fn face_normals(mesh: &Mesh) -> Vec<[f32; 3]> {
    mesh.face_offsets
        .windows(2)
        .map(|w| {
            let corners = &mesh.corner_verts[w[0] as usize..w[1] as usize];
            let mut n = glam::Vec3::ZERO;
            for (i, &v) in corners.iter().enumerate() {
                let a = glam::Vec3::from_array(mesh.positions[v as usize]);
                let b = glam::Vec3::from_array(mesh.positions[corners[(i + 1) % corners.len()] as usize]);
                n += glam::vec3((a.y - b.y) * (a.z + b.z), (a.z - b.z) * (a.x + b.x), (a.x - b.x) * (a.y + b.y));
            }
            n.normalize_or(glam::Vec3::Z).to_array()
        })
        .collect()
}

/// Blender's `Mesh::normals_domain` and the normals stored at it.
fn normals(mesh: &Mesh) -> DomResult<(&'static str, Vec<[f32; 3]>)> {
    if mesh.custom_normals.is_some() {
        return Ok(match &mesh.custom_normals {
            Some(CustomNormals::Float(MeshDomain::Corner, values)) => ("faceVarying", values.clone()),
            Some(CustomNormals::Float(MeshDomain::Face, values)) => ("uniform", values.clone()),
            Some(CustomNormals::Float(MeshDomain::Point, values)) => ("vertex", values.clone()),
            Some(CustomNormals::Encoded(MeshDomain::Corner, pairs)) => (
                "faceVarying",
                match mesh.decode_corner_normal_pairs(pairs).map_err(invalid)? {
                    Some(values) => values,
                    None => mesh.auto_corner_normals().map_err(invalid)?,
                },
            ),
            _ => ("faceVarying", mesh.auto_corner_normals().map_err(invalid)?),
        });
    }
    let all = |flags: &[bool]| !flags.is_empty() && flags.iter().all(|&s| s);
    if all(&mesh.sharp_face) || all(&mesh.sharp_edge) {
        return Ok(("uniform", face_normals(mesh)));
    }
    if mesh.sharp_face.contains(&true) || mesh.sharp_edge.contains(&true) {
        return Ok(("faceVarying", mesh.auto_corner_normals().map_err(invalid)?));
    }
    let values = if mesh.normals.len() == mesh.positions.len() {
        mesh.normals.to_vec()
    } else {
        ba_blend::mesh::vertex_normals(&mesh.positions, &mesh.corner_verts, &mesh.face_offsets, None)
            .map_err(invalid)?
    };
    Ok(("vertex", values))
}

fn geometry(
    state: &mut State,
    mesh: &Mesh,
    scheme: Option<Subdivision>,
    velocities: Vec<Vec<[f32; 3]>>,
    out: &mut Out,
    time: Option<f64>,
) -> DomResult<()> {
    if !mesh.positions.is_empty() {
        let (mut min, mut max) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        for p in &mesh.positions {
            for k in 0..3 {
                min[k] = min[k].min(p[k]);
                max[k] = max[k].max(p[k]);
            }
        }
        out.attr(None, "extent", "float3[]", Value::Float3s(Cow::Owned(vec![min, max])), time);
    }
    let (mut edges, mut lengths, mut sharpness) = (Vec::new(), Vec::new(), Vec::new());
    for (edge, &crease) in mesh.edges.iter().zip(&mesh.crease_edges) {
        if crease > 0. {
            edges.extend_from_slice(edge);
            lengths.push(2);
            let c = crease.clamp(0., 1.);
            sharpness.push(c * c * 10.);
        }
    }
    if !lengths.is_empty() {
        out.attr(None, "creaseIndices", "int[]", Value::Ints(Cow::Owned(edges)), time);
        out.attr(None, "creaseLengths", "int[]", Value::Ints(Cow::Owned(lengths)), time);
        out.attr(None, "creaseSharpnesses", "float[]", Value::Floats(Cow::Owned(sharpness)), time);
    }
    let (corners, sharp): (Vec<i32>, Vec<f32>) = mesh
        .crease_vertices
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c > 0.)
        .map(|(i, &c)| (i as i32, c.clamp(0., 1.).powi(2) * 10.))
        .unzip();
    if !corners.is_empty() {
        out.attr(None, "cornerIndices", "int[]", Value::Ints(Cow::Owned(corners)), time);
        out.attr(None, "cornerSharpnesses", "float[]", Value::Floats(Cow::Owned(sharp)), time);
    }
    for velocity in velocities {
        out.attr(None, "velocities", "vector3f[]", Value::Float3s(Cow::Owned(velocity)), time);
    }
    match scheme {
        None => {
            if state.options.normals && mesh.face_count() != 0 {
                let (interpolation, values) = normals(mesh)?;
                out.attr(None, "normals", "normal3f[]", Value::Float3s(Cow::Owned(values)), time)
                    .interpolation = Some(interpolation);
            }
            let attribute = out.attr(None, "subdivisionScheme", "token", Value::Token("none".into()), None);
            attribute.uniform = true;
        }
        Some(scheme) => {
            out.attr(None, "subdivisionScheme", "token", Value::Token("catmullClark".into()), None).uniform = true;
            out.attr(None, "faceVaryingLinearInterpolation", "token", Value::Token(scheme.face_varying.into()), None);
            out.attr(None, "interpolateBoundary", "token", Value::Token(scheme.boundary.into()), None);
        }
    }
    let counts: Vec<i32> = mesh.face_offsets.windows(2).map(|w| w[1] - w[0]).collect();
    out.attr(None, "faceVertexCounts", "int[]", Value::Ints(Cow::Owned(counts)), time);
    Ok(())
}

fn interpolation(domain: MeshDomain) -> Option<&'static str> {
    match domain {
        MeshDomain::Point => Some("vertex"),
        MeshDomain::Face => Some("uniform"),
        MeshDomain::Corner => Some("faceVarying"),
        _ => None,
    }
}

fn expand<T: Copy + Default>(values: Vec<T>, single: bool, count: usize) -> Vec<T> {
    if single {
        vec![values.first().copied().unwrap_or_default(); count]
    } else {
        values
    }
}

/// Unique values per vertex and the corner indices into them, as Blender's
/// `BKE_mesh_uv_vert_map_create` groups them.
fn index_uvs(mesh: &Mesh, uv: &[[f32; 2]]) -> (Vec<[f32; 2]>, Vec<i32>) {
    const LIMIT: f32 = 0.0001;
    let vertices = mesh.positions.len();
    let mut offsets = vec![0u32; vertices + 1];
    for &v in &mesh.corner_verts {
        offsets[v as usize + 1] += 1;
    }
    for i in 0..vertices {
        offsets[i + 1] += offsets[i];
    }
    let mut corners = vec![0u32; mesh.corner_verts.len()];
    let mut next = offsets.clone();
    for (corner, &v) in mesh.corner_verts.iter().enumerate() {
        corners[next[v as usize] as usize] = corner as u32;
        next[v as usize] += 1;
    }
    let mut unique = Vec::with_capacity(vertices);
    let mut indices = vec![-1i32; mesh.corner_verts.len()];
    let mut heads = Vec::new();
    for v in 0..vertices {
        let ring = &corners[offsets[v] as usize..offsets[v + 1] as usize];
        heads.clear();
        for i in (0..ring.len()).rev() {
            let first = ring[i] as usize;
            if indices[first] >= 0 {
                continue;
            }
            let cluster = heads.len() as i32;
            indices[first] = cluster;
            let mut head = first;
            for &other in ring[..i].iter().rev() {
                let other = other as usize;
                if indices[other] < 0
                    && (uv[other][0] - uv[first][0]).abs() < LIMIT
                    && (uv[other][1] - uv[first][1]).abs() < LIMIT
                {
                    indices[other] = cluster;
                    head = other;
                }
            }
            heads.push(head);
        }
        // Blender lists the clusters of a vertex last found first.
        let base = unique.len() as i32;
        let count = heads.len() as i32;
        unique.extend(heads.iter().rev().map(|&c| uv[c]));
        for &c in ring {
            indices[c as usize] = base + count - 1 - indices[c as usize];
        }
    }
    (unique, indices)
}

fn primvars(
    engine: &NativeEngine,
    state: &mut State,
    mesh: &Mesh,
    authored: Option<(&Mesh, Vec<GenericAttribute>)>,
    split: Option<&FaceMap>,
    bones: &HashSet<String>,
    out: &mut Out,
    time: Option<f64>,
    indices_time: Option<f64>,
) -> DomResult<()> {
    let unicode = state.options.unicode;
    let skels = state.options.armatures || state.options.shapekeys;
    let skipped = |name: &str| name.starts_with('.') || skels && name.starts_with("skel:") || bones.contains(name);
    let put = |out: &mut Out, name: &str, type_name: &'static str, value: Value<'static>, mode: &'static str| {
        out.attr(None, &format!("primvars:{}", names::primvar(name, unicode)), type_name, value, time)
            .interpolation = Some(mode);
    };
    // The default UV map is renamed to `st`.
    let default_uv = uv_name(engine, mesh, "default_uv_map_attribute");
    let corners = mesh.corner_verts.len();
    if state.options.uvmaps {
        for uv in &mesh.uv_maps {
            if skipped(&uv.name) || uv.values.len() != corners || corners == 0 {
                continue;
            }
            let renamed = state.options.rename_uvmaps && default_uv == uv.name;
            let name = if renamed { "st" } else { uv.name.as_str() };
            let (values, indices) = index_uvs(mesh, &uv.values);
            put(out, name, "texCoord2f[]", Value::Float2s(Cow::Owned(values)), "faceVarying");
            let key = format!("primvars:{}:indices", names::primvar(name, unicode));
            out.attr(None, &key, "int[]", Value::Ints(Cow::Owned(indices)), indices_time);
        }
    }
    for attribute in &mesh.float2_attributes {
        if attribute.domain == MeshDomain::Corner || skipped(&attribute.name) {
            continue;
        }
        if let Some(mode) = interpolation(attribute.domain) {
            put(out, &attribute.name, "float2[]", Value::Float2s(Cow::Owned(attribute.values.to_vec())), mode);
        }
    }
    // Color layers are generic primvars, independent of material display-color export.
    for color in &mesh.colors {
        if skipped(&color.name) || color.values.is_empty() {
            continue;
        }
        let Some(mode) = interpolation(color.domain) else {
            continue;
        };
        if color.name == "displayColor" {
            let values = color.values.iter().map(|c| [c[0], c[1], c[2]]).collect();
            put(out, &color.name, "color3f[]", Value::Float3s(Cow::Owned(values)), mode);
        } else {
            put(out, &color.name, "color4f[]", Value::Float4s(Cow::Owned(color.values.clone())), mode);
        }
    }
    // Vertex groups are float attributes of the points.
    let mut columns: Vec<Option<Vec<f32>>> = mesh
        .vertex_groups
        .iter()
        .map(|name| (!skipped(name)).then(|| vec![0.; mesh.positions.len()]))
        .collect();
    for (vertex, row) in mesh.weights.iter().enumerate() {
        for &(group, weight) in row {
            if let Some(Some(column)) = columns.get_mut(group as usize)
                && let Some(slot) = column.get_mut(vertex)
            {
                *slot = weight;
            }
        }
    }
    let mut written: HashSet<&str> = HashSet::new();
    for (name, column) in mesh.vertex_groups.iter().zip(columns) {
        if let Some(column) = column {
            written.insert(name);
            put(out, name, "float[]", Value::Floats(Cow::Owned(column)), "vertex");
        }
    }
    let Some((authored, attributes)) = authored else {
        return Ok(());
    };
    let same = split.is_some() || std::ptr::eq(authored, mesh) || (authored.positions.len() == mesh.positions.len()
        && authored.corner_verts == mesh.corner_verts
        && authored.face_offsets == mesh.face_offsets);
    for attribute in attributes {
        let name = attribute.name.as_str();
        if skipped(name)
            || written.contains(name)
            || matches!(name, "position" | "material_index" | "velocity" | "crease_vert" | "custom_normal" | "sharp_face")
        {
            continue;
        }
        let Some(mode) = interpolation(attribute.domain) else {
            continue;
        };
        if !same {
            state.warn(format!(
                "'{}': attribute '{name}' is not carried through its modifiers and is not exported",
                mesh.name
            ));
            continue;
        }
        let count = match attribute.domain {
            MeshDomain::Face => mesh.face_count(),
            MeshDomain::Corner => corners,
            _ => mesh.positions.len(),
        };
        let single = attribute.single;
        let indices = split.and_then(|map| match attribute.domain {
            MeshDomain::Face => Some(map.faces.as_slice()),
            MeshDomain::Corner => Some(map.corners.as_slice()),
            _ => None,
        });
        fn remap<T: Copy + Default>(values: Vec<T>, single: bool, count: usize, indices: Option<&[usize]>) -> Vec<T> {
            if let Some(indices) = indices.filter(|_| !single) {
                indices.iter().map(|&i| values.get(i).copied().unwrap_or_default()).collect()
            } else {
                expand(values, single, count)
            }
        }
        let (type_name, value) = match attribute.values {
            AttributeValues::Bool(v) => ("bool[]", Value::Bools(Cow::Owned(remap(v, single, count, indices)))),
            AttributeValues::Int(v) => ("int[]", Value::Ints(Cow::Owned(remap(v, single, count, indices)))),
            AttributeValues::Float(v) => ("float[]", Value::Floats(Cow::Owned(remap(v, single, count, indices)))),
            AttributeValues::Vector(v) => ("float3[]", Value::Float3s(Cow::Owned(remap(v, single, count, indices)))),
        };
        put(out, name, type_name, value, mode);
    }
    Ok(())
}

/// The mesh data's UV map named by `key`, else its first one.
fn uv_name(engine: &NativeEngine, mesh: &Mesh, key: &str) -> String {
    engine
        .document()
        .get(mesh.old)
        .map(|data| data.string(key).to_owned())
        .filter(|name| !name.is_empty())
        .or_else(|| mesh.uv_maps.first().map(|uv| uv.name.clone()))
        .unwrap_or_default()
}

/// The evaluated material of every slot.
pub(super) fn slots(engine: &NativeEngine, object: Handle, mesh: Option<&Mesh>) -> DomResult<Vec<Option<Handle>>> {
    match mesh.and_then(|m| m.evaluated_material_slots.as_deref()) {
        Some(ids) => {
            let materials = engine.items(Kind::Material);
            Ok(ids.iter().map(|&id| materials.iter().copied().find(|m| m.old() == id)).collect())
        }
        None => engine.material_slots(object),
    }
}

fn materials(
    engine: &NativeEngine,
    state: &mut State,
    object: Handle,
    mesh: &Mesh,
    out: &mut Out,
    time: Option<f64>,
) -> DomResult<()> {
    if !state.options.materials {
        return Ok(());
    }
    let slots = slots(engine, object, Some(mesh))?;
    if slots.is_empty() {
        return Ok(());
    }
    let Some(first) = slots.iter().flatten().next().copied() else {
        out.attr(None, "doubleSided", "bool", Value::Bool(true), None).uniform = true;
        return Ok(());
    };
    let uv = uv_name(engine, mesh, "active_uv_map_attribute");
    let path = state.materials.add(engine, first, &uv, &state.options)?;
    out.prim.api("ColorSpaceAPI");
    out.prim.api("MaterialBindingAPI");
    out.attr(None, "colorSpace:name", "token", Value::Token("lin_rec709_scene".into()), None).uniform = true;
    out.prim.relate("material:binding", vec![path]);
    let culling = engine.get_json(first, "use_backface_culling").ok().as_ref().and_then(Json::as_bool) == Some(true);
    out.attr(None, "doubleSided", "bool", Value::Bool(!culling), None).uniform = true;
    if slots.len() < 2 || mesh.material_indices.is_empty() {
        return Ok(());
    }
    let mut groups = BTreeMap::<i32, Vec<i32>>::new();
    for (face, &slot) in mesh.material_indices.iter().enumerate().take(mesh.face_count()) {
        groups.entry(slot).or_default().push(face as i32);
    }
    if groups.len() < 2 {
        return Ok(());
    }
    for (slot, faces) in groups {
        let Some(Some(material)) = usize::try_from(slot).ok().and_then(|s| slots.get(s)).copied() else {
            continue;
        };
        let path = state.materials.add(engine, material, &uv, &state.options)?;
        let name = state.safe(engine.value(material)?.id_name());
        let subset = out.child(&name, "GeomSubset");
        subset.api("MaterialBindingAPI");
        subset.relate("material:binding", vec![path]);
        out.attr(Some(&name), "elementType", "token", Value::Token("face".into()), None).uniform = true;
        out.attr(Some(&name), "familyName", "token", Value::Token("materialBind".into()), None).uniform = true;
        out.attr(Some(&name), "indices", "int[]", Value::Ints(Cow::Owned(faces)), time);
    }
    out.attr(None, "subsetFamily:materialBind:familyType", "token", Value::Token("nonOverlapping".into()), None)
        .uniform = true;
    Ok(())
}
