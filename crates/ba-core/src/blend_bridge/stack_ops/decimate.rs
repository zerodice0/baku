use super::{Remap, face_normal, group, original_cage, weight};
use crate::blend_bridge::eval::{charge, layer_maps, nodes_mesh::NodesContext};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::{AttributeLayer, Mesh, MeshDomain},
    scene::{ModifierSummary, Object},
};
use glam::Vec3;
use rustc_hash::FxHashMap;
use std::collections::{BTreeMap, HashSet, VecDeque};

type Corner = (i32, usize);

#[derive(Clone)]
struct Polygon {
    owner: usize,
    corners: Vec<Corner>,
}

pub(super) fn apply(
    file: &Blend<'_>,
    _: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    _: &NodesContext<'_>,
    budget: &mut usize,
    authored: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing decimate settings")?;
    let ratio = raw.float("percent");
    let iters = raw.int("iter").max(0) as usize;
    let mode = raw.int("mode");
    let angle = raw.float("angle");
    if (mode == 0 && ratio == 1.) || (mode == 1 && iters == 0) || (mode == 2 && angle == 0.) {
        return Ok(mesh.clone());
    }
    ensure!(
        mesh.face_count() > 3,
        "Decimate requires more than three input faces"
    );
    let mesh = original_cage(mesh)?;
    let flags = raw.int("flag");
    let mut out = match mode {
        0 => {
            ensure!(flags & 8 == 0, "symmetric Decimate collapse is unsupported");
            let factor = raw.float("defgrp_factor");
            let weights = group(&mesh, raw.string("defgrp_name"))
                .filter(|_| factor > 0. && !mesh.weights.is_empty())
                .map(|g| {
                    (0..mesh.positions.len())
                        .map(|i| {
                            let w = weight(&mesh, i, g);
                            if flags & 1 == 0 { w } else { 1. - w }
                        })
                        .collect()
                });
            collapse(&mesh, ratio, flags & 2 != 0, weights, factor, None)
        }
        1 => unsubdivide(&mesh, iters),
        2 => {
            charge(
                budget,
                mesh.positions.len() + mesh.corner_verts.len() + mesh.edges.len(),
            )?;
            let delimit = raw.int("delimit");
            let seam = if delimit & 4 != 0 && authored {
                file.generic_attributes(&mesh)?.0.into_iter().find_map(|a| {
                    if a.name != ".uv_seam" || a.domain != MeshDomain::Edge {
                        return None;
                    }
                    if let ba_blend::mesh::AttributeValues::Bool(values) = a.values {
                        Some(values)
                    } else {
                        None
                    }
                })
            } else {
                None
            };
            ensure!(
                delimit & 4 == 0
                    || authored
                    || mesh.colors.iter().any(|c| c.name == ".ba_pb..uv_seam"),
                "missing generated seam attributes"
            );
            dissolve(
                &mesh,
                angle,
                flags & 4 != 0,
                delimit,
                seam.as_deref(),
                budget,
            )
        }
        _ => anyhow::bail!("invalid Decimate mode"),
    }?;
    layer_maps::bmesh_round_trip(&mut out, true);
    Ok(out)
}

type MappedStep<'a> = &'a mut dyn FnMut(&Mesh, Remap, &[(usize, usize, f32)]);

pub(crate) fn edit_reduction(
    mesh: &Mesh, ratio: f32, weights: Vec<f32>, weight_factor: f32, apply: MappedStep<'_>,
) -> Result<()> {
    collapse(mesh, ratio, false, Some(weights), weight_factor, Some(apply))?;
    Ok(())
}

fn polygons(mesh: &Mesh) -> Vec<Polygon> {
    mesh.face_offsets
        .windows(2)
        .enumerate()
        .map(|(f, w)| Polygon {
            owner: f,
            corners: (w[0] as usize..w[1] as usize)
                .map(|c| (mesh.corner_verts[c], c))
                .collect(),
        })
        .collect()
}

