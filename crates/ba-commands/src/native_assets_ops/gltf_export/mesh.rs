//! `blender/exp/{mesh,primitives,primitive_extract,primitive_attributes}.py`.

use super::doc::{ARRAY_BUFFER, ELEMENT_ARRAY_BUFFER, UBYTE, UINT, USHORT};
use super::material::{self, ColorSource, Gathered, UvRef, VcInfo};
use super::tree::{self, inverse};
use super::{Exporter, Materials, VertexColor};
use crate::native_assets_ops::failed;
use ba_blend::mesh::{Mesh, MeshDomain};
use ba_core::dom::{Handle, Kind, MeshAttributeColumn, NativeEngine};
use ba_protocol::CommandError;
use glam::{Mat3, Quat, Vec3};
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

/// Influences this light are not influences.
const MIN_INFLUENCE: f32 = 0.0001;

/// What identifies a glTF mesh that objects may share.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Key {
    data: u64,
    /// The object, when its geometry is its own (skinned or modified).
    object: u64,
    materials: Vec<u64>,
}

/// The armature a mesh is skinned to.
pub(super) struct Skin {
    pub armature_world: glam::Mat4,
    /// Joint names in joint order.
    pub joints: Vec<String>,
}

pub(super) struct Built {
    pub mesh: usize,
    /// Some vertex follows no joint and was given the neutral one.
    pub neutral_bone: bool,
}

struct Attribute {
    name: String,
    width: usize,
    /// Per corner.
    values: Vec<f32>,
    /// Written as normalized 16 bit integers.
    normalized: bool,
}

/// A shape key to export, as deltas.
struct Target {
    name: String,
    value: f32,
    positions: Vec<[f32; 3]>,
    normals: Option<Vec<[f32; 3]>>,
}

struct ColorSet {
    color: String,
    alpha: String,
    add_alpha: bool,
    forced: bool,
}

struct Source {
    mesh: Arc<Mesh>,
    slots: Vec<Option<Handle>>,
    /// The mesh datablock, when the geometry has one.
    data: Option<Handle>,
    modified: bool,
    name: String,
}

fn swizzle(v: Vec3, yup: bool) -> [f32; 3] {
    if yup { [v.x, v.z, -v.y] } else { v.to_array() }
}

fn zero_negative(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

fn round4(v: f32) -> f32 {
    zero_negative((v * 10_000.0).round_ties_even() / 10_000.0)
}

fn unit_or_up(v: Vec3) -> Vec3 {
    let n = v.normalize_or_zero();
    if n == Vec3::ZERO { Vec3::Z } else { n }
}

/// Corner normals, computing the vertex normals a detached copy lacks.
fn corner_normals(mesh: &Mesh) -> Result<Vec<[f32; 3]>, CommandError> {
    if mesh.normals.len() == mesh.positions.len() {
        return Ok(ba_core::dom::api_mesh_normals(mesh, "CORNER")?);
    }
    let mut copy = mesh.clone();
    copy.normals = ba_blend::mesh::vertex_normals(
        &copy.positions,
        &copy.corner_verts,
        &copy.face_offsets,
        None,
    )
    .map_err(|e| failed(format!("glTF normals: {e}")))?.into();
    Ok(ba_core::dom::api_mesh_normals(&copy, "CORNER")?)
}

/// The UV layers of a mesh: its corner `float2` attributes.
fn uv_layers(mesh: &Mesh) -> Vec<(&str, &[[f32; 2]])> {
    let corners = mesh.corner_verts.len();
    let mut layers: Vec<(&str, &[[f32; 2]])> = mesh
        .uv_maps
        .iter()
        .filter(|a| a.domain == MeshDomain::Corner && a.values.len() == corners)
        .map(|a| (a.name.as_str(), &a.values[..]))
        .collect();
    if layers.is_empty() && !mesh.uvs.is_empty() && mesh.uvs.len() == corners {
        layers.push(("UVMap", &mesh.uvs));
    }
    layers
}

/// The index of the render UV map.
fn render_uv(engine: &NativeEngine, data: Option<Handle>, layers: &[(&str, &[[f32; 2]])]) -> usize {
    let Some(value) = data.and_then(|d| engine.value(d).ok()) else {
        return 0;
    };
    ["default_uv_map_attribute", "active_uv_map_attribute"]
        .into_iter()
        .find_map(|key| {
            let name = value.string(key).to_owned();
            layers.iter().position(|(layer, _)| *layer == name)
        })
        .unwrap_or(0)
}

/// Geometry and material slots as `__gather_mesh` chooses them.
fn source(x: &mut Exporter<'_>, object: usize) -> Result<Option<Source>, CommandError> {
    let info = &x.tree.infos[object];
    let (handle, kind, data, has_modifiers) =
        (info.handle, info.kind, info.data, info.has_modifiers);
    let converted = matches!(kind, tree::OBJ_CURVE | tree::OBJ_SURFACE | tree::OBJ_FONT);
    let modified = x.o.apply && (converted || has_modifiers);
    let mut slots = Vec::new();
    let mut warnings = Vec::new();
    let read = x.engine.object_polygon_mesh_in(
        handle,
        modified || converted,
        &mut warnings,
        Some(&mut slots),
    )?;
    for warning in warnings {
        x.warn(warning);
    }
    let Some(read) = read else {
        return Ok(None);
    };
    let own = x.engine.material_slots(handle)?;
    let mut materials: Vec<Option<Handle>> = if converted {
        own.into_iter().filter(Option::is_some).collect()
    } else if !modified || slots.is_empty() || (slots.len() == 1 && slots[0].is_none()) {
        own
    } else {
        slots
    };
    // With variants, a mesh is written with its default materials, not the displayed variant.
    if let Some(data) = data
        && x.variants_enabled()?
        && let Some(Value::Array(rows)) = x
            .engine
            .system_idprop_get(data, "gltf2_variant_default_materials")?
    {
        for row in &rows {
            let Some(slot) = row["material_slot_index"]
                .as_u64()
                .and_then(|i| materials.get_mut(usize::try_from(i).ok()?))
            else {
                continue;
            };
            *slot = row["default_material"]
                .as_str()
                .and_then(|name| x.engine.find(Kind::Material, name).ok());
        }
    }
    // The mesh `to_mesh` makes from a curve, surface or text is called "Mesh".
    let name = match data {
        _ if converted => "Mesh".to_owned(),
        Some(data) => x.id_name(data),
        None => x.tree.infos[object].name.clone(),
    };
    Ok(Some(Source {
        mesh: read.mesh,
        slots: materials,
        data: data.filter(|_| !converted),
        modified,
        name,
    }))
}

/// The glTF mesh of an object node.
pub(super) fn gather(
    x: &mut Exporter<'_>,
    object: usize,
    skin: Option<&Skin>,
) -> Result<Option<Built>, CommandError> {
    let info = &x.tree.infos[object];
    let handle = info.handle;
    if info.kind == tree::OBJ_POINTCLOUD {
        return point_cloud(x, object);
    }
    let Some(source) = source(x, object)? else {
        return Ok(None);
    };
    let own = skin.is_some() || source.modified || source.data.is_none();
    let key = Key {
        data: source.data.map_or(0, Handle::old),
        object: if own { handle.old() } else { 0 },
        materials: source
            .slots
            .iter()
            .map(|m| m.map_or(0, Handle::old))
            .collect(),
    };
    if let Some(&found) = x.meshes.get(&key) {
        return Ok(found.map(|mesh| Built {
            mesh,
            neutral_bone: false,
        }));
    }
    let built = build(x, &source, handle, skin)?;
    x.meshes.insert(key, built.as_ref().map(|b| b.mesh));
    Ok(built)
}

/// A glTF mesh of an evaluated instance's triangles.
pub(super) fn gather_instance(
    x: &mut Exporter<'_>,
    mesh: &ba_scene_graph::Mesh,
    object: usize,
) -> Result<Option<Built>, CommandError> {
    let handle = x.tree.infos[object].handle;
    let mut out = Mesh::default();
    out.positions = mesh.positions.to_vec().into();
    out.corner_verts = mesh
        .indices
        .iter()
        .flatten()
        .map(|&i| i as i32)
        .collect();
    out.face_offsets = (0..=mesh.indices.len()).map(|i| (i * 3) as i32).collect();
    out.material_indices = mesh.tri_material.iter().map(|&m| m as i32).collect();
    out.material_indices.resize(mesh.indices.len(), 0);
    let corners = out.corner_verts.len();
    let per_corner = |values: &[[f32; 2]]| -> Option<Vec<[f32; 2]>> {
        if values.len() == corners {
            Some(values.to_vec())
        } else if values.len() == out.positions.len() {
            Some(out.corner_verts.iter().map(|&v| values[v as usize]).collect())
        } else {
            None
        }
    };
    if let Some(uv) = per_corner(&mesh.uv) {
        out.uvs = uv.into();
    }
    if mesh.corner_normals && mesh.normals.len() == corners {
        out.custom_normals = Some(ba_blend::mesh::CustomNormals::Float(
            MeshDomain::Corner,
            mesh.normals.to_vec(),
        ));
    } else if mesh.normals.len() == out.positions.len() {
        out.normals = mesh.normals.to_vec().into();
    }
    let source = Source {
        mesh: Arc::new(out),
        slots: x.engine.material_slots(handle)?,
        data: None,
        modified: true,
        name: "GN Instance".into(),
    };
    build(x, &source, handle, None)
}

/// The vertex-group weights of each vertex as joints.
struct Influences {
    /// Sorted by weight, per vertex.
    vertices: Vec<Vec<(u32, f32)>>,
    sets: usize,
    neutral: bool,
}

fn influences(mesh: &Mesh, joints: &[String]) -> Influences {
    let by_name: HashMap<&str, u32> = joints
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i as u32))
        .collect();
    let groups: Vec<Option<u32>> = mesh
        .vertex_groups
        .iter()
        .map(|g| by_name.get(g.as_str()).copied())
        .collect();
    let mut neutral = false;
    let mut most = 0;
    let vertices = (0..mesh.positions.len())
        .map(|v| {
            let mut bones: Vec<(u32, f32)> = mesh
                .weights
                .get(v)
                .into_iter()
                .flatten()
                .filter(|&&(_, w)| w > MIN_INFLUENCE)
                .filter_map(|&(g, w)| Some((groups.get(g as usize).copied().flatten()?, w)))
                .collect();
            bones.sort_by(|a, b| b.1.total_cmp(&a.1));
            if bones.is_empty() {
                bones.push((joints.len() as u32, 1.0));
                neutral = true;
            }
            most = most.max(bones.len());
            bones
        })
        .collect();
    Influences {
        vertices,
        sets: most.div_ceil(4),
        neutral,
    }
}

