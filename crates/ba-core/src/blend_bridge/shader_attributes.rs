//! BSG1 has one default UV stream. Named layers and two-ring pointiness
//! use auxiliary vertex/corner attributes, matched by the canonical mesh
//! position and triangle digests. A topology edit cannot reuse old corners.
use super::{BlenderNode, Definition, MaterialGraph, Scene, Value};
use ba_blend::{
    Blend,
    material::Material,
    mesh::{AttributeValues, Mesh, MeshDomain},
};
use ba_scene_graph::{MeshArray, wire};
use glam::Vec3;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

pub(super) fn aov_output(file: &Blend<'_>, node: &BlenderNode) -> Option<Definition> {
    let name = file.get(node.old)?.follow("storage")?.string("name");
    (!name.is_empty()).then(|| {
        Definition::new("aov_output")
            .param("name", Value::Str(name.to_owned()))
            .input("Color", "color")
            .input("Value", "value")
    })
}

const POINTINESS: &str = ".cycles.pointiness";
pub(in crate::blend_bridge) const RANDOM_PER_ISLAND: &str = ".cycles.random_per_island";
const UV: &str = ".cycles.uv.";
const ATTR: &str = ".cycles.attr.";

pub(super) fn uv_label(name: &str) -> String {
    format!("{UV}{name}")
}

fn generic_label(name: &str) -> String {
    if name.starts_with(ATTR) {
        name.to_owned()
    } else {
        format!("{ATTR}{name}")
    }
}

fn raw_generic_name(name: &str) -> &str {
    name.strip_prefix(ATTR).unwrap_or(name)
}

fn generic_attribute_to_rgba(attribute: &ba_blend::mesh::GenericAttribute) -> (MeshDomain, Vec<[f32; 4]>) {
    let values = match &attribute.values {
        AttributeValues::Bool(values) => values
            .iter()
            .map(|&value| {
                let f = if value { 1.0 } else { 0.0 };
                [f, f, f, 1.0]
            })
            .collect(),
        AttributeValues::Int(values) => values
            .iter()
            .map(|&value| {
                let f = value as f32;
                [f, f, f, 1.0]
            })
            .collect(),
        AttributeValues::Float(values) => values
            .iter()
            .map(|&value| [value, value, value, 1.0])
            .collect(),
        AttributeValues::Vector(values) => values
            .iter()
            .map(|&[x, y, z]| [x, y, z, 1.0])
            .collect(),
    };
    (attribute.domain, values)
}

pub(in crate::blend_bridge) fn encode_rgba_bytes(values: &[[f32; 4]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 16);
    for rgba in values {
        for &v in rgba {
            out.extend_from_slice(&super::super::geometry::color_bytes(v));
        }
    }
    out
}

pub(in crate::blend_bridge) fn encode_baattr02_hashed(
    positions_hash: ba_scene_graph::H,
    indices_hash: ba_scene_graph::H,
    entity_id: ba_scene_graph::Id,
    emit_label: &str,
    corners: bool,
    raw_values_bytes: &[u8],
) -> (ba_scene_graph::Id, ba_scene_graph::H, Vec<u8>) {
    let mut data = Vec::with_capacity(
        8 + 32 + 32 + 16 + 4 + emit_label.len() + 1 + raw_values_bytes.len(),
    );
    data.extend_from_slice(b"BAATTR02");
    data.extend_from_slice(&positions_hash);
    data.extend_from_slice(&indices_hash);
    data.extend_from_slice(&entity_id);
    data.extend_from_slice(&(emit_label.len() as u32).to_le_bytes());
    data.extend_from_slice(emit_label.as_bytes());
    data.push(u8::from(corners));
    data.extend_from_slice(raw_values_bytes);
    let h = wire::slab_hash(13, 1, 1, data.len() as u64, &data);
    (h[..16].try_into().unwrap(), h, data)
}

pub(in crate::blend_bridge) fn encode_baattr02(
    positions_hash: ba_scene_graph::H,
    indices_hash: ba_scene_graph::H,
    entity_id: ba_scene_graph::Id,
    emit_label: &str,
    corners: bool,
    raw_values_bytes: &[u8],
) -> (ba_scene_graph::Id, Vec<u8>) {
    let (id, _, data) = encode_baattr02_hashed(
        positions_hash,
        indices_hash,
        entity_id,
        emit_label,
        corners,
        raw_values_bytes,
    );
    (id, data)
}

pub(in crate::blend_bridge) fn compute_pointiness_bytes(
    cage: &Mesh,
    normals: &[[f32; 3]],
) -> Option<Vec<u8>> {
    let values = pointiness(cage, normals)?;
    if values.is_empty() || !values.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    Some(encode_rgba_bytes(&values))
}

pub(in crate::blend_bridge) fn attribute_values_from_cached(
    mesh: &Mesh,
    name: &str,
    extra_generic: Option<&[ba_blend::mesh::GenericAttribute]>,
    file_generic: Option<&[ba_blend::mesh::GenericAttribute]>,
) -> Option<(MeshDomain, Vec<[f32; 4]>)> {
    if let Some(extra) = extra_generic
        && let Some(attribute) = extra.iter().find(|attribute| attribute.name == name)
    {
        return Some(generic_attribute_to_rgba(attribute));
    }
    if let Some(color) = mesh.colors.iter().find(|color| color.name == name) {
        return Some((color.domain, color.values.clone()));
    }
    if let Some(attributes) = file_generic
        && let Some(attribute) = attributes.iter().find(|attribute| attribute.name == name)
    {
        return Some(generic_attribute_to_rgba(attribute));
    }
    if let Some(layer) = mesh
        .float2_attributes
        .iter()
        .find(|layer| layer.name == name)
    {
        return Some((
            layer.domain,
            layer
                .values
                .iter()
                .map(|&[u, v]| [u, v, 0.0, 1.0])
                .collect(),
        ));
    }
    None
}

