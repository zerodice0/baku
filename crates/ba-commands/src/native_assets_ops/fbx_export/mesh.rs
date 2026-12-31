//! The meshes the exporter writes: which data each object gets
//! (`fbx_data_from_scene`) and the `Geometry` records (`fbx_data_mesh_elements`).

use super::math::transform_point;
use super::props::{self, P, V};
use super::scene::{MESH, Obj};
use super::{Settings, Smoothing, ColorsType};
use ba_blend::mesh::{AttributeLayer, ColorAttribute, CustomNormals, Float2Attribute, Mesh, MeshColumn, MeshDomain};
use ba_core::dom::apimesh::api_face_triangles;
use ba_core::dom::{
    Handle, MeshAttributeColumn, NativeEngine, Result, ShimError, api_mesh_normals,
    api_mesh_normals_domain, api_mesh_smooth_groups, api_mesh_tangents,
};
use glam::{Mat3, Mat4, Vec3};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use ufbx_write::tree::Elem;

pub(super) struct KeyBlock {
    pub name: String,
    pub relative: usize,
    pub vgroup: String,
    pub value: f32,
    pub positions: Vec<[f32; 3]>,
}

pub(super) struct Keys {
    /// The key as the evaluator reads it.
    pub source: ba_blend::shape::ShapeKeys,
    /// A temporary mesh is outside the evaluated scene. Its copied key values
    /// remain at the scene's frame when the export collects the geometry.
    pub copied: bool,
    pub relative: bool,
    pub blocks: Vec<KeyBlock>,
}

pub(super) struct MeshData {
    pub name: String,
    /// The mesh data-block whose custom properties the export keeps.
    pub props: Option<Handle>,
    pub mesh: Arc<Mesh>,
    pub material_index: Option<MeshColumn<i32>>,
    /// Which color layers are byte colors.
    pub byte_colors: Vec<bool>,
    pub active_color: String,
    pub keys: Option<Keys>,
}

impl MeshData {
    pub fn key(&self) -> String {
        format!("Mesh#{}", self.name)
    }
}

/// Meshes by their key, and the names taken in `bpy.data.meshes`.
pub(super) struct MeshStore {
    pub meshes: Vec<MeshData>,
    by_name: HashMap<String, usize>,
    names: HashSet<String>,
}

impl MeshStore {
    pub fn new(engine: &NativeEngine) -> Result<Self> {
        let mut names = HashSet::new();
        for handle in engine.items(ba_core::dom::Kind::Mesh) {
            names.insert(engine.value(handle)?.id_name().to_owned());
        }
        Ok(Self { meshes: Vec::new(), by_name: HashMap::new(), names })
    }

    /// The name a new data-block gets (`BKE_id_new`).
    fn unique(&mut self, base: &str) -> String {
        if self.names.insert(base.to_owned()) {
            return base.to_owned();
        }
        let stem = match base.rsplit_once('.') {
            Some((stem, digits)) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => stem,
            _ => base,
        };
        let mut number = 1;
        loop {
            let name = format!("{stem}.{number:03}");
            if self.names.insert(name.clone()) {
                return name;
            }
            number += 1;
        }
    }

    fn push(&mut self, data: MeshData) -> usize {
        let index = self.meshes.len();
        self.by_name.insert(data.name.clone(), index);
        self.meshes.push(data);
        index
    }

