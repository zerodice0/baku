//! Domain boundaries between the polygon planner and mesh modifiers.
use anyhow::{Context, Result, ensure};
use ba_blend::mesh::{CustomNormals, Mesh, MeshDomain};
use glam::Vec3;
use rustc_hash::FxHashMap;
use std::sync::Arc;
use crate::blend_bridge::shared_plan::SharedPlans;

/// A generated cage has corner vertices but no edge indices. Reconstruct
/// undirected edges in encounter order, without welding coincident vertices.
pub(super) fn edges(mesh: &mut Mesh) -> Result<()> {
    if mesh.corner_edges.len() == mesh.corner_verts.len() {
        return Ok(());
    }
    ensure!(mesh.corner_edges.is_empty(), "incomplete corner edge domain");
    reconstruct(mesh.positions.len(), &mesh.corner_verts, &mesh.face_offsets,
        mesh.edges.make_mut(), mesh.corner_edges.make_mut())
}

/// Rebuild the edges of a mesh without loose edges as `mesh_calc_edges` does:
/// in face corner order, each closing edge first, stored low vertex first.
/// Meshes of 1000 faces or more use one table per low vertex bit pattern.
pub(super) fn calc_edges(mesh: &mut Mesh) -> Result<()> {
    let faces = mesh.face_offsets.len().saturating_sub(1);
    let tables = if faces < 1000 {
        1
    } else {
        let threads = std::thread::available_parallelism().map_or(1, usize::from).min(8);
        1 << threads.ilog2()
    };
    let mut maps: Vec<(FxHashMap<u64, i32>, Vec<[i32; 2]>)> = vec![Default::default(); tables];
    let mut slots = vec![(0u8, 0i32); mesh.corner_verts.len()];
    for pair in mesh.face_offsets.windows(2) {
        let (start, end) = (pair[0] as usize, pair[1] as usize);
        ensure!(start <= end && end <= mesh.corner_verts.len(), "invalid face offsets");
        for corner in start..end {
            // The edge from the previous corner belongs to that corner.
            let previous = if corner == start { end - 1 } else { corner - 1 };
            let (a, b) = (mesh.corner_verts[previous], mesh.corner_verts[corner]);
            let table = a.min(b) as usize & (tables - 1);
            let (ids, edges) = &mut maps[table];
            let id = *ids.entry(edge_key(a, b)).or_insert_with(|| {
                edges.push([a.min(b), a.max(b)]);
                edges.len() as i32 - 1
            });
            slots[previous] = (table as u8, id);
        }
    }
    let mut starts = Vec::with_capacity(tables);
    mesh.edges.clear();
    for (_, edges) in &maps {
        starts.push(mesh.edges.len() as i32);
        mesh.edges.extend_from_slice(edges);
    }
    mesh.corner_edges = slots.into_iter().map(|(table, id)| starts[usize::from(table)] + id).collect();
    Ok(())
}

fn edge_key(a: i32, b: i32) -> u64 {
    (u64::from(a.min(b) as u32) << 32) | u64::from(a.max(b) as u32)
}

fn edge_indices(edges: &[[i32; 2]], estimate: usize) -> FxHashMap<u64, i32> {
    let mut indices = FxHashMap::with_capacity_and_hasher(edges.len().max(estimate), Default::default());
    indices.extend(edges.iter().enumerate().map(|(i, &[a, b])| (edge_key(a, b), i as i32)));
    indices
}