fn attribute_values(
    file: &Blend<'_>,
    mesh: &Mesh,
    name: &str,
    extra_generic: Option<&[ba_blend::mesh::GenericAttribute]>,
) -> Option<(MeshDomain, Vec<[f32; 4]>)> {
    if let Some(extra) = extra_generic
        && let Some(attribute) = extra.iter().find(|attribute| attribute.name == name)
    {
        return Some(generic_attribute_to_rgba(attribute));
    }
    if let Some(color) = mesh.colors.iter().find(|color| color.name == name) {
        return Some((color.domain, color.values.clone()));
    }
    if let Ok((attributes, _)) = file.generic_attributes(mesh)
        && let Some(attribute) = attributes.into_iter().find(|attribute| attribute.name == name)
    {
        let values = match attribute.values {
            AttributeValues::Bool(values) => values
                .into_iter()
                .map(|value| {
                    let f = if value { 1.0 } else { 0.0 };
                    [f, f, f, 1.0]
                })
                .collect(),
            AttributeValues::Int(values) => values
                .into_iter()
                .map(|value| {
                    let f = value as f32;
                    [f, f, f, 1.0]
                })
                .collect(),
            AttributeValues::Float(values) => values
                .into_iter()
                .map(|value| [value, value, value, 1.0])
                .collect(),
            AttributeValues::Vector(values) => values
                .into_iter()
                .map(|[x, y, z]| [x, y, z, 1.0])
                .collect(),
        };
        return Some((attribute.domain, values));
    }
    if let Some(layer) = mesh
        .float2_attributes
        .iter()
        .find(|layer| layer.name == name)
    {
        return Some((
            layer.domain,
            layer
                .values
                .iter()
                .map(|&[u, v]| [u, v, 0.0, 1.0])
                .collect(),
        ));
    }
    if let Some(color) = mesh.colors.iter().find(|color| color.name == name) {
        return Some((color.domain, color.values.clone()));
    }
    None
}

pub(super) fn geometry_output(node: &BlenderNode, socket: &str) -> Option<&'static str> {
    if !matches!(node.idname.as_str(), "ShaderNodeNewGeometry" | "ShaderNodeGeometry") {
        return None;
    }
    match socket {
        "Pointiness" => Some("Pointiness"),
        "Random Per Island" => Some("Random Per Island"),
        _ => None,
    }
}

pub(super) fn geometry_attribute(output: &'static str) -> Definition {
    let attribute = if output == "Pointiness" { POINTINESS } else { RANDOM_PER_ISLAND };
    Definition::new("attribute")
        .param("attribute", Value::Str(attribute.into()))
        .out(output, "fac")
}

pub(super) fn named_uv(file: &Blend<'_>, node: &BlenderNode) -> Option<Definition> {
    let name = file.get(node.old)?.follow("storage")?.string("uv_map");
    if name.is_empty() || node.custom1 != 0 {
        return None;
    }
    Some(
        Definition::new("attribute")
            .param("attribute", Value::Str(format!("{UV}{name}")))
            .out("UV", "vector"),
    )
}

fn smooth_cage_normals(mesh: &Mesh) -> Option<Vec<[f32; 3]>> {
    let n = mesh.positions.len();
    if n == 0 {
        return None;
    }
    let mut sums = vec![Vec3::ZERO; n];
    for pair in mesh.face_offsets.windows(2) {
        let start = usize::try_from(pair[0]).ok()?;
        let end = usize::try_from(pair[1]).ok()?;
        let face = mesh.corner_verts.get(start..end)?;
        if face.len() < 3 {
            continue;
        }
        let mut fn_sum = Vec3::ZERO;
        let p0 = Vec3::from(*mesh.positions.get(usize::try_from(face[0]).ok()?)?);
        for w in face[1..].windows(2) {
            let p1 = Vec3::from(*mesh.positions.get(usize::try_from(w[0]).ok()?)?);
            let p2 = Vec3::from(*mesh.positions.get(usize::try_from(w[1]).ok()?)?);
            fn_sum += (p1 - p0).cross(p2 - p0);
        }
        let face_normal = fn_sum.normalize_or_zero();
        if face_normal == Vec3::ZERO {
            continue;
        }
        for (i, &vi) in face.iter().enumerate() {
            let idx = usize::try_from(vi).ok()?;
            let prev = usize::try_from(face[(i + face.len() - 1) % face.len()]).ok()?;
            let next = usize::try_from(face[(i + 1) % face.len()]).ok()?;
            let p = Vec3::from(*mesh.positions.get(idx)?);
            let e1 = (Vec3::from(*mesh.positions.get(prev)?) - p).normalize_or_zero();
            let e2 = (Vec3::from(*mesh.positions.get(next)?) - p).normalize_or_zero();
            let angle = e1.dot(e2).clamp(-1.0, 1.0).acos();
            sums[idx] += face_normal * angle;
        }
    }
    Some(
        sums.into_iter()
            .enumerate()
            .map(|(i, s)| {
                let v = s.normalize_or_zero();
                if v != Vec3::ZERO {
                    v.to_array()
                } else {
                    Vec3::from(mesh.positions[i])
                        .try_normalize()
                        .unwrap_or(Vec3::Z)
                        .to_array()
                }
            })
            .collect(),
    )
}