fn compact(
    mesh: &Mesh,
    positions: &[[f32; 3]],
    keep: &[bool],
    faces: &[Polygon],
    loose: impl IntoIterator<Item = [i32; 2]>,
) -> Result<Mesh> {
    let (mut out,map) = compact_mapped(mesh, positions, keep, faces, loose)?;
    map.attributes(mesh, &mut out);
    Ok(out)
}

fn compact_mapped(
    mesh: &Mesh,
    positions: &[[f32; 3]],
    keep: &[bool],
    faces: &[Polygon],
    loose: impl IntoIterator<Item = [i32; 2]>,
) -> Result<(Mesh,Remap)> {
    let mut map = Remap { bmesh: true, ..Default::default() };
    let mut out = Mesh {
        face_offsets: vec![0].into(),
        ..Default::default()
    };
    let mut point = vec![-1; positions.len()];
    for (i, (&co, &keep)) in positions.iter().zip(keep).enumerate() {
        if keep {
            point[i] = out.positions.len() as i32;
            out.positions.push(co);
            map.point.push(i);
        }
    }
    let mut wire = HashSet::new();
    for [a, b] in loose {
        let [a, b] = [point[a as usize], point[b as usize]];
        if a >= 0 && b >= 0 && a != b && wire.insert(sorted(a, b)) {
            out.edges.push([a, b]);
        }
    }
    for face in faces {
        map.face(
            &mut out,
            face.owner,
            face.corners.iter().map(|&(v, c)| (point[v as usize], c)),
        );
    }
    map.edges(mesh, &mut out)?;
    Ok((out,map))
}

fn sorted(a: i32, b: i32) -> (i32, i32) {
    (a.min(b), a.max(b))
}
fn loose(mesh: &Mesh) -> Vec<[i32; 2]> {
    let mut used = vec![false; mesh.edges.len()];
    for &e in &mesh.corner_edges {
        if let Some(used) = used.get_mut(e as usize) {
            *used = true;
        }
    }
    mesh.edges.iter().zip(used).filter_map(|(&e, used)| (!used).then_some(e)).collect()
}