/// `__gather_skins`: the sets written, limited and normalized.
fn skin_attributes(x: &mut Exporter<'_>, skin: &Influences, vertices: &[u32], out: &mut Map<String, Value>) {
    if !x.o.skins || skin.sets == 0 {
        return;
    }
    let all = x.o.all_influences;
    let wanted = if all {
        skin.sets
    } else {
        x.o.influence_count.div_ceil(4).min(skin.sets)
    };
    let keep = if all { wanted * 4 } else { x.o.influence_count };
    if !all && skin.vertices.iter().any(|v| v.len() > keep) {
        x.warn(format!(
            "There are more than {keep} joint vertex influences. The {keep} with highest weight are used (and normalized)."
        ));
    }
    let mut joints = vec![vec![0u32; vertices.len() * 4]; wanted];
    let mut weights = vec![vec![0f32; vertices.len() * 4]; wanted];
    for (row, &vertex) in vertices.iter().enumerate() {
        for (i, &(joint, weight)) in skin.vertices[vertex as usize]
            .iter()
            .take(keep.min(wanted * 4))
            .enumerate()
        {
            joints[i / 4][row * 4 + i % 4] = joint;
            weights[i / 4][row * 4 + i % 4] = weight;
        }
    }
    let totals: Vec<f32> = (0..vertices.len())
        .map(|row| {
            weights
                .iter()
                .map(|set| set[row * 4..row * 4 + 4].iter().sum::<f32>())
                .sum()
        })
        .collect();
    for (set, (joints, weights)) in joints.iter().zip(&mut weights).enumerate() {
        let top = joints.iter().copied().max().unwrap_or(0);
        let index = if top < 256 {
            let bytes: Vec<u8> = joints.iter().map(|&j| j as u8).collect();
            x.doc.data(&bytes, Some(ARRAY_BUFFER), UBYTE, vertices.len(), "VEC4")
        } else {
            let shorts: Vec<u16> = joints.iter().map(|&j| j as u16).collect();
            x.doc.data(
                bytemuck::cast_slice(&shorts),
                Some(ARRAY_BUFFER),
                USHORT,
                vertices.len(),
                "VEC4",
            )
        };
        out.insert(format!("JOINTS_{set}"), json!(index));
        for (row, values) in weights.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if totals[row] > 0.0 {
                values.iter_mut().for_each(|w| *w /= totals[row]);
            }
        }
    }
    for (set, weights) in weights.iter().enumerate() {
        let index = x.doc.floats(weights, 4, false, Some(ARRAY_BUFFER));
        out.insert(format!("WEIGHTS_{set}"), json!(index));
    }
}