fn pointiness(mesh: &Mesh, normals: &[[f32; 3]]) -> Option<Vec<[f32; 4]>> {
    let n = mesh.positions.len();
    let computed_normals;
    let normals = if n == normals.len() {
        normals
    } else {
        computed_normals = smooth_cage_normals(mesh)?;
        computed_normals.as_slice()
    };
    let edge_pairs: Vec<[i32; 2]>;
    let raw_edges: &[[i32; 2]] = if !mesh.edges.is_empty() {
        &mesh.edges
    } else {
        let mut list = Vec::new();
        for pair in mesh.face_offsets.windows(2) {
            let start = usize::try_from(pair[0]).ok()?;
            let end = usize::try_from(pair[1]).ok()?;
            let face = mesh.corner_verts.get(start..end)?;
            for (&a, &b) in face.iter().zip(face.iter().cycle().skip(1)) {
                if a != b {
                    list.push([a, b]);
                }
            }
        }
        edge_pairs = list;
        &edge_pairs
    };
    if raw_edges.is_empty() {
        return None;
    }
    let mut ring = vec![Vec3::ZERO; n];
    let mut degree = vec![0u32; n];
    let mut edges = Vec::with_capacity(raw_edges.len());
    let mut seen = HashSet::new();
    let mut weld = HashMap::new();
    let mut normal = vec![Vec3::ZERO; n];
    let mut index = Vec::with_capacity(n);
    for (i, p) in mesh.positions.iter().enumerate() {
        let key = p.map(super::super::geometry::color_bytes);
        let root = *weld.entry(key).or_insert(i);
        normal[root] += Vec3::from(normals[i]);
        index.push(root);
    }
    for &[u, v] in raw_edges {
        let a = *index.get(u as usize)?;
        let b = *index.get(v as usize)?;
        if a == b || !seen.insert((a.min(b), a.max(b))) {
            continue;
        }
        let dir =
            (Vec3::from(mesh.positions[b]) - Vec3::from(mesh.positions[a])).normalize_or_zero();
        ring[a] += dir;
        ring[b] -= dir;
        degree[a] += 1;
        degree[b] += 1;
        edges.push((a, b));
    }
    let raw: Vec<_> = (0..n)
        .map(|i| {
            if degree[i] == 0 {
                return 0.;
            }
            let cosine = normal[i]
                .normalize_or_zero()
                .dot(ring[i] / degree[i] as f32);
            cosine.clamp(-1., 1.).acos() * std::f32::consts::FRAC_1_PI
        })
        .collect();
    let mut blurred = raw.clone();
    for (a, b) in edges {
        blurred[a] += raw[b];
        blurred[b] += raw[a];
    }
    Some(
        index
            .into_iter()
            .map(|i| {
                let v = blurred[i] / (degree[i] + 1) as f32;
                [v, v, v, 1.]
            })
            .collect(),
    )
}

