//! Merge by Distance (all vertices): the KD-tree duplicate pass and the
//! welding topology and attribute mixing of `mesh_merge_verts.cc`.

use super::layer_maps::{MergeMaps, NEW};
use super::mesh_nodes::{Attr, Data, Domain, Geo, Kind, Storage};
use anyhow::{Result, ensure};
use ba_blend::{Blend, mesh::Mesh as BlendMesh};
use std::collections::HashMap;

const OUT_OF_CONTEXT: i32 = -1;
const ELEM_COLLAPSED: i32 = -2;
const ELEM_DUPLICATE: i32 = -3;

#[derive(Clone, Copy, Default)]
struct Removed {
    faces: usize,
    corners: usize,
}

#[derive(Clone, Copy)]
struct WeldFace {
    face_dst: i32,
    face_src: usize,
    corner_start: usize,
    corner_end: usize,
    corners_num: usize,
}

fn mix_indices(data: &Data, indices: &[usize]) -> Data {
    match data {
        Data::Bool(v) => Data::Bool(vec![indices.iter().any(|&i| v[i])]),
        Data::Int(v) => {
            let weight = 1.0f32 / indices.len() as f32;
            let mut acc = 0.0f64;
            for &i in indices {
                acc += v[i] as f64 * weight as f64;
            }
            Data::Int(vec![acc.round() as i32])
        }
        Data::Float(v) => {
            let weight = 1.0f32 / indices.len() as f32;
            let mut acc = 0.0f32;
            for &i in indices {
                acc += v[i] * weight;
            }
            Data::Float(vec![acc])
        }
        Data::Vector(v) => {
            let weight = 1.0f32 / indices.len() as f32;
            let mut acc = [0.0f32; 3];
            for &i in indices {
                acc[0] += v[i][0] * weight;
                acc[1] += v[i][1] * weight;
                acc[2] += v[i][2] * weight;
            }
            Data::Vector(vec![acc])
        }
        Data::Matrix(v) => Data::Matrix(vec![super::mesh_nodes::mix_matrices(indices.iter().map(|&i| (v[i], 1.0)))]),
    }
}

fn scalar_at(data: &Data, index: usize) -> Data {
    data.gather(&[index])
}

fn uniform_data(kind: Kind, value: &Data, n: usize) -> Data {
    let v = if value.len() == 0 {
        Data::zeros(kind, 1)
    } else {
        scalar_at(value, 0)
    };
    match (&v, kind) {
        (Data::Bool(x), Kind::Bool) => Data::Bool(vec![x[0]; n]),
        (Data::Int(x), Kind::Int) => Data::Int(vec![x[0]; n]),
        (Data::Float(x), Kind::Float) => Data::Float(vec![x[0]; n]),
        (Data::Vector(x), Kind::Vector) => Data::Vector(vec![x[0]; n]),
        (Data::Matrix(x), Kind::Matrix) => Data::Matrix(vec![x[0]; n]),
        _ => Data::zeros(kind, n),
    }
}

#[allow(clippy::too_many_arguments)]
fn mix_attr(
    name: &str,
    domain: Domain,
    kind: Kind,
    data: &Data,
    storage: Storage,
    dst_to_src: &[usize],
    mixed: &[(usize, Vec<usize>)],
    dst_len: usize,
) -> Attr {
    if storage == Storage::Single {
        return Attr {
            name: name.to_owned(),
            domain,
            data: uniform_data(kind, data, dst_len),
            storage: Storage::Single,
        };
    }
    let mixed_map: HashMap<usize, &Vec<usize>> = mixed.iter().map(|(d, g)| (*d, g)).collect();
    let mut out = Data::zeros(kind, dst_len);
    for j in 0..dst_len {
        let value = if let Some(group) = mixed_map.get(&j) {
            mix_indices(data, group)
        } else {
            scalar_at(data, dst_to_src[j])
        };
        match (&mut out, &value) {
            (Data::Bool(o), Data::Bool(v)) => o[j] = v[0],
            (Data::Int(o), Data::Int(v)) => o[j] = v[0],
            (Data::Float(o), Data::Float(v)) => o[j] = v[0],
            (Data::Vector(o), Data::Vector(v)) => o[j] = v[0],
            (Data::Matrix(o), Data::Matrix(v)) => o[j] = v[0],
            _ => unreachable!(),
        }
    }
    Attr {
        name: name.to_owned(),
        domain,
        data: out,
        storage: match storage {
            Storage::Single => Storage::Single,
            _ => Storage::Array,
        },
    }
}