fn collapse(
    mesh: &Mesh,
    ratio: f32,
    triangulate: bool,
    weights: Option<Vec<f32>>,
    factor: f32,
    edit: Option<MappedStep<'_>>,
) -> Result<Mesh> {
    let mut triangles = Vec::new();
    let mut provenance = Vec::new();
    let mut additional_faces = Vec::new();
    let mut tess = Vec::new();
    let mut edges = mesh
        .edges
        .iter()
        .map(|e| e.map(|v| v as u32))
        .collect::<Vec<_>>();
    let key = |[a, b]: [u32; 2]| (a.min(b), a.max(b));
    let mut known_edges: HashSet<_> = edges.iter().copied().map(key).collect();
    for p in polygons(mesh) {
        let n = p.corners.len();
        let point = |i: usize| mesh.positions[p.corners[i].0 as usize];
        tess.clear();
        if n == 3 {
            tess.push([0, 1, 2]);
        } else if n == 4 {
            tess.extend(super::triangulate::split_quad(
                [point(0), point(1), point(2), point(3)],
                0,
            ));
        } else {
            crate::triangulate::checked_triangles(n, point, &mut tess)?;
        }
        for (i, &t) in tess.iter().enumerate() {
            let verts = t.map(|i| p.corners[i].0 as u32);
            for edge in [
                [verts[2], verts[0]],
                [verts[0], verts[1]],
                [verts[1], verts[2]],
            ] {
                if known_edges.insert(key(edge)) {
                    edges.push(edge);
                }
            }
            let source = (p.owner, t.map(|i| p.corners[i].1));
            if i + 1 == tess.len() {
                triangles.push(verts);
                provenance.push(source);
            } else {
                additional_faces.push((verts, source));
            }
        }
    }
    for (vertices, source) in additional_faces {
        triangles.push(vertices);
        provenance.push(source);
    }
    let mut result = ba_remesh_gpu::modifier_collapse(
        &mesh.positions,
        &triangles,
        &edges,
        ratio,
        weights,
        factor,
    )?;
    if result.steps.is_empty() {
        return Ok(mesh.clone());
    }
    let keep: Vec<_> = result
        .parent
        .iter()
        .enumerate()
        .map(|(i, &p)| p as usize == i)
        .collect();
    let mut faces = Vec::<Polygon>::new();
    if !triangulate {
        result
            .triangles
            .sort_unstable_by_key(|&(i, _)| (provenance[i].0, i));
    }
    for (i, verts) in result.triangles {
        let (owner, corners) = provenance[i];
        let face = Polygon {
            owner,
            corners: verts
                .into_iter()
                .zip(corners)
                .map(|(v, c)| (v as i32, c))
                .collect(),
        };
        if !triangulate
            && let Some(other) = faces
                .iter_mut()
                .rev()
                .take_while(|f| f.owner == owner)
                .find_map(|f| join(&f.corners, &face.corners).map(|joined| (f, joined)))
        {
            other.0.corners = other.1;
        } else {
            faces.push(face);
        }
    }
    let wires = loose(mesh).into_iter().map(|e| e.map(|v| result.parent[v as usize] as i32));
    if let Some(edit) = edit {
        let (out,map)=compact_mapped(mesh,&result.positions,&keep,&faces,wires)?;
        edit(&out,map,&result.steps);
        return Ok(out);
    }
    let mut source = mesh.clone();
    // Faces the collapse had to triangulate come back unselected.
    if let Some(selected) = source.layers.iter_mut().find(|layer| layer.name == ".select_poly") {
        let values: Vec<bool> = selected.bools().iter().zip(mesh.face_offsets.windows(2))
            .map(|(&on, range)| on && range[1] - range[0] == 3)
            .collect();
        *selected = AttributeLayer::from_bools(&selected.name, selected.domain, &values);
    }
    for layer in source.layers.iter_mut().filter(|layer| layer.domain == MeshDomain::Point) {
        *layer = layer.collapse(&result.steps);
    }
    let mut edited_weights = std::collections::HashMap::<usize, Vec<(u32, f32)>>::new();
    for (u, v, t) in result.steps {
        for layer in source
            .colors
            .iter_mut()
            .filter(|layer| layer.domain == MeshDomain::Point)
        {
            if layer.name == super::ORIGINAL_POINT
                || layer.name.starts_with(".ba_pi.")
                || layer.name.starts_with(".ba_pb.")
            {
                continue;
            }
            if let (Some(a), Some(b)) = (layer.values.get(u).copied(), layer.values.get(v).copied())
            {
                layer.values[u] = std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t);
            }
        }
        for layer in &mut source.float2_attributes {
            if layer.domain == MeshDomain::Point
                && let (Some(a), Some(b)) =
                    (layer.values.get(u).copied(), layer.values.get(v).copied())
            {
                std::sync::Arc::make_mut(&mut layer.values)[u] =
                    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t);
            }
        }
        if !source.weights.is_empty() {
            let row = |i| edited_weights.get(&i).map_or(&source.weights[i], Vec::as_slice);
            let mut weights = BTreeMap::<_, f32>::new();
            for &(g, w) in row(u) {
                *weights.entry(g).or_default() += w * (1. - t);
            }
            for &(g, w) in row(v) {
                *weights.entry(g).or_default() += w * t;
            }
            edited_weights.insert(u, weights.into_iter()
                .map(|(g, w)| (g, w.clamp(0., 1.))).collect());
        }
    }
    if !edited_weights.is_empty() {
        source.weights = source.weights.iter().enumerate()
            .map(|(i, row)| edited_weights.get(&i).map_or(row, Vec::as_slice)).collect();
    }
    compact(
        &source,
        &result.positions,
        &keep,
        &faces,
        wires,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube() -> Mesh {
        let mut cube = Mesh {
            positions: vec![
                [1., 1., 1.],
                [1., 1., -1.],
                [1., -1., 1.],
                [1., -1., -1.],
                [-1., 1., 1.],
                [-1., 1., -1.],
                [-1., -1., 1.],
                [-1., -1., -1.],
            ].into(),
            edges: vec![
                [5, 7],
                [1, 5],
                [0, 1],
                [7, 6],
                [2, 3],
                [4, 5],
                [2, 6],
                [0, 2],
                [7, 3],
                [6, 4],
                [4, 0],
                [3, 1],
            ].into(),
            face_offsets: vec![0, 4, 8, 12, 16, 20, 24].into(),
            corner_verts: vec![
                0, 4, 6, 2, 3, 2, 6, 7, 7, 6, 4, 5, 5, 1, 3, 7, 1, 0, 2, 3, 5, 4, 0, 1,
            ].into(),
            ..Default::default()
        };
        super::super::stack_geometry::edges(&mut cube).unwrap();
        cube
    }

    #[test]
    fn parity_modifiers_decimate_collapse_tetrahedron() {
        let cage = collapse(&cube(), 0.45, true, None, 1., None).unwrap();
        assert_eq!(
            (cage.positions.len(), cage.face_count(), cage.edges.len()),
            (4, 4, 6)
        );
        assert!(cage.face_offsets.windows(2).all(|w| w[1] - w[0] == 3));
        assert_eq!(
            cage.positions,
            [
                [1., -1. / 3., 1.],
                [1., 1. / 3., -1.],
                [-1., -1. / 3., -1.],
                [-1., 1. / 3., 1.],
            ]
        );
    }

    #[test]
    fn parity_modifiers_decimate_unsubdivide_cube() {
        let cage = unsubdivide(&cube(), 1).unwrap();
        assert_eq!(
            (cage.positions.len(), cage.face_count(), cage.edges.len()),
            (4, 4, 6)
        );
        assert!(cage.face_offsets.windows(2).all(|w| w[1] - w[0] == 3));
    }

    #[test]
    fn parity_modifiers_decimate_dissolve_triangulated_cube() {
        let mut mesh = cube();
        let quads = std::mem::take(&mut mesh.corner_verts);
        mesh.corner_edges.clear();
        mesh.corner_verts = quads
            .chunks_exact(4)
            .flat_map(|q| [q[0], q[1], q[2], q[0], q[2], q[3]])
            .collect();
        mesh.face_offsets = (0..=12).map(|i| i * 3).collect();
        super::super::stack_geometry::edges(&mut mesh).unwrap();
        let cage = dissolve(&mesh, 5_f32.to_radians(), false, 0, None, &mut 10_000).unwrap();
        assert_eq!(
            (cage.positions.len(), cage.face_count(), cage.edges.len()),
            (8, 6, 12)
        );
        assert!(cage.face_offsets.windows(2).all(|w| w[1] - w[0] == 4));
    }
}