pub(super) fn stage(file: &Blend<'_>, m: &Material, graph: &mut MaterialGraph, scene: &mut Scene) {
    let tangent_uvs = named_tangent_uvs(graph);
    let wanted: BTreeSet<_> = graph
        .nodes
        .values()
        .filter(|n| n.ty == "attribute")
        .filter_map(|n| match n.params.get("attribute") {
            Some(Value::Str(name)) if valid_attribute_name(name) => Some(name.clone()),
            _ => None,
        })
        .chain(tangent_uvs.iter().cloned())
        .collect();
    if wanted.is_empty() {
        return;
    }
    let membership = file
        .ids("GLOB")
        .next()
        .and_then(|g| g.follow("curscene"))
        .or_else(|| file.ids("SC").next())
        .and_then(super::super::members);
    let mut objects: Vec<_> = file
        .objects()
        .filter(|o| {
            o.ty == ba_blend::scene::ObjectType::Mesh
                && membership.as_ref().is_none_or(|ids| ids.contains(&o.old))
                && o.material_slots.iter().any(|s| s.material == m.old)
        })
        .collect();
    // A named socket may use the native UV stream only if the requested
    // layer is active on every user with UVs. Classify the original meshes
    // before splitting caps, applying modifiers or spending staging budget.
    let mut present = BTreeSet::new();
    let mut auxiliary = BTreeSet::new();
    if wanted.iter().any(|key| key.starts_with(UV)) {
        let mut seen = HashSet::new();
        for o in &objects {
            if !seen.insert(o.data) {
                continue;
            }
            let Ok(mesh) = file.mesh(o.data) else {
                continue;
            };
            classify_uvs(&mesh, &wanted, &mut present, &mut auxiliary);
        }
    }
    let active = |label: &str| present.contains(label) && !auxiliary.contains(label);
    for (&id, node) in &mut graph.nodes {
        if node.ty == "attribute"
            && let Some(Value::Str(name)) = node.params.get("attribute")
            && name.starts_with(UV)
            && active(name)
        {
            *node = Definition::new("texture_coordinate").node;
            for link in graph.links.iter_mut().filter(|l| l.src == id) {
                link.out = "UV";
            }
        }
    }
    // A missing name stays an unbound attribute (zero). Never let a failed
    // user switch the graph back to the active map for successful users.
    let wanted: Vec<_> = wanted
        .iter()
        .filter(|name| {
            if name.as_str() == POINTINESS {
                true
            } else if name.starts_with(UV) {
                present.contains(*name) && (!active(name) || tangent_uvs.contains(*name))
            } else {
                true
            }
        })
        .collect();
    if wanted.is_empty() {
        return;
    }
    let mut budget = usize::MAX;
    let mut staged_generic = BTreeSet::new();
    // Use the same convex-polygon loop order as the main mesh pipeline.
    super::super::eval::nonmesh::prepare(file, &mut objects);
    let mut evaluated = BTreeMap::new();
    super::super::eval::nonmesh::collect(file, &objects, &mut evaluated,None);
    const STAGE_PREFIX: &str = ".ba_stage.";
    for o in objects {
        let Some(mut base_mesh) = evaluated
            .get(&o.data)
            .cloned()
            .or_else(|| file.mesh(o.data).ok())
        else {
            continue;
        };
        if file
            .get(base_mesh.old)
            .is_some_and(|value| value.ptr("key") != 0)
        {
            let frame = scene.frame as f32 + scene.subframe;
            if let Ok(positions) = super::super::shapes::positions_for_object(file, o.old, &base_mesh, frame)
                && positions.len() == base_mesh.positions.len()
            {
                base_mesh.positions = positions.into();
                base_mesh.normals.clear();
                base_mesh.custom_normals = None;
            }
        }
        for name in &wanted {
            let label = name.as_str();
            let is_uv = label.starts_with(UV);
            let is_pointiness = label == POINTINESS;
            let is_generic = !is_uv && !is_pointiness;
            let mut mesh = base_mesh.clone();
            let mut generic_domain = None;
            let mut staged_name = None;
            if is_generic {
                let Some((domain, values)) = attribute_values(file, &mesh, label, None) else {
                    continue;
                };
                let expected = match domain {
                    MeshDomain::Point => mesh.positions.len(),
                    MeshDomain::Corner => mesh.corner_verts.len(),
                    MeshDomain::Face => mesh.face_count(),
                    _ => continue,
                };
                if values.len() != expected
                    || values.is_empty()
                    || !values.iter().flatten().all(|value| value.is_finite())
                {
                    continue;
                }
                let internal = format!("{STAGE_PREFIX}{label}");
                mesh.colors.retain(|color| color.name != internal);
                mesh.colors.push(ba_blend::mesh::ColorAttribute {
                    name: internal.clone(),
                    domain,
                    values,
                });
                generic_domain = Some(domain);
                staged_name = Some(internal);
            }
            if let Some(name) = label.strip_prefix(UV) {
                let Some(map) = mesh.uv_map(name) else {
                    continue;
                };
                mesh.uvs = map.values.clone();
            } else if is_pointiness {
                mesh.sharp_face.fill(false);
                mesh.sharp_edge.fill(false);
                mesh.custom_normals = None;
            }
            let slots = vec![[1; 16]; o.material_slots.len().max(1)];
            let mut cage = None;
            let has_stack = o.modifiers.iter().any(|m| m.show_render);
            let lowered = if is_generic || (is_pointiness && has_stack) {
                super::super::eval::lower_with_cage(
                    file,
                    &mut mesh,
                    &o,
                    &slots,
                    None,
                    &mut budget,
                    Some(&mut cage),
                )
            } else if !is_pointiness && has_stack {
                super::super::eval::lower(file, &mut mesh, &o, &slots, None, &mut budget)
            } else {
                super::super::geometry::lower(&mesh, slots)
            };
            let Ok(lowered) = lowered else {
                continue;
            };
            if lowered.indices.is_empty() {
                continue;
            }
            let (corners, values): (bool, Vec<[f32; 4]>) = if is_uv {
                (
                    true,
                    lowered
                        .uv
                        .iter()
                        .map(|&[u, v]| [u, v, 0., 1.])
                        .collect(),
                )
            } else if is_pointiness {
                let Some(values) = pointiness(cage.as_ref().unwrap_or(&mesh), &lowered.normals)
                else {
                    continue;
                };
                (false, values)
            } else {
                let (Some(domain), Some(internal)) = (generic_domain, staged_name) else {
                    continue;
                };
                let Some(evaluated_mesh) = cage.as_ref() else {
                    continue;
                };
                let Some(staged) = evaluated_mesh
                    .colors
                    .iter()
                    .find(|color| color.name == internal)
                else {
                    continue;
                };
                match domain {
                    MeshDomain::Point => {
                        if staged.values.len() != evaluated_mesh.positions.len()
                            || staged.values.len() != lowered.positions.len()
                        {
                            continue;
                        }
                        (false, staged.values.clone())
                    }
                    MeshDomain::Corner => {
                        if staged.values.len() != evaluated_mesh.corner_verts.len() {
                            continue;
                        }
                        let Ok((loops, _)) = super::super::geometry::expanded_faces(
                            evaluated_mesh,
                            &evaluated_mesh.positions,
                        ) else {
                            continue;
                        };
                        if loops.len() != lowered.indices.len() * 3 {
                            continue;
                        }
                        let mut values = Vec::with_capacity(loops.len());
                        let mut valid = true;
                        for &corner in &loops {
                            if let Some(&value) = staged.values.get(corner) {
                                values.push(value);
                            } else {
                                valid = false;
                                break;
                            }
                        }
                        if !valid {
                            continue;
                        }
                        (true, values)
                    }
                    MeshDomain::Face => {
                        if staged.values.len() != evaluated_mesh.face_count() {
                            continue;
                        }
                        let Ok((_, face_ids)) = super::super::geometry::expanded_faces(
                            evaluated_mesh,
                            &evaluated_mesh.positions,
                        ) else {
                            continue;
                        };
                        if face_ids.len() != lowered.indices.len() * 3 {
                            continue;
                        }
                        let mut values = Vec::with_capacity(face_ids.len());
                        let mut valid = true;
                        for &face in &face_ids {
                            if let Some(&value) = staged.values.get(face) {
                                values.push(value);
                            } else {
                                valid = false;
                                break;
                            }
                        }
                        if !valid {
                            continue;
                        }
                        (true, values)
                    }
                    _ => continue,
                }
            };
            if values.is_empty()
                || !values.iter().flatten().all(|v| v.is_finite())
            {
                continue;
            }
            let emit_label = if is_generic {
                staged_generic.insert(label.to_owned());
                generic_label(label)
            } else {
                label.to_owned()
            };
            let p: Vec<_> = lowered
                .positions
                .iter()
                .flatten()
                .copied()
                .flat_map(super::super::geometry::color_bytes)
                .collect();
            let t: Vec<_> = lowered
                .indices
                .iter()
                .flatten()
                .copied()
                .flat_map(u32::to_le_bytes)
                .collect();
            let mut data = b"BAATTR01".to_vec();
            data.extend(wire::slab_hash(
                13,
                7,
                12,
                lowered.positions.len() as u64,
                &p,
            ));
            data.extend(wire::slab_hash(13, 9, 12, lowered.indices.len() as u64, &t));
            data.extend((o.name.len() as u32).to_le_bytes());
            data.extend(o.name.as_bytes());
            data.extend((emit_label.len() as u32).to_le_bytes());
            data.extend(emit_label.as_bytes());
            data.push(u8::from(corners));
            data.extend(
                values
                    .into_iter()
                    .flatten()
                    .flat_map(super::super::geometry::color_bytes),
            );
            let h = wire::slab_hash(13, 1, 1, data.len() as u64, &data);
            scene
                .assets
                .0
                .entry(h[..16].try_into().unwrap())
                .or_insert(data);
        }
    }
    for node in graph.nodes.values_mut() {
        if node.ty != "attribute" {
            continue;
        }
        let Some(Value::Str(name)) = node.params.get("attribute").cloned() else {
            continue;
        };
        if name.is_empty()
            || name == POINTINESS
            || name.starts_with(UV)
            || !staged_generic.contains(&name)
        {
            continue;
        }
        node.params
            .insert("attribute", Value::Str(generic_label(&name)));
    }
}

#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Hash)]
enum EvalVariant {
    Base,
    Uv(String),
}

#[allow(dead_code)]
struct EvaluatedMesh {
    lowered: ba_scene_graph::Mesh,
    cage: Option<Mesh>,
    positions_hash: ba_scene_graph::H,
    indices_hash: ba_scene_graph::H,
    generic_domains: HashMap<String, MeshDomain>,
}