fn collapse_weld_face(
    face: &mut WeldFace,
    corner_edges: &[i32],
    edge_target: &[i32],
    corner_next: &mut [i32],
    removed: &mut Removed,
) -> usize {
    let mut face_size = face.corner_end - face.corner_start + 1;
    let mut corner_prev: i32 = -1;
    let mut changed_corner_start = false;
    let mut corner = face.corner_start;
    loop {
        if edge_target[corner_edges[corner] as usize] == ELEM_COLLAPSED {
            if face_size == 3 {
                face.face_dst = ELEM_COLLAPSED;
                removed.faces += 1;
                removed.corners += 3;
                return 0;
            }
            if corner == face.corner_start {
                changed_corner_start = true;
            }
            removed.corners += 1;
            face_size -= 1;
        } else {
            if changed_corner_start {
                face.corner_start = corner;
                changed_corner_start = false;
            }
            if corner_prev != -1 {
                corner_next[corner_prev as usize] = corner as i32;
            }
            corner_prev = corner as i32;
        }
        let was_end = corner == face.corner_end;
        corner += 1;
        if was_end {
            break;
        }
    }
    corner_next[corner_prev as usize] = face.corner_start as i32;
    face.corner_end = corner_prev as usize;
    face.corners_num = face_size;
    face_size
}

#[allow(clippy::too_many_arguments)]
fn weld_face_split_recursive(
    face_idx: usize,
    mut face_size: usize,
    corner_verts: &[i32],
    vert_target: &[i32],
    vert_affected: &[bool],
    weld_faces: &mut Vec<WeldFace>,
    corner_next: &mut [i32],
    new_faces_num: &mut usize,
    removed: &mut Removed,
) {
    if face_size < 3 {
        return;
    }
    let mut removed_corners_num = 0usize;
    let mut corner_end = weld_faces[face_idx].corner_end;
    let mut corner_a_prev = corner_end;
    let mut corner_a = weld_faces[face_idx].corner_start;
    let face_src = weld_faces[face_idx].face_src;
    loop {
        let vert_a = vert_target[corner_verts[corner_a] as usize];
        if !vert_affected[vert_a as usize] {
            corner_a_prev = corner_a;
            corner_a = corner_next[corner_a] as usize;
            if corner_a == corner_end {
                break;
            }
            continue;
        }
        let mut dist_a = 1usize;
        let mut lb_prev = corner_a;
        let mut corner_b = corner_next[corner_a] as usize;
        loop {
            let vert_b = vert_target[corner_verts[corner_b] as usize];
            if vert_a != vert_b {
                dist_a += 1;
                lb_prev = corner_b;
                corner_b = corner_next[corner_b] as usize;
            } else {
                let dist_b = face_size - dist_a;
                if dist_a == 1 || dist_b == 1 {
                    debug_assert!(dist_a != dist_b);
                } else if dist_a == 2 && dist_b == 2 {
                    removed_corners_num += 4;
                    weld_faces[face_idx].face_dst = ELEM_COLLAPSED;
                    removed.faces += 1;
                    removed.corners += removed_corners_num;
                    return;
                } else {
                    corner_next[corner_a_prev] = corner_b as i32;
                    corner_next[lb_prev] = corner_a as i32;
                    if weld_faces[face_idx].corner_start == corner_a {
                        weld_faces[face_idx].corner_start = corner_b;
                    }
                    if dist_a == 2 {
                        removed_corners_num += 2;
                    } else if dist_b == 2 {
                        removed_corners_num += 2;
                        weld_faces[face_idx].corner_start = corner_a;
                        weld_faces[face_idx].corner_end = lb_prev;
                        corner_end = lb_prev;
                        face_size = dist_a;
                        break;
                    } else {
                        let new_idx = weld_faces.len();
                        weld_faces.push(WeldFace {
                            face_dst: OUT_OF_CONTEXT,
                            face_src,
                            corner_start: corner_a,
                            corner_end: lb_prev,
                            corners_num: dist_a,
                        });
                        *new_faces_num += 1;
                        weld_face_split_recursive(
                            new_idx,
                            dist_a,
                            corner_verts,
                            vert_target,
                            vert_affected,
                            weld_faces,
                            corner_next,
                            new_faces_num,
                            removed,
                        );
                    }
                    corner_a = corner_b;
                    face_size = dist_b;
                    dist_a = 1;
                }
                lb_prev = corner_b;
                corner_b = corner_next[corner_b] as usize;
            }
            if lb_prev == corner_end {
                break;
            }
        }
        corner_a_prev = corner_a;
        if corner_a == corner_end {
            break;
        }
        corner_a = corner_next[corner_a] as usize;
        if corner_a == corner_end {
            break;
        }
    }
    removed.corners += removed_corners_num;
    weld_faces[face_idx].corners_num = face_size;
}