fn reconstruct(
    points: usize, corners: &[i32], offsets: &[i32], edges: &mut Vec<[i32; 2]>, corner_edges: &mut Vec<i32>,
) -> Result<()> {
    let estimate = corners.len() / 2;
    let dense = points <= corners.len().saturating_add(edges.len().saturating_mul(2))
        && edges.len().saturating_add(corners.len()) < i32::MAX as usize
        && corners.iter().all(|&v| (v as usize) < points)
        && edges.iter().flatten().all(|&v| (v as usize) < points);
    let mut indices = (!dense).then(|| edge_indices(edges, estimate));
    let mut heads = if dense { vec![0i32; points] } else { Vec::new() };
    let mut next = Vec::new();
    if dense {
        // Small adjacency lists are cheaper than a hash lookup on every loop.
        // Visit the last authored duplicate first, like insertion into the map.
        next.reserve(edges.len().max(estimate));
        for (i, &[a, b]) in edges.iter().enumerate() {
            let head = &mut heads[a.min(b) as usize];
            next.push(*head);
            *head = i as i32 + 1;
        }
    }
    corner_edges.reserve_exact(corners.len());
    for pair in offsets.windows(2) {
        let face = &corners[pair[0] as usize..pair[1] as usize];
        for (&a, &b) in face.iter().zip(face.iter().cycle().skip(1)) {
            ensure!(a != b, "collapsed polygon edge");
            if indices.is_none() {
                let (lo, hi) = (a.min(b) as usize, a.max(b));
                let mut link = heads[lo];
                for _ in 0..8 {
                    if link == 0 {
                        break;
                    }
                    let id = (link - 1) as usize;
                    let [u, v] = edges[id];
                    if u.max(v) == hi {
                        break;
                    }
                    link = next[id];
                }
                if link == 0 {
                    let id = edges.len() as i32;
                    next.push(heads[lo]);
                    heads[lo] = id + 1;
                    edges.push([a, b]);
                    corner_edges.push(id);
                    continue;
                }
                let [u, v] = edges[(link - 1) as usize];
                if u.max(v) == hi {
                    corner_edges.push(link - 1);
                    continue;
                }
                // One unusually connected vertex should not make subsequent
                // queries unbounded. Keep the edge order already emitted.
                indices = Some(edge_indices(edges, estimate));
            }
            let id = indices.as_mut().unwrap().entry(edge_key(a, b)).or_insert_with(|| {
                let index = edges.len() as i32;
                edges.push([a, b]);
                index
            });
            corner_edges.push(*id);
        }
    }
    Ok(())
}

struct EdgeKey {
    corners: Vec<i32>,
    offsets: Vec<i32>,
    existing: Vec<[i32; 2]>,
}

pub struct CageEdgeColumns {
    pub edges: Vec<[i32; 2]>,
    pub corners: Vec<i32>,
}

const CAGE_EDGE_CACHE_BYTES: usize = 8 << 20;
static CAGE_EDGES: SharedPlans<EdgeKey, Option<Arc<CageEdgeColumns>>> = SharedPlans::new(CAGE_EDGE_CACHE_BYTES, 16);

/// Only callers that read the edge domain need to reconstruct missing edges.
/// The authored edge order, including loose edges, is part of the plan key.
pub(super) fn cage_edges(mesh: &mut Mesh) -> Result<()> {
    if mesh.corner_edges.len() == mesh.corner_verts.len() || !mesh.corner_edges.is_empty() {
        return edges(mesh);
    }
    if let Some(plan) = cached_edge_columns(mesh) {
        mesh.edges = plan.edges.clone().into();
        mesh.corner_edges = plan.corners.clone().into();
        Ok(())
    } else {
        edges(mesh)
    }
}

pub(in crate::blend_bridge) fn cage_edge_columns(mesh: &Mesh) -> Arc<CageEdgeColumns> {
    cached_edge_columns(mesh).unwrap_or_else(|| {
        let mut edges = mesh.edges.clone();
        let mut corners = Vec::new();
        // As in `complete_cage`, expose the portion reconstructed before a
        // collapsed edge if the original polygon cage was malformed.
        let _ = reconstruct(mesh.positions.len(), &mesh.corner_verts, &mesh.face_offsets, edges.make_mut(), &mut corners);
        Arc::new(CageEdgeColumns { edges: edges.into_vec(), corners })
    })
}