impl EvaluatedMesh {
    fn new(
        lowered: ba_scene_graph::Mesh, cage: Option<Mesh>, generic_domains: HashMap<String, MeshDomain>,
    ) -> Self {
        let mut p_bytes = Vec::with_capacity(lowered.positions.len() * 12);
        for point in lowered.positions.iter() {
            p_bytes.extend_from_slice(point.map(super::super::geometry::color_bytes).as_flattened());
        }
        let mut t_bytes = Vec::with_capacity(lowered.indices.len() * 12);
        for triangle in lowered.indices.iter() {
            t_bytes.extend_from_slice(triangle.map(u32::to_le_bytes).as_flattened());
        }
        let positions_hash = wire::slab_hash(13, 7, 12, lowered.positions.len() as u64, &p_bytes);
        let indices_hash = wire::slab_hash(13, 9, 12, lowered.indices.len() as u64, &t_bytes);
        Self { lowered, cage, positions_hash, indices_hash, generic_domains }
    }
}

#[allow(dead_code)]
fn named_tangent_uvs(graph: &MaterialGraph) -> BTreeSet<String> {
    graph.nodes.values().filter_map(|node| {
        if node.ty == "tangent"
            && let Some(Value::Str(name)) = node.params.get("attribute")
            && name.starts_with(UV)
        {
            return Some(name.clone());
        }
        None
    }).collect()
}

fn valid_attribute_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(".cycles.obj.")
        && !name.starts_with(".cycles.inst.")
        && !name.starts_with(".cycles.view_layer.")
        && !matches!(name, ".cycles.default_color" | RANDOM_PER_ISLAND | ATTR)
}

/// Evaluate the native triangle stream of one UV layer on an object without a
/// modifier stack. Nothing here depends on another object's evaluation.
fn evaluate_plain_uv(
    file: &Blend<'_>,
    object: &ba_blend::scene::Object,
    source_id: u64,
    uv_name: &str,
    evaluated_meshes: &BTreeMap<u64, Mesh>,
    decoded: &HashMap<u64, Arc<Mesh>>,
    skins: &HashMap<u64, MeshArray<[f32; 3]>>,
    frame: f32,
) -> Option<EvaluatedMesh> {
    let slots = vec![[1; 16]; object.material_slots.len().max(1)];
    let shared = evaluated_meshes.get(&object.data)
        .or_else(|| decoded.get(&object.data).map(Arc::as_ref));
    let own;
    let mesh = if let Some(mesh) = shared
        && !(file.get(source_id).is_some_and(|v| v.ty() == "Mesh" && v.ptr("key") != 0)
            || file.get(mesh.old).is_some_and(|v| v.ptr("key") != 0))
    {
        mesh
    } else {
        let mut mesh = load_base_mesh(file, object, source_id, evaluated_meshes, decoded)?;
        if !apply_shape_keys(file, object, &mut mesh, skins, frame) {
            return None;
        }
        own = mesh;
        &own
    };
    let uvs = &mesh.uv_map(uv_name)?.values;
    let lowered = super::super::geometry::lower_with_uvs(mesh, uvs, slots).ok()?;
    if lowered.indices.is_empty() {
        return None;
    }
    Some(EvaluatedMesh::new(lowered, None, HashMap::new()))
}

#[allow(dead_code)]
fn load_base_mesh(
    file: &Blend<'_>,
    object: &ba_blend::scene::Object,
    source_id: u64,
    evaluated_meshes: &BTreeMap<u64, Mesh>,
    decoded: &HashMap<u64, Arc<Mesh>>,
) -> Option<Mesh> {
    let mut mesh = evaluated_meshes
        .get(&object.data)
        .cloned()
        .or_else(|| decoded.get(&object.data).map(|mesh| Mesh::clone(mesh)))
        .or_else(|| file.mesh(object.data).ok())
        .or_else(|| {
            (source_id != object.data)
                .then(|| file.mesh(source_id).ok())
                .flatten()
        })?;
    if mesh.old != source_id && file.get(source_id).is_some_and(|v| v.ty() == "Mesh") {
        mesh.old = source_id;
    }
    Some(mesh)
}

#[allow(dead_code)]
fn apply_shape_keys(
    file: &Blend<'_>,
    object: &ba_blend::scene::Object,
    mesh: &mut Mesh,
    skins: &HashMap<u64, MeshArray<[f32; 3]>>,
    frame: f32,
) -> bool {
    if file.get(mesh.old).is_some_and(|v| v.ptr("key") != 0)
        && !skins.contains_key(&object.old)
        && let Ok(positions) = super::super::shapes::positions_for_object(file, object.old, mesh, frame)
        && positions.len() == mesh.positions.len()
    {
        mesh.positions = positions.into();
        mesh.normals.clear();
        mesh.custom_normals = None;
    }
    true
}