fn custom_attributes(
    x: &mut Exporter<'_>,
    source: &Source,
    corner_vert: &[usize],
    face_of: &[usize],
) -> Result<Vec<Attribute>, CommandError> {
    let mut out: Vec<Attribute> = Vec::new();
    let Some(data) = source.data.filter(|_| x.o.attributes) else {
        return Ok(out);
    };
    let value = x.engine.value(data)?;
    let mut warnings = Vec::new();
    for info in x.engine.mesh_attributes(data)? {
        if !(info.name.starts_with('_') || info.name.starts_with("KHR_")) || info.domain == "EDGE" {
            continue;
        }
        let name = info.name.to_uppercase();
        if out.iter().any(|a| a.name == name) {
            warnings.push(format!(
                "Attribute collision name: {}, ignoring one of them",
                info.name
            ));
            continue;
        }
        let Some(column) = NativeEngine::mesh_attribute_column(value, &info.name)? else {
            continue;
        };
        let values: Vec<f32> = match column {
            MeshAttributeColumn::Floats(v) => v,
            MeshAttributeColumn::Ints(v) => v.into_iter().map(|v| v as f32).collect(),
        };
        if info.len == 0 || values.len() % info.len != 0 {
            continue;
        }
        let width = values.len() / info.len;
        if !matches!(width, 1..=4 | 16) {
            continue;
        }
        let elements = corner_vert.len();
        let element = |corner: usize| match info.domain {
            "POINT" => corner_vert[corner],
            "FACE" => face_of[corner],
            _ => corner,
        };
        if (0..elements).any(|c| element(c) >= info.len) {
            warnings.push(format!(
                "Attribute {} does not fit the evaluated mesh and was not exported",
                info.name
            ));
            continue;
        }
        let spread = (0..elements)
            .flat_map(|c| values[element(c) * width..(element(c) + 1) * width].iter().copied())
            .map(zero_negative)
            .collect();
        out.push(Attribute {
            name,
            width,
            values: spread,
            normalized: info.data_type == "BYTE_COLOR",
        });
    }
    for warning in warnings {
        x.warn(warning);
    }
    Ok(out)
}

fn render_color(engine: &NativeEngine, source: &Source) -> Option<String> {
    let colors = &source.mesh.colors;
    let named = source
        .data
        .and_then(|d| engine.value(d).ok())
        .map(|v| v.string("default_color_attribute").to_owned())
        .filter(|name| colors.iter().any(|c| c.name == *name));
    named.or_else(|| colors.first().map(|c| c.name.clone()))
}

/// The materials of the primitives and the colour sets they read.
struct Choice {
    /// Per material index used by some triangle.
    materials: Vec<(i32, Option<Handle>, Option<Rc<Gathered>>, VcInfo)>,
    sets: Vec<ColorSet>,
    /// The sets each material reads, parallel to `materials`.
    used: Vec<Vec<usize>>,
}

fn manage_colors(x: &mut Exporter<'_>, source: &Source, choice: &mut Choice) {
    let mode = x.o.vertex_color();
    let colors = &source.mesh.colors;
    let has = |name: &str| colors.iter().any(|c| c.name == name);
    let render = render_color(x.engine, source);
    let wanted = x.o.vertex_color_name.clone();
    let mut key: Option<(String, String)> = None;
    for i in 0..choice.materials.len() {
        if mode == VertexColor::None {
            break;
        }
        let (_, _, gathered, info) = &choice.materials[i];
        let mut names = (None, None);
        let add_alpha;
        if info.color_type == ColorSource::None && info.alpha_type == ColorSource::None {
            let unmaterialed = gathered.is_none() && x.o.color_without_material;
            if !(gathered.is_some() && matches!(mode, VertexColor::Active | VertexColor::Name)
                || unmaterialed)
            {
                continue;
            }
            if (gathered.is_some() && mode == VertexColor::Active) || unmaterialed {
                names = (render.clone(), render.clone());
            } else if has(&wanted) {
                names = (Some(wanted.clone()), Some(wanted.clone()));
            }
            add_alpha = true;
        } else if info.color_type == ColorSource::None {
            x.warn("Vertex Color alpha without color is not supported");
            continue;
        } else {
            match mode {
                VertexColor::Name => {
                    if has(&wanted) {
                        names = (Some(wanted.clone()), Some(wanted.clone()));
                    }
                }
                VertexColor::Active => names = (render.clone(), render.clone()),
                _ => {
                    names.0 = match info.color_type {
                        ColorSource::Named => Some(info.color.clone()),
                        ColorSource::Active => render.clone(),
                        ColorSource::None => None,
                    };
                    names.1 = match info.alpha_type {
                        ColorSource::Named => Some(info.alpha.clone()),
                        ColorSource::Active => render.clone(),
                        ColorSource::None => None,
                    };
                }
            }
            add_alpha = names.1.is_some()
                && (matches!(mode, VertexColor::Name | VertexColor::Active)
                    || info.alpha_mode != "OPAQUE");
        }
        let (Some(color), alpha) = names else {
            continue;
        };
        if !has(&color) {
            continue;
        }
        let alpha = alpha.unwrap_or_default();
        let this = (color.clone(), alpha.clone());
        match &key {
            Some(previous) if *previous == this => {
                choice.used[i].push(choice.sets.len().saturating_sub(1));
            }
            Some(_) => {
                x.warn("glTF specification does not allow multiple materials with different Vertex Color");
                key = Some(this);
            }
            None => {
                key = Some(this);
                choice.used[i].push(choice.sets.len());
                choice.sets.push(ColorSet {
                    color,
                    alpha,
                    add_alpha,
                    forced: false,
                });
            }
        }
    }
    if !x.o.all_vertex_colors {
        return;
    }
    let materials = choice.materials.iter().any(|m| m.2.is_some());
    if materials && choice.sets.is_empty() && !colors.is_empty() {
        choice.used.iter_mut().for_each(|u| u.push(0));
        choice.sets.push(ColorSet {
            color: String::new(),
            alpha: String::new(),
            add_alpha: true,
            forced: true,
        });
    }
    if materials || x.o.color_without_material {
        for color in colors {
            if choice.sets.iter().any(|s| !s.forced && s.color == color.name) {
                continue;
            }
            let index = choice.sets.len();
            choice.used.iter_mut().for_each(|u| u.push(index));
            choice.sets.push(ColorSet {
                color: color.name.clone(),
                alpha: color.name.clone(),
                add_alpha: true,
                forced: false,
            });
        }
    }
}

/// The value of one colour set at a corner.
fn color_at(mesh: &Mesh, set: &ColorSet, corner: usize, vertex: usize) -> [f32; 4] {
    if set.forced {
        return [1.0; 4];
    }
    let fetch = |name: &str| {
        let layer = mesh.colors.iter().find(|c| c.name == name)?;
        let at = if layer.domain == MeshDomain::Point {
            vertex
        } else {
            corner
        };
        layer.values.get(at).copied()
    };
    let mut color = fetch(&set.color).unwrap_or([1.0; 4]);
    if set.add_alpha
        && let Some(alpha) = fetch(&set.alpha)
    {
        color[3] = alpha[3];
    }
    color.map(zero_negative)
}

/// The exported values of each corner, laid out as Blender's dot rows.
struct Columns {
    /// (name, width, per corner values, normalized).
    attributes: Vec<Attribute>,
    /// Index of the first morph normal column, one per target.
    morph_normals: usize,
    morph_count: usize,
}