fn cached_edge_columns(mesh: &Mesh) -> Option<Arc<CageEdgeColumns>> {
    // The key and result both retain a corner column. Do not copy a key
    // that cannot fit even before accounting for generated edges.
    let minimum = 2 * size_of_val(mesh.corner_verts.as_slice())
        + size_of_val(mesh.face_offsets.as_slice()) + 2 * size_of_val(mesh.edges.as_slice());
    if minimum > CAGE_EDGE_CACHE_BYTES {
        return None;
    }
    CAGE_EDGES.get(
        |key| key.corners == mesh.corner_verts && key.offsets == mesh.face_offsets
            && key.existing == mesh.edges,
        || EdgeKey {
            corners: mesh.corner_verts.to_vec(),
            offsets: mesh.face_offsets.to_vec(),
            existing: mesh.edges.to_vec(),
        },
        || {
            let mut new_edges = mesh.edges.clone();
            let mut corner_edges = Vec::with_capacity(mesh.corner_verts.len());
            let result = reconstruct(
                mesh.positions.len(), &mesh.corner_verts, &mesh.face_offsets, new_edges.make_mut(), &mut corner_edges,
            );
            if result.is_err() {
                return (None, usize::MAX);
            }
            let bytes = size_of::<EdgeKey>() + size_of::<CageEdgeColumns>()
                + size_of_val(mesh.corner_verts.as_slice()) + size_of_val(mesh.face_offsets.as_slice())
                + size_of_val(mesh.edges.as_slice()) + new_edges.capacity() * size_of::<[i32; 2]>()
                + corner_edges.capacity() * size_of::<i32>();
            (Some(Arc::new(CageEdgeColumns { edges: new_edges.into_vec(), corners: corner_edges })), bytes)
        },
    )
}