fn canonical_face(verts: &[i32]) -> Vec<i32> {
    let n = verts.len();
    if n == 0 {
        return Vec::new();
    }
    let mut i_min = 0;
    for i in 1..n {
        if verts[i] < verts[i_min] {
            i_min = i;
        }
    }
    let base = (i_min + n) as i64;
    let prev = (base - 1).rem_euclid(n as i64) as usize;
    let next = (base + 1).rem_euclid(n as i64) as usize;
    let sign: i64 = if verts[next] < verts[prev] { 1 } else { -1 };
    (0..n)
        .map(|i| verts[((base + i as i64 * sign).rem_euclid(n as i64)) as usize])
        .collect()
}

fn mix_weights(group: &[usize], src: &[Vec<(u32, f32)>]) -> Vec<(u32, f32)> {
    if group.len() == 1 {
        return src[group[0]].clone();
    }
    let inv = 1.0f32 / group.len() as f32;
    let mut dw: Vec<(u32, f32)> = Vec::new();
    for &i in group {
        for &(def_nr, weight) in &src[i] {
            if let Some(entry) = dw.iter_mut().find(|e| e.0 == def_nr) {
                entry.1 += weight * inv;
            } else {
                dw.push((def_nr, weight * inv));
            }
        }
    }
    dw.sort_by_key(|e| e.0);
    dw
}

fn groups_map(
    src_to_target: &[i32],
    survivors: &[usize],
    src_to_dst: &[i32],
) -> (Vec<usize>, Vec<(usize, Vec<usize>)>) {
    let mut merged_by_dst: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, &target) in src_to_target.iter().enumerate() {
        if target != i as i32 && target >= 0 {
            let dst = src_to_dst[i];
            if dst >= 0 {
                merged_by_dst.entry(dst as usize).or_default().push(i);
            }
        }
    }
    let mut mixed = Vec::new();
    for (dst, sources) in merged_by_dst {
        let mut group = vec![survivors[dst]];
        group.extend(sources);
        mixed.push((dst, group));
    }
    mixed.sort_by_key(|(dst, _)| *dst);
    (survivors.to_vec(), mixed)
}

pub(in crate::blend_bridge::eval) fn weld_mesh(
    file: &Blend<'_>,
    mesh: &BlendMesh,
    materials: &[u64],
    slots: &[u64],
    authored: bool,
    selection: &[bool],
    distance: f32,
) -> Result<BlendMesh> {
    let geo = Geo::from_mesh(file, mesh, materials, authored)?;
    let Some(targets) = distance_targets(&geo.positions, selection, distance)? else {
        return Ok(mesh.clone());
    };
    welded_mesh(&geo, mesh, targets, true, materials, slots)
}

/// Weld `geo` (read from `mesh`) and carry the generic layers of `mesh`.
fn welded_mesh(
    geo: &Geo, mesh: &BlendMesh, targets: Vec<i32>, mix: bool, materials: &[u64], slots: &[u64],
) -> Result<BlendMesh> {
    let mut maps = None;
    let want = (!mesh.layers.is_empty()).then_some(&mut maps);
    let Some(welded) = weld_targets(geo, targets, mix, want)? else {
        return Ok(mesh.clone());
    };
    let mut out = welded.to_mesh(materials, slots)?;
    if let Some(maps) = maps {
        out.layers = maps.apply(&mesh.layers);
    }
    Ok(out)
}

pub(super) fn merge_by_distance_connected(
    geo: &Geo, selected: &[bool], distance: f32,
) -> Result<Option<Geo>> {
    ensure!(distance.is_finite() && distance >= 0.0, "invalid merge distance");
    ensure!(selected.len() == geo.positions.len(), "invalid merge selection");
    let mut parents:Vec<usize>=(0..geo.positions.len()).collect();
    let mut positions=geo.positions.clone();
    let mut sizes=vec![1;positions.len()];
    fn root(parents:&mut [usize],mut i:usize)->usize {
        while parents[i]!=i {
            let p=parents[i];
            parents[i]=parents[p];
            i=p;
        }
        i
    }
    let limit=distance*distance;
    for &[a,b] in &geo.edges {
        let (a,b)=(root(&mut parents,a as usize),root(&mut parents,b as usize));
        if a==b || !(selected[a]&&selected[b]) {continue;}
        let (a,b)=(a.min(b),a.max(b));
        let delta=glam::Vec3::from_array(positions[b])-glam::Vec3::from_array(positions[a]);
        if delta.length_squared()>limit {continue;}
        let total=sizes[a]+sizes[b];
        let influence=sizes[b] as f32/total as f32;
        positions[a]=(glam::Vec3::from_array(positions[a])+delta*influence).to_array();
        sizes[a]=total;
        parents[b]=a;
    }
    let targets=(0..parents.len()).map(|i|root(&mut parents,i) as i32).collect();
    weld_targets(geo, targets, true, None)
}