/// Cancel a disk's shared edges, then follow the remaining oriented boundary.
/// A non-disk result cannot be represented by a single Blender polygon.
fn join(a: &[Corner], b: &[Corner]) -> Option<Vec<Corner>> {
    let mut boundary = BTreeMap::<(i32, i32), usize>::new();
    let mut cancelled = false;
    for corners in [a, b] {
        for (&(u, c), &(v, _)) in corners.iter().zip(corners.iter().cycle().skip(1)) {
            if boundary.remove(&(v, u)).is_some() {
                cancelled = true;
            } else if boundary.insert((u, v), c).is_some() {
                return None;
            }
        }
    }
    if !cancelled || boundary.len() < 3 {
        return None;
    }
    let start = a
        .iter()
        .find(|(u, _)| {
            boundary
                .range((*u, i32::MIN)..=(*u, i32::MAX))
                .next()
                .is_some()
        })?
        .0;
    let mut result = Vec::with_capacity(boundary.len());
    let mut u = start;
    loop {
        let mut exits = boundary.range((u, i32::MIN)..=(u, i32::MAX));
        let (&k, &c) = exits.next()?;
        if exits.next().is_some() {
            return None;
        }
        boundary.remove(&k);
        result.push((u, c));
        u = k.1;
        if u == start {
            return boundary.is_empty().then_some(result);
        }
    }
}