const STAGE_PREFIX: &str = ".ba_stage.";

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
fn evaluate_attribute_mesh(
    file: &Blend<'_>,
    object: &ba_blend::scene::Object,
    source_id: u64,
    variant: &EvalVariant,
    generic_names: &[String],
    needs_pointiness: bool,
    evaluated_meshes: &BTreeMap<u64, Mesh>,
    decoded: &HashMap<u64, Arc<Mesh>>,
    skins: &HashMap<u64, MeshArray<[f32; 3]>>,
    nodes_context: &super::super::eval::NodesContext<'_>,
    frame: f32,
    remaining: &mut usize,
    warnings: &mut Vec<String>,
    generic_cache: &mut HashMap<u64, Vec<ba_blend::mesh::GenericAttribute>>,
) -> Option<EvaluatedMesh> {
    let cached_entry = nodes_context
        .cache_meshes
        .and_then(|map| map.get(&object.old));
    let mut mesh = if let Some(staged) = cached_entry {
        let mut m = staged.mesh.clone();
        m.old = source_id;
        m
    } else {
        load_base_mesh(file, object, source_id, evaluated_meshes, decoded)?
    };
    if let EvalVariant::Uv(uv_name) = variant {
        let map = mesh.uv_map(uv_name)?;
        mesh.uvs = map.values.clone();
    }
    if cached_entry.is_none() && !apply_shape_keys(file, object, &mut mesh, skins, frame) {
        return None;
    }
    let mut generic_domains = HashMap::new();
    if matches!(variant, EvalVariant::Base) && !generic_names.is_empty() {
        let extra_generic = cached_entry.map(|s| s.generic_attributes.as_slice());
        let file_generic = generic_cache
            .entry(mesh.old)
            .or_insert_with(|| file.generic_attributes(&mesh).map_or_else(|_| Vec::new(), |(a, _)| a))
            .as_slice();
        for raw_name in generic_names {
            let Some((domain, values)) =
                attribute_values_from_cached(&mesh, raw_name, extra_generic, Some(file_generic))
            else {
                continue;
            };
            generic_domains.insert(raw_name.clone(), domain);
            let expected = match domain {
                MeshDomain::Point => mesh.positions.len(),
                MeshDomain::Corner => mesh.corner_verts.len(),
                MeshDomain::Face => mesh.face_count(),
                _ => continue,
            };
            if values.len() != expected
                || values.is_empty()
                || !values.iter().flatten().all(|v| v.is_finite())
            {
                continue;
            }
            let internal = format!("{STAGE_PREFIX}{raw_name}");
            mesh.colors.retain(|color| color.name != internal);
            mesh.colors.push(ba_blend::mesh::ColorAttribute {
                name: internal,
                domain,
                values,
            });
        }
    }
    let slots = vec![[1; 16]; object.material_slots.len().max(1)];
    let mut cage = None;
    let has_stack = object.modifiers.iter().any(|m| m.show_render);
    let lowered = if has_stack {
        let skin = skins.get(&object.old).map(|points| points.to_vec());
        match super::super::eval::lower_in_with_cage_warnings(
            file,
            &mut mesh,
            object,
            &slots,
            skin,
            remaining,
            nodes_context,
            Some(&mut cage),
            warnings,
        ) {
            Ok(lowered) => lowered,
            Err(_) => return None,
        }
    } else {
        match super::super::geometry::lower(&mesh, slots) {
            Ok(lowered) => std::sync::Arc::new(lowered),
            Err(_) => return None,
        }
    };
    if lowered.indices.is_empty() {
        return None;
    }
    if needs_pointiness
        && let Some(mesh) = cage.as_mut()
    {
        super::super::eval::complete_cage(mesh);
    }
    Some(EvaluatedMesh::new(
        Arc::unwrap_or_clone(lowered),
        Some(cage.map_or(mesh, Arc::unwrap_or_clone)),
        generic_domains,
    ))
}