/// Weld each source into its target. Targets may themselves map to another vertex.
/// `mix` averages the data of merged elements; otherwise the target's is kept.
pub(in crate::blend_bridge::eval) fn weld_mesh_pairs(
    file: &Blend<'_>,
    mesh: &BlendMesh,
    materials: &[u64],
    slots: &[u64],
    authored: bool,
    pairs: &[(usize, usize)],
    mix: bool,
) -> Result<BlendMesh> {
    let geo = Geo::from_mesh(file, mesh, materials, authored)?;
    let targets = pair_targets(geo.positions.len(), pairs)?;
    welded_mesh(&geo, mesh, targets, mix, materials, slots)
}

pub(in crate::blend_bridge::eval) fn weld_array_targets(
    file: &Blend<'_>,
    mesh: &BlendMesh,
    materials: &[u64],
    targets: Vec<i32>,
) -> Result<Option<BlendMesh>> {
    let geo = Geo::from_mesh(file, mesh, materials, false)?;
    if targets.iter().enumerate().all(|(v, &target)| target == v as i32) {
        return Ok(None);
    }
    welded_mesh(&geo, mesh, targets, false, materials, materials).map(Some)
}

fn pair_targets(n: usize, pairs: &[(usize, usize)]) -> Result<Vec<i32>> {
    let mut targets: Vec<i32> = (0..n as i32).collect();
    for &(src, dst) in pairs {
        ensure!(src < n && dst < n, "weld vertex index out of range");
        ensure!(
            targets[src] == src as i32 || targets[src] == dst as i32,
            "multiple targets for weld vertex {src}"
        );
        targets[src] = dst as i32;
    }
    let mut resolved = vec![false; n];
    let mut path = Vec::new();
    for (src, _) in pairs.iter().copied() {
        let mut dst = src;
        while !resolved[dst] && targets[dst] != dst as i32 {
            let next = targets[dst];
            ensure!(next >= 0, "cyclic weld vertex mapping");
            path.push(dst);
            targets[dst] = -1;
            dst = next as usize;
        }
        let root = targets[dst];
        for vertex in path.drain(..) {
            targets[vertex] = root;
            resolved[vertex] = true;
        }
    }
    Ok(targets)
}

pub(super) fn merge_by_distance_all(
    geo: &Geo,
    selection: &[bool],
    distance: f32,
) -> Result<Option<Geo>> {
    let Some(targets) = distance_targets(&geo.positions, selection, distance)? else {
        return Ok(None);
    };
    weld_targets(geo, targets, true, None)
}

fn distance_targets(
    positions: &[[f32; 3]],
    selection: &[bool],
    distance: f32,
) -> Result<Option<Vec<i32>>> {
    let nverts = positions.len();
    ensure!(selection.len() == nverts, "merge selection size");
    let selected = || selection.iter().enumerate().filter_map(|(i, &s)| s.then_some(i));
    if distance.is_nan() {
        return Ok(None);
    }
    let radius_sq = distance * distance;
    let mut vert_target = vec![-1i32; nverts];
    let mut merged = false;
    let within = |a: [f32; 3], b: [f32; 3]| -> bool {
        let dx = a[0] - b[0];
        let dy = a[1] - b[1];
        let dz = a[2] - b[2];
        dx * dx + dy * dy + dz * dz <= radius_sq
    };
    if distance == 0.0 {
        let key = |p: [f32; 3]| -> (u32, u32, u32) {
            let norm = |v: f32| (if v == 0.0 { 0.0f32 } else { v }).to_bits();
            (norm(p[0]), norm(p[1]), norm(p[2]))
        };
        let mut buckets = rustc_hash::FxHashMap::default();
        for i in selected() {
            let first = *buckets.entry(key(positions[i])).or_insert(i);
            if i != first {
                vert_target[i] = first as i32;
                merged = true;
            }
        }
    } else {
        let cell = distance.abs();
        let cell_of = |p: [f32; 3]| -> (i64, i64, i64) {
            let f = |v: f32| -> i64 {
                if cell.is_infinite() {
                    0
                } else {
                    ((v as f64) / (cell as f64)).floor() as i64
                }
            };
            (f(p[0]), f(p[1]), f(p[2]))
        };
        // Each bucket is a chain of vertex IDs in a single dense allocation.
        // A representative always claims *all* still-unmapped neighbors, so
        // iteration order within an individual bucket does not affect targets.
        let mut grid = rustc_hash::FxHashMap::with_capacity_and_hasher(nverts, Default::default());
        let mut next = vec![usize::MAX; nverts];
        let mut low = [i64::MAX; 3];
        let mut high = [i64::MIN; 3];
        for j in selected() {
            let cell = cell_of(positions[j]);
            let coords = [cell.0, cell.1, cell.2];
            for k in 0..3 {
                low[k] = low[k].min(coords[k]);
                high[k] = high[k].max(coords[k]);
            }
            if let Some(prev) = grid.insert(cell, j) {
                next[j] = prev;
            }
        }
        for i in selected() {
            if vert_target[i] != -1 && vert_target[i] != i as i32 {
                continue;
            }
            let p = positions[i];
            let (cx, cy, cz) = cell_of(p);
            let mut found = false;
            let mut visit = |c| {
                let Some(&head) = grid.get(&c) else { return };
                let mut j = head;
                while j != usize::MAX {
                    if j != i && vert_target[j] == -1 && within(p, positions[j]) {
                        vert_target[j] = i as i32;
                        found = true;
                    }
                    j = next[j];
                }
            };
            if cell.is_infinite() {
                visit((cx, cy, cz));
            } else {
                // A planar (or linear) selection cannot have candidates in
                // neighbor slabs outside the occupied cell range.
                let neighbors = |axis: usize, value: i64| {
                    value.saturating_sub(1).max(low[axis])..=value.saturating_add(1).min(high[axis])
                };
                for x in neighbors(0, cx) {
                    for y in neighbors(1, cy) {
                        for z in neighbors(2, cz) {
                            visit((x, y, z));
                        }
                    }
                }
            }
            if found {
                vert_target[i] = i as i32;
                merged = true;
            }
        }
    }
    if !merged {
        return Ok(None);
    }
    for (v, target) in vert_target.iter_mut().enumerate() {
        if *target == -1 {
            *target = v as i32;
        }
    }
    Ok(Some(vert_target))
}

