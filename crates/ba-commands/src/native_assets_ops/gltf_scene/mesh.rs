//! `io_scene_gltf2/blender/imp/mesh.py`: the primitives of one glTF mesh as one
//! Blender mesh, skinned into the armature's bind pose.
use super::super::model::VariantMapping;
use super::super::scene::id_name;
use super::{Doc, Import, Shading, material};
use ba_core::dom::{
    Handle, Kind, MeshAttributeDomain as Domain, MeshAttributeType as Type, MeshAttributeValues as Values,
    Result as DomResult, ShimError, mesh::MeshGeometry,
};
use glam::{Mat3, Mat4, Vec3, Vec4};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const UV_MAX: usize = 8;
const COLOR_MAX: usize = 8;

/// The key name of each morph target, `None` for one that moves no position.
pub(super) fn shape_key_names(doc: &Doc, pymesh: &Value) -> Vec<Option<String>> {
    let primitives = pymesh["primitives"].as_array().map_or(&[][..], Vec::as_slice);
    let mut used: HashSet<String> = HashSet::from(["Basis".to_owned()]);
    let Some(targets) = primitives.iter()
        .filter_map(|p| p["targets"].as_array())
        .find(|t| !t.is_empty())
    else {
        return Vec::new();
    };
    (0..targets.len())
        .map(|sk| {
            if !primitives.iter().any(|p| p["targets"][sk]["POSITION"].is_u64()) {
                return None;
            }
            let given = &pymesh["extras"]["targetNames"][sk];
            let name = given.as_str().map(str::to_owned)
                .or_else(|| (!given.is_null()).then(|| given.to_string()))
                .filter(|n| !n.is_empty())
                .or_else(|| {
                    let accessor = primitives[0]["targets"][sk]["POSITION"].as_u64()?;
                    doc.json["accessors"][accessor as usize]["name"].as_str().map(str::to_owned)
                })
                .unwrap_or_else(|| format!("target_{sk}"));
            let mut unique = name.clone();
            let mut number = 0;
            while used.contains(&unique) {
                number += 1;
                unique = format!("{name}.{number:03}");
            }
            used.insert(unique.clone());
            Some(unique)
        })
        .collect()
}

struct Custom {
    name: String,
    component: u64,
    width: usize,
    values: Vec<f32>,
}

#[derive(Default)]
struct Data {
    locs: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    joints: Vec<Vec<[u32; 4]>>,
    weights: Vec<Vec<[f32; 4]>>,
    keys: Vec<Vec<[f32; 3]>>,
    loops: Vec<u32>,
    edges: Vec<u32>,
    uvs: Vec<Vec<[f32; 2]>>,
    /// Per loop, or per vertex for a set with point or line colours.
    colors: Vec<Vec<[f32; 4]>>,
    point_color: Vec<bool>,
    custom: Vec<Custom>,
    /// Number of unique points contributed by each POINTS primitive.
    point_counts: Vec<(usize, usize)>,
    /// Faces each primitive contributes.
    faces: Vec<usize>,
}

fn attribute(primitive: &Value, name: &str) -> Option<usize> {
    primitive["attributes"][name].as_u64().map(|v| v as usize)
}

fn triangles(mode: u64, indices: &[u32]) -> Vec<u32> {
    match mode {
        4 => indices[..indices.len() / 3 * 3].to_vec(),
        5 => indices.windows(3).enumerate()
            .flat_map(|(i, t)| if i % 2 == 0 { [t[0], t[1], t[2]] } else { [t[0], t[2], t[1]] })
            .collect(),
        _ => indices.windows(2).skip(1).flat_map(|t| [indices[0], t[0], t[1]]).collect(),
    }
}

fn lines(mode: u64, indices: &[u32]) -> Vec<u32> {
    match mode {
        1 => indices[..indices.len() / 2 * 2].to_vec(),
        2 => {
            let mut out: Vec<u32> = indices.windows(2).flatten().copied().collect();
            if let (Some(&first), Some(&last)) = (indices.first(), indices.last()) {
                out.extend([last, first]);
            }
            out
        }
        _ => indices.windows(2).flatten().copied().collect(),
    }
}