    /// The mesh the file gets for one mesh-like object, and the materials that
    /// replace the object's slots when modifiers changed them.
    pub fn acquire(
        &mut self,
        engine: &mut NativeEngine,
        settings: &Settings,
        object: &Obj,
        enabled: bool,
        warnings: &mut Vec<String>,
    ) -> Result<(usize, Option<Vec<Option<Handle>>>)> {
        let value = engine.value(object.handle)?;
        let slot_count = value.int("totcol").max(0) as usize;
        let object_links: Vec<bool> = value
            .data("matbits")
            .map(|bits| bits.iter().take(slot_count).map(|&b| b != 0).collect())
            .unwrap_or_default();
        let do_copy = object_links.iter().any(|&linked| linked) || settings.use_triangles;
        let do_convert = object.ty != MESH;
        let mut do_evaluate = do_convert && settings.use_mesh_modifiers;
        let mut disabled = Vec::new();
        if object.ty == MESH && settings.use_mesh_modifiers {
            let mut last_subsurf = None;
            for modifier in engine.modifiers(object.handle)? {
                let value = engine.value(modifier)?;
                if value.ty() == "ArmatureModifierData" && settings.types.armature {
                    // Blender poses the armature at rest; without the modifier
                    // the mesh is the same.
                    if value.follow("object").is_some_and(|o| o.int("type") == super::scene::ARMATURE) {
                        disabled.push(modifier);
                    }
                } else if value.int("modifier.mode") & 3 != 0 {
                    let catmull = settings.use_subsurf
                        && value.ty() == "SubsurfModifierData"
                        && engine.get_json(modifier, "subdivision_type")? == "CATMULL_CLARK";
                    if catmull {
                        do_evaluate |= last_subsurf.is_some();
                        last_subsurf = Some(modifier);
                    } else {
                        do_evaluate = true;
                    }
                }
            }
            disabled.extend(last_subsurf);
        }
        let data = object.data;
        let data_name = data.map(|d| super::scene::bid_name(engine, d)).transpose()?.unwrap_or_default();
        if !do_evaluate && !do_convert && !do_copy {
            if let Some(&index) = self.by_name.get(&data_name) {
                return Ok((index, None));
            }
        }
        let mut override_materials = None;
        let read = if do_evaluate || do_convert {
            let evaluate = do_evaluate && enabled;
            let original = engine.material_slots(object.handle)?;
            let mut slots = Vec::new();
            let checkpoint = engine.checkpoint();
            let result = (|| {
                if evaluate {
                    for &modifier in &disabled {
                        engine.set_json(modifier, "show_viewport", false.into())?;
                    }
                }
                engine.object_polygon_mesh_in(object.handle, evaluate, warnings, Some(&mut slots))
            })();
            engine.restore(&checkpoint)?;
            let mesh = result?.map(|read| read.mesh).unwrap_or_default();
            if do_evaluate && !slots.is_empty() && slots != original {
                for (at, linked) in object_links.iter().enumerate() {
                    if *linked && at < slots.len() && at < original.len() {
                        slots[at] = original[at];
                    }
                }
                override_materials = Some(slots);
            }
            mesh
        } else {
            Arc::new(engine.mesh_read(object.handle)?)
        };
        let authored = !do_evaluate && !do_convert;
        let source = match data {
            Some(data) if object.ty == MESH => Some(engine.value(data)?),
            _ => None,
        };
        let mut byte_colors = Vec::new();
        let infos = source.map(NativeEngine::mesh_attributes_from_data).transpose()?.unwrap_or_default();
        for layer in &read.colors {
            byte_colors.push(infos.iter().any(|a| a.name == layer.name && a.data_type == "BYTE_COLOR"));
        }
        let active_color = source.map(|s| s.string("active_color_attribute").to_owned()).unwrap_or_default();
        let has_index = infos.iter().any(|a| a.name == "material_index");
        let material_index = match source {
            Some(source) if authored && has_index => match NativeEngine::mesh_attribute_column(source, "material_index")? {
                Some(MeshAttributeColumn::Ints(values)) => Some(values.into_iter().map(|v| v as i32).collect()),
                _ => None,
            },
            _ => (has_index || read.material_indices.iter().any(|&m| m != 0)).then(|| read.material_indices.clone()),
        };
        // `Mesh.copy()` keeps shape keys; `new_from_object` does not.
        let mut keys = match data {
            Some(data) if authored => read_keys(engine, data)?,
            _ => None,
        };
        if let Some(keys) = &mut keys
            && do_copy
        {
            keys.copied = true;
            let values = engine.evaluated_shape_weights(&keys.source, warnings)?;
            for (block, (source, value)) in keys.blocks.iter_mut().zip(keys.source.blocks.iter().zip(values)) {
                if !source.muted {
                    block.value = value;
                }
            }
        }
        let name = if do_evaluate || do_convert {
            let base = if object.ty == MESH && !data_name.is_empty() { data_name } else { "Mesh".to_owned() };
            self.unique(&base)
        } else if do_copy {
            self.unique(&data_name)
        } else {
            data_name
        };
        let props = if authored { data } else { None };
        let (mesh, material_index) = if settings.use_triangles {
            let (mesh, sources) = triangulate(engine.document(), &read)?;
            let material_index = material_index.map(|values| sources.iter().filter_map(|&f| values.get(f).copied()).collect());
            (Arc::new(mesh), material_index)
        } else {
            (read, material_index)
        };
        let index = self.push(MeshData { name, props, mesh, material_index, byte_colors, active_color, keys });
        Ok((index, override_materials))
    }
}

fn read_keys(engine: &NativeEngine, mesh: Handle) -> Result<Option<Keys>> {
    let data = engine.value(mesh)?;
    let address = data.ptr("key");
    if address == 0 {
        return Ok(None);
    }
    let Some(handle) = engine
        .items(ba_core::dom::Kind::ShapeKey)
        .into_iter()
        .find(|key| key.old() == address)
    else {
        return Ok(None);
    };
    let value = engine.value(handle)?;
    let relative = value.int("type") == 1;
    let blocks: Vec<_> = value
        .list("block")
        .map(|block| {
            let count = block.int("totelem").max(0) as usize;
            let positions = block
                .data("data")
                .map(|bytes| {
                    bytes
                        .as_chunks::<12>()
                        .0
                        .iter()
                        .take(count)
                        .map(|p| std::array::from_fn(|i| f32::from_le_bytes([p[i * 4], p[i * 4 + 1], p[i * 4 + 2], p[i * 4 + 3]])))
                        .collect()
                })
                .unwrap_or_default();
            KeyBlock {
                name: block.string("name").to_owned(),
                relative: block.int("relative").max(0) as usize,
                vgroup: block.string("vgroup").to_owned(),
                value: block.float("curval"),
                positions,
            }
        })
        .collect();
    if blocks.len() <= 1 {
        return Ok(None);
    }
    let source = ba_blend::shape::shape_key_metadata(data)
        .map_err(|e| ShimError::value(e.to_string()))?
        .ok_or_else(|| ShimError::missing("shape key"))?;
    Ok(Some(Keys { source, copied: false, relative, blocks }))
}