fn weld_targets(
    geo: &Geo, vert_target: Vec<i32>, mix_vertex_edge_data: bool, maps: Option<&mut Option<MergeMaps>>,
) -> Result<Option<Geo>> {
    let nverts = geo.positions.len();
    let removed_verts = vert_target
        .iter()
        .enumerate()
        .filter(|&(v, target)| *target != v as i32)
        .count();
    if removed_verts == 0 {
        return Ok(None);
    }
    ensure!(
        geo.instances.is_none() && !geo.cloud && geo.curves.is_none(),
        "unsupported weld geometry"
    );
    let mut vert_affected = vec![false; nverts];
    for v in 0..nverts {
        let target = vert_target[v] as usize;
        if target != v {
            vert_affected[v] = true;
            vert_affected[target] = true;
        }
    }
    // Edges.
    let edges = &geo.edges;
    let mut edge_target: Vec<i32> = (0..edges.len() as i32).collect();
    let mut weld_edges = Vec::new();
    let mut collapsed_edges_num = 0usize;
    for e in 0..edges.len() {
        let a = edges[e][0] as usize;
        let b = edges[e][1] as usize;
        if !(vert_affected[a] || vert_affected[b]) {
            continue;
        }
        if vert_target[a] != vert_target[b] {
            weld_edges.push(e);
        } else {
            edge_target[e] = ELEM_COLLAPSED;
            collapsed_edges_num += 1;
        }
    }
    let mut duplicate_edges_num = 0usize;
    {
        let mut by_pair: HashMap<(i32, i32), usize> = HashMap::new();
        for &e in &weld_edges {
            let a = vert_target[edges[e][0] as usize];
            let b = vert_target[edges[e][1] as usize];
            let key = if a < b { (a, b) } else { (b, a) };
            if let Some(&first) = by_pair.get(&key) {
                edge_target[e] = first as i32;
                duplicate_edges_num += 1;
            } else {
                by_pair.insert(key, e);
            }
        }
    }
    let removed_edges_num = collapsed_edges_num + duplicate_edges_num;
    let remaining_edge_ctx_num = weld_edges.len() - duplicate_edges_num;

    // Weld faces and corners.
    let faces_num = geo.face_count();
    let corners = &geo.corner_verts;
    let corner_edges = &geo.corner_edges;
    let mut corner_next = vec![0i32; corners.len()];
    let mut face_to_weld_face = vec![OUT_OF_CONTEXT; faces_num];
    let mut weld_faces: Vec<WeldFace> = Vec::new();
    for (f, face_slot) in face_to_weld_face.iter_mut().enumerate() {
        let range = geo.face(f);
        let affected = range.clone().any(|c| vert_affected[corners[c] as usize]);
        if !affected {
            continue;
        }
        for (c, slot) in corner_next
            .iter_mut()
            .enumerate()
            .take(range.end - 1)
            .skip(range.start)
        {
            *slot = (c + 1) as i32;
        }
        corner_next[range.end - 1] = range.start as i32;
        *face_slot = weld_faces.len() as i32;
        weld_faces.push(WeldFace {
            face_dst: OUT_OF_CONTEXT,
            face_src: f,
            corner_start: range.start,
            corner_end: range.end - 1,
            corners_num: range.len(),
        });
    }
    let mut new_faces_num = 0usize;
    let removed_faces_num;
    let mut removed_corners_num;
    if remaining_edge_ctx_num == 0 {
        let mut corners_removed = 0usize;
        for wf in &mut weld_faces {
            corners_removed += wf.corners_num;
            wf.face_dst = ELEM_COLLAPSED;
        }
        removed_faces_num = weld_faces.len();
        removed_corners_num = corners_removed;
    } else {
        let src_len = weld_faces.len();
        let mut removed = Removed::default();
        for i in 0..src_len {
            let face_size = collapse_weld_face(
                &mut weld_faces[i],
                corner_edges,
                &edge_target,
                &mut corner_next,
                &mut removed,
            );
            if face_size > 0 && face_size < 6 {
                weld_face_split_recursive(
                    i,
                    face_size,
                    corners,
                    &vert_target,
                    &vert_affected,
                    &mut weld_faces,
                    &mut corner_next,
                    &mut new_faces_num,
                    &mut removed,
                );
            }
        }
        for i in 0..src_len {
            if weld_faces[i].face_dst == OUT_OF_CONTEXT && weld_faces[i].corners_num >= 6 {
                let size = weld_faces[i].corners_num;
                weld_face_split_recursive(
                    i,
                    size,
                    corners,
                    &vert_target,
                    &vert_affected,
                    &mut weld_faces,
                    &mut corner_next,
                    &mut new_faces_num,
                    &mut removed,
                );
            }
        }
        removed_faces_num = removed.faces;
        removed_corners_num = removed.corners;
    }
    // Duplicate faces among the remaining weld faces.
    if removed_faces_num != weld_faces.len() {
        let mut seen: HashMap<Vec<i32>, usize> = HashMap::new();
        for (i, wf) in weld_faces.iter_mut().enumerate() {
            if wf.face_dst != OUT_OF_CONTEXT {
                continue;
            }
            let mut verts = Vec::with_capacity(wf.corners_num);
            let start = wf.corner_start;
            let mut c = start;
            loop {
                verts.push(vert_target[corners[c] as usize]);
                c = corner_next[c] as usize;
                if c == start {
                    break;
                }
            }
            let canon = canonical_face(&verts);
            if let std::collections::hash_map::Entry::Vacant(e) = seen.entry(canon) {
                e.insert(i);
            } else {
                wf.face_dst = ELEM_DUPLICATE;
                removed_corners_num += wf.corners_num;
            }
        }
    }

    // Vertex propagation.
    let vert_survivors: Vec<usize> = (0..nverts)
        .filter(|&v| vert_target[v] == v as i32)
        .collect();
    let dst_verts_num = nverts - removed_verts;
    ensure!(
        vert_survivors.len() == dst_verts_num,
        "vertex survivor count"
    );
    let dst_to_src_vert = &vert_survivors;
    let mut vert_src_to_dst = vec![0i32; nverts];
    for (dst, &src) in vert_survivors.iter().enumerate() {
        vert_src_to_dst[src] = dst as i32;
    }
    for v in 0..nverts {
        let t = vert_target[v];
        if t != v as i32 {
            vert_src_to_dst[v] = if t >= 0 {
                vert_src_to_dst[t as usize]
            } else {
                0
            };
        }
    }
    let vert_mixed = if mix_vertex_edge_data {
        groups_map(&vert_target, &vert_survivors, &vert_src_to_dst).1
    } else {
        Vec::new()
    };

    // Edge propagation.
    let edge_survivors: Vec<usize> = (0..edges.len())
        .filter(|&e| edge_target[e] == e as i32)
        .collect();
    ensure!(
        edge_survivors.len() == edges.len() - removed_edges_num,
        "edge survivor count"
    );
    let mut edge_src_to_dst = vec![0i32; edges.len()];
    for (dst, &src) in edge_survivors.iter().enumerate() {
        edge_src_to_dst[src] = dst as i32;
    }
    for e in 0..edges.len() {
        let t = edge_target[e];
        if t != e as i32 {
            edge_src_to_dst[e] = if t >= 0 {
                edge_src_to_dst[t as usize]
            } else {
                0
            };
        }
    }
    let edge_mixed = if mix_vertex_edge_data {
        groups_map(&edge_target, &edge_survivors, &edge_src_to_dst).1
    } else {
        Vec::new()
    };

    // Attributes: Point.
    let mut out_attrs: Vec<Attr> = Vec::new();
    for attr in &geo.attrs {
        if attr.domain != Domain::Point {
            continue;
        }
        if geo.groups.contains(&attr.name) {
            continue;
        }
        let attr_out = mix_attr(
            &attr.name,
            Domain::Point,
            attr.data.kind(),
            &attr.data,
            attr.storage,
            dst_to_src_vert,
            &vert_mixed,
            dst_verts_num,
        );
        out_attrs.push(attr_out);
    }
    // Edge attributes.
    for attr in &geo.attrs {
        if attr.domain != Domain::Edge || attr.name == ".edge_verts" {
            continue;
        }
        let attr_out = mix_attr(
            &attr.name,
            Domain::Edge,
            attr.data.kind(),
            &attr.data,
            attr.storage,
            &edge_survivors,
            &edge_mixed,
            edge_survivors.len(),
        );
        out_attrs.push(attr_out);
    }

    // Faces and corners.
    let kept_src_faces: Vec<usize> = (0..faces_num)
        .filter(|&f| {
            let ctx = face_to_weld_face[f];
            ctx == OUT_OF_CONTEXT || weld_faces[ctx as usize].face_dst == OUT_OF_CONTEXT
        })
        .collect();
    let new_start = weld_faces.len() - new_faces_num;
    let kept_new_faces: Vec<usize> = (new_start..weld_faces.len())
        .filter(|&i| weld_faces[i].face_dst == OUT_OF_CONTEXT)
        .collect();
    let dst_faces_num = kept_src_faces.len() + kept_new_faces.len();
    let dst_corners_num = corners.len() - removed_corners_num;
    let mut face_offsets = Vec::with_capacity(dst_faces_num + 1);
    face_offsets.push(0i32);
    let mut acc = 0i32;
    for &src_face in &kept_src_faces {
        let ctx = face_to_weld_face[src_face];
        let size = if ctx == OUT_OF_CONTEXT {
            geo.face(src_face).len()
        } else {
            weld_faces[ctx as usize].corners_num
        };
        acc += size as i32;
        face_offsets.push(acc);
    }
    for &wf in &kept_new_faces {
        acc += weld_faces[wf].corners_num as i32;
        face_offsets.push(acc);
    }
    ensure!(acc as usize == dst_corners_num, "corner count after merge");
    let mut dst_corner_verts = vec![0i32; dst_corners_num];
    let mut dst_corner_edges = vec![0i32; dst_corners_num];
    let mut corner_dst_to_src = vec![0usize; dst_corners_num];
    let mut corner_mixed: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut dst_face = 0usize;
    let fill_weld = |wf_idx: usize,
                     dst_start: usize,
                     dst_corner_verts: &mut [i32],
                     dst_corner_edges: &mut [i32],
                     corner_dst_to_src: &mut [usize],
                     corner_mixed: &mut Vec<(usize, Vec<usize>)>| {
        let wf = weld_faces[wf_idx];
        let src_face = geo.face(wf.face_src);
        let start = wf.corner_start;
        let mut dst_corner = dst_start;
        let mut c = start;
        loop {
            let vert = vert_target[corners[c] as usize];
            let edge = edge_target[corner_edges[c] as usize];
            dst_corner_verts[dst_corner] = vert_src_to_dst[vert as usize];
            dst_corner_edges[dst_corner] = edge_src_to_dst[edge as usize];
            let affected = vert_affected[vert as usize];
            let mut group = Vec::new();
            if !affected {
                group.push(c);
            } else {
                for gc in src_face.clone() {
                    if vert_target[corners[gc] as usize] == vert {
                        group.push(gc);
                    }
                }
            }
            corner_dst_to_src[dst_corner] = group[0];
            if group.len() > 1 {
                corner_mixed.push((dst_corner, group));
            }
            dst_corner += 1;
            c = corner_next[c] as usize;
            if c == start {
                break;
            }
        }
        dst_corner - dst_start
    };
    for &src_face in &kept_src_faces {
        let range = geo.face(src_face);
        let dst_start = face_offsets[dst_face] as usize;
        let ctx = face_to_weld_face[src_face];
        if ctx != OUT_OF_CONTEXT {
            let n = fill_weld(
                ctx as usize,
                dst_start,
                &mut dst_corner_verts,
                &mut dst_corner_edges,
                &mut corner_dst_to_src,
                &mut corner_mixed,
            );
            ensure!(
                n == weld_faces[ctx as usize].corners_num,
                "weld face corners"
            );
            let _ = range;
        } else {
            for (i, c) in range.enumerate() {
                let dst = dst_start + i;
                dst_corner_verts[dst] = vert_src_to_dst[corners[c] as usize];
                dst_corner_edges[dst] = edge_src_to_dst[corner_edges[c] as usize];
                corner_dst_to_src[dst] = c;
            }
        }
        dst_face += 1;
    }
    for &wf in &kept_new_faces {
        let dst_start = face_offsets[dst_face] as usize;
        let _ = fill_weld(
            wf,
            dst_start,
            &mut dst_corner_verts,
            &mut dst_corner_edges,
            &mut corner_dst_to_src,
            &mut corner_mixed,
        );
        dst_face += 1;
    }
    corner_mixed.sort_by_key(|(d, _)| *d);

    // Face attributes: kept values, new faces default.
    for attr in &geo.attrs {
        if attr.domain != Domain::Face {
            continue;
        }
        let kind = attr.data.kind();
        if attr.storage == Storage::Single {
            out_attrs.push(Attr {
                name: attr.name.clone(),
                domain: Domain::Face,
                data: uniform_data(kind, &attr.data, dst_faces_num),
                storage: Storage::Single,
            });
            continue;
        }
        let mut out = Data::zeros(kind, dst_faces_num);
        for (dst_f, &src_f) in kept_src_faces.iter().enumerate() {
            let val = scalar_at(&attr.data, src_f);
            match (&mut out, &val) {
                (Data::Bool(o), Data::Bool(v)) => o[dst_f] = v[0],
                (Data::Int(o), Data::Int(v)) => o[dst_f] = v[0],
                (Data::Float(o), Data::Float(v)) => o[dst_f] = v[0],
                (Data::Vector(o), Data::Vector(v)) => o[dst_f] = v[0],
                (Data::Matrix(o), Data::Matrix(v)) => o[dst_f] = v[0],
                _ => unreachable!(),
            }
        }
        out_attrs.push(Attr {
            name: attr.name.clone(),
            domain: Domain::Face,
            data: out,
            storage: Storage::Array,
        });
    }
    // Corner attributes.
    for attr in &geo.attrs {
        if attr.domain != Domain::Corner
            || matches!(attr.name.as_str(), ".corner_vert" | ".corner_edge")
        {
            continue;
        }
        // Blender retains the fan-space shorts on surviving corners.
        // When corners collapse, mix the two shorts independently rather
        // than treating their packed representation as a signed integer.
        if attr.name == "custom_normal" && let Data::Int(packed) = &attr.data {
            let mut values = corner_dst_to_src.iter().map(|&i| packed[i]).collect::<Vec<_>>();
            for (dst, src) in &corner_mixed {
                let (a, b) = src.iter().fold((0f64, 0f64), |(a,b), &i| {
                    let p = packed[i];
                    (a + f64::from(p as i16), b + f64::from((p >> 16) as i16))
                });
                let n = src.len() as f64;
                values[*dst] = i32::from((a/n).round() as i16 as u16)
                    | (i32::from((b/n).round() as i16) << 16);
            }
            out_attrs.push(Attr { data: Data::Int(values), ..attr.clone() });
            continue;
        }
        let attr_out = mix_attr(
            &attr.name,
            Domain::Corner,
            attr.data.kind(),
            &attr.data,
            attr.storage,
            &corner_dst_to_src,
            &corner_mixed,
            dst_corners_num,
        );
        out_attrs.push(attr_out);
    }

    let positions: Vec<[f32; 3]> = vert_survivors
        .iter()
        .enumerate()
        .map(|(dst, &src)| {
            if let Some((_, group)) = vert_mixed.iter().find(|(d, _)| *d == dst) {
                let weight = 1.0f32 / group.len() as f32;
                let mut acc = [0.0f32; 3];
                for &i in group {
                    let p = geo.positions[i];
                    acc[0] += p[0] * weight;
                    acc[1] += p[1] * weight;
                    acc[2] += p[2] * weight;
                }
                acc
            } else {
                geo.positions[src]
            }
        })
        .collect();
    let dst_edges: Vec<[i32; 2]> = edge_survivors
        .iter()
        .map(|&e| {
            let edge = edges[e];
            [
                vert_src_to_dst[edge[0] as usize],
                vert_src_to_dst[edge[1] as usize],
            ]
        })
        .collect();
    let weights = if geo.weights.is_empty() {
        Vec::new()
    } else {
        let mut out = Vec::with_capacity(dst_verts_num);
        for (dst, &src) in vert_survivors.iter().enumerate() {
            if let Some((_, group)) = vert_mixed.iter().find(|(d, _)| *d == dst) {
                out.push(mix_weights(group, &geo.weights));
            } else {
                out.push(geo.weights[src].clone());
            }
        }
        out
    };
    let result = Geo {
        positions,
        edges: dst_edges.into(),
        corner_verts: dst_corner_verts.into(),
        corner_edges: dst_corner_edges.into(),
        face_offsets: if dst_faces_num == 0 {
            Default::default()
        } else {
            face_offsets.into()
        },
        attrs: out_attrs,
        groups: geo.groups.clone(),
        weights,
        materials: geo.materials.clone(),
        complete: geo.complete,
        unmodeled: geo.unmodeled.clone(),
        active_uv: geo.active_uv.clone(),
        source: false,
        custom_normals: geo.custom_normals,
        cloud: false,
        instances: None,
        ..Geo::default()
    };
    result.check()?;
    if let Some(maps) = maps {
        let mut face = kept_src_faces.clone();
        face.resize(dst_faces_num, NEW);
        *maps = Some(MergeMaps {
            point: MergeMaps::groups(&vert_survivors, &vert_mixed),
            edge: MergeMaps::groups(&edge_survivors, &edge_mixed),
            face,
            corner: MergeMaps::groups(&corner_dst_to_src, &corner_mixed),
        });
    }
    Ok(Some(result))
}