/// Returns the authored meshes it decoded, for the passes that follow.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub(in crate::blend_bridge) fn stage_evaluated(
    file: &Blend<'_>,
    materials: &mut BTreeMap<ba_scene_graph::Id, MaterialGraph>,
    blend_materials: &[Material],
    objects: &[ba_blend::scene::Object],
    membership: Option<&HashSet<u64>>,
    skins: &HashMap<u64, MeshArray<[f32; 3]>>,
    nodes_context: &super::super::eval::NodesContext<'_>,
    key: &impl Fn(&[u8], u64) -> ba_scene_graph::Id,
    scene: &mut Scene,
) -> HashMap<u64, Arc<Mesh>> {
    let fallback_membership;
    let membership = match membership {
        Some(ids) => Some(ids),
        None => {
            fallback_membership = file
                .ids("GLOB")
                .next()
                .and_then(|g| g.follow("curscene"))
                .or_else(|| file.ids("SC").next())
                .and_then(super::super::members);
            fallback_membership.as_ref()
        }
    };
    let mut stage_objects: Vec<_> = objects
        .iter()
        .filter(|o| membership.is_none_or(|ids| ids.contains(&o.old)))
        // Strands read named values from their own table, not from the proxy.
        .filter(|o| file.get(o.data).is_none_or(|data| data.ty() != "Curves"))
        .cloned()
        .collect();
    let original_data: Vec<u64> = stage_objects.iter().map(|o| o.data).collect();
    let mut users_by_material: HashMap<u64, Vec<usize>> = HashMap::new();
    for (idx, o) in stage_objects.iter().enumerate() {
        if o.ty != ba_blend::scene::ObjectType::Mesh {
            continue;
        }
        for slot in &o.material_slots {
            let users = users_by_material.entry(slot.material).or_default();
            if !users.contains(&idx) {
                users.push(idx);
            }
        }
    }
    struct MaterialPlan {
        id: ba_scene_graph::Id,
        users: Vec<usize>,
        wanted: Vec<String>,
        staged_generic: BTreeSet<String>,
    }
    let wanted_names = |graph: &MaterialGraph, tangent_uvs: &BTreeSet<String>| {
        let mut wanted_scan = tangent_uvs.clone();
        for node in graph.nodes.values() {
            if !matches!(node.ty, "attribute" | "normal_map") {
                continue;
            }
            if let Some(Value::Str(name)) = node.params.get("attribute")
                && valid_attribute_name(name)
            {
                wanted_scan.insert(name.clone());
            }
        }
        wanted_scan
    };
    let mut classified = HashSet::new();
    let decoded = super::super::decode_ahead::shared(file, blend_materials.iter().filter_map(|m| {
        let graph = materials.get(&key(b"MA", m.old))?;
        (!wanted_names(graph, &named_tangent_uvs(graph)).is_empty())
            .then(|| users_by_material.get(&m.old)).flatten()
    }).flatten().map(|&idx| stage_objects[idx].data).filter(|&old| classified.insert(old)));
    let mut plans = Vec::new();
    for m in blend_materials {
        let id = key(b"MA", m.old);
        let Some(graph) = materials.get_mut(&id) else {
            continue;
        };
        let users = users_by_material.get(&m.old).cloned().unwrap_or_default();
        let tangent_uvs = named_tangent_uvs(graph);
        let wanted_scan = wanted_names(graph, &tangent_uvs);
        if wanted_scan.is_empty() {
            continue;
        }
        let mut present = BTreeSet::new();
        let mut auxiliary = BTreeSet::new();
        if wanted_scan.iter().any(|name| name.starts_with(UV)) {
            let mut seen = HashSet::new();
            for &idx in &users {
                let o = &stage_objects[idx];
                if !seen.insert(o.data) {
                    continue;
                }
                if let Some(mesh) = decoded.get(&o.data) {
                    classify_uvs(mesh, &wanted_scan, &mut present, &mut auxiliary);
                } else if let Ok(mesh) = file.mesh_read(o.data) {
                    classify_uvs(&mesh, &wanted_scan, &mut present, &mut auxiliary);
                }
            }
        }
        let active = |label: &str| present.contains(label) && !auxiliary.contains(label);
        for (&node_id, node) in &mut graph.nodes {
            if !matches!(node.ty, "attribute" | "normal_map") {
                continue;
            }
            let Some(Value::Str(name)) = node.params.get("attribute").cloned() else {
                continue;
            };
            if !name.starts_with(UV) || !active(&name) {
                continue;
            }
            if node.ty == "attribute" {
                *node = Definition::new("texture_coordinate").node;
                for link in graph.links.iter_mut().filter(|l| l.src == node_id) {
                    link.out = "UV";
                }
            } else {
                node.params.remove("attribute");
            }
        }
        let wanted: Vec<String> = wanted_scan
            .into_iter()
            .filter(|name| {
                if name.as_str() == POINTINESS {
                    true
                } else if name.starts_with(UV) {
                    present.contains(name) && (!active(name) || tangent_uvs.contains(name))
                } else {
                    true
                }
            })
            .collect();
        if wanted.is_empty() {
            continue;
        }
        plans.push(MaterialPlan {
            id,
            users,
            wanted,
            staged_generic: BTreeSet::new(),
        });
    }
    if plans.is_empty() {
        return decoded;
    }
    let mut pointiness_objects = HashSet::new();
    let mut generic_by_object: HashMap<u64, BTreeSet<String>> = HashMap::new();
    for plan in &plans {
        for name in &plan.wanted {
            if name == POINTINESS {
                for &idx in &plan.users {
                    pointiness_objects.insert(stage_objects[idx].old);
                }
            } else if !name.starts_with(UV) {
                let raw = raw_generic_name(name).to_owned();
                for &idx in &plan.users {
                    generic_by_object
                        .entry(stage_objects[idx].old)
                        .or_default()
                        .insert(raw.clone());
                }
            }
        }
    }
    super::super::eval::nonmesh::prepare(file, &mut stage_objects);
    let mut evaluated_meshes = BTreeMap::new();
    super::super::eval::nonmesh::collect(file, &stage_objects, &mut evaluated_meshes,None);
    let frame = scene.frame as f32 + scene.subframe;
    let mut budget = usize::MAX;
    let mut warnings = Vec::new();
    let mut eval_cache: HashMap<(u64, EvalVariant), Option<EvaluatedMesh>> = HashMap::new();
    let mut generic_cache: HashMap<u64, Vec<ba_blend::mesh::GenericAttribute>> = HashMap::new();
    let mut plain_uvs = Vec::new();
    let mut seen = HashSet::new();
    for plan in &plans {
        for &idx in &plan.users {
            let o = &stage_objects[idx];
            if o.modifiers.iter().any(|m| m.show_render)
                || nodes_context.cache_meshes.is_some_and(|map| map.contains_key(&o.old))
            {
                continue;
            }
            for uv_name in plan.wanted.iter().filter_map(|name| name.strip_prefix(UV)) {
                if seen.insert((o.old, uv_name)) {
                    plain_uvs.push((idx, uv_name));
                }
            }
        }
    }
    {
        use rayon::prelude::*;
        let evaluate = |(idx, uv_name): (usize, &str)| {
            let o = &stage_objects[idx];
            let evaluated = evaluate_plain_uv(
                file, o, original_data[idx], uv_name, &evaluated_meshes, &decoded, skins, frame,
            );
            ((o.old, EvalVariant::Uv(uv_name.to_owned())), evaluated)
        };
        if plain_uvs.len() > 1 {
            eval_cache.par_extend(plain_uvs.into_par_iter().map(evaluate));
        } else {
            eval_cache.extend(plain_uvs.into_iter().map(evaluate));
        }
    }
    let mut staged: HashSet<(u64, String)> = HashSet::new();
    let mut attempted: HashSet<(u64, String)> = HashSet::new();
    for plan in &mut plans {
        let users = plan.users.clone();
        let wanted = plan.wanted.clone();
        for idx in users {
            let o = &stage_objects[idx];
            let source_id = original_data[idx];
            for name in &wanted {
                let is_uv = name.starts_with(UV);
                let is_pointiness = name == POINTINESS;
                let is_generic = !is_uv && !is_pointiness;
                let emit_label = if is_generic {
                    generic_label(name)
                } else {
                    name.clone()
                };
                let stage_key = (o.old, emit_label.clone());
                if staged.contains(&stage_key) {
                    if is_generic {
                        plan.staged_generic.insert(name.clone());
                    }
                    continue;
                }
                if !attempted.insert(stage_key.clone()) {
                    continue;
                }
                let needs_pointiness = pointiness_objects.contains(&o.old);
                let variant = if is_uv {
                    let Some(uv_name) = name.strip_prefix(UV) else {
                        continue;
                    };
                    EvalVariant::Uv(uv_name.to_string())
                } else {
                    EvalVariant::Base
                };
                let cache_key = (o.old, variant.clone());
                if !eval_cache.contains_key(&cache_key) {
                    let generic_names: Vec<String> = generic_by_object
                        .get(&o.old)
                        .map(|set| set.iter().cloned().collect())
                        .unwrap_or_default();
                    let evaluated = evaluate_attribute_mesh(
                        file,
                        o,
                        source_id,
                        &variant,
                        &generic_names,
                        needs_pointiness,
                        &evaluated_meshes,
                        &decoded,
                        skins,
                        nodes_context,
                        frame,
                        &mut budget,
                        &mut warnings,
                        &mut generic_cache,
                    );
                    eval_cache.insert(cache_key.clone(), evaluated);
                }
                let Some(evaluated) = eval_cache.get(&cache_key).and_then(|entry| entry.as_ref())
                else {
                    continue;
                };
                let computed: Option<(bool, Vec<[f32; 4]>)> = if is_uv {
                    Some((
                        true,
                        evaluated
                            .lowered
                            .uv
                            .iter()
                            .map(|&[u, v]| [u, v, 0., 1.])
                            .collect(),
                    ))
                } else if is_pointiness {
                    let Some(cage) = evaluated.cage.as_ref() else {
                        continue;
                    };
                    pointiness(cage, &evaluated.lowered.normals)
                        .map(|values| (false, values))
                } else {
                    let Some(&domain) = evaluated.generic_domains.get(raw_generic_name(name)) else {
                        continue;
                    };
                    let Some(evaluated_mesh) = evaluated.cage.as_ref() else {
                        continue;
                    };
                    let internal = format!("{STAGE_PREFIX}{}", raw_generic_name(name));
                    let Some(staged_attr) = evaluated_mesh
                        .colors
                        .iter()
                        .find(|color| color.name == internal)
                    else {
                        continue;
                    };
                    match domain {
                        MeshDomain::Point => {
                            if staged_attr.values.len() != evaluated_mesh.positions.len()
                                || staged_attr.values.len() != evaluated.lowered.positions.len()
                            {
                                None
                            } else {
                                Some((false, staged_attr.values.clone()))
                            }
                        }
                        MeshDomain::Corner => {
                            if staged_attr.values.len() != evaluated_mesh.corner_verts.len() {
                                None
                            } else {
                                let Some((loops, _)) = super::super::geometry::expanded_faces(
                                    evaluated_mesh,
                                    &evaluated_mesh.positions,
                                )
                                .ok() else {
                                    continue;
                                };
                                if loops.len() != evaluated.lowered.indices.len() * 3 {
                                    None
                                } else {
                                    let mut values = Vec::with_capacity(loops.len());
                                    let mut valid = true;
                                    for &corner in &loops {
                                        if let Some(&value) = staged_attr.values.get(corner) {
                                            values.push(value);
                                        } else {
                                            valid = false;
                                            break;
                                        }
                                    }
                                    valid.then_some((true, values))
                                }
                            }
                        }
                        MeshDomain::Face => {
                            if staged_attr.values.len() != evaluated_mesh.face_count() {
                                None
                            } else {
                                let Some((_, face_ids)) = super::super::geometry::expanded_faces(
                                    evaluated_mesh,
                                    &evaluated_mesh.positions,
                                )
                                .ok() else {
                                    continue;
                                };
                                if face_ids.len() != evaluated.lowered.indices.len() * 3 {
                                    None
                                } else {
                                    let mut values = Vec::with_capacity(face_ids.len());
                                    let mut valid = true;
                                    for &face in &face_ids {
                                        if let Some(&value) = staged_attr.values.get(face) {
                                            values.push(value);
                                        } else {
                                            valid = false;
                                            break;
                                        }
                                    }
                                    valid.then_some((true, values))
                                }
                            }
                        }
                        _ => None,
                    }
                };
                let Some((corners, values)) = computed else {
                    continue;
                };
                if values.is_empty() || !values.iter().flatten().all(|v| v.is_finite()) {
                    continue;
                }
                let raw_vals = encode_rgba_bytes(&values);
                let (asset_id, data) = encode_baattr02(
                    evaluated.positions_hash,
                    evaluated.indices_hash,
                    key(b"OB", o.old),
                    &emit_label,
                    corners,
                    &raw_vals,
                );
                scene.assets.0.entry(asset_id).or_insert(data);
                staged.insert(stage_key);
                if is_generic {
                    plan.staged_generic.insert(name.clone());
                }
            }
        }
    }
    for plan in &plans {
        let Some(graph) = materials.get_mut(&plan.id) else {
            continue;
        };
        for node in graph.nodes.values_mut() {
            if !matches!(node.ty, "attribute" | "normal_map") {
                continue;
            }
            let Some(Value::Str(name)) = node.params.get("attribute").cloned() else {
                continue;
            };
            if name.is_empty()
                || name == POINTINESS
                || name.starts_with(UV)
                || !plan.staged_generic.contains(&name)
            {
                continue;
            }
            node.params
                .insert("attribute", Value::Str(generic_label(&name)));
        }
    }
    decoded
}

