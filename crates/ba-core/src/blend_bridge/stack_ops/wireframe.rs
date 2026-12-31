use super::{NEW, Remap, face_normal, group, original_cage, weight};
use crate::blend_bridge::eval::{charge, layer_maps, nodes_mesh::NodesContext, weighted_geometry};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::{AttributeLayer, ColorAttribute, Mesh, MeshDomain},
    scene::{ModifierSummary, Object},
};
use glam::Vec3;

struct Settings {
    thickness: f32,
    offset: f32,
    min_weight: f32,
    crease: f32,
    flags: i64,
    mat_offset: i32,
    max_mat: i32,
    group: Option<u32>,
}

pub(super) fn apply(
    file: &Blend<'_>,
    object: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    _: &NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing wireframe settings")?;
    let settings = Settings {
        thickness: raw.float("offset"),
        offset: raw.float("offset_fac"),
        min_weight: raw.float("offset_fac_vg"),
        crease: raw.float("crease_weight"),
        flags: raw.int("flag"),
        mat_offset: raw.int("mat_ofs") as i32,
        max_mat: object.material_slots.len().saturating_sub(1) as i32,
        group: group(mesh, raw.string("defgrp_name")).filter(|_| !mesh.weights.is_empty()),
    };
    ensure!(
        [
            settings.thickness,
            settings.offset,
            settings.min_weight,
            settings.crease
        ]
        .iter()
        .all(|v| v.is_finite()),
        "non-finite Wireframe settings"
    );
    let mesh = original_cage(mesh)?;
    charge(
        budget,
        mesh.positions.len().saturating_mul(3).saturating_add(
            mesh.corner_verts
                .len()
                .saturating_mul(if settings.flags & 4 != 0 { 16 } else { 8 }),
        ),
    )?;
    construct(&mesh, &settings)
}

fn construct(mesh: &Mesh, s: &Settings) -> Result<Mesh> {
    construct_mapped(mesh,s,None).map(|(mesh,_)|mesh)
}

pub(crate) fn edit_wireframe(mesh:&Mesh, thickness:f32, offset:f32, boundary:bool, even:bool, crease:Option<f32>, normals:&[Vec3], relative:Option<&[f32]>) -> Result<EditWireframe> {
    let flags=2|4*i64::from(boundary)|8*i64::from(even)|32*i64::from(crease.is_some());
    let options=Settings{thickness,offset,flags,crease:crease.unwrap_or_default(),min_weight:0.,mat_offset:0,max_mat:0,group:None};
    let (mesh, map)=construct_mapped(mesh,&options,Some((normals,relative)))?;
    Ok(EditWireframe{mesh,points:map.point,faces:map.face,corners:map.corner})
}

pub(crate) struct EditWireframe {
    pub(crate) mesh:Mesh,
    pub(crate) points:Vec<usize>,
    pub(crate) faces:Vec<usize>,
    pub(crate) corners:Vec<usize>,
}