fn gather(
    import: &Import, primitives: &[Value], skinned: bool, keys: &[Option<String>], point_cloud: bool,
) -> Result<Data, String> {
    let doc = &import.doc;
    let normals_wanted = !point_cloud && import.options.shading == Shading::Normals;
    let mut data = Data::default();
    let present: Vec<&Value> = primitives.iter().filter(|p| attribute(p, "POSITION").is_some()).collect();
    let has_normals = normals_wanted && present.iter().any(|p| attribute(p, "NORMAL").is_some());
    let sets = |p: &Value, prefix: &str, max: usize| {
        (0..max).take_while(|i| attribute(p, &format!("{prefix}_{i}")).is_some()).count()
    };
    let num_joints = if skinned {
        present.iter()
            .map(|p| (0..).take_while(|i| {
                attribute(p, &format!("JOINTS_{i}")).is_some() && attribute(p, &format!("WEIGHTS_{i}")).is_some()
            }).count())
            .max().unwrap_or(0)
    } else {
        0
    };
    let num_uvs = if point_cloud { 0 } else { present.iter().map(|p| sets(p, "TEXCOORD", UV_MAX)).max().unwrap_or(0) };
    let num_colors = if point_cloud { 0 } else { present.iter().map(|p| sets(p, "COLOR", COLOR_MAX)).max().unwrap_or(0) };
    for p in &present {
        for (name, accessor) in p["attributes"].as_object().into_iter().flatten() {
            if (name.starts_with('_') || name.starts_with("KHR_") || point_cloud && name.starts_with("COLOR_"))
                && !data.custom.iter().any(|c| &c.name == name)
            {
                let accessor = &doc.json["accessors"][accessor.as_u64().unwrap_or(0) as usize];
                let width = match accessor["type"].as_str() {
                    Some("SCALAR") => 1,
                    Some("VEC2") => 2,
                    Some("VEC3") => 3,
                    Some("MAT4") => 16,
                    _ => 4,
                };
                data.custom.push(Custom {
                    name: name.clone(),
                    component: accessor["componentType"].as_u64().unwrap_or(0),
                    width,
                    values: Vec::new(),
                });
            }
        }
    }
    data.joints = vec![Vec::new(); num_joints];
    data.weights = vec![Vec::new(); num_joints];
    data.uvs = vec![Vec::new(); num_uvs];
    data.colors = vec![Vec::new(); num_colors];
    data.point_color = (0..num_colors)
        .map(|i| {
            let name = format!("COLOR_{i}");
            primitives.iter().any(|p| {
                !matches!(p["mode"].as_u64(), None | Some(4..=6))
                    && p["attributes"].as_object().is_some_and(|a| a.keys().any(|k| k.contains(&name)))
            })
        })
        .collect();
    data.keys = vec![Vec::new(); keys.iter().flatten().count()];

    for (primitive_index, primitive) in primitives.iter().enumerate() {
        #[cfg(feature = "script")]
        if crate::native_script_ops::budget_expired() {
            return Err("import timed out (timeout_ms budget exceeded)".into());
        }
        let Some(position) = attribute(primitive, "POSITION") else {
            data.faces.push(0);
            continue;
        };
        let base = u32::try_from(data.locs.len()).map_err(|_| "a mesh has too many vertices")?;
        let positions = doc.accessor(position)?;
        let count = positions.count();
        let indices = match primitive["indices"].as_u64() {
            Some(accessor) => doc.indices(accessor as usize)?,
            None => (0..count as u32).collect(),
        };
        if indices.iter().any(|&i| i as usize >= count) {
            return Err("a primitive indexes a vertex it has not got".into());
        }
        let mode = primitive["mode"].as_u64().unwrap_or(4);
        let (indices, is_edges, is_tris) = match mode {
            0 => (indices, false, false),
            1..=3 => (lines(mode, &indices), true, false),
            4..=6 => (triangles(mode, &indices), false, true),
            _ => return Err(format!("primitive mode {mode} is not implemented")),
        };
        // One vertex per index used, in index order.
        let mut slot = vec![u32::MAX; count];
        for &i in &indices {
            slot[i as usize] = 0;
        }
        let mut unique = Vec::new();
        for (i, s) in slot.iter_mut().enumerate() {
            if *s == 0 {
                *s = base + unique.len() as u32;
                unique.push(i);
            }
        }
        if mode == 0 {
            data.point_counts.push((primitive_index, unique.len()));
        }
        let read = |accessor: usize, what: &str| {
            let out = doc.accessor(accessor)?;
            if out.count() < count {
                return Err(format!("{what} has fewer elements than POSITION"));
            }
            Ok::<_, String>(out)
        };
        data.locs.extend(unique.iter().map(|&i| positions.array::<3>(i)));
        if has_normals {
            match attribute(primitive, "NORMAL") {
                Some(accessor) => {
                    let normals = read(accessor, "NORMAL")?;
                    data.normals.extend(unique.iter().map(|&i| normals.array::<3>(i)));
                }
                None => data.normals.resize(data.locs.len(), [0.; 3]),
            }
        }
        for set in 0..num_joints {
            match (attribute(primitive, &format!("JOINTS_{set}")), attribute(primitive, &format!("WEIGHTS_{set}"))) {
                (Some(joints), Some(weights)) => {
                    let joints = read(joints, "JOINTS")?;
                    let weights = read(weights, "WEIGHTS")?;
                    data.joints[set].extend(unique.iter().map(|&i| joints.array::<4>(i).map(|v| v as u32)));
                    data.weights[set].extend(unique.iter().map(|&i| weights.array::<4>(i)));
                }
                _ => {
                    data.joints[set].resize(data.locs.len(), [0; 4]);
                    data.weights[set].resize(data.locs.len(), [0.; 4]);
                }
            }
        }
        for (column, sk) in keys.iter().enumerate().filter(|(_, k)| k.is_some()).map(|(sk, _)| sk).enumerate() {
            match primitive["targets"][sk]["POSITION"].as_u64() {
                Some(accessor) => {
                    let deltas = read(accessor as usize, "a morph target")?;
                    data.keys[column].extend(unique.iter().map(|&i| deltas.array::<3>(i)));
                }
                None => data.keys[column].resize(data.locs.len(), [0.; 3]),
            }
        }
        let corners = indices.iter().map(|&i| slot[i as usize]);
        if is_edges {
            data.edges.extend(corners);
            data.faces.push(0);
        } else if is_tris {
            data.faces.push(indices.len() / 3);
            data.loops.extend(corners);
            for (set, uvs) in data.uvs.iter_mut().enumerate() {
                match attribute(primitive, &format!("TEXCOORD_{set}")) {
                    Some(accessor) => {
                        let values = read(accessor, "TEXCOORD")?;
                        uvs.extend(indices.iter().map(|&i| values.array::<2>(i as usize)));
                    }
                    None => uvs.resize(uvs.len() + indices.len(), [0.; 2]),
                }
            }
        } else {
            data.faces.push(0);
        }
        for set in 0..num_colors {
            let used: Vec<usize> = if data.point_color[set] {
                unique.clone()
            } else {
                indices.iter().map(|&i| i as usize).collect()
            };
            match attribute(primitive, &format!("COLOR_{set}")) {
                Some(accessor) => {
                    let values = read(accessor, "COLOR")?;
                    data.colors[set].extend(used.iter().map(|&i| {
                        let mut rgba = [1.; 4];
                        rgba[..values.width.min(4)].copy_from_slice(&values.row(i)[..values.width.min(4)]);
                        rgba
                    }));
                }
                None => {
                    let len = data.colors[set].len() + used.len();
                    data.colors[set].resize(len, [1.; 4]);
                }
            }
        }
        for custom in &mut data.custom {
            match attribute(primitive, &custom.name) {
                Some(accessor) => {
                    let values = read(accessor, &custom.name)?;
                    if values.width != custom.width {
                        return Err(format!("attribute {} changes its type between primitives", custom.name));
                    }
                    for &i in &unique {
                        custom.values.extend_from_slice(values.row(i));
                    }
                }
                None => custom.values.resize(data.locs.len() * custom.width, 0.),
            }
        }
    }
    Ok(data)
}