/// `bmesh.ops.triangulate` with the Beauty methods, keeping BMesh's order: each
/// split face keeps its slot for its last triangle and appends the others.
/// Also returns the source face of every output face.
fn triangulate(file: &ba_blend::Blend<'_>, mesh: &Mesh) -> Result<(Mesh, Vec<usize>)> {
    let faces = mesh.face_count();
    let mut face_corners: Vec<Vec<usize>> = (0..faces)
        .map(|f| (mesh.face_offsets[f] as usize..mesh.face_offsets[f + 1] as usize).collect())
        .collect();
    let mut face_source: Vec<usize> = (0..faces).collect();
    let mut edges = mesh.edges.clone();
    let mut edge_of: HashMap<(i32, i32), i32> = HashMap::with_capacity(edges.len());
    for (i, e) in edges.iter().enumerate() {
        edge_of.entry((e[0].min(e[1]), e[0].max(e[1]))).or_insert(i as i32);
    }
    let mut triangles = Vec::new();
    for f in 0..faces {
        let corners = face_corners[f].clone();
        if corners.len() < 4 {
            continue;
        }
        let point = |i: usize| Vec3::from_array(mesh.positions[mesh.corner_verts[corners[i]] as usize]);
        triangles.clear();
        if corners.len() == 4 {
            let first = if super::super::mesh_export::beauty_first_diagonal([point(0), point(1), point(2), point(3)]) { 0 } else { 1 };
            triangles.push([first, first + 1, first + 2]);
            triangles.push([first, first + 2, (first + 3) % 4]);
        } else {
            let position = |i: usize| point(i).to_array();
            if !api_face_triangles(corners.len(), &position, &mut triangles) {
                return Err(ShimError::range("polygon tessellation failed"));
            }
            let origin = point(0);
            let area = (1..corners.len() - 1)
                .map(|i| (point(i) - origin).cross(point(i + 1) - origin))
                .sum::<Vec3>();
            ba_core::bmesh::beautify_triangles(&mut triangles, point, area);
        }
        let last = triangles.len() - 1;
        for (j, triangle) in triangles.iter().enumerate() {
            let tri: Vec<usize> = triangle.iter().map(|&k| corners[k]).collect();
            for (a, b) in [(2, 0), (0, 1), (1, 2)] {
                let (a, b) = (mesh.corner_verts[tri[a]], mesh.corner_verts[tri[b]]);
                edge_of.entry((a.min(b), a.max(b))).or_insert_with(|| {
                    edges.push([a, b]);
                    edges.len() as i32 - 1
                });
            }
            if j == last {
                face_corners[f] = tri;
            } else {
                face_corners.push(tri);
                face_source.push(f);
            }
        }
    }
    let corners: Vec<usize> = face_corners.iter().flatten().copied().collect();
    let mut offsets = Vec::with_capacity(face_corners.len() + 1);
    offsets.push(0);
    let mut end = 0;
    for face in &face_corners {
        end += face.len() as i32;
        offsets.push(end);
    }
    let corner_verts: Vec<i32> = corners.iter().map(|&c| mesh.corner_verts[c]).collect();
    let mut corner_edges = vec![0; corner_verts.len()];
    for face in offsets.windows(2) {
        let (start, end) = (face[0] as usize, face[1] as usize);
        for c in start..end {
            let next = if c + 1 == end { start } else { c + 1 };
            let (a, b) = (corner_verts[c], corner_verts[next]);
            corner_edges[c] = edge_of.get(&(a.min(b), a.max(b))).copied().unwrap_or(0);
        }
    }
    fn gather<T: Clone>(values: &[T], at: &[usize]) -> Vec<T> {
        if values.is_empty() { Vec::new() } else { at.iter().filter_map(|&i| values.get(i).cloned()).collect() }
    }
    let layer = |attribute: &Float2Attribute| Float2Attribute {
        name: attribute.name.clone(),
        domain: attribute.domain,
        values: gather(&attribute.values, &corners).into(),
    };
    // BMesh copies the packed custom layer. The short angles are interpreted
    // in the fan space of the triangulated mesh, not the source polygon.
    let packed = (corners.len() != mesh.corner_verts.len()).then(|| {
        super::super::mesh_export::source_corner_normal_pairs(file, mesh)
    }).transpose()?.flatten();
    let encoded = super::super::mesh_export::raw_corner_normal_pairs(mesh, packed.as_deref()).map(|pairs| {
        CustomNormals::Encoded(MeshDomain::Corner, corners.iter().map(|&c| pairs(c)).collect())
    });
    let custom_normals = encoded.or_else(|| match &mesh.custom_normals {
        Some(CustomNormals::Float(MeshDomain::Corner, values)) => {
            Some(CustomNormals::Float(MeshDomain::Corner, gather(values, &corners)))
        }
        Some(CustomNormals::Encoded(MeshDomain::Corner, values)) => Some(CustomNormals::Encoded(
            MeshDomain::Corner,
            gather(values, &corners),
        )),
        Some(CustomNormals::Float(MeshDomain::Face, values)) => {
            Some(CustomNormals::Float(MeshDomain::Face, gather(values, &face_source)))
        }
        other => other.clone(),
    });
    let mut sharp_edge = mesh.sharp_edge.clone();
    if !sharp_edge.is_empty() {
        sharp_edge.resize(edges.len(), false);
    }
    let mut crease_edges = mesh.crease_edges.clone();
    if !crease_edges.is_empty() {
        crease_edges.resize(edges.len(), 0.0);
    }
    // Original edges keep their order; added diagonals hold default values.
    let layers = mesh
        .layers
        .iter()
        .map(|layer| {
            let stride = ba_blend::mesh::attribute_stride(layer.data_type).unwrap_or(0);
            let data: Vec<u8> = match layer.domain {
                MeshDomain::Corner | MeshDomain::Face if stride != 0 => {
                    let at = if layer.domain == MeshDomain::Corner { &corners } else { &face_source };
                    at.iter()
                        .filter_map(|&i| layer.data.get(i * stride..(i + 1) * stride))
                        .flatten()
                        .copied()
                        .collect()
                }
                MeshDomain::Edge => {
                    let mut data = layer.data.to_vec();
                    data.resize(edges.len() * stride, 0);
                    data
                }
                _ => layer.data.to_vec(),
            };
            AttributeLayer { data: data.into(), ..layer.clone() }
        })
        .collect();
    let out = Mesh {
        layers,
        old: mesh.old,
        name: mesh.name.clone(),
        positions: mesh.positions.clone(),
        edges: edges.into(),
        corner_verts: corner_verts.into(),
        corner_edges: corner_edges.into(),
        face_offsets: offsets.into(),
        uvs: gather(&mesh.uvs, &corners).into(),
        uv_maps: mesh.uv_maps.iter().map(layer).collect(),
        float2_attributes: Vec::new(),
        material_indices: gather(&mesh.material_indices, &face_source).into(),
        evaluated_material_slots: mesh.evaluated_material_slots.clone(),
        sharp_face: gather(&mesh.sharp_face, &face_source).into(),
        sharp_edge: sharp_edge.into(),
        crease_edges: crease_edges.into(),
        crease_vertices: mesh.crease_vertices.clone(),
        vertex_groups: mesh.vertex_groups.clone(),
        weights: mesh.weights.clone(),
        custom_normals,
        normals: mesh.normals.clone(),
        colors: mesh
            .colors
            .iter()
            .map(|c| ColorAttribute {
                name: c.name.clone(),
                domain: c.domain,
                values: if c.domain == MeshDomain::Corner { gather(&c.values, &corners) } else { c.values.clone() },
            })
            .collect(),
    };
    Ok((out, face_source))
}