impl Columns {
    /// The bytes that make two corners one vertex, in Blender's field order.
    fn rows(&self, corner_vert: &[usize]) -> (Vec<u8>, usize) {
        let stride = 4 + self.attributes.iter().map(|a| a.width * 4).sum::<usize>();
        let mut rows = vec![0u8; stride * corner_vert.len()];
        let fill = |corner: usize, row: &mut [u8]| {
            row[..4].copy_from_slice(&(corner_vert[corner] as u32).to_le_bytes());
            let mut at = 4;
            for attribute in &self.attributes {
                let width = attribute.width;
                for &value in &attribute.values[corner * width..(corner + 1) * width] {
                    row[at..at + 4].copy_from_slice(&value.to_le_bytes());
                    at += 4;
                }
            }
        };
        if corner_vert.len() > 1 << 14 {
            rows.par_chunks_mut(stride)
                .enumerate()
                .for_each(|(c, row)| fill(c, row));
        } else {
            rows.chunks_mut(stride)
                .enumerate()
                .for_each(|(c, row)| fill(c, row));
        }
        (rows, stride)
    }
}

/// The distinct rows among `corners`: one corner of each, and each corner's index.
/// They are ordered as NumPy orders them in Blender: little-endian 32-bit words
/// from the first (one 64-bit word for two-word rows).
fn unique(rows: &[u8], stride: usize, corners: &[usize]) -> (Vec<usize>, Vec<u32>) {
    let row = |c: usize| &rows[c * stride..(c + 1) * stride];
    let words = |c: usize| row(c).as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w));
    let mut order: Vec<u32> = (0..corners.len() as u32).collect();
    let compare = |a: &u32, b: &u32| {
        let (a, b) = (corners[*a as usize], corners[*b as usize]);
        if stride == 8 {
            words(a).rev().cmp(words(b).rev())
        } else {
            words(a).cmp(words(b))
        }
    };
    if order.len() > 1 << 14 {
        order.par_sort_unstable_by(compare);
    } else {
        order.sort_unstable_by(compare);
    }
    let mut representatives: Vec<usize> = Vec::new();
    let mut indices = vec![0u32; corners.len()];
    for &at in &order {
        let corner = corners[at as usize];
        if representatives.last().is_none_or(|&last| row(last) != row(corner)) {
            representatives.push(corner);
        }
        indices[at as usize] = representatives.len() as u32 - 1;
    }
    (representatives, indices)
}

fn index_accessor(x: &mut Exporter<'_>, indices: &[u32]) -> usize {
    let top = indices.iter().copied().max().unwrap_or(0);
    if top < 65_535 {
        let shorts: Vec<u16> = indices.iter().map(|&i| i as u16).collect();
        x.doc.data(
            bytemuck::cast_slice(&shorts),
            Some(ELEMENT_ARRAY_BUFFER),
            USHORT,
            indices.len(),
            "SCALAR",
        )
    } else {
        x.doc.data(
            bytemuck::cast_slice(indices),
            Some(ELEMENT_ARRAY_BUFFER),
            UINT,
            indices.len(),
            "SCALAR",
        )
    }
}

fn attribute_accessor(x: &mut Exporter<'_>, attribute: &Attribute, corners: &[usize]) -> usize {
    let width = attribute.width;
    let values: Vec<f32> = corners
        .iter()
        .flat_map(|&c| attribute.values[c * width..(c + 1) * width].iter().copied())
        .collect();
    if attribute.normalized {
        let shorts: Vec<u16> = values
            .iter()
            .map(|v| (v.clamp(0.0, 1.0) * 65_535.0 + 0.5) as u16)
            .collect();
        let index = x.doc.data(
            bytemuck::cast_slice(&shorts),
            Some(ARRAY_BUFFER),
            USHORT,
            corners.len(),
            super::doc::vector(width),
        );
        x.doc.accessors[index]["normalized"] = json!(true);
        index
    } else {
        x.doc.floats(&values, width, false, Some(ARRAY_BUFFER))
    }
}

/// Locate the tile of a Blender UV. A tile owns its upper edge only where
/// there is no adjacent tile that would otherwise own that edge.
fn udim_tile(tiles: &HashSet<(i32, i32)>, [x, y]: [f32; 2]) -> Option<(i32, i32)> {
    if !x.is_finite() || !y.is_finite() || !(0.0..=10.0).contains(&x) || !(0.0..=100.0).contains(&y) {
        return None;
    }
    let (u, v) = (x.floor() as i32, y.floor() as i32);
    for (p, q) in [(u, v), (u - 1, v), (u, v - 1), (u - 1, v - 1)] {
        if !tiles.contains(&(p, q)) { continue; }
        let (hi_u, hi_v) = ((p + 1) as f32, (q + 1) as f32);
        if x >= p as f32 && y >= q as f32
            && (x < hi_u || x == hi_u && !tiles.contains(&(p + 1, q)))
            && (y < hi_v || y == hi_v && !tiles.contains(&(p, q + 1)))
        {
            return Some((p, q));
        }
    }
    None
}

fn udim_groups(
    x: &mut Exporter<'_>, gathered: &Gathered, attribute: &mut Attribute, corners: &[usize],
) -> Result<BTreeMap<(i32, i32), Vec<usize>>, CommandError> {
    let Some((_, image)) = gathered.udim.first() else { return Ok(BTreeMap::new()); };
    let tiles: HashSet<(i32, i32)> = x.engine.value(*image)?.list("tiles")
        .filter_map(|t| {
            let t = i32::try_from(t.int("tile_number")).ok()?.checked_sub(1001)?;
            (0..=999).contains(&t).then_some((t % 10, t / 10))
        }).collect();
    let classify = |c| {
        let at: usize = c * 2;
        udim_tile(&tiles, [attribute.values[at], 1.0 - attribute.values[at + 1]])
    };
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    // Blender selects the primitive by each triangle's first corner.
    for &[a, b, c] in corners.as_chunks::<3>().0 {
        if let Some(tile) = classify(a) {
            groups.entry(tile).or_default().extend([a, b, c]);
        }
    }
    let mut shifted = HashSet::new();
    for &corner in corners {
        if shifted.insert(corner)
            && let Some((u, v)) = udim_tile(&tiles, [
                attribute.values[corner * 2], 1.0 - attribute.values[corner * 2 + 1],
            ])
        {
            attribute.values[corner * 2] = zero_negative(attribute.values[corner * 2] - u as f32);
            attribute.values[corner * 2 + 1] = zero_negative(attribute.values[corner * 2 + 1] + v as f32);
        }
    }
    Ok(groups)
}