fn classify_uvs(
    mesh: &Mesh,
    wanted: &BTreeSet<String>,
    present: &mut BTreeSet<String>,
    auxiliary: &mut BTreeSet<String>,
) {
    for label in wanted {
        let Some(name) = label.strip_prefix(UV) else {
            continue;
        };
        if let Some(map) = mesh.uv_map(name) {
            present.insert(label.clone());
            if !std::sync::Arc::ptr_eq(&mesh.uvs, &map.values) {
                auxiliary.insert(label.clone());
            }
        } else if !mesh.uvs.is_empty() {
            auxiliary.insert(label.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_blend::mesh::{Float2Attribute, MeshDomain};
    #[test]
    fn shared_uv_names_require_agreement_across_meshes() {
        let a = Float2Attribute {
            name: "UVMap".into(),
            domain: MeshDomain::Corner,
            values: vec![[0.9, 0.1]].into(),
        };
        let b = Float2Attribute {
            name: "Second".into(),
            domain: MeshDomain::Corner,
            values: vec![[0.1, 0.9]].into(),
        };
        let first = Mesh {
            uvs: a.values.clone(),
            uv_maps: vec![a.clone(), b.clone()],
            ..Mesh::default()
        };
        let other = Mesh {
            uvs: b.values.clone(),
            uv_maps: vec![b],
            ..Mesh::default()
        };
        let labels = ["UVMap", "Second", "Absent"].map(|name| format!("{UV}{name}"));
        let wanted = BTreeSet::from(labels.clone());
        for users in [[&first, &other], [&other, &first]] {
            let mut present = BTreeSet::new();
            let mut aux = BTreeSet::new();
            for mesh in users {
                classify_uvs(mesh, &wanted, &mut present, &mut aux);
            }
            assert!(!present.contains(&labels[2]));
            assert!(present.contains(&labels[0]) && aux.contains(&labels[0]));
            assert!(present.contains(&labels[1]) && aux.contains(&labels[1]));
        }
    }
}