#[cfg(test)]
#[test]
fn cage_edges_preserves_authored_edge_order_when_reusing_topology() -> Result<()> {
    let src = Mesh {
        positions: vec![[0.; 3]; 6].into(),
        corner_verts: vec![0, 1, 2, 0, 2, 3].into(),
        face_offsets: vec![0, 3, 6].into(),
        edges: vec![[3, 2], [4, 5], [2, 0]].into(),
        ..Default::default()
    };
    for (input, expected) in [
        (src.edges.clone(), vec![3, 4, 2, 2, 0, 5]),
        (src.edges.clone(), vec![3, 4, 2, 2, 0, 5]),
        (vec![[2, 0], [4, 5], [3, 2]].into(), vec![3, 4, 0, 0, 2, 5]),
    ] {
        let mut cage = Mesh { edges: input.clone(), ..src.clone() };
        cage_edges(&mut cage)?;
        assert_eq!(cage.corner_edges, expected);
        assert_eq!(&cage.edges[..input.len()], input.as_slice());
        assert_eq!(&cage.edges[input.len()..], &[[0, 1], [1, 2], [3, 0]]);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn dense_reconstruction_preserves_edge_order_across_a_high_valence_fan() -> Result<()> {
    let input = vec![[0, 1], [1, 0], [17, 18]];
    let corners: Vec<_> = (1..17).flat_map(|v| [0, v, v + 1]).collect();
    let offsets: Vec<_> = (0..=16).map(|f| 3 * f).collect();
    let (mut dense_edges, mut sparse_edges) = (input.clone(), input);
    let (mut dense_corners, mut sparse_corners) = (Vec::new(), Vec::new());
    reconstruct(19, &corners, &offsets, &mut dense_edges, &mut dense_corners)?;
    reconstruct(0, &corners, &offsets, &mut sparse_edges, &mut sparse_corners)?;
    assert_eq!(dense_edges, sparse_edges);
    assert_eq!(dense_corners, sparse_corners);
    assert_eq!(dense_corners[0], 1);
    Ok(())
}

/// Compute hardened split normals for a beveled mesh.
///
/// On a closed all-edge bevel without sharp edges or prior custom normals, the
/// planner emits the inset faces first, then `segments` quads per edge and
/// finally the corner patches, so one normal per vertex suffices. On partial
/// bevel masks, open meshes, sharp edges, or meshes with prior custom normals,
/// per-corner split normals are emitted: rebuilt faces keep their own face
/// normal, bevel corners touching a single rebuilt face inherit that face's
/// normal, and remaining bevel corners bisect adjacent strip normals or use
/// angle-weighted vertex normals.
pub(super) fn harden(src: &Mesh, mesh: &mut Mesh, segments: usize) -> Result<()> {
    let rebuilt = src.face_count().min(mesh.face_count());
    let strips = rebuilt.saturating_add(src.edges.len().saturating_mul(segments));
    let face_count = mesh.face_count();
    let vert_count = mesh.positions.len();
    if face_count == 0 || vert_count == 0 {
        return Ok(());
    }
    let mut face_normals = Vec::with_capacity(face_count);
    for i in 0..face_count {
        let face = mesh.face_verts(i).context("missing bevel face")?;
        let n = face.len();
        let point = |k: usize| Vec3::from(mesh.positions[face[k % n] as usize]);
        let normal = (1..n.saturating_sub(1))
            .map(|k| (point(k) - point(0)).cross(point(k + 1) - point(0)))
            .sum::<Vec3>()
            .try_normalize()
            .unwrap_or(Vec3::Z);
        face_normals.push(normal);
    }

    let mut original: Vec<Option<Vec3>> = vec![None; vert_count];
    let mut multi_original = vec![false; vert_count];
    let mut profile = vec![Vec3::ZERO; vert_count];
    let mut interior = vec![Vec3::ZERO; vert_count];
    let strip_end = strips.min(face_count);
    for (i, &normal) in face_normals.iter().enumerate() {
        let face = mesh.face_verts(i).context("missing bevel face")?;
        let n = face.len();
        let point = |k: usize| Vec3::from(mesh.positions[face[k % n] as usize]);
        for (k, &index) in face.iter().enumerate() {
            let v = index as usize;
            if i < rebuilt {
                if let Some(prev) = original[v] {
                    if prev.dot(normal) < 1.0 - 1e-6 {
                        multi_original[v] = true;
                    }
                    original[v] = Some((prev + normal).try_normalize().unwrap_or(normal));
                } else {
                    original[v] = Some(normal);
                }
            } else if i < strip_end {
                profile[v] += normal;
            } else {
                let prev = point(k + n - 1) - point(k);
                let next = point(k + 1) - point(k);
                interior[v] += normal * prev.cross(next).length().atan2(prev.dot(next));
            }
        }
    }

    let fast_point = src.edges.len() * 2 == src.corner_verts.len()
        && src.custom_normals.is_none()
        && !src.sharp_edge.contains(&true)
        && strips <= face_count
        && !multi_original.iter().any(|&m| m);
    if fast_point {
        let values = original
            .into_iter()
            .zip(profile)
            .zip(interior)
            .map(|((face, row), cap)| {
                face.or_else(|| row.try_normalize())
                    .or_else(|| cap.try_normalize())
                    .unwrap_or(Vec3::Z)
                    .to_array()
            })
            .collect::<Vec<_>>();
        mesh.custom_normals = Some(CustomNormals::Float(MeshDomain::Point, values));
        return Ok(());
    }

    let mut corner_normals = Vec::with_capacity(mesh.corner_verts.len());
    for (i, &fno) in face_normals.iter().enumerate() {
        let face = mesh.face_verts(i).context("missing bevel face")?;
        for &index in face {
            let v = index as usize;
            let n = if i < rebuilt {
                fno
            } else if !multi_original[v]
                && let Some(orig) = original[v]
            {
                orig
            } else {
                profile[v]
                    .try_normalize()
                    .or_else(|| interior[v].try_normalize())
                    .or(original[v])
                    .unwrap_or(fno)
            };
            corner_normals.push(n.to_array());
        }
    }
    mesh.custom_normals = Some(CustomNormals::Float(MeshDomain::Corner, corner_normals));
    Ok(())
}

/// A non-welded Array preserves the disk order of each authored copy.
/// Recover that order for the adjacent corner planner, using the actual
/// transformed positions rather than recomputing the offset accumulation.
pub(super) fn array_source(mesh: &Mesh, cage: &super::Cage, copies: usize) -> Option<Mesh> {
    let n = mesh.positions.len();
    if n == 0
        || n.checked_mul(copies)? != cage.vertex_count()
        || mesh.edges.len().checked_mul(2)? != 3 * n
        || mesh.corner_verts.len() != 3 * n
        || cage.topology.indices.len() != 3 * cage.vertex_count()
    {
        return None;
    }
    let mut edges = Vec::with_capacity(mesh.edges.len() * copies);
    for i in 0..copies {
        let start = i32::try_from(n * i).ok()?;
        for &[a, b] in &mesh.edges {
            edges.push([start.checked_add(a)?, start.checked_add(b)?]);
        }
    }
    Some(Mesh {
        positions: cage
            .positions
            .cpu()
            .ok()?
            .iter()
            .map(|p| p.truncate().to_array())
            .collect(),
        face_offsets: cage
            .topology
            .face_offsets
            .iter()
            .map(|&i| i as i32)
            .collect(),
        corner_verts: cage.topology.indices.iter().map(|&i| i as i32).collect(),
        edges: edges.into(),
        ..Default::default()
    })
}

fn safe_acos_approx(x: f32) -> f32 {
    let f = x.abs();
    let m = if f < 1.0 { f } else { 1.0 };
    let a = (1.0 - m).sqrt()
        * (std::f32::consts::FRAC_PI_2
            + m * (-0.213_300_99 + m * (0.077_980_48 - m * 0.021_640_95)));
    if x < 0.0 { std::f32::consts::PI - a } else { a }
}

fn calc_tangent_loop(prev: Vec3, next: Vec3) -> Option<glam::Mat3> {
    let eps = f32::EPSILON * 10.0;
    if (prev.x - next.x).abs() <= eps
        && (prev.y - next.y).abs() <= eps
        && (prev.z - next.z).abs() <= eps
    {
        return None;
    }
    let t2 = prev.cross(next).normalize_or_zero();
    let t0 = (prev + next).normalize_or_zero();
    let t1 = t2.cross(t0);
    Some(glam::Mat3::from_cols(t0, t1, t2))
}

fn calc_tangent_spaces(
    mesh: &Mesh,
    coords: &[[f32; 3]],
    with_weights: bool,
) -> (Vec<glam::Mat3>, Vec<f32>, Vec<f32>) {
    let nc = mesh.corner_verts.len();
    let nv = coords.len();
    let mut spaces = vec![glam::Mat3::IDENTITY; nc];
    let mut weights = if with_weights {
        vec![0.0f32; nc]
    } else {
        Vec::new()
    };
    let mut per_vert = if with_weights {
        vec![0.0f32; nv]
    } else {
        Vec::new()
    };
    for pair in mesh.face_offsets.windows(2) {
        let start = pair[0] as usize;
        let term = pair[1] as usize;
        if term < start + 3 || term > nc {
            continue;
        }
        let mut prev_c = term - 2;
        let mut curr_c = term - 1;
        let mut v_prev = (Vec3::from(coords[mesh.corner_verts[prev_c] as usize])
            - Vec3::from(coords[mesh.corner_verts[curr_c] as usize]))
        .normalize_or_zero();
        for next_c in start..term {
            let v_curr_idx = mesh.corner_verts[curr_c] as usize;
            let v_next_idx = mesh.corner_verts[next_c] as usize;
            let v_next = (Vec3::from(coords[v_curr_idx]) - Vec3::from(coords[v_next_idx]))
                .normalize_or_zero();
            if let Some(ts) = calc_tangent_loop(v_prev, v_next) {
                spaces[curr_c] = ts;
                if with_weights {
                    let w = safe_acos_approx(v_next.dot(v_prev)).abs();
                    weights[curr_c] = w;
                    per_vert[v_curr_idx] += w;
                }
            }
            v_prev = v_next;
            let _ = prev_c;
            prev_c = curr_c;
            curr_c = next_c;
        }
    }
    (spaces, weights, per_vert)
}

fn smooth_positions(
    edges: &[[i32; 2]],
    coords: &mut [[f32; 3]],
    degree: &[f32],
    smooth_weights: Option<&[f32]>,
    weighted: bool,
    factor: f32,
    iterations: usize,
) -> Result<()> {
    let n = coords.len();
    if weighted {
        let lambda = factor * 2.0;
        let mut delta = vec![glam::Vec4::ZERO; n];
        for _ in 0..iterations {
            for &[a, b] in edges {
                let (a, b) = (a as usize, b as usize);
                let diff = Vec3::from(coords[b]) - Vec3::from(coords[a]);
                let dist = diff.length();
                let d = diff * dist;
                delta[a] += d.extend(dist);
                delta[b] += (-d).extend(dist);
            }
            for (i, ((p, &count), sum)) in coords.iter_mut().zip(degree).zip(&mut delta).enumerate()
            {
                let div = count * sum.w;
                if div > 10.0 * f32::EPSILON {
                    let w = smooth_weights.map_or(lambda, |sw| lambda * sw[i]);
                    let q = Vec3::from(*p) + sum.truncate() * (w / div);
                    ensure!(q.is_finite(), "non-finite smoothing result");
                    *p = q.to_array();
                }
                *sum = glam::Vec4::ZERO;
            }
        }
    } else {
        let div: Vec<f32> = (0..n)
            .map(|i| {
                let inv = if degree[i] != 0.0 {
                    1.0 / degree[i]
                } else {
                    1.0
                };
                smooth_weights.map_or(factor * inv, |sw| sw[i] * factor * inv)
            })
            .collect();
        let mut delta = vec![Vec3::ZERO; n];
        for _ in 0..iterations {
            for &[a, b] in edges {
                let (a, b) = (a as usize, b as usize);
                let diff = Vec3::from(coords[b]) - Vec3::from(coords[a]);
                delta[a] += diff;
                delta[b] -= diff;
            }
            for ((p, &d_scale), sum) in coords.iter_mut().zip(&div).zip(&mut delta) {
                let q = Vec3::from(*p) + *sum * d_scale;
                ensure!(q.is_finite(), "non-finite smoothing result");
                *p = q.to_array();
                *sum = Vec3::ZERO;
            }
        }
    }
    Ok(())
}

/// Port of Blender 5.3 `MOD_correctivesmooth.cc`: supports Only Smooth as well
/// as `ORCO` / `BIND` tangent-space rest-delta ("delta-mush"), vertex groups,
/// group inversion, boundary pinning and scale.
pub(super) fn corrective(
    file: &ba_blend::Blend<'_>,
    object: &ba_blend::scene::Object,
    raw: ba_blend::Value<'_>,
    mesh: &mut Mesh,
    remaining: &mut usize,
) -> Result<()> {
    let flag = raw.int("flag");
    let smooth_type = raw.int("smooth_type");
    let rest_source = raw.field("rest_source").map_or(0, |f| f.int(""));
    ensure!(
        raw.ty() == "CorrectiveSmoothModifierData"
            && flag & !7 == 0
            && matches!(smooth_type, 0 | 1)
            && matches!(rest_source, 0 | 1),
        "invalid corrective smooth modifier settings"
    );
    let invert_vgroup = flag & 1 != 0;
    let only_smooth = flag & 2 != 0;
    let pin_boundary = flag & 4 != 0;
    let weighted = smooth_type == 1;
    let iterations = usize::try_from(raw.int("repeat").max(0))?;
    let factor = raw.float("lambda");
    let scale = raw.field("scale").map_or(1.0, |f| f.float(""));
    ensure!(
        factor.is_finite() && scale.is_finite(),
        "invalid corrective smooth settings"
    );
    if iterations == 0 || factor == 0.0 || mesh.positions.is_empty() {
        return Ok(());
    }
    edges(mesh)?;
    let n = mesh.positions.len();
    for &cv in &mesh.corner_verts {
        ensure!(
            cv >= 0 && (cv as usize) < n,
            "corrective smooth corner vertex out of range"
        );
    }
    super::charge(
        remaining,
        iterations
            .saturating_add(2)
            .saturating_mul(n.max(mesh.edges.len()).max(mesh.corner_verts.len())),
    )?;

    let mut degree = vec![0f32; n];
    for &[a, b] in &mesh.edges {
        for v in [a, b] {
            *degree.get_mut(v as usize).context("bad smooth edge")? += 1.;
        }
    }

    let defgrp_name = raw.string("defgrp_name");
    let vgroup = if defgrp_name.is_empty() || mesh.weights.len() != n {
        None
    } else {
        mesh.vertex_groups.iter().position(|g| g == defgrp_name)
    };
    let smooth_weights = if vgroup.is_some() || pin_boundary {
        let mut sw = if let Some(grp) = vgroup {
            mesh.weights
                .iter()
                .map(|list| {
                    let w = list
                        .iter()
                        .find(|&&(g, _)| g as usize == grp)
                        .map_or(0.0, |&(_, v)| v);
                    if invert_vgroup { 1.0 - w } else { w }
                })
                .collect::<Vec<f32>>()
        } else {
            vec![1.0f32; n]
        };
        if pin_boundary {
            let mut boundaries = vec![0u8; mesh.edges.len()];
            for &ce in &mesh.corner_edges {
                if let Some(b) = boundaries.get_mut(ce as usize) {
                    *b |= b.wrapping_add(1);
                }
            }
            for (ei, &b) in boundaries.iter().enumerate() {
                if b == 1 {
                    let [u, v] = mesh.edges[ei];
                    sw[u as usize] = 0.0;
                    sw[v as usize] = 0.0;
                }
            }
        }
        Some(sw)
    } else {
        None
    };

    if only_smooth {
        smooth_positions(
            &mesh.edges,
            &mut mesh.positions,
            &degree,
            smooth_weights.as_deref(),
            weighted,
            factor,
            iterations,
        )?;
        mesh.normals.clear();
        return Ok(());
    }

    let rest_coords: Vec<[f32; 3]> = if rest_source == 0 {
        let orig = file
            .mesh(object.data)
            .context("missing corrective smooth rest mesh")?;
        if orig.positions.len() != n {
            // Match Blender's BKE_modifier_set_error(..., "Original vertex count mismatch"):
            // leave vertexCos unchanged when topology changed upstream.
            return Ok(());
        }
        orig.positions.into_vec()
    } else {
        let bind_num = usize::try_from(raw.int("bind_coords_num")).unwrap_or(0);
        let Some(bytes) = raw.data("bind_coords") else {
            return Ok(());
        };
        if bind_num != n || bytes.len() < n.saturating_mul(12) {
            return Ok(());
        }
        let endian = file.header().endian;
        let mut coords = Vec::with_capacity(n);
        for i in 0..n {
            let base = i * 12;
            let p = [
                endian.f32(bytes[base..base + 4].try_into().unwrap()),
                endian.f32(bytes[base + 4..base + 8].try_into().unwrap()),
                endian.f32(bytes[base + 8..base + 12].try_into().unwrap()),
            ];
            ensure!(
                p.iter().all(|v| v.is_finite()),
                "non-finite corrective bind coord"
            );
            coords.push(p);
        }
        coords
    };

    let mut smooth_rest = rest_coords.clone();
    smooth_positions(
        &mesh.edges,
        &mut smooth_rest,
        &degree,
        smooth_weights.as_deref(),
        weighted,
        factor,
        iterations,
    )?;
    let (rest_tangents, _, _) = calc_tangent_spaces(mesh, &smooth_rest, false);
    let nc = mesh.corner_verts.len();
    let compute_delta = |(&cv, &ts): (&i32, &glam::Mat3)| {
        let v_idx = cv as usize;
        let delta = Vec3::from(rest_coords[v_idx]) - Vec3::from(smooth_rest[v_idx]);
        let imat = if ts.determinant().abs() > 1e-12 {
            ts.inverse()
        } else {
            ts.transpose()
        };
        imat * delta
    };
    let rest_deltas: Vec<Vec3> = if nc >= 4096 {
        use rayon::prelude::*;
        mesh.corner_verts[..nc]
            .par_iter()
            .zip(&rest_tangents[..nc])
            .map(compute_delta)
            .collect()
    } else {
        mesh.corner_verts[..nc]
            .iter()
            .zip(&rest_tangents[..nc])
            .map(compute_delta)
            .collect()
    };

    smooth_positions(
        &mesh.edges,
        &mut mesh.positions,
        &degree,
        smooth_weights.as_deref(),
        weighted,
        factor,
        iterations,
    )?;
    let (posed_tangents, tangent_weights, weights_per_vert) =
        calc_tangent_spaces(mesh, &mesh.positions, true);
    for (l_idx, &cv) in mesh.corner_verts.iter().enumerate().take(nc) {
        let v_idx = cv as usize;
        let denom = weights_per_vert[v_idx];
        let weight = if denom > 0.0 {
            tangent_weights[l_idx] / denom
        } else {
            0.0
        };
        if weight <= 0.0 || !weight.is_finite() {
            continue;
        }
        let d = (posed_tangents[l_idx] * rest_deltas[l_idx]) * (weight * scale);
        let q = Vec3::from(mesh.positions[v_idx]) + d;
        ensure!(q.is_finite(), "non-finite corrective smooth output");
        mesh.positions[v_idx] = q.to_array();
    }
    mesh.normals.clear();
    Ok(())
}