fn build(
    x: &mut Exporter<'_>,
    source: &Source,
    object: Handle,
    skin: Option<&Skin>,
) -> Result<Option<Built>, CommandError> {
    let mesh = &*source.mesh;
    let vertex_count = mesh.positions.len();
    if vertex_count == 0 {
        return Ok(None);
    }
    let yup = x.o.yup;
    let corner_vert: Vec<usize> = mesh.corner_verts.iter().map(|&v| v as usize).collect();
    let corners = corner_vert.len();
    let mut face_of = vec![0usize; corners];
    for (face, range) in mesh.face_offsets.windows(2).enumerate() {
        face_of[range[0] as usize..range[1] as usize].fill(face);
    }

    // Shape keys survive only on unmodified geometry.
    let keys = match source.data {
        Some(data) if x.o.morph && !source.modified => {
            ba_blend::shape::shape_keys(x.engine.value(data)?)
                .map_err(|e| failed(format!("glTF shape keys: {e}")))?
        }
        _ => None,
    };
    let keys: Option<_> = keys.filter(|k| {
        k.blocks
            .first()
            .is_some_and(|b| b.positions.len() == vertex_count)
    });
    let exported: Vec<usize> = keys.as_ref().map_or_else(Vec::new, |k| {
        (1..k.blocks.len())
            .filter(|&i| {
                let block = &k.blocks[i];
                !block.muted && block.relative != i && block.positions.len() == vertex_count
            })
            .collect()
    });
    let basis: &[[f32; 3]] = match &keys {
        Some(k) if !exported.is_empty() => {
            let relative = k.blocks[exported[0]].relative;
            k.blocks
                .get(relative)
                .map_or(&mesh.positions[..], |b| &b.positions[..])
        }
        _ => &mesh.positions,
    };

    // Skinned geometry is written in world space.
    let world = x.world(object)?;
    let (place, normal_matrix, tangent_rotation) = match skin {
        Some(skin) => {
            let apply = inverse(skin.armature_world) * world;
            let normals = Mat3::from_mat4(skin.armature_world)
                * Mat3::from_mat4(apply).inverse().transpose();
            let (_, rotation, _) = tree::decompose(apply);
            let flipped = Mat3::from_mat4(apply).determinant() < 0.0;
            (
                Some(world),
                Some(normals),
                Some((Quat::from_array(rotation.to_array()), flipped)),
            )
        }
        None => (None, None, None),
    };
    let placed = |p: [f32; 3]| -> Vec3 {
        let p = Vec3::from_array(p);
        place.map_or(p, |m| m.transform_point3(p))
    };
    let locations: Vec<Vec3> = basis.iter().map(|&p| placed(p)).collect();
    let positions: Vec<[f32; 3]> = locations.iter().map(|&p| swizzle(p, yup)).collect();

    // Normals, per corner.
    let use_normals = x.o.normals && corners > 0;
    let transform_normals = |values: Vec<[f32; 3]>| -> Vec<Vec3> {
        values
            .into_iter()
            .map(|n| {
                let n = Vec3::from_array(n.map(round4)).normalize_or_zero();
                let n = match normal_matrix {
                    Some(m) => (m * n).normalize_or_zero(),
                    None => n,
                };
                unit_or_up(n)
            })
            .collect()
    };
    let morph_normals = use_normals && x.o.morph_normal && !exported.is_empty();
    let base_normals = if use_normals {
        let raw = match (&keys, exported.is_empty()) {
            (Some(_), false) if morph_normals => {
                let mut copy = mesh.clone();
                copy.positions = basis.to_vec().into();
                copy.normals = Default::default();
                corner_normals(&copy)?
            }
            _ => corner_normals(mesh)?,
        };
        transform_normals(raw)
    } else {
        Vec::new()
    };

    let mut targets = Vec::new();
    if let Some(keys) = &keys {
        for &i in &exported {
            let block = &keys.blocks[i];
            let deltas = block
                .positions
                .iter()
                .zip(&locations)
                .map(|(&p, &base)| {
                    let delta = placed(p) - base;
                    let delta = Vec3::from_array(delta.to_array().map(|v| {
                        if v.is_nan() { 0.0 } else { v }
                    }));
                    swizzle(delta, yup)
                })
                .collect();
            let normals = if morph_normals {
                let mut copy = mesh.clone();
                copy.positions = block.positions.clone().into();
                copy.normals = Default::default();
                let raw = transform_normals(corner_normals(&copy)?);
                Some(
                    raw.iter()
                        .zip(&base_normals)
                        .map(|(&n, &base)| swizzle(n - base, yup).map(zero_negative))
                        .collect::<Vec<_>>(),
                )
            } else {
                None
            };
            targets.push(Target {
                name: block.name.clone(),
                value: block.value,
                positions: deltas,
                normals,
            });
        }
    }

    // Columns in the order of Blender's dot fields.
    let mut columns = Columns {
        attributes: custom_attributes(x, source, &corner_vert, &face_of)?,
        morph_normals: 0,
        morph_count: 0,
    };
    let flat3 = |values: &[[f32; 3]]| values.as_flattened().to_vec();
    if use_normals {
        let normals: Vec<[f32; 3]> = base_normals
            .iter()
            .map(|&n| swizzle(n, yup).map(zero_negative))
            .collect();
        columns.attributes.push(Attribute {
            name: "NORMAL".into(),
            width: 3,
            values: flat3(&normals),
            normalized: false,
        });
    }
    let layers = uv_layers(mesh);
    let flipped_uv = |values: &[[f32; 2]]| -> Vec<f32> {
        values
            .iter()
            .flat_map(|uv| [zero_negative(uv[0]), zero_negative(1.0 - uv[1])])
            .collect()
    };
    let texcoords = if x.o.texcoords { layers.len() } else { 0 };
    for (i, (_, values)) in layers.iter().take(texcoords).enumerate() {
        columns.attributes.push(Attribute {
            name: format!("TEXCOORD_{i}"),
            width: 2,
            values: flipped_uv(values),
            normalized: false,
        });
    }
    let render = render_uv(x.engine, source.data, &layers);
    if x.o.tangents && use_normals && !layers.is_empty() {
        let (name, values) = layers[render.min(layers.len() - 1)];
        match ba_core::dom::apimesh::corner_tangents(
            &mesh.positions,
            bytemuck::cast_slice(&mesh.face_offsets),
            bytemuck::cast_slice(&mesh.corner_verts),
            &corner_normals(mesh)?,
            values,
        ) {
            Ok(tangents) => {
                let values = tangents
                    .into_iter()
                    .flat_map(|t| {
                        let mut tangent = Vec3::new(round4(t[0]), round4(t[1]), round4(t[2]));
                        let mut sign = t[3];
                        if let Some((rotation, flipped)) = tangent_rotation {
                            tangent = (rotation * tangent).normalize_or_zero();
                            tangent = Vec3::from_array(tangent.to_array().map(round4));
                            if flipped {
                                sign = -sign;
                            }
                        }
                        let t = swizzle(tangent, yup).map(zero_negative);
                        [t[0], t[1], t[2], sign]
                    })
                    .collect();
                columns.attributes.push(Attribute {
                    name: "TANGENT".into(),
                    width: 4,
                    values,
                    normalized: false,
                });
            }
            Err(error) => x.warn(format!(
                "could not compute tangents from UV map '{name}': {}",
                error.message
            )),
        }
    }
    columns.morph_normals = columns.attributes.len();
    for target in &targets {
        if let Some(normals) = &target.normals {
            columns.attributes.push(Attribute {
                name: "MORPH_NORMAL".into(),
                width: 3,
                values: flat3(normals),
                normalized: false,
            });
            columns.morph_count += 1;
        }
    }

    // Triangles by material index.
    let triangles = ba_core::dom::api_mesh_triangles(mesh)?;
    let mut by_material: std::collections::BTreeMap<i32, Vec<usize>> = Default::default();
    for &(tri, face) in &triangles {
        let index = if x.o.materials() == Materials::None {
            -1
        } else {
            mesh.material_indices.get(face).copied().unwrap_or(0)
        };
        by_material.entry(index).or_default().extend(tri);
    }

    // Materials and vertex colours.
    let mut choice = Choice {
        materials: Vec::new(),
        sets: Vec::new(),
        used: Vec::new(),
    };
    for &index in by_material.keys() {
        let material = usize::try_from(index)
            .ok()
            .filter(|_| matches!(x.o.materials(), Materials::Export | Materials::Viewport))
            .and_then(|i| source.slots.get(i).or_else(|| source.slots.last()))
            .copied()
            .flatten();
        let gathered = match material {
            Some(material) => material::gather(x, material)?,
            None => None,
        };
        let info = match &gathered {
            Some(g) => g.vc.clone(),
            None if x.o.color_without_material => VcInfo {
                color_type: ColorSource::Active,
                alpha_type: ColorSource::Active,
                alpha_mode: "BLEND",
                ..VcInfo::default()
            },
            None => VcInfo::default(),
        };
        choice.materials.push((index, material, gathered, info));
        choice.used.push(Vec::new());
    }
    manage_colors(x, source, &mut choice);

    // Attribute UV maps a material names that are not UV layers.
    let mut extra_uv: Vec<(String, usize)> = Vec::new();
    for (_, _, gathered, _) in &choice.materials {
        let Some(gathered) = gathered else { continue };
        for (_, uv) in &gathered.uv {
            let UvRef::Named(name) = uv else { continue };
            if layers.iter().any(|(n, _)| n == name) || extra_uv.iter().any(|(n, _)| n == name) {
                continue;
            }
            let Some(data) = source.data else { continue };
            let found = x
                .engine
                .mesh_attributes(data)?
                .into_iter()
                .find(|a| a.name == *name && matches!(a.domain, "POINT" | "CORNER"));
            let Some(found) = found else { continue };
            let value = x.engine.value(data)?;
            let Some(MeshAttributeColumn::Floats(values)) =
                NativeEngine::mesh_attribute_column(value, name)?
            else {
                continue;
            };
            let width = values.len() / found.len.max(1);
            let element = |c: usize| if found.domain == "POINT" { corner_vert[c] } else { c };
            if width < 2 || (0..corners).any(|c| element(c) >= found.len) {
                continue;
            }
            let pairs: Vec<[f32; 2]> = (0..corners)
                .map(|c| [values[element(c) * width], values[element(c) * width + 1]])
                .collect();
            let index = texcoords + extra_uv.len();
            columns.attributes.push(Attribute {
                name: format!("TEXCOORD_{index}"),
                width: 2,
                values: flipped_uv(&pairs),
                normalized: false,
            });
            extra_uv.push((name.clone(), index));
        }
    }

    // Colour columns: white wherever a material does not read the set.
    let mut set_of_corner = vec![0usize; corners];
    for (position, (_, list)) in by_material.iter().enumerate() {
        for &c in list {
            set_of_corner[c] = position;
        }
    }
    for (set_index, set) in choice.sets.iter().enumerate() {
        let width = if set.add_alpha { 4 } else { 3 };
        let mut values = Vec::with_capacity(corners * width);
        for c in 0..corners {
            let reads = choice
                .used
                .get(set_of_corner[c])
                .is_some_and(|u| u.contains(&set_index));
            let color = if reads {
                color_at(mesh, set, c, corner_vert[c])
            } else {
                [1.0; 4]
            };
            values.extend_from_slice(&color[..width]);
        }
        columns.attributes.push(Attribute {
            name: format!("COLOR_{set_index}"),
            width,
            values,
            normalized: set.add_alpha,
        });
    }

    let uv_index = |uv: &UvRef| -> usize {
        match uv {
            UvRef::Render => render,
            UvRef::Named(name) => layers.iter().position(|(n, _)| n == name)
                .or_else(|| extra_uv.iter().find(|(n, _)| n == name).map(|e| e.1))
                .unwrap_or(render),
        }
    };
    let mut groups = Vec::new();
    for (position, (&index, list)) in by_material.iter().enumerate() {
        let udim = choice.materials[position].2.as_ref()
            .and_then(|g| g.udim.first().map(|(uv, _)| (g, uv_index(uv))));
        if let Some((g, channel)) = udim {
            let name = format!("TEXCOORD_{channel}");
            if let Some(attr) = columns.attributes.iter_mut().find(|a| a.name == name)
                && g.udim.iter().all(|(uv, _)| uv_index(uv) == channel)
            {
                groups.extend(udim_groups(x, g, attr, list)?.into_iter()
                    .map(|((u, v), list)| (position, index, Cow::Owned(list), Some((1001 + u + 10 * v) as u32))));
                continue;
            }
            x.warn("UDIM textures in one material must use the same exported UV map");
        }
        groups.push((position, index, Cow::Borrowed(list.as_slice()), None));
    }

    let influence = skin
        .filter(|_| x.o.skins)
        .map(|skin| influences(mesh, &skin.joints));
    let (rows, stride) = columns.rows(&corner_vert);
    let shared = x.o.shared_accessors;
    let mut primitives = Vec::new();
    let all: Vec<usize> = if shared { groups.iter().flat_map(|g| g.2.iter().copied()).collect() } else { Vec::new() };
    let shared_data = if shared && !all.is_empty() {
        let (representatives, indices) = unique(&rows, stride, &all);
        let (attributes, morph) = write_vertices(
            x,
            &columns,
            &positions,
            &corner_vert,
            &representatives,
            &targets,
            influence.as_ref(),
        );
        Some((attributes, morph, indices))
    } else {
        None
    };
    let mut offset = 0;
    for (position, index, list, tile) in groups {
        if list.is_empty() {
            continue;
        }
        let (attributes, morph, accessor) = match &shared_data {
            Some((attributes, morph, indices)) => {
                let accessor = index_accessor(x, &indices[offset..offset + list.len()]);
                offset += list.len();
                (attributes.clone(), morph.clone(), accessor)
            }
            None => {
                let (representatives, indices) = unique(&rows, stride, &list);
                let (attributes, morph) = write_vertices(
                    x,
                    &columns,
                    &positions,
                    &corner_vert,
                    &representatives,
                    &targets,
                    influence.as_ref(),
                );
                (attributes, morph, index_accessor(x, &indices))
            }
        };
        let mut primitive = Map::new();
        primitive.insert("attributes".into(), Value::Object(attributes));
        primitive.insert("indices".into(), json!(accessor));
        let (_, material, gathered, _) = &choice.materials[position];
        debug_assert_eq!(choice.materials[position].0, index);
        let coords = |g: &Gathered| -> Vec<u32> {
            g.uv.iter().map(|(_, uv)| uv_index(uv) as u32).collect()
        };
        if let (Some(material), Some(gathered)) = (material, gathered) {
            let tiled = match tile { Some(tile) => material::gather_tile(x, *material, tile)?, None => None };
            let gathered = tiled.as_ref().unwrap_or(gathered);
            let index = material::place(x, *material, gathered, coords(gathered));
            primitive.insert("material".into(), json!(index));
        }
        if !morph.is_empty() {
            primitive.insert("targets".into(), Value::Array(morph));
        }
        if let Some(variants) = super::nodes::variant_mappings(x, source.data, index, &coords)? {
            primitive.insert("extensions".into(), json!({"KHR_materials_variants": variants}));
        }
        primitives.push(Value::Object(primitive));
    }

    // Loose edges and points.
    let mut in_edge = vec![false; vertex_count];
    let mut used_edge = vec![false; mesh.edges.len()];
    for &e in &mesh.corner_edges {
        if let Some(used) = used_edge.get_mut(e as usize) {
            *used = true;
        }
    }
    let mut loose_edges = Vec::new();
    for (e, edge) in mesh.edges.iter().enumerate() {
        for &v in edge {
            in_edge[v as usize] = true;
        }
        if !used_edge[e] {
            loose_edges.extend(edge.map(|v| v as usize));
        }
    }
    let loose_points: Vec<usize> = (0..vertex_count).filter(|&v| !in_edge[v]).collect();
    for (wanted, vertices, mode) in [
        (x.o.loose_edges, &loose_edges, 1u32),
        (x.o.loose_points, &loose_points, 0),
    ] {
        if !wanted || vertices.is_empty() {
            continue;
        }
        primitives.push(loose_primitive(
            x,
            source,
            &positions,
            &choice.sets,
            &targets,
            influence.as_ref(),
            vertices,
            mode,
        )?);
    }
    if primitives.is_empty() {
        return Ok(None);
    }

    let mut json = Map::new();
    let mut extras = source
        .data
        .and_then(|d| x.extras(d))
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if !targets.is_empty() {
        extras.insert(
            "targetNames".into(),
            json!(targets.iter().map(|t| &t.name).collect::<Vec<_>>()),
        );
    }
    if !extras.is_empty() {
        json.insert("extras".into(), Value::Object(extras));
    }
    json.insert("name".into(), json!(source.name));
    json.insert("primitives".into(), Value::Array(primitives));
    if !targets.is_empty() {
        json.insert(
            "weights".into(),
            json!(targets.iter().map(|t| t.value).collect::<Vec<_>>()),
        );
    }
    let index = x.doc.meshes.len();
    x.doc.meshes.push(Value::Object(json));
    x.mesh_shape_keys
        .insert(index, targets.iter().map(|t| t.name.clone()).collect());
    Ok(Some(Built {
        mesh: index,
        neutral_bone: influence.is_some_and(|i| i.neutral),
    }))
}