/// `merge_duplicate_verts`: vertices with equal per-vertex data, ordered by
/// NumPy's UCS4 view of each row of little-endian 32-bit words.
fn merge_vertices(data: &mut Data) {
    for n in &mut data.normals {
        *n = n.map(|v| (v * 50000.).trunc() * (1. / 50000.));
    }
    let count = data.locs.len();
    let mut records = Vec::new();
    let mut size = 0;
    for i in 0..count {
        let float = |records: &mut Vec<u32>, v: f32| records.push(if v == 0. { 0 } else { v.to_bits() });
        for v in data.locs[i] {
            float(&mut records, v);
        }
        if !data.normals.is_empty() {
            for v in data.normals[i] {
                float(&mut records, v);
            }
        }
        for (joints, weights) in data.joints.iter().zip(&data.weights) {
            for j in joints[i] {
                records.push(j);
            }
            for w in weights[i] {
                float(&mut records, w);
            }
        }
        for key in &data.keys {
            for v in key[i] {
                float(&mut records, v);
            }
        }
        if i == 0 {
            size = records.len();
        }
    }
    if size == 0 {
        return;
    }
    let record = |i: usize| &records[i * size..(i + 1) * size];
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|&a, &b| record(a).cmp(record(b)));
    let mut remap = vec![0u32; count];
    let mut kept: Vec<usize> = Vec::new();
    for &i in &order {
        if kept.last().is_none_or(|&last| record(last) != record(i)) {
            kept.push(i);
        }
        remap[i] = kept.len() as u32 - 1;
    }
    fn pick<T: Copy>(values: &mut Vec<T>, kept: &[usize]) {
        if !values.is_empty() {
            *values = kept.iter().map(|&i| values[i]).collect();
        }
    }
    pick(&mut data.locs, &kept);
    pick(&mut data.normals, &kept);
    data.joints.iter_mut().for_each(|v| pick(v, &kept));
    data.weights.iter_mut().for_each(|v| pick(v, &kept));
    data.keys.iter_mut().for_each(|v| pick(v, &kept));
    for (colors, &point) in data.colors.iter_mut().zip(&data.point_color) {
        if point {
            pick(colors, &kept);
        }
    }
    for custom in &mut data.custom {
        custom.values = kept.iter()
            .flat_map(|&i| custom.values[i * custom.width..(i + 1) * custom.width].iter().copied())
            .collect();
    }
    for index in data.loops.iter_mut().chain(&mut data.edges) {
        *index = remap[*index as usize];
    }
}

