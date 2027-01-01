use crate::bmesh::{self, attrs::{AttrElem, CornerDomainAttr, DomainAttr, EdgeDomainAttr}};
use crate::blend_bridge::eval::{charge, layer_maps};
use anyhow::{Result, ensure};
use ba_blend::mesh::{Float2Attribute, Mesh, MeshDomain};
use glam::{Mat4, Vec2, Vec3};
use std::sync::Arc;

fn edge_key([a, b]: [usize; 2]) -> [usize; 2] {
    [a.min(b), a.max(b)]
}

pub(in crate::blend_bridge::eval) fn half(
    mesh: &Mesh, owner: Mat4, reference: Mat4, axis: usize, flip: bool,
    threshold: f32, budget: &mut usize,
) -> Result<Mesh> {
    let to_owner = owner.inverse() * reference;
    let origin = to_owner.w_axis.truncate();
    let mut normal = [to_owner.x_axis, to_owner.y_axis, to_owner.z_axis][axis].truncate();
    let scale_sq = Vec3::new(owner.x_axis.truncate().length_squared(),
        owner.y_axis.truncate().length_squared(), owner.z_axis.truncate().length_squared());
    if scale_sq.max_element() != 0. {
        normal *= scale_sq / scale_sq.max_element();
    }
    if !flip { normal = -normal; }
    ensure!(origin.is_finite() && normal.is_finite() && normal != Vec3::ZERO, "invalid Mirror bisect plane");
    charge(budget, mesh.positions.len().max(mesh.edges.len()).max(mesh.corner_verts.len()))?;
    let active = mesh.uv_maps.iter().position(|layer| Arc::ptr_eq(&layer.values, &mesh.uvs));
    let mut cage = bmesh::Mesh {
        positions: mesh.positions.iter().copied().map(Vec3::from).collect(),
        edges: mesh.edges.iter().map(|edge| edge.map(|v| v as usize)).collect(),
        faces: mesh.face_offsets.windows(2).enumerate().map(|(f, range)| {
            let mut face = bmesh::Face::new(mesh.corner_verts[range[0] as usize..range[1] as usize]
                .iter().map(|&v| v as usize));
            face.material = mesh.material_indices.get(f).copied().unwrap_or_default().max(0) as u32;
            face.smooth = mesh.sharp_face.get(f) != Some(&true);
            if active.is_none() {
                for (i, corner) in face.corners.iter_mut().enumerate() {
                    if let Some(&uv) = mesh.uvs.get(range[0] as usize + i) {
                        corner.uv = Vec2::from(uv);
                    }
                }
            }
            face
        }).collect(),
        ..Default::default()
    };
    cage.attrs.vertex_group_names.clone_from(&mesh.vertex_groups);
    cage.attrs.vertex_weights = mesh.weights.iter().map(<[_]>::to_vec).collect();

    let mut add = |domain, name: &str, default: AttrElem, len, at: &dyn Fn(usize) -> AttrElem| {
        match domain {
            MeshDomain::Point if len == mesh.positions.len() => {
                cage.attrs.point_attrs.push(DomainAttr { name: name.into(), data_type: 0, values: (0..len).map(at).collect() });
            }
            MeshDomain::Face if len == mesh.face_count() => {
                cage.attrs.face_attrs.push(DomainAttr { name: name.into(), data_type: 0, values: (0..len).map(at).collect() });
            }
            MeshDomain::Corner if len == mesh.corner_verts.len() => {
                let values = mesh.face_offsets.windows(2).map(|range| {
                    (range[0] as usize..range[1] as usize).map(at).collect()
                }).collect();
                cage.attrs.corner_attrs.push(CornerDomainAttr { name: name.into(), data_type: 0, default, values });
            }
            MeshDomain::Edge if len == mesh.edges.len() => {
                let values = cage.edges.iter().enumerate().map(|(i, &edge)| (edge_key(edge), at(i))).collect();
                cage.attrs.edge_attrs.push(EdgeDomainAttr { name: name.into(), data_type: 0, default, values });
            }
            _ => {}
        }
    };
    for attr in &mesh.float2_attributes {
        add(attr.domain, &attr.name, AttrElem::Float2([0.; 2]), attr.values.len(), &|i| AttrElem::Float2(attr.values[i]));
    }
    for attr in &mesh.uv_maps {
        if !mesh.float2_attributes.iter().any(|other| other.name == attr.name) {
            add(attr.domain, &attr.name, AttrElem::Float2([0.; 2]), attr.values.len(), &|i| AttrElem::Float2(attr.values[i]));
        }
    }
    for attr in &mesh.colors {
        add(attr.domain, &attr.name, AttrElem::ColorFloat([0.; 4]), attr.values.len(), &|i| AttrElem::ColorFloat(attr.values[i]));
    }
    if !mesh.sharp_edge.is_empty() {
        add(MeshDomain::Edge, "sharp_edge", AttrElem::Bool(false), mesh.sharp_edge.len(), &|i| AttrElem::Bool(mesh.sharp_edge[i]));
    }
    if !mesh.crease_edges.is_empty() {
        add(MeshDomain::Edge, "crease_edge", AttrElem::Float(0.), mesh.crease_edges.len(), &|i| AttrElem::Float(mesh.crease_edges[i]));
    }
    if !mesh.crease_vertices.is_empty() {
        add(MeshDomain::Point, "crease_vert", AttrElem::Float(0.), mesh.crease_vertices.len(), &|i| AttrElem::Float(mesh.crease_vertices[i]));
    }
    // Strings and creases (carried by their own columns below) stay out.
    let carried: Vec<_> = mesh.layers.iter()
        .filter(|layer| layer.data_type != ba_blend::mesh::ATTR_STRING && !layer.name.starts_with("crease_"))
        .map(|layer| (format!(".ba_layer.{}", layer.name), layer))
        .collect();
    for (name, layer) in &carried {
        let default = layer_maps::element(layer, &layer.default_element(true));
        add(layer.domain, name, default, layer.len(), &|i| {
            layer.element(i).map_or(default, |bytes| layer_maps::element(layer, bytes))
        });
    }
    cage.validate()?;
    let cut = serde_json::json!({"op": "bisect", "plane_co": origin.to_array(),
        "plane_no": normal.to_array(), "threshold": threshold, "clear_outer": true, "use_snap_center": true});
    let mut cage = cage.apply_owned(&[cut])?;
    let mut out = Mesh {
        old: mesh.old, name: mesh.name.clone(),
        positions: cage.positions.iter().map(|v| v.to_array()).collect(),
        edges: cage.edges.iter().map(|edge| edge.map(|v| v as i32)).collect(),
        vertex_groups: std::mem::take(&mut cage.attrs.vertex_group_names),
        weights: std::mem::take(&mut cage.attrs.vertex_weights).into(),
        face_offsets: vec![0].into(), ..Default::default()
    };
    let edge_indices: rustc_hash::FxHashMap<_, _> = cage.edges.iter().enumerate()
        .map(|(i, &edge)| (edge_key(edge), i as i32)).collect();
    for face in &cage.faces {
        out.material_indices.push(face.material as i32);
        out.sharp_face.push(!face.smooth);
        for (a, b) in face.pairs() {
            out.corner_verts.push(a.vertex as i32);
            out.corner_edges.push(edge_indices[&edge_key([a.vertex, b.vertex])]);
        }
        out.face_offsets.push(out.corner_verts.len() as i32);
    }
    let read = |domain, name: &str, push: &mut dyn FnMut(AttrElem)| {
        match domain {
            MeshDomain::Point | MeshDomain::Face => {
                let attrs = if domain == MeshDomain::Point { &cage.attrs.point_attrs } else { &cage.attrs.face_attrs };
                if let Some(attr) = attrs.iter().find(|attr| attr.name == name) { attr.values.iter().copied().for_each(push); }
            }
            MeshDomain::Corner => {
                if let Some(attr) = cage.attrs.corner_attrs.iter().find(|attr| attr.name == name) {
                    attr.values.iter().flatten().copied().for_each(push);
                }
            }
            MeshDomain::Edge => {
                if let Some(attr) = cage.attrs.edge_attrs.iter().find(|attr| attr.name == name) {
                    cage.edges.iter().map(|&edge| attr.values.get(&edge_key(edge)).copied().unwrap_or(attr.default)).for_each(push);
                }
            }
            MeshDomain::Other => {}
        }
    };
    let layer = |attr: &Float2Attribute| {
        let mut values = Vec::new();
        read(attr.domain, &attr.name, &mut |value| if let AttrElem::Float2(v) = value { values.push(v); });
        Float2Attribute { name: attr.name.clone(), domain: attr.domain, values: values.into() }
    };
    out.uv_maps = mesh.uv_maps.iter().map(layer).collect();
    out.uvs = if let Some(active) = active {
        out.uv_maps[active].values.clone()
    } else if !mesh.uvs.is_empty() {
        cage.faces.iter().flat_map(|f| f.corners.iter().map(|c| c.uv.to_array())).collect::<Vec<_>>().into()
    } else { Default::default() };
    out.float2_attributes = mesh.float2_attributes.iter().map(|attr| {
        out.uv_maps.iter().find(|l| l.name == attr.name).cloned().unwrap_or_else(|| layer(attr))
    }).collect();
    for attr in &mesh.colors {
        let mut vals = Vec::new();
        read(attr.domain, &attr.name, &mut |value| if let AttrElem::ColorFloat(v) = value { vals.push(v); });
        out.colors.push(ba_blend::mesh::ColorAttribute { name: attr.name.clone(), domain: attr.domain, values: vals });
    }
    read(MeshDomain::Edge, "sharp_edge", &mut |value| if let AttrElem::Bool(v) = value { out.sharp_edge.push(v); });
    read(MeshDomain::Edge, "crease_edge", &mut |value| if let AttrElem::Float(v) = value { out.crease_edges.push(v); });
    read(MeshDomain::Point, "crease_vert", &mut |value| if let AttrElem::Float(v) = value { out.crease_vertices.push(v); });
    for (name, layer) in &carried {
        let mut values = Vec::new();
        read(layer.domain, name, &mut |value| values.push(value));
        out.layers.push(layer_maps::from_elements(layer, &values));
    }
    for (name, values) in [("crease_edge", &out.crease_edges), ("crease_vert", &out.crease_vertices)] {
        if let Some(layer) = mesh.layer(name) {
            out.layers.push(ba_blend::mesh::AttributeLayer::from_floats(name, layer.domain, values));
        }
    }
    Ok(out)
}