/// The vertex accessors of one set of representative corners.
fn write_vertices(
    x: &mut Exporter<'_>,
    columns: &Columns,
    positions: &[[f32; 3]],
    corner_vert: &[usize],
    corners: &[usize],
    targets: &[Target],
    influence: Option<&Influences>,
) -> (Map<String, Value>, Vec<Value>) {
    let vertices: Vec<u32> = corners.iter().map(|&c| corner_vert[c] as u32).collect();
    let mut attributes = Map::new();
    let points: Vec<[f32; 3]> = vertices.iter().map(|&v| positions[v as usize]).collect();
    let index = x
        .doc
        .floats(points.as_flattened(), 3, true, Some(ARRAY_BUFFER));
    attributes.insert("POSITION".into(), json!(index));
    for attribute in &columns.attributes {
        if attribute.name == "MORPH_NORMAL" {
            continue;
        }
        let index = attribute_accessor(x, attribute, corners);
        attributes.insert(attribute.name.clone(), json!(index));
    }
    if let Some(influence) = influence {
        skin_attributes(x, influence, &vertices, &mut attributes);
    }
    let mut morph = Vec::with_capacity(targets.len());
    let mut normal_column = columns.morph_normals;
    for target in targets {
        let mut entry = Map::new();
        let rows: Vec<[f32; 3]> = vertices
            .iter()
            .map(|&v| target.positions[v as usize])
            .collect();
        let index = x.doc.target_rows(
            &rows,
            true,
            x.o.sparse_shape_keys,
            x.o.omit_sparse_shape_keys,
        );
        entry.insert("POSITION".into(), json!(index));
        if target.normals.is_some() && normal_column < columns.morph_normals + columns.morph_count {
            let column = &columns.attributes[normal_column];
            normal_column += 1;
            let rows: Vec<[f32; 3]> = corners
                .iter()
                .map(|&c| {
                    [
                        column.values[c * 3],
                        column.values[c * 3 + 1],
                        column.values[c * 3 + 2],
                    ]
                })
                .collect();
            let index = x.doc.target_rows(
                &rows,
                false,
                x.o.sparse_shape_keys,
                x.o.omit_sparse_shape_keys,
            );
            entry.insert("NORMAL".into(), json!(index));
            if x.o.tangents && x.o.morph_tangent {
                if let Some(deltas) = morph_tangents(columns, corners, &rows) {
                    let index = x.doc.target_rows(
                        &deltas,
                        false,
                        x.o.sparse_shape_keys,
                        x.o.omit_sparse_shape_keys,
                    );
                    entry.insert("TANGENT".into(), json!(index));
                }
            }
        }
        morph.push(Value::Object(entry));
    }
    (attributes, morph)
}