fn skin_into_bind_pose(import: &Import, skin: usize, data: &mut Data) -> Result<(), String> {
    let pyskin = &import.doc.list("skins")[skin];
    let joints: Vec<usize> = pyskin["joints"].as_array().into_iter().flatten()
        .filter_map(Value::as_u64).map(|j| j as usize).collect();
    let inverse = match pyskin["inverseBindMatrices"].as_u64() {
        Some(accessor) => Some(import.doc.accessor(accessor as usize)?),
        None => None,
    };
    let mut matrices = Vec::with_capacity(joints.len());
    for (i, &joint) in joints.iter().enumerate() {
        let bind = import.tree.get(import.tree.of_node[joint]).bind_arma;
        let inverse = match &inverse {
            Some(a) if i < a.count() => import.doc.matrix(a.row(i)),
            Some(_) => return Err("a skin has fewer inverse bind matrices than joints".into()),
            None => Mat4::IDENTITY,
        };
        matrices.push(bind * inverse);
    }
    if data.joints.iter().flatten().flatten().any(|&j| j as usize >= matrices.len()) {
        return Err("a vertex names a joint its skin has not got".into());
    }
    let zero = Mat4::from_cols(Vec4::ZERO, Vec4::ZERO, Vec4::ZERO, Vec4::ZERO);
    let mut unweighted = false;
    for v in 0..data.locs.len() {
        let blend = |data: &Data| {
            let (mut matrix, mut total) = (zero, 0.);
            for (joints, weights) in data.joints.iter().zip(&data.weights) {
                for (&j, &w) in joints[v].iter().zip(&weights[v]) {
                    matrix += matrices[j as usize] * w;
                    total += w;
                }
            }
            (matrix, total)
        };
        let (mut matrix, mut total) = blend(data);
        if total == 0. {
            unweighted = true;
            data.weights[0][v][0] = 1.;
            (matrix, total) = blend(data);
        }
        let matrix = matrix * (1. / total);
        let rotation = Mat3::from_mat4(matrix);
        let translation = matrix.w_axis.truncate();
        let apply = |p: &mut [f32; 3]| *p = (rotation * Vec3::from_array(*p) + translation).to_array();
        apply(&mut data.locs[v]);
        for key in &mut data.keys {
            apply(&mut key[v]);
        }
        if let Some(normal) = data.normals.get_mut(v) {
            let n = rotation * Vec3::from_array(*normal);
            let length = n.length();
            *normal = if length != 0. { n / length } else { n }.to_array();
        }
    }
    if unweighted {
        import.doc.warn("File is invalid: some vertices are not assigned to any bone".into());
    }
    Ok(())
}