/// The inverse-transpose normal matrix of a baked space transform.
pub(super) fn normal_matrix(settings: &Settings) -> Mat3 {
    let m = Mat3::from_mat4(settings.global_matrix_inv.transpose());
    Mat3::from_cols(m.x_axis.normalize_or_zero(), m.y_axis.normalize_or_zero(), m.z_axis.normalize_or_zero())
}

pub(super) fn positions_array(positions: &[[f32; 3]], bake: Option<Mat4>) -> Vec<f64> {
    let mut out = Vec::with_capacity(positions.len() * 3);
    for &p in positions {
        match bake {
            Some(matrix) => out.extend(transform_point(matrix, p).to_array()),
            None => out.extend(p.map(f64::from)),
        }
    }
    out
}

pub(super) fn normal_value(n: [f32; 3], bake: Option<Mat3>) -> [f64; 3] {
    let v = n.map(f64::from);
    match bake {
        Some(m) => {
            let a = m.to_cols_array().map(f64::from);
            [
                a[0] * v[0] + a[3] * v[1] + a[6] * v[2],
                a[1] * v[0] + a[4] * v[1] + a[7] * v[2],
                a[2] * v[0] + a[5] * v[1] + a[8] * v[2],
            ]
        }
        None => v,
    }
}

fn normals_array(normals: &[[f32; 3]], bake: Option<Mat3>) -> Vec<f64> {
    normals.iter().flat_map(|&n| normal_value(n, bake)).collect()
}

/// Blender's `np.unique(..., return_inverse=True)` orders the distinct keys.
fn order_rows<K: Ord>(rows: &mut [(K, i32)], inverse: &mut [i32]) {
    if rows.len() < 2 {
        return;
    }
    rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut indices = vec![0; rows.len()];
    for (position, (_, key)) in rows.iter().enumerate() {
        indices[*key as usize] = position as i32;
    }
    for index in inverse {
        *index = indices[*index as usize];
    }
}