/// Each tangent turned as its normal turns, as a delta.
fn morph_tangents(columns: &Columns, corners: &[usize], normal_deltas: &[[f32; 3]]) -> Option<Vec<[f32; 3]>> {
    let find = |name: &str| columns.attributes.iter().find(|a| a.name == name);
    let normals = find("NORMAL")?;
    let tangents = find("TANGENT")?;
    Some(
        corners
            .iter()
            .zip(normal_deltas)
            .map(|(&c, &delta)| {
                let n = Vec3::from_slice(&normals.values[c * 3..c * 3 + 3]);
                let morphed = n + Vec3::from_array(delta);
                let t = Vec3::from_slice(&tangents.values[c * 4..c * 4 + 3]);
                let rotation = Quat::from_rotation_arc(
                    morphed.normalize_or_zero(),
                    n.normalize_or_zero(),
                );
                (rotation * t - t).to_array()
            })
            .collect(),
    )
}

#[allow(clippy::too_many_arguments)]
fn loose_primitive(
    x: &mut Exporter<'_>,
    source: &Source,
    positions: &[[f32; 3]],
    sets: &[ColorSet],
    targets: &[Target],
    influence: Option<&Influences>,
    vertices: &[usize],
    mode: u32,
) -> Result<Value, CommandError> {
    let mesh = &*source.mesh;
    let identity: Vec<usize> = (0..mesh.positions.len()).collect();
    // Point-domain data only: there are no corners here.
    let mut columns = Columns {
        attributes: Vec::new(),
        morph_normals: 0,
        morph_count: 0,
    };
    for (set_index, set) in sets.iter().enumerate() {
        let point = set.forced
            || mesh
                .colors
                .iter()
                .any(|c| c.name == set.color && c.domain == MeshDomain::Point);
        if !point {
            continue;
        }
        let width = if set.add_alpha { 4 } else { 3 };
        columns.attributes.push(Attribute {
            name: format!("COLOR_{set_index}"),
            width,
            values: identity
                .iter()
                .flat_map(|&v| color_at(mesh, set, v, v).into_iter().take(width))
                .collect(),
            normalized: set.add_alpha,
        });
    }
    let (rows, stride) = columns.rows(&identity);
    let (representatives, indices) = unique(&rows, stride, vertices);
    let (attributes, morph) = write_vertices(
        x,
        &columns,
        positions,
        &identity,
        &representatives,
        targets,
        influence,
    );
    let mut primitive = Map::new();
    primitive.insert("attributes".into(), Value::Object(attributes));
    primitive.insert("indices".into(), json!(index_accessor(x, &indices)));
    primitive.insert("mode".into(), json!(mode));
    if !morph.is_empty() {
        primitive.insert("targets".into(), Value::Array(morph));
    }
    Ok(Value::Object(primitive))
}