pub(super) fn create(
    import: &mut Import,
    pymesh: &Value,
    label: &str,
    name: Option<&str>,
    skin: Option<usize>,
    keys: &[Option<String>],
) -> DomResult<(Handle, Handle)> {
    let primitives = pymesh["primitives"].as_array().cloned().unwrap_or_default();
    let unique = id_name(import.engine, label, "Mesh");
    let mesh = import.engine.create(Kind::Mesh, &unique)?;
    let object = import.data_object(name, mesh)?;
    let mut data = gather(import, &primitives, skin.is_some(), keys, false).map_err(ShimError::value)?;
    if import.options.merge_vertices {
        merge_vertices(&mut data);
    }
    // Shape keys are absolute positions.
    for key in &mut data.keys {
        for (delta, loc) in key.iter_mut().zip(&data.locs) {
            *delta = [delta[0] + loc[0], delta[1] + loc[1], delta[2] + loc[2]];
        }
    }
    for p in data.locs.iter_mut().chain(data.keys.iter_mut().flatten()) {
        *p = import.doc.loc(*p).to_array();
    }
    for n in &mut data.normals {
        *n = import.doc.direction(*n).to_array();
    }
    if !data.joints.is_empty()
        && let Some(skin) = skin
    {
        skin_into_bind_pose(import, skin, &mut data).map_err(ShimError::value)?;
    }
    for uv in data.uvs.iter_mut().flatten() {
        uv[1] = 1. - uv[1];
    }

    // Smooth and flat faces, then `mesh.validate()`.
    let faces = data.loops.len() / 3;
    let mut sharp_face = vec![false; faces];
    let mut face = 0;
    for (p, primitive) in primitives.iter().enumerate() {
        let count = data.faces.get(p).copied().unwrap_or(0);
        let missing = attribute(primitive, "NORMAL").is_none();
        for f in face..face + count {
            sharp_face[f] = match import.options.shading {
                Shading::Flat => true,
                Shading::Smooth => missing,
                Shading::Normals if missing || data.normals.is_empty() => true,
                Shading::Normals => {
                    let corners = [0, 1, 2].map(|k| data.loops[f * 3 + k] as usize);
                    let [a, b, c] = corners.map(|v| Vec3::from_array(data.locs[v]));
                    let normal = (a - b).cross(b - c).normalize_or_zero();
                    !corners.iter().any(|&v| Vec3::from_array(data.normals[v]).dot(normal) <= 0.999_999_9)
                }
            };
        }
        face += count;
    }
    let (materials, mappings) = materials(import, &primitives, mesh, &data.faces)?;
    let mut seen = rustc_hash::FxHashSet::with_capacity_and_hasher(faces, Default::default());
    let kept: Vec<usize> = (0..faces)
        .filter(|&f| {
            let mut v = [data.loops[f * 3], data.loops[f * 3 + 1], data.loops[f * 3 + 2]];
            v.sort_unstable();
            v[0] != v[1] && v[1] != v[2] && seen.insert(v)
        })
        .collect();
    let corners = |f: usize| f * 3..f * 3 + 3;
    let corner_verts: Vec<i32> = kept.iter().flat_map(|&f| corners(f)).map(|c| data.loops[c] as i32).collect();
    let mut seen_edges = rustc_hash::FxHashSet::with_capacity_and_hasher(data.edges.len() / 2, Default::default());
    let edges: Vec<[i32; 2]> = data.edges.chunks_exact(2)
        .filter(|e| e[0] != e[1] && seen_edges.insert([e[0].min(e[1]), e[0].max(e[1])]))
        .map(|e| [e[0] as i32, e[1] as i32])
        .collect();
    drop(seen);
    drop(seen_edges);
    let uv = |values: &[[f32; 2]]| -> Vec<[f32; 2]> {
        kept.iter().flat_map(|&f| corners(f)).map(|c| values[c]).collect()
    };
    let vertex_count = data.locs.len();
    let typed = import.engine.mesh_replace_owned_with_proof(mesh, MeshGeometry {
        positions: std::mem::take(&mut data.locs),
        edges,
        face_offsets: if kept.is_empty() { Vec::new() } else { (0..=kept.len() as i32).map(|f| f * 3).collect() },
        corner_verts,
        uvs: data.uvs.first().map_or_else(Vec::new, |values| uv(values)),
        material_indices: materials.map_or_else(Vec::new, |m| kept.iter().map(|&f| m[f]).collect()),
        sharp_face: kept.iter().map(|&f| sharp_face[f]).collect(),
        sharp_edge: Vec::new(),
    }, false)?;
    for (set, values) in data.uvs.iter().enumerate().skip(1) {
        import.engine.mesh_attribute_set_owned_floats(mesh, &format!("UVMap.{set:03}"),
            Domain::Corner, Type::Float2, bytemuck::allocation::cast_vec(uv(values)))?;
    }
    for (set, values) in data.colors.iter().enumerate() {
        let name = if set == 0 { "Color".to_owned() } else { format!("Color.{set:03}") };
        let (domain, values): (_, Vec<[f32; 4]>) = if data.point_color[set] {
            (Domain::Point, values.clone())
        } else {
            (Domain::Corner, kept.iter().flat_map(|&f| corners(f)).map(|c| values[c]).collect())
        };
        import.engine.mesh_attribute_set(mesh, &name, domain, Type::ByteColor, Values::Floats(values.as_flattened()))?;
    }
    if !data.colors.is_empty() {
        import.engine.set_str(mesh, "default_color_attribute", "Color")?;
        import.engine.set_str(mesh, "active_color_attribute", "Color")?;
    }
    if vertex_count == 0 {
        return Ok((mesh, object));
    }

    if let Some(skin) = skin
        && !data.joints.is_empty()
    {
        vertex_groups(import, object, skin, &data, vertex_count)?;
    }
    if !data.keys.is_empty() {
        import.engine.shape_key_add(object, "Basis", false)?;
        if let Some(key) = import.engine.ptr(mesh, "key")? {
            let name = import.engine.value(mesh)?.id_name().to_owned();
            if let Err(error) = import.engine.set_str(key, "name", &name) {
                import.doc.warn(format!("shape keys of '{name}' keep their name: {error}"));
            }
        }
        for (name, values) in keys.iter().flatten().zip(&data.keys) {
            let name = id_name(import.engine, name, "Key");
            let block = import.engine.shape_key_add(object, &name, false)?;
            import.engine.set_json(block, "value", json!(0.))?;
            import.engine.key_block_set_points_flat(block, values.as_flattened())?;
        }
    }
    let indices = import.variants.clone();
    let (slots, used): (Vec<Option<Handle>>, Vec<Handle>) = mappings.slots;
    super::super::variants::store_mesh(import.engine, mesh, &mappings.rows, &indices, &slots, &used)?;

    for custom in &data.custom {
        let float = custom.component == 5126;
        let ty = match (custom.width, custom.component) {
            (1, 5126) => Type::Float,
            (1, 5121) => Type::Int,
            (2, 5126) => Type::Float2,
            (3, 5126) => Type::FloatVector,
            (4, 5126) => Type::FloatColor,
            (4, 5121 | 5123) => Type::ByteColor,
            _ => {
                import.doc.warn(format!("attribute {} has no Blender attribute type", custom.name));
                continue;
            }
        };
        if !float && ty == Type::Int {
            let values: Vec<i32> = custom.values.iter().map(|&v| v as i32).collect();
            import.engine.mesh_attribute_set(mesh, &custom.name, Domain::Point, ty, Values::Ints(&values))?;
        } else {
            import.engine.mesh_attribute_set(mesh, &custom.name, Domain::Point, ty, Values::Floats(&custom.values))?;
        }
    }

    // Blender stores the point normals as short angles in the corner fans.
    if !data.normals.is_empty() && !kept.is_empty() {
        import.engine.mesh_set_import_normals(mesh, &data.normals, true)?;
    }
    import.set_extras(mesh, &pymesh["extras"], &["targetNames"])?;
    if typed && !kept.is_empty() && data.keys.is_empty() && data.custom.is_empty() {
        import.written_meshes.push(ba_core::dom::WrittenMesh { mesh, typed, new: true });
    }
    Ok((mesh, object))
}