fn unique_rows<K: Ord + Copy + std::hash::Hash>(rows: impl Iterator<Item = K>) -> (Vec<(K, i32)>, Vec<i32>) {
    let mut keys = FxHashMap::default();
    let mut inverse = Vec::with_capacity(rows.size_hint().0);
    let mut previous = None;
    for key in rows {
        let index = if let Some((last, index)) = previous && key == last {
            index
        } else {
            let next = keys.len() as i32;
            let index = *keys.entry(key).or_insert(next);
            previous = Some((key, index));
            index
        };
        inverse.push(index);
    }
    let mut keys: Vec<_> = keys.into_iter().collect();
    order_rows(&mut keys, &mut inverse);
    (keys, inverse)
}

fn layer_header<'g>(
    geom: &'g mut Elem,
    id: &'static str,
    index: i32,
    version: i32,
    name: &str,
    mapping: &str,
    reference: &str,
) -> &'g mut Elem {
    let layer = geom.child_i32(id, index);
    layer.child_i32("Version", version);
    layer.child_str("Name", name);
    layer.child_str("MappingInformationType", mapping);
    layer.child_str("ReferenceInformationType", reference);
    layer
}

fn layer_element(layer: &mut Elem, kind: &str, index: i32) {
    let element = layer.child("LayerElement");
    element.child_str("Type", kind);
    element.child_i32("TypedIndex", index);
}