fn dissolve(
    mesh: &Mesh,
    angle: f32,
    boundary: bool,
    delimit: i64,
    seam: Option<&[bool]>,
    budget: &mut usize,
) -> Result<Mesh> {
    ensure!(angle.is_finite() && angle >= 0., "invalid dissolve angle");
    let mut polys: Vec<_> = polygons(mesh).into_iter().map(Some).collect();
    let mut parent: Vec<_> = (0..polys.len()).collect();
    let normal = |corners: &[Corner]| {
        face_normal(mesh, &corners.iter().map(|&(v, _)| v).collect::<Vec<_>>())
    };
    let normals: Vec<_> = polys
        .iter()
        .map(|p| normal(&p.as_ref().unwrap().corners))
        .collect();
    let mut edges = vec![Vec::new(); mesh.edges.len()];
    for (f, w) in mesh.face_offsets.windows(2).enumerate() {
        let (start, end) = (w[0] as usize, w[1] as usize);
        for c in start..end {
            edges[mesh.corner_edges[c] as usize].push((
                f,
                c,
                if c + 1 == end { start } else { c + 1 },
            ));
        }
    }
    let threshold = angle.cos();
    let root = |parents: &[usize], mut x: usize| {
        while parents[x] != x {
            x = parents[x];
        }
        x
    };
    let seam_layer = mesh
        .colors
        .iter()
        .find(|a| a.name == ".ba_pb..uv_seam" && a.domain == MeshDomain::Edge);
    let mut candidates = Vec::new();
    for (e, pairs) in edges.iter().enumerate() {
        let [(f, a, b), (g, c, d)] = pairs.as_slice() else {
            continue;
        };
        if mesh.corner_verts[*a] != mesh.corner_verts[*d]
            || mesh.corner_verts[*b] != mesh.corner_verts[*c]
        {
            continue;
        }
        if delimit & 2 != 0 && mesh.material_indices.get(*f) != mesh.material_indices.get(*g) {
            continue;
        }
        if delimit & 4 != 0
            && (seam.and_then(|s| s.get(e)) == Some(&true)
                || seam_layer
                    .and_then(|s| s.values.get(e))
                    .is_some_and(|v| v[0] != 0.))
        {
            continue;
        }
        if delimit & 8 != 0 && mesh.sharp_edge.get(e) == Some(&true) {
            continue;
        }
        if delimit & 16 != 0
            && mesh.uv_maps.iter().any(|u| {
                u.values.get(*a) != u.values.get(*d) || u.values.get(*b) != u.values.get(*c)
            })
        {
            continue;
        }
        let cos = normals[*f].dot(normals[*g]);
        if cos >= threshold {
            candidates.push((cos, *f, *g));
        }
    }
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, f, g) in candidates {
        let f = root(&parent, f);
        let g = root(&parent, g);
        if f == g {
            continue;
        }
        let (keep, discard) = (f.min(g), f.max(g));
        let a = &polys[keep].as_ref().unwrap().corners;
        let b = &polys[discard].as_ref().unwrap().corners;
        charge(budget, a.len() + b.len())?;
        if normal(a).dot(normal(b)) >= threshold
            && let Some(joined) = join(a, b)
        {
            polys[keep].as_mut().unwrap().corners = joined;
            polys[discard] = None;
            parent[discard] = keep;
        }
    }
    let mut polys: Vec<_> = polys.into_iter().flatten().collect();
    let wire = loose(mesh);
    let mut old_used = vec![false; mesh.positions.len()];
    for &v in &mesh.corner_verts {
        old_used[v as usize] = true;
    }
    let mut keep: Vec<_> = old_used.iter().map(|&x| !x).collect();
    let mut neighbors = vec![HashSet::new(); keep.len()];
    for p in &polys {
        for (&(a, _), &(b, _)) in p.corners.iter().zip(p.corners.iter().cycle().skip(1)) {
            neighbors[a as usize].insert(b);
            neighbors[b as usize].insert(a);
        }
    }
    for [a, b] in &wire {
        neighbors[*a as usize].insert(*b);
        neighbors[*b as usize].insert(*a);
        keep[*a as usize] = true;
        keep[*b as usize] = true;
    }
    for p in &mut polys {
        let mut i = 0;
        while i < p.corners.len() && p.corners.len() > 3 {
            let n = p.corners.len();
            let (a, b, c) = (
                p.corners[(i + n - 1) % n].0,
                p.corners[i].0,
                p.corners[(i + 1) % n].0,
            );
            let [a_pos, b_pos, c_pos] = [a, b, c].map(|v| Vec3::from(mesh.positions[v as usize]));
            let straight = (b_pos - a_pos)
                .normalize_or_zero()
                .dot((c_pos - b_pos).normalize_or_zero());
            if !keep[b as usize]
                && neighbors[b as usize].len() == 2
                && straight >= (if boundary { threshold } else { 1. - 1e-6 })
            {
                p.corners.remove(i);
            } else {
                i += 1;
            }
        }
    }
    for p in &polys {
        for &(v, _) in &p.corners {
            keep[v as usize] = true;
        }
    }
    compact(mesh, &mesh.positions, &keep, &polys, wire)
}