fn point_cloud(x: &mut Exporter<'_>, object: usize) -> Result<Option<Built>, CommandError> {
    if !x.o.point_clouds {
        return Ok(None);
    }
    use ba_blend::mesh::{ATTR_BYTE_COLOR, ATTR_FLOAT, ATTR_FLOAT3, ATTR_FLOAT_COLOR};
    let info = &x.tree.infos[object];
    let Some(data) = info.data else { return Ok(None) };
    let slot = x.engine.material_slots(info.handle)?.first().copied().flatten();
    let key = Key { data: data.old(), object: 0, materials: vec![slot.map_or(0, Handle::old)] };
    if let Some(&mesh) = x.meshes.get(&key) {
        return Ok(mesh.map(|mesh| Built { mesh, neutral_bone: false }));
    }
    let gathered = match slot {
        Some(mat) => material::gather(x, mat)?,
        None => None,
    };
    let file = x.engine.document();
    let value = x.engine.value(data)?;
    if value.int("type") != 0 {
        return Ok(None);
    }
    let count = usize::try_from(value.int("totpoint")).unwrap_or(0);
    let Some(layers) = ba_blend::strands::stored_attributes(file, data.old()).filter(|_| count != 0) else {
        return Ok(None);
    };
    let color = gathered.as_ref().and_then(|mat| match x.o.vertex_color() {
        VertexColor::Name if mat.vc.color_type != ColorSource::None || mat.vc.alpha_type == ColorSource::None => {
            Some(x.o.vertex_color_name.as_str())
        }
        VertexColor::Material if mat.vc.color_type == ColorSource::Named => Some(mat.vc.color.as_str()),
        _ => None,
    });
    let endian = file.header().endian;
    let mut attributes = Map::new();
    for layer in &layers {
        if layer.domain != 0 {
            continue;
        }
        let (semantic, position) = match layer.name.as_str() {
            "position" if layer.data_type == ATTR_FLOAT3 => ("POSITION", true),
            "radius" if layer.data_type == ATTR_FLOAT => ("_RADIUS", false),
            name if x.o.attributes && name.starts_with('_') => (name, false),
            _ => continue,
        };
        let Some((width, mut values)) = point_attribute(layer, count, endian) else { continue };
        if position {
            for p in values.chunks_exact_mut(3) {
                let [_, y, z] = [p[0], p[1], p[2]];
                p[1] = z;
                p[2] = -y;
            }
        }
        let index = if layer.data_type == ATTR_BYTE_COLOR {
            let shorts: Vec<u16> = values.into_iter().map(|v| (v * 65_535. + 0.5) as u16).collect();
            let index = x.doc.data(bytemuck::cast_slice(&shorts), Some(ARRAY_BUFFER), USHORT, count, "VEC4");
            x.doc.accessors[index]["normalized"] = json!(true);
            index
        } else {
            x.doc.floats(&values, width, position, Some(ARRAY_BUFFER))
        };
        attributes.insert(semantic.to_owned(), json!(index));
    }
    if !attributes.contains_key("POSITION") {
        return Ok(None);
    }
    if let Some(layer) = color.and_then(|name| layers.iter().find(|l| {
        l.name == name && l.domain == 0 && matches!(l.data_type, ATTR_BYTE_COLOR | ATTR_FLOAT_COLOR)
    })) && let Some((_, values)) = point_attribute(layer, count, endian) {
        let index = x.doc.floats(&values, 4, false, Some(ARRAY_BUFFER));
        attributes.insert("COLOR_0".into(), json!(index));
    }
    let mut primitive = json!({"attributes": attributes, "mode": 0});
    if let (Some(slot), Some(gathered)) = (slot, gathered) {
        primitive["material"] = json!(material::place(x, slot, &gathered, Vec::new()));
    }
    let mut json = json!({"name": x.id_name(data), "primitives": [primitive]});
    if let Some(extras) = x.extras(data) {
        json["extras"] = extras;
    }
    let index = x.doc.meshes.len();
    x.doc.meshes.push(json);
    x.meshes.insert(key, Some(index));
    Ok(Some(Built { mesh: index, neutral_bone: false }))
}

fn point_attribute(
    layer: &ba_blend::strands::StoredAttribute<'_>,
    count: usize,
    endian: ba_blend::Endian,
) -> Option<(usize, Vec<f32>)> {
    use ba_blend::mesh::*;
    let width = match layer.data_type {
        ATTR_BOOL | ATTR_INT8 | ATTR_INT32 | ATTR_FLOAT => 1,
        ATTR_FLOAT2 => 2,
        ATTR_FLOAT3 => 3,
        ATTR_BYTE_COLOR | ATTR_FLOAT_COLOR | ATTR_QUATERNION | ATTR_FLOAT4 => 4,
        ATTR_FLOAT4X4 => 16,
        _ => return None,
    };
    let stride = attribute_stride(layer.data_type)?;
    let elements = if layer.single { 1 } else { count };
    if layer.bytes.len() < elements.checked_mul(stride)? {
        return None;
    }
    let mut values = Vec::with_capacity(count.checked_mul(width)?);
    for i in 0..count {
        let start = if layer.single { 0 } else { i * stride };
        let row = &layer.bytes[start..start + stride];
        match layer.data_type {
            ATTR_BOOL => values.push(f32::from(u8::from(row[0] != 0))),
            ATTR_INT8 => values.push(f32::from(row[0] as i8)),
            ATTR_INT32 => values.push(endian.u32(row.try_into().ok()?) as i32 as f32),
            ATTR_BYTE_COLOR => {
                for (index, &byte) in row.iter().enumerate() {
                    let c = f32::from(byte) / 255.;
                    values.push(if index == 3 { c } else if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) });
                }
            }
            _ => values.extend(row.as_chunks::<4>().0.iter().map(|&b| f32::from_bits(endian.u32(b)))),
        }
    }
    Some((width, values))
}