fn construct_mapped(mesh: &Mesh, s: &Settings, edit:Option<(&[Vec3],Option<&[f32]>)>) -> Result<(Mesh,Remap)> {
    let replace = s.flags & 2 != 0;
    let boundary = s.flags & 4 != 0;
    let even = s.flags & 8 != 0;
    let relative = s.flags & 16 != 0;
    let crease = s.flags & 32 != 0;
    let inset = s.thickness * 0.5;
    let middle = s.offset * inset;
    let n = mesh.positions.len();
    let pos = |v: usize| Vec3::from(mesh.positions[v]);
    let vertex = |c: usize| mesh.corner_verts[c] as usize;
    // Mesh::vert_normals, which mixes custom corner normals back to points.
    let computed: Vec<Vec3> = if edit.is_none() {
        weighted_geometry::vertex_normals(mesh).context("invalid Wireframe normals")?
            .into_iter().map(Vec3::from_array).collect()
    } else {
        Vec::new()
    };
    let mut faces = Vec::with_capacity(mesh.face_count());
    let mut used = vec![false; n];
    let mut edge_users = vec![0u32; mesh.edges.len()];
    let mut edge_loop = vec![(0, 0, 0); mesh.edges.len()];
    for (f, range) in mesh.face_offsets.windows(2).enumerate() {
        let start = range[0] as usize;
        let end = range[1] as usize;
        ensure!(end - start >= 3, "invalid Wireframe face");
        let face = face_normal(mesh, &mesh.corner_verts[start..end]);
        faces.push(face);
        for c in start..end {
            let i = vertex(c);
            let next = vertex(if c + 1 == end { start } else { c + 1 });
            used[i] = true;
            let e = mesh.corner_edges[c] as usize;
            edge_users[e] += 1;
            edge_loop[e] = (f, i, next);
        }
    }
    let normals=edit.map_or(computed.as_slice(),|(n,_)|n);
    let mut factors = if relative||s.group.is_some() {vec![1.;n]}else{Vec::new()};
    let mut boundary_edges = vec![[NEW; 2]; if boundary { n } else { 0 }];
    if relative || boundary {
        let mut degree = vec![0u32; n];
        let mut lengths = vec![0.; n];
        for (e, &[a, b]) in mesh.edges.iter().enumerate() {
            let (a, b) = (a as usize, b as usize);
            if relative {
                let len = pos(a).distance(pos(b));
                if used[b] {
                    lengths[a] += len;
                }
                if used[a] {
                    lengths[b] += len;
                }
                degree[a] += 1;
                degree[b] += 1;
            }
            if boundary && edge_users[e] == 1 {
                for p in [a, b] {
                    if boundary_edges[p][0] == NEW {
                        boundary_edges[p][0] = e;
                    } else if boundary_edges[p][1] == NEW {
                        boundary_edges[p][1] = e;
                    }
                }
            }
        }
        if relative {
            for i in 0..n {
                factors[i] = lengths[i] / degree[i].max(1) as f32;
            }
        }
    }
    if let Some(g) = s.group {
        for (i, f) in factors.iter_mut().enumerate() {
            let w = weight(mesh, i, g);
            let w = if s.flags & 1 == 0 { w } else { 1. - w };
            *f *= s.min_weight + w * (1. - s.min_weight);
        }
    }
    let factor=|i|edit.and_then(|(_,f)|f).and_then(|f|f.get(i))
        .or_else(||factors.get(i)).copied().unwrap_or(1.);
    let mut map = Remap::default();
    let mut out = Mesh {
        face_offsets: vec![0].into(),
        ..Default::default()
    };
    if !replace {
        out.positions.clone_from(&mesh.positions);
        out.edges.clone_from(&mesh.edges);
        map.point.extend(0..n);
        map.edge.extend(0..mesh.edges.len());
        for f in 0..mesh.face_count() {
            let range = mesh.face_offsets[f] as usize..mesh.face_offsets[f + 1] as usize;
            map.face(&mut out, f, range.map(|c| (mesh.corner_verts[c], c)));
        }
    }
    let mut wall = vec![[0; 2]; n];
    for i in (0..n).filter(|&i| used[i]) {
        for (side, shift) in [middle - inset, middle + inset].into_iter().enumerate() {
            wall[i][side] = add_point(
                &mut out,
                &mut map,
                i,
                pos(i) + normals[i] * (shift * factor(i)),
            );
        }
    }
    let mut rim = vec![None; if boundary { n } else { 0 }];
    let mut loop_point = Vec::with_capacity(mesh.corner_verts.len());
    for (f, range) in mesh.face_offsets.windows(2).enumerate() {
        let (start, end) = (range[0] as usize, range[1] as usize);
        for c in start..end {
            let i = vertex(c);
            let prev = vertex(if c == start { end - 1 } else { c - 1 });
            let next = vertex(if c + 1 == end { start } else { c + 1 });
            let (a, b) = (
                (pos(prev) - pos(i)).normalize_or_zero(),
                (pos(i) - pos(next)).normalize_or_zero(),
            );
            let face = faces[f];
            let tangent_n = if a.abs_diff_eq(b, f32::EPSILON * 10.) {
                face
            } else {
                let cross = a.cross(b);
                if cross.dot(face) < 0. { -cross } else { cross }
            };
            let dir = (a + b).cross(tangent_n).normalize_or_zero();
            let scale = if even { distance_scale(-a, b) } else { 1. };
            loop_point.push(add_point(
                &mut out,
                &mut map,
                i,
                pos(i) + (dir * inset * scale + normals[i] * middle) * factor(i),
            ));
            if boundary && edge_users[mesh.corner_edges[c] as usize] == 1 {
                for p in [i, next] {
                    if rim[p].is_some() {
                        continue;
                    }
                    let [e1, e2] = boundary_edges[p];
                    let other = |e: usize| {
                        let [a, b] = mesh.edges[e].map(|v| v as usize);
                        if a == p { b } else { a }
                    };
                    let edge_tangent = |e: usize| {
                        let (f, a, b) = edge_loop[e];
                        faces[f].cross((pos(b) - pos(a)).normalize_or_zero())
                    };
                    let d1 = (pos(other(e1)) - pos(p)).normalize_or_zero();
                    let (dir, scale) = if e2 == NEW {
                        let n = faces[edge_loop[e1].0];
                        let tangent = (-d1).cross(n).normalize_or_zero();
                        (
                            if tangent.dot(edge_tangent(e1)) > 0. {
                                -tangent
                            } else {
                                tangent
                            },
                            1.,
                        )
                    } else {
                        let d2 = (pos(other(e2)) - pos(p)).normalize_or_zero();
                        let normal =
                            (faces[edge_loop[e1].0] + faces[edge_loop[e2].0]).normalize_or_zero();
                        let tangent = (d2 - d1).cross(normal).normalize_or_zero();
                        let tangent = if tangent.dot(edge_tangent(e1) + edge_tangent(e2)) > 0. {
                            -tangent
                        } else {
                            tangent
                        };
                        let s = if even {
                            let project = |v: Vec3| (v - normal * v.dot(normal)).normalize_or_zero();
                            distance_scale(project(d1), project(d2))
                        } else { 1. };
                        (tangent, s)
                    };
                    rim[p] = Some(add_point(
                        &mut out,
                        &mut map,
                        p,
                        pos(p) + (dir * inset * scale + normals[p] * middle) * factor(p),
                    ));
                }
            }
        }
    }
    let first_wire = out.face_count();
    let mut creases = std::collections::HashSet::new();
    for (f, range) in mesh.face_offsets.windows(2).enumerate() {
        let (start, end) = (range[0] as usize, range[1] as usize);
        for c in start..end {
            let d = if c + 1 == end { start } else { c + 1 };
            let (a, b) = (vertex(c), vertex(d));
            let (l, r) = (loop_point[c], loop_point[d]);
            let ([a0, a1], [b0, b1]) = (wall[a], wall[b]);
            map.face(&mut out, f, [(l, c), (r, d), (b0, d), (a0, c)]);
            map.face(&mut out, f, [(r, d), (l, c), (a1, c), (b1, d)]);
            if crease {
                for (p, q) in [(l, a0), (l, a1), (r, b0), (r, b1)] {
                    creases.insert((p.min(q), p.max(q)));
                }
            }
            if boundary && edge_users[mesh.corner_edges[c] as usize] == 1 {
                let (u, v) = (
                    rim[a].context("missing Wireframe boundary")?,
                    rim[b].context("missing Wireframe boundary")?,
                );
                map.face(&mut out, f, [(v, d), (u, c), (a0, c), (b0, d)]);
                map.face(&mut out, f, [(u, c), (v, d), (b1, d), (a1, c)]);
                if crease {
                    for (p, q) in [(u, a0), (u, a1), (v, b0), (v, b1)] {
                        creases.insert((p.min(q), p.max(q)));
                    }
                }
            }
        }
    }
    // BM_face_create_verts inserts the closing edge before the other edges,
    // although the face's first loop still refers to its first side.
    let mut ids: rustc_hash::FxHashMap<(i32, i32), i32> = out.edges.iter().enumerate()
        .map(|(i, &[a, b])| ((a.min(b), a.max(b)), i as i32))
        .collect();
    out.corner_edges.resize(out.corner_verts.len(), 0);
    for range in out.face_offsets.windows(2) {
        let (start, end) = (range[0] as usize, range[1] as usize);
        let mut prev = end - 1;
        for curr in start..end {
            let (a, b) = (out.corner_verts[prev], out.corner_verts[curr]);
            out.corner_edges[prev] = *ids.entry((a.min(b), a.max(b))).or_insert_with(|| {
                let id = out.edges.len() as i32;
                out.edges.push([a, b]);
                id
            });
            prev = curr;
        }
    }
    map.edge.resize(out.edges.len(), NEW);
    if edit.is_none() {
        map.bmesh = true;
        map.attributes(mesh, &mut out);
        // `BM_elem_attrs_copy` keeps a new element's own selection flag.
        let [points, edges, faces] = if replace { [0; 3] } else { [n, mesh.edges.len(), mesh.face_count()] };
        for layer in &mut out.layers {
            let originals = match layer.name.as_str() {
                ".select_vert" => points,
                ".select_edge" => edges,
                ".select_poly" => faces,
                _ => continue,
            };
            if layer.data.len() > originals {
                let mut data = layer.data.to_vec();
                data[originals..].fill(0);
                layer.data = data.into();
            }
        }
        layer_maps::bmesh_round_trip(&mut out, true);
    }
    if s.mat_offset != 0 {
        out.material_indices.resize(out.face_count(), 0);
        for mat in &mut out.material_indices[first_wire..] {
            *mat = (*mat + s.mat_offset).clamp(0, s.max_mat);
        }
    }
    if crease {
        let paint = |values: &mut Vec<[f32; 4]>| {
            values.resize(out.edges.len(), [0., 0., 0., 1.]);
            for (&[a, b], value) in out.edges.iter().zip(values) {
                if creases.contains(&(a.min(b), a.max(b))) {
                    value[0] = s.crease;
                }
            }
        };
        if let Some(layer) = out
            .colors
            .iter_mut()
            .find(|c| c.name == ".ba_pf.crease_edge")
        {
            paint(&mut layer.values);
        } else {
            let mut values = Vec::new();
            paint(&mut values);
            out.colors.push(ColorAttribute {
                name: ".ba_pf.crease_edge".into(),
                domain: MeshDomain::Edge,
                values,
            });
        }
        if !out.layers.is_empty() {
            let mut values = out.layer("crease_edge").map_or_else(Vec::new, AttributeLayer::floats);
            values.resize(out.edges.len(), 0.);
            for (&[a, b], value) in out.edges.iter().zip(&mut values) {
                if creases.contains(&(a.min(b), a.max(b))) {
                    *value = s.crease;
                }
            }
            out.set_layer(AttributeLayer::from_floats("crease_edge", MeshDomain::Edge, &values));
        }
    }
    Ok((out,map))
}