/// Most faces fit in the inline key. Sort the vertices, not the source
/// corners, so this ignores winding without affecting attribute provenance.
#[derive(Eq, Hash, PartialEq)]
enum FaceKey {
    Tri([i32; 3]),
    Quad([i32; 4]),
    Ngon(Vec<i32>),
}

impl FaceKey {
    fn new(corners: &[Corner]) -> Self {
        fn key<const N: usize>(corners: &[Corner]) -> [i32; N] {
            let mut key = std::array::from_fn(|i| corners[i].0);
            key.sort_unstable();
            key
        }
        match corners.len() {
            3 => Self::Tri(key(corners)),
            4 => Self::Quad(key(corners)),
            _ => {
                let mut key: Vec<_> = corners.iter().map(|c| c.0).collect();
                key.sort_unstable();
                Self::Ngon(key)
            }
        }
    }
}

fn unsubdivide(input: &Mesh, iterations: usize) -> Result<Mesh> {
    let mut mesh = std::borrow::Cow::Borrowed(input);
    for _ in 0..iterations {
        let mut faces = polygons(&mesh).into_iter().map(Some).collect::<Vec<_>>();
        let mut keys = FxHashMap::<FaceKey, usize>::with_capacity_and_hasher(faces.len(), Default::default());
        for face in faces.iter().flatten() {
            *keys.entry(FaceKey::new(&face.corners)).or_default() += 1;
        }
        let mut wire = loose(&mesh);
        let mut wire_users = FxHashMap::<i32, Vec<usize>>::default();
        for (i, edge) in wire.iter().enumerate() {
            for &v in edge {
                wire_users.entry(v).or_default().push(i);
            }
        }
        let mut users = vec![0u32; mesh.edges.len()];
        for &e in &mesh.corner_edges {
            users[e as usize] += 1;
        }
        let mut neighbors = vec![Vec::new(); mesh.positions.len()];
        let mut incident = vec![Vec::new(); mesh.positions.len()];
        for (f, p) in faces.iter().enumerate() {
            for &(v, _) in &p.as_ref().unwrap().corners {
                incident[v as usize].push(f);
            }
        }
        for (i, &[a, b]) in mesh.edges.iter().enumerate() {
            neighbors[a as usize].push((b, i));
            neighbors[b as usize].push((a, i));
        }
        let mut tags: Vec<i8> = neighbors
            .iter()
            .map(|edges| {
                let mut degree = [0; 3];
                for &(_, e) in edges {
                    if users[e] >= 3 {
                        return 1;
                    }
                    degree[users[e] as usize] += 1;
                }
                if matches!(degree, [0, 0, 2..=4] | [0, 2, 1] | [2, 0, 0]) {
                    0
                } else {
                    1
                }
            })
            .collect();
        for start in 0..tags.len() {
            if tags[start] != 0 {
                continue;
            }
            tags[start] = 1;
            let mut queue = VecDeque::from([start]);
            while let Some(i) = queue.pop_front() {
                for &(v, _) in &neighbors[i] {
                    if tags[v as usize] == 0 {
                        tags[v as usize] = -tags[i];
                        queue.push_back(v as usize);
                    }
                }
            }
        }
        let mut keep = vec![true; tags.len()];
        let mut spawned = Vec::new();
        let mut fan = FxHashMap::<i32, (i32, usize, usize)>::default();
        for (v, tag) in tags.into_iter().enumerate() {
            if tag != -1 {
                continue;
            }
            let adj = &neighbors[v];
            let fids = &incident[v];
            if fids.is_empty() {
                // A loose degree-two chain reduces to one edge.
                let [(a, _), (b, _)] = adj.as_slice() else {
                    continue;
                };
                if let Some(ids) = wire_users.remove(&(v as i32)) {
                    for id in ids {
                        wire[id] = [-1; 2];
                    }
                }
                for &u in [a, b] {
                    wire_users.entry(u).or_default().push(wire.len());
                }
                wire.push([*a, *b]);
                keep[v] = false;
                continue;
            }
            fan.clear();
            let mut ok = true;
            for &f in fids {
                let Some(face) = &faces[f] else {
                    ok = false;
                    break;
                };
                let Some(k) = face.corners.iter().position(|&(i, _)| i as usize == v) else {
                    ok = false;
                    break;
                };
                let len = face.corners.len();
                let before = face.corners[(k + len - 1) % len];
                let after = face.corners[(k + 1) % len];
                if fan.insert(before.0, (after.0, before.1, after.1)).is_some() {
                    ok = false;
                    break;
                }
            }
            if !ok || fan.is_empty() {
                continue;
            }
            let mut start = fan
                .keys()
                .copied()
                .filter(|u| !fan.values().any(|&(to, _, _)| to == *u))
                .min();
            let open = start.is_some();
            if start.is_none() {
                start = fan.keys().copied().min();
            }
            let start = start.unwrap();
            let mut cursor = start;
            let mut corners = Vec::with_capacity(fan.len() + 1);
            while let Some((next, src, end)) = fan.remove(&cursor) {
                corners.push((cursor, src));
                cursor = next;
                if cursor == start {
                    break;
                }
                if open && !fan.contains_key(&cursor) {
                    corners.push((cursor, end));
                }
            }
            if !fan.is_empty() || (corners.len() < 3 && adj.len() != 2) {
                continue;
            }
            if corners.len() >= 3 {
                let owner = faces[fids[0]].as_ref().unwrap().owner;
                let slot = keys.entry(FaceKey::new(&corners)).or_default();
                if *slot != 0 {
                    continue;
                }
                *slot = 1;
                // Neighboring faces keep their orientation on the shortened
                // boundary. The new fan face traverses it in reverse.
                corners.reverse();
                spawned.push(Polygon { owner, corners });
            }
            for &f in fids {
                let face = faces[f].as_mut().unwrap();
                let std::collections::hash_map::Entry::Occupied(mut entry) =
                    keys.entry(FaceKey::new(&face.corners))
                else {
                    unreachable!("a live face has a counted key");
                };
                *entry.get_mut() -= 1;
                if *entry.get() == 0 {
                    entry.remove();
                }
                if face.corners.len() == 3 {
                    faces[f] = None;
                } else {
                    face.corners.retain(|&(i, _)| i as usize != v);
                    *keys.entry(FaceKey::new(&face.corners)).or_default() += 1;
                }
            }
            keep[v] = false;
        }
        if keep.iter().all(|&k| k) {
            break;
        }
        let faces: Vec<_> = faces.into_iter().flatten().chain(spawned).collect();
        let wire = wire.into_iter().filter(|e| e[0] >= 0);
        mesh = std::borrow::Cow::Owned(compact(&mesh, &mesh.positions, &keep, &faces, wire)?);
    }
    Ok(mesh.into_owned())
}