fn vertex_groups(import: &mut Import, object: Handle, skin: usize, data: &Data, vertex_count: usize) -> DomResult<()> {
    let mut groups: Vec<(String, Vec<i32>, Vec<f32>)> = import.doc.list("skins")[skin]["joints"]
        .as_array().into_iter().flatten()
        .filter_map(Value::as_u64)
        .map(|j| (import.bone_names[import.tree.of_node[j as usize]].clone(), Vec::new(), Vec::new()))
        .collect();
    let mut held: Vec<(u32, f32)> = Vec::new();
    for v in 0..vertex_count {
        held.clear();
        for (joints, weights) in data.joints.iter().zip(&data.weights) {
            for (&joint, &weight) in joints[v].iter().zip(&weights[v]) {
                if weight != 0. {
                    match held.iter_mut().find(|(j, _)| *j == joint) {
                        Some(entry) => entry.1 = weight,
                        None => held.push((joint, weight)),
                    }
                }
            }
        }
        for &(joint, weight) in &held {
            let group = groups.get_mut(joint as usize)
                .ok_or_else(|| ShimError::value("a vertex names a joint its skin has not got"))?;
            group.1.push(v as i32);
            group.2.push(if weight.is_finite() { weight.clamp(0., 1.) } else { 0. });
        }
    }
    import.engine.vertex_groups_assign_batch(object, &groups)
}