fn srgb(value: f32) -> f32 {
    if value < 0.003_130_8 {
        if value < 0.0 { 0.0 } else { value * 12.92 }
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

pub(super) struct Subsurf {
    pub preserve_corners: bool,
    pub levels: i32,
    pub render_levels: i32,
    pub use_creases: bool,
}

/// The first object's last Catmull-Clark subdivision, when `use_subsurf`.
pub(super) fn subsurf(engine: &NativeEngine, object: Handle) -> Result<Option<Subsurf>> {
    let mut last = None;
    for modifier in engine.modifiers(object)? {
        let value = engine.value(modifier)?;
        if value.int("modifier.mode") & 3 != 0
            && value.ty() == "SubsurfModifierData"
            && engine.get_json(modifier, "subdivision_type")? == "CATMULL_CLARK"
        {
            last = Some(modifier);
        }
    }
    let Some(modifier) = last else { return Ok(None) };
    let number = |name| -> Result<i64> {
        engine.get_json(modifier, name)?.as_i64().ok_or_else(|| ShimError::missing(name))
    };
    Ok(Some(Subsurf {
        preserve_corners: engine.get_json(modifier, "boundary_smooth")? == "PRESERVE_CORNERS",
        levels: number("levels")? as i32,
        render_levels: number("render_levels")? as i32,
        use_creases: engine.get_json(modifier, "use_creases")? == true,
    }))
}

/// What one `Geometry` record depends on besides the mesh.
pub(super) struct GeometryInput<'a> {
    pub data: &'a MeshData,
    pub subsurf: Option<Subsurf>,
    /// The writing object's material slots.
    pub materials: &'a [Option<Handle>],
    /// The file's material index of each material used by this mesh.
    pub material_slots: Option<&'a [(u64, i32)]>,
    pub has_shapes: bool,
    pub bake: bool,
}

/// The `Geometry` record without its `Properties70`, which the shape keys
/// still add to.
pub(super) fn geometry(settings: &Settings, input: GeometryInput<'_>, geom: &mut Elem, warnings: &mut Vec<String>) -> Result<()> {
    let data = input.data;
    let mesh = &*data.mesh;
    let bake_co = input.bake.then_some(settings.global_matrix);
    let bake_no = input.bake.then(|| normal_matrix(settings));
    let mut write_crease = false;
    if let Some(sub) = &input.subsurf {
        geom.child_i32("Smoothness", 2);
        geom.child_i32("BoundaryRule", if sub.preserve_corners { 1 } else { 2 });
        geom.child_i32("PreviewDivisionLevels", sub.levels);
        geom.child_i32("RenderDivisionLevels", sub.render_levels);
        geom.child_i32("PreserveBorders", 0);
        geom.child_i32("PreserveHardEdges", 0);
        geom.child_i32("PropagateEdgeHardness", 0);
        write_crease = sub.use_creases;
    }
    let write_crease = write_crease || !mesh.crease_edges.is_empty();
    geom.child_i32("GeometryVersion", 124);
    geom.child("Vertices").add_f64_array(&positions_array(&mesh.positions, bake_co));

    let faces = mesh.face_count();
    let real_corners = mesh.corner_verts.len();
    let mut polygons = mesh.corner_verts.clone();
    for &end in mesh.face_offsets.iter().skip(1) {
        polygons[end as usize - 1] ^= -1;
    }
    let mut edge_indices = Vec::new();
    let mut eli = Vec::new();
    let mut seen = FxHashSet::with_capacity_and_hasher(mesh.edges.len(), Default::default());
    let mut emitted = vec![false; mesh.edges.len()];
    let keep_edge_indices = write_crease || settings.smooth == Smoothing::Edge;
    let mut emit_edge = |corner: usize, edge: usize, [a, b]: [i32; 2]| {
        if seen.insert((a.min(b), a.max(b))) {
            eli.push(corner as i32);
            if keep_edge_indices {
                edge_indices.push(edge);
            }
        }
    };
    for (c, &e) in mesh.corner_edges.iter().enumerate() {
        let e = e as usize;
        if !std::mem::replace(&mut emitted[e], true) {
            emit_edge(c, e, mesh.edges[e]);
        }
    }
    if settings.use_mesh_edges {
        for (e, &[a, b]) in mesh.edges.iter().enumerate().filter(|&(e, _)| !emitted[e]) {
            emit_edge(polygons.len(), e, [a, b]);
            polygons.extend_from_slice(&[a, !b]);
        }
    }
    geom.child("PolygonVertexIndex").add_i32_array(&polygons);
    geom.child("Edges").add_i32_array(&eli);
    drop((polygons, eli, seen, emitted));

    let sharp_face = |f: usize| mesh.sharp_face.get(f).copied().unwrap_or(false);
    if settings.smooth != Smoothing::Off {
        let (mapping, values): (&str, Vec<i32>) = match settings.smooth {
            Smoothing::Face => ("ByPolygon", (0..faces).map(|f| i32::from(!sharp_face(f))).collect()),
            Smoothing::Group => ("ByPolygon", api_mesh_smooth_groups(mesh, true, true).0),
            _ => {
                let mut values = Vec::new();
                if !edge_indices.is_empty() {
                    let mut uses = vec![0u32; mesh.edges.len()];
                    for &e in &mesh.corner_edges {
                        uses[e as usize] += 1;
                    }
                    let mut sharp: Vec<bool> = (0..mesh.edges.len())
                        .map(|e| uses[e] > 2 || mesh.sharp_edge.get(e).copied().unwrap_or(false))
                        .collect();
                    for f in (0..faces).filter(|&f| sharp_face(f)) {
                        for c in mesh.face_offsets[f] as usize..mesh.face_offsets[f + 1] as usize {
                            sharp[mesh.corner_edges[c] as usize] = true;
                        }
                    }
                    values = edge_indices.iter().map(|&e| i32::from(!sharp[e])).collect();
                }
                ("ByEdge", values)
            }
        };
        let layer = geom.child_i32("LayerElementSmoothing", 0);
        layer.child_i32("Version", 102);
        layer.child_str("Name", "");
        layer.child_str("MappingInformationType", mapping);
        layer.child_str("ReferenceInformationType", "Direct");
        layer.child("Smoothing").add_i32_array(&values);
    }
    if write_crease {
        let values: Vec<f64> = edge_indices
            .iter()
            .map(|&e| {
                let crease = f64::from(mesh.crease_edges.get(e).copied().unwrap_or(0.0));
                crease * crease
            })
            .collect();
        let layer = layer_header(geom, "LayerElementEdgeCrease", 0, 101, "", "ByEdge", "Direct");
        layer.child("EdgeCrease").add_f64_array(&values);
    }

    let domain = api_mesh_normals_domain(mesh);
    let mapping = if domain == "POINT" { "ByVertice" } else { "ByPolygonVertex" };
    let normals = api_mesh_normals(mesh, if domain == "POINT" { "POINT" } else { "CORNER" })?;
    let (table, indices): (Vec<f64>, Vec<i32>) = if domain == "POINT" || input.has_shapes {
        (normals_array(&normals, bake_no), (0..normals.len() as i32).collect())
    } else {
        // Rows compare as little-endian 32-bit words, as NumPy sorts them.
        let words = normals.iter().map(|&normal| {
            let bits = normal_value(normal, bake_no).map(|v| (v + 0.0).to_bits());
            std::array::from_fn::<_, 6, _>(|i| (bits[i / 2] >> (32 * (i % 2))) as u32)
        });
        let (keys, inverse) = unique_rows(words);
        let table = keys.into_iter().flat_map(|(words, _)| {
            std::array::from_fn::<_, 3, _>(|i| f64::from_bits(u64::from(words[2 * i]) | u64::from(words[2 * i + 1]) << 32))
        }).collect();
        (table, inverse)
    };
    let layer = layer_header(geom, "LayerElementNormal", 0, 101, "", mapping, "IndexToDirect");
    layer.child("Normals").add_f64_array(&table);
    layer.child("NormalsIndex").add_i32_array(&indices);
    drop((table, indices));

    let mut tangent_layers = 0;
    if settings.use_tspace && !mesh.uv_maps.is_empty() {
        tangent_layers = mesh.uv_maps.len();
        if mesh.face_offsets.windows(2).any(|f| f[1] - f[0] > 4) {
            warnings.push(format!(
                "Mesh '{}' has polygons with more than 4 vertices, cannot compute/export tangent space for it",
                data.name
            ));
        } else {
            let corners;
            let normals = if domain == "POINT" {
                corners = api_mesh_normals(mesh, "CORNER")?;
                &corners
            } else {
                &normals
            };
            for (index, uv) in mesh.uv_maps.iter().enumerate() {
                let tangents = if real_corners > 0 { api_mesh_tangents(mesh, &uv.name)? } else { Vec::new() };
                let bitangents: Vec<[f32; 3]> = tangents
                    .iter()
                    .zip(normals)
                    .map(|(t, &n)| (Vec3::from_array(n).cross(Vec3::new(t[0], t[1], t[2])) * t[3]).to_array())
                    .collect();
                let layer = layer_header(geom, "LayerElementBinormal", index as i32, 101, &uv.name, "ByPolygonVertex", "Direct");
                layer.child("Binormals").add_f64_array(&normals_array(&bitangents, bake_no));
                let tangents: Vec<[f32; 3]> = tangents.iter().map(|t| [t[0], t[1], t[2]]).collect();
                let layer = layer_header(geom, "LayerElementTangent", index as i32, 101, &uv.name, "ByPolygonVertex", "Direct");
                layer.child("Tangents").add_f64_array(&normals_array(&tangents, bake_no));
            }
        }
    }

    drop(normals);
    let colors = if settings.colors == ColorsType::None {
        Vec::new()
    } else {
        let mut order: Vec<usize> = (0..mesh.colors.len())
            .filter(|&i| matches!(mesh.colors[i].domain, MeshDomain::Point | MeshDomain::Corner))
            .collect();
        if settings.prioritize_active_color {
            order.sort_by_key(|&i| mesh.colors[i].name != data.active_color);
        }
        order
    };
    for (index, &at) in colors.iter().enumerate() {
        let attribute = &mesh.colors[at];
        let byte = data.byte_colors.get(at).copied().unwrap_or(false);
        let words = attribute
            .values
            .iter()
            .map(|&value| {
                let mut value = value;
                if settings.colors == ColorsType::Srgb {
                    for channel in &mut value[..3] {
                        *channel = srgb(*channel);
                        if byte {
                            *channel = (*channel * 255.0).round() / 255.0;
                        }
                    }
                }
                value.map(|c| (c + 0.0).to_bits())
            });
        let (keys, inverse) = unique_rows(words);
        let table: Vec<f64> = keys.into_iter().flat_map(|(bits, _)| bits.map(|bits| f64::from(f32::from_bits(bits)))).collect();
        let indices = if attribute.domain == MeshDomain::Point {
            mesh.corner_verts.iter().map(|&v| inverse[v as usize]).collect()
        } else {
            inverse
        };
        let layer = layer_header(geom, "LayerElementColor", index as i32, 101, &attribute.name, "ByPolygonVertex", "IndexToDirect");
        layer.child("Colors").add_f64_array(&table);
        layer.child("ColorIndex").add_i32_array(&indices);
    }

    if !mesh.uv_maps.is_empty() {
        for (index, uv) in mesh.uv_maps.iter().enumerate() {
            if uv.values.iter().take(real_corners).flatten().any(|v| v.is_nan()) {
                return Err(ShimError::value(format!("UV layer {} on {} has invalid UVs containing NaN values", uv.name, data.name)));
            }
            // Assign the first row of each vertex directly; only seams need a hash lookup.
            let mut vertices = vec![usize::MAX; mesh.positions.len()];
            let mut seams = FxHashMap::default();
            let mut keys = Vec::<((u64, i32), i32)>::new();
            let mut indices = Vec::with_capacity(real_corners);
            for (&uv, &vertex) in uv.values.iter().zip(&mesh.corner_verts) {
                let [lo, hi] = uv.map(|c| u64::from((c + 0.0).to_bits()));
                let key = (lo | hi << 32, vertex);
                let first = &mut vertices[vertex as usize];
                let index = if *first == usize::MAX {
                    *first = keys.len();
                    keys.push((key, *first as i32));
                    *first as i32
                } else if keys[*first].0 == key {
                    *first as i32
                } else {
                    *seams.entry(key).or_insert_with(|| {
                        let id = keys.len() as i32;
                        keys.push((key, id));
                        id
                    })
                };
                indices.push(index);
            }
            drop((vertices, seams));
            order_rows(&mut keys, &mut indices);
            let table: Vec<f64> = keys.into_iter().flat_map(|((bits, _), _)| {
                [f64::from(f32::from_bits(bits as u32)), f64::from(f32::from_bits((bits >> 32) as u32))]
            }).collect();
            let layer = layer_header(geom, "LayerElementUV", index as i32, 101, &uv.name, "ByPolygonVertex", "IndexToDirect");
            layer.child("UV").add_f64_array(&table);
            layer.child("UVIndex").add_i32_array(&indices);
        }
    }

    if let Some(slots) = input.material_slots
        && !slots.is_empty()
        && !input.materials.is_empty()
    {
        let fbx_index = |material: Option<Handle>| {
            material.and_then(|m| slots.iter().find(|(old, _)| *old == m.old()).map(|&(_, i)| i))
        };
        let layer = geom.child_i32("LayerElementMaterial", 0);
        layer.child_i32("Version", 101);
        layer.child_str("Name", "");
        let first = input
            .materials
            .iter()
            .enumerate()
            .find_map(|(i, &m)| fbx_index(m).map(|index| (i, index)));
        let multiple = slots.len() > 1;
        match (&data.material_index, first) {
            (Some(values), Some((default_slot, default_index))) if multiple => {
                let table: Vec<i32> = input.materials.iter().map(|&m| fbx_index(m).unwrap_or(default_index)).collect();
                let out: Vec<i32> = values
                    .iter()
                    .take(faces)
                    .map(|&v| {
                        let slot = if v as u32 as usize >= input.materials.len() { default_slot } else { v as usize };
                        table[slot]
                    })
                    .collect();
                layer.child_str("MappingInformationType", "ByPolygon");
                layer.child_str("ReferenceInformationType", "IndexToDirect");
                layer.child("Materials").add_i32_array(&out);
            }
            _ => {
                layer.child_str("MappingInformationType", "AllSame");
                layer.child_str("ReferenceInformationType", "IndexToDirect");
                let index = if multiple { first.map_or(0, |f| f.1) } else { 0 };
                layer.child("Materials").add_i32_array(&[index]);
            }
        }
    }

    let layer = geom.child_i32("Layer", 0);
    layer.child_i32("Version", 100);
    layer_element(layer, "LayerElementNormal", 0);
    if tangent_layers > 0 {
        layer_element(layer, "LayerElementBinormal", 0);
        layer_element(layer, "LayerElementTangent", 0);
    }
    if settings.smooth != Smoothing::Off {
        layer_element(layer, "LayerElementSmoothing", 0);
    }
    if write_crease {
        layer_element(layer, "LayerElementEdgeCrease", 0);
    }
    if !colors.is_empty() {
        layer_element(layer, "LayerElementColor", 0);
    }
    if !mesh.uv_maps.is_empty() {
        layer_element(layer, "LayerElementUV", 0);
    }
    if input.material_slots.is_some() {
        layer_element(layer, "LayerElementMaterial", 0);
    }
    let longest = colors.len().max(mesh.uv_maps.len()).max(tangent_layers);
    for i in 1..longest {
        let color = if i < colors.len() { i } else { 0 };
        let uv = if i < mesh.uv_maps.len() { i } else { 0 };
        let tangent = if i < tangent_layers { i } else { 0 };
        let layer = geom.child_i32("Layer", color.max(uv) as i32);
        layer.child_i32("Version", 100);
        if color > 0 {
            layer_element(layer, "LayerElementColor", color as i32);
        }
        if uv > 0 {
            layer_element(layer, "LayerElementUV", uv as i32);
        }
        if tangent > 0 {
            layer_element(layer, "LayerElementBinormal", tangent as i32);
            layer_element(layer, "LayerElementTangent", tangent as i32);
        }
    }
    Ok(())
}

/// Custom properties of a data-block or bone (`fbx_data_element_custom_properties`).
pub(super) fn custom_properties(engine: &NativeEngine, owner: Handle, items: &mut Vec<Elem>) -> Result<()> {
    for name in engine.idprop_keys(owner)? {
        let value = engine.idprop_get(owner, &name)?;
        use serde_json::Value as J;
        match &value {
            J::String(text) => props::custom(items, P::KString, &name, text.as_str()),
            J::Bool(flag) => props::custom(items, P::Integer, &name, *flag),
            J::Number(number) if number.is_i64() || number.is_u64() => {
                props::custom(items, P::Integer, &name, V::I(number.as_i64().unwrap_or(i64::MAX)));
            }
            J::Number(number) => props::custom(items, P::Double, &name, number.as_f64().unwrap_or(0.0)),
            J::Array(list) if list.len() == 3 && list.iter().all(J::is_number) => {
                let vector: [f64; 3] = std::array::from_fn(|i| list[i].as_f64().unwrap_or(0.0));
                props::custom(items, P::Vector, &name, vector);
            }
            other => props::custom(items, P::KString, &name, python_repr(other).as_str()),
        }
    }
    Ok(())
}

/// Python's `str()` of an ID property converted to lists and dicts.
fn python_repr(value: &serde_json::Value) -> String {
    use serde_json::Value as J;
    match value {
        J::Null => "None".to_owned(),
        J::Bool(true) => "True".to_owned(),
        J::Bool(false) => "False".to_owned(),
        J::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
        J::Number(n) => {
            let n = n.as_f64().unwrap_or(0.0);
            let text = format!("{n:?}");
            match text.split_once('e') {
                Some((mantissa, exponent)) => {
                    let exponent: i32 = exponent.parse().unwrap_or(0);
                    format!("{}e{}{:02}", mantissa.trim_end_matches(".0"), if exponent < 0 { '-' } else { '+' }, exponent.abs())
                }
                None => text,
            }
        }
        J::String(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")),
        J::Array(list) => format!("[{}]", list.iter().map(python_repr).collect::<Vec<_>>().join(", ")),
        J::Object(map) => format!(
            "{{{}}}",
            map.iter().map(|(k, v)| format!("'{k}': {}", python_repr(v))).collect::<Vec<_>>().join(", ")
        ),
    }
}