fn add_point(out: &mut Mesh, map: &mut Remap, src: usize, co: Vec3) -> i32 {
    let id = out.positions.len() as i32;
    out.positions.push(co.to_array());
    map.point.push(src);
    id
}

fn distance_scale(a: Vec3, b: Vec3) -> f32 {
    let sine = ((1. - a.dot(b).clamp(-1., 1.)) * 0.5).sqrt();
    if sine > f32::EPSILON {
        sine.recip()
    } else {
        1.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_modifiers_wireframe_open_face_boundaries() {
        let src = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]].into(),
            edges: vec![[0, 1], [1, 2], [2, 3], [3, 0]].into(),
            corner_verts: vec![0, 1, 2, 3].into(),
            corner_edges: vec![0, 1, 2, 3].into(),
            face_offsets: vec![0, 4].into(),
            ..Default::default()
        };
        let s = Settings {
            thickness: 0.12,
            offset: 0.,
            min_weight: 0.,
            crease: 1.,
            flags: 2 | 4 | 8,
            mat_offset: 0,
            max_mat: 0,
            group: None,
        };
        let mesh = construct(&src, &s).unwrap();
        assert_eq!((mesh.positions.len(), mesh.face_count()), (16, 16));
        assert!(
            mesh.positions
                .iter()
                .any(|p| (Vec3::from(*p) - Vec3::new(-0.06, -0.06, 0.)).length() < 1e-6)
        );
        assert!(
            mesh.positions
                .iter()
                .any(|p| (Vec3::from(*p) - Vec3::new(0.06, 0.06, 0.)).length() < 1e-6)
        );
    }
}