#[derive(Default)]
struct Mappings {
    rows: Vec<VariantMapping>,
    /// The mesh's material slots, and the materials `rows` index.
    slots: (Vec<Option<Handle>>, Vec<Handle>),
}

/// `manage_materials`: the mesh's slots and the slot of each face.
fn materials(
    import: &mut Import,
    primitives: &[Value],
    data: Handle,
    faces: &[usize],
) -> DomResult<(Option<Vec<i32>>, Mappings)> {
    let has_variant = |p: &Value| p["extensions"].get("KHR_materials_variants").is_some();
    let gaussian = |p: &Value| p["extensions"].get("KHR_gaussian_splatting").is_some();
    let has_materials = primitives.iter().any(|p| p["material"].is_u64() && !gaussian(p))
        || primitives.iter().any(has_variant)
        || primitives.iter().any(|p| attribute(p, "COLOR_0").is_some() || gaussian(p));
    let mut mappings = Mappings::default();
    if !has_materials {
        return Ok((None, mappings));
    }
    let merge = import.options.merge_material_slots && !primitives.iter().any(gaussian);
    let mut indices = vec![0i32; faces.iter().sum()];
    let mut slots: Vec<Option<Handle>> = Vec::new();
    let mut default_slot: Option<usize> = None;
    let mut empty_slot: Option<usize> = None;
    let mut at = 0;
    let append = |import: &mut Import, slots: &mut Vec<Option<Handle>>, material: Option<Handle>| -> DomResult<usize> {
        match material {
            Some(material) => import.engine.append_material(data, material)?,
            None => import.engine.append_empty_material_slot(data)?,
        }
        slots.push(material);
        Ok(slots.len() - 1)
    };
    for (p, primitive) in primitives.iter().enumerate() {
        let variant = has_variant(primitive);
        let color = attribute(primitive, "COLOR_0").is_some();
        let index = primitive["material"].as_u64().filter(|_| !gaussian(primitive)).map(|m| m as usize);
        let slot = match index {
            Some(index) => {
                let material = material::cached(import, index, color)?;
                match slots.iter().position(|&m| m == Some(material)) {
                    Some(slot) if merge && !variant => slot,
                    _ => append(import, &mut slots, Some(material))?,
                }
            }
            None if color => match default_slot {
                Some(slot) if merge && !variant => slot,
                Some(slot) => {
                    let material = slots[slot];
                    append(import, &mut slots, material)?
                }
                None => {
                    let material = material::create(import, None, Some(color))?;
                    let slot = append(import, &mut slots, Some(material))?;
                    default_slot = Some(slot);
                    slot
                }
            },
            None => match empty_slot {
                Some(slot) if merge && !variant => slot,
                _ => {
                    let slot = append(import, &mut slots, None)?;
                    if merge && !variant {
                        empty_slot = Some(slot);
                    }
                    slot
                }
            },
        };
        let count = faces.get(p).copied().unwrap_or(0);
        indices[at..at + count].fill(slot as i32);
        at += count;
        for mapping in primitive["extensions"]["KHR_materials_variants"]["mappings"].as_array().into_iter().flatten() {
            let variants: Vec<usize> = mapping["variants"].as_array().into_iter().flatten()
                .filter_map(Value::as_u64).map(|v| v as usize)
                .filter(|&v| v < import.variants.len())
                .collect();
            let material = match mapping["material"].as_u64() {
                Some(index) if (index as usize) < import.doc.list("materials").len() => {
                    mappings.slots.1.push(material::cached(import, index as usize, color)?);
                    Some(mappings.slots.1.len() - 1)
                }
                _ => None,
            };
            if !variants.is_empty() {
                mappings.rows.push(VariantMapping { slot, material, variants });
            }
        }
    }
    mappings.slots.0 = slots;
    Ok((Some(indices), mappings))
}

pub(super) fn set_morph_weights(
    import: &mut Import,
    object: Handle,
    keys: &[Option<String>],
    weights: &Value,
) -> DomResult<()> {
    let Some(mesh) = import.engine.ptr(object, "data")? else { return Ok(()) };
    let Some(key) = import.engine.ptr(mesh, "key")? else { return Ok(()) };
    let mut blocks = HashMap::new();
    for block in import.engine.collection_items(key, "key_blocks")? {
        blocks.insert(import.engine.value(block)?.string("name").to_owned(), block);
    }
    for (name, weight) in keys.iter().zip(weights.as_array().into_iter().flatten()) {
        let Some(&block) = name.as_ref().and_then(|n| blocks.get(n)) else { continue };
        let weight = weight.as_f64().unwrap_or(0.);
        let limit = |import: &Import, field: &str| import.engine.get_json(block, field).ok().and_then(|v| v.as_f64());
        if limit(import, "slider_min").is_some_and(|min| weight < min) {
            import.engine.set_json(block, "slider_min", json!(weight))?;
        }
        if limit(import, "slider_max").is_some_and(|max| weight > max) {
            import.engine.set_json(block, "slider_max", json!(weight))?;
        }
        import.engine.set_json(block, "value", json!(weight))?;
    }
    Ok(())
}

/// `create_pointcloud`: a mesh whose primitives are all points.
pub(super) fn point_cloud(
    import: &mut Import,
    pymesh: &Value,
    label: &str,
    name: Option<&str>,
) -> DomResult<(Handle, Handle)> {
    let primitives = pymesh["primitives"].as_array().cloned().unwrap_or_default();
    let unique = id_name(import.engine, label, "PointCloud");
    let cloud = import.engine.create(Kind::PointCloud, &unique)?;
    let data = gather(import, &primitives, false, &[], true).map_err(ShimError::value)?;
    let positions: Vec<[f32; 3]> = data.locs.into_iter().map(|p| import.doc.loc(p).to_array()).collect();
    let mut primitive_indices = Vec::with_capacity(positions.len());
    let mut counts = vec![0; primitives.len()];
    for &(index, count) in &data.point_counts {
        primitive_indices.extend(std::iter::repeat_n(index as i32, count));
        counts[index] = count;
    }
    let (material_indices, variants) = materials(import, &primitives, cloud, &counts)?;
    let integer_columns: Vec<Vec<i32>> = data.custom.iter().map(|c| {
        if c.width == 1 && c.component == 5121 {
            c.values.iter().map(|&v| v as i32).collect()
        } else {
            Vec::new()
        }
    }).collect();
    let mut columns = vec![
        ("position", Type::FloatVector, Values::Floats(positions.as_flattened())),
        ("glTF_primitive_index", Type::Int, Values::Ints(&primitive_indices)),
    ];
    if let Some(indices) = &material_indices {
        columns.push(("material_index", Type::Int, Values::Ints(indices)));
    }
    for ((c, ints), name) in data.custom.iter().zip(&integer_columns)
        .zip(data.custom.iter().map(|c| if c.name == "_RADIUS" { "radius" } else { c.name.as_str() }))
    {
        let ty = match (c.width, c.component) {
            (1, 5121) => Type::Int,
            (1, 5126) => Type::Float,
            (2, 5126) => Type::Float2,
            (3, 5126) => Type::FloatVector,
            (4, 5126) => Type::FloatColor,
            (4, 5121 | 5123) => Type::ByteColor,
            (16, 5126) => Type::Float4x4,
            _ => {
                import.doc.warn(format!("attribute {} has no Blender attribute type", c.name));
                continue;
            }
        };
        let values = if ty == Type::Int { Values::Ints(ints) } else { Values::Floats(&c.values) };
        columns.push((name, ty, values));
    }
    import.engine.pointcloud_set_columns(cloud, positions.len(), &columns)?;
    super::super::variants::store_mesh(
        import.engine, cloud, &variants.rows, &import.variants, &variants.slots.0, &variants.slots.1,
    )?;
    let object = import.data_object(name, cloud)?;
    import.set_extras(cloud, &pymesh["extras"], &[])?;
    Ok((cloud, object))
}
