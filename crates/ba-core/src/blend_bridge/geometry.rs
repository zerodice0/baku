//! Geometry conversion between Blender polygon meshes and BSG1 triangles.
//!
//! BSG1 stores triangle lists with either one normal per vertex or one normal
//! per triangle corner, while Blender stores polygons with corner attributes.
//! Lowering triangulates polygons in corner space, carries UV and material slots, and
//! expands corner normals only when flat or custom shading needs them.

use anyhow::{Result, anyhow, bail, ensure};
use ba_blend::{
    mesh::{CustomNormals, Mesh as BlendMesh, MeshColumn, MeshDomain},
    writer::Geometry,
};
use ba_scene_graph::{Id, Mesh as SceneMesh, MeshView};
use std::collections::{HashMap, hash_map::Entry};

#[path = "corner_tris.rs"]
pub(crate) mod corner_tris;

// A face whose ear clipping runs out of work keeps the bounded fallback and
// clears `exact`. So does the rest of the mesh after it: a mesh pays for
// that search once.
fn triangulate(
    count: usize,
    point: impl Fn(usize) -> [f32; 3],
    output: &mut Vec<[usize; 3]>,
    exact: &mut bool,
) -> Result<()> {
    if count == 0 {
        // `Mesh.polygons.add` creates an editable face with no corners yet.
        output.clear();
        return Ok(());
    }
    if *exact {
        if corner_tris::corner_tris(count, &point, output) {
            return Ok(());
        }
        *exact = false;
    }
    crate::triangulate::triangles(count, point, output)
}

fn triangle_vertices(corners: &[i32], indices: [usize; 3]) -> Option<[i32; 3]> {
    let [a, b, c] = indices.map(|i| corners[i]);
    (a != b && b != c && a != c).then_some([a, b, c])
}

/// Expand polygon corners into triangle corners and their owning face indices,
/// in the same loop order as lowering. Degenerate triangles are skipped like
/// the lowering path.
pub(super) fn expanded_faces(
    mesh: &BlendMesh,
    positions: &[[f32; 3]],
) -> Result<(Vec<usize>, Vec<usize>)> {
    for &vertex in &mesh.corner_verts {
        if vertex < 0 || vertex as usize >= positions.len() {
            bail!("corner vertex index out of range");
        }
    }
    let mut corners = Vec::new();
    let mut faces = Vec::new();
    let mut triangles = Vec::new();
    let mut exact = true;
    for (face, pair) in mesh.face_offsets.windows(2).enumerate() {
        let start = usize::try_from(pair[0]).map_err(|_| anyhow!("negative face offset"))?;
        let end = usize::try_from(pair[1]).map_err(|_| anyhow!("negative face offset"))?;
        if start > end || end > mesh.corner_verts.len() {
            bail!("invalid face offsets");
        }
        triangles.clear();
        triangulate(
            end - start,
            |i| positions[mesh.corner_verts[start + i] as usize],
            &mut triangles,
            &mut exact,
        )?;
        for triangle in &triangles {
            let raw = triangle.map(|i| start + i);
            if triangle_vertices(&mesh.corner_verts, raw).is_none() {
                continue;
            }
            for &corner in &raw {
                corners.push(corner);
                faces.push(face);
            }
        }
    }
    Ok((corners, faces))
}

/// Blender 5.3 stores flat faces in the optional `sharp_face` boolean layer.
/// When the layer is absent (or shorter) every face is smooth, matching RNA
/// `use_smooth` and Cycles' smooth flag.
fn is_smooth(m: &BlendMesh, face: usize) -> bool {
    !m.sharp_face.get(face).copied().unwrap_or(false)
}

fn checked_normal(normal: [f32; 3], what: &str) -> Result<[f32; 3]> {
    if normal.iter().any(|value| !value.is_finite()) {
        bail!("non-finite {what}");
    }
    let v = glam::DVec3::from_array(normal.map(f64::from));
    Ok(v.try_normalize()
        .unwrap_or(glam::DVec3::Z)
        .as_vec3()
        .to_array())
}

fn polygon_normal(positions: &[[f32; 3]], verts: &[i32]) -> [f32; 3] {
    polygon_normal_at(|i| positions[i], verts)
}

fn polygon_normal_at(position: impl Fn(usize) -> [f32; 3], verts: &[i32]) -> [f32; 3] {
    if verts.is_empty() { return [0., 0., 1.]; }
    let mut normal = [0f32; 3];
    let mut a = position(verts[verts.len() - 1] as usize);
    for &vertex in verts {
        let b = position(vertex as usize);
        normal[0] += (a[1] - b[1]) * (a[2] + b[2]);
        normal[1] += (a[2] - b[2]) * (a[0] + b[0]);
        normal[2] += (a[0] - b[0]) * (a[1] + b[1]);
        a = b;
    }
    let length_squared = normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2];
    if length_squared > 1e-35 && length_squared.is_finite() {
        let scale = 1. / length_squared.sqrt();
        let result = normal.map(|value| value * scale);
        if result.iter().all(|value| value.is_finite()) {
            return result;
        }
    }
    [0., 0., 1.]
}

/// `safe_acos_approx`, the angle weight of Blender's normals.
pub(crate) fn corner_angle(dot: f32) -> f32 {
    use std::f32::consts::{FRAC_PI_2, PI};
    let m = 1. - (1. - dot.abs().min(1.));
    let angle =
        (1. - m).sqrt() * (FRAC_PI_2 + m * (-0.213_300_99 + m * (0.077_980_48 - m * 0.021_640_95)));
    if dot < 0. { PI - angle } else { angle }
}

fn normalize(mut vector: [f32; 3]) -> [f32; 3] {
    let length = (vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2]).sqrt();
    if length > 0. && length.is_finite() {
        vector[0] /= length;
        vector[1] /= length;
        vector[2] /= length;
        vector
    } else {
        [0.; 3]
    }
}

/// `normalize_v3`, which multiplies by the reciprocal length.
fn normalize_reciprocal(vector: [f32; 3]) -> [f32; 3] {
    let length_squared = dot(vector, vector);
    if length_squared > 1e-35 {
        let scale = 1. / length_squared.sqrt();
        vector.map(|value| value * scale)
    } else {
        [0.; 3]
    }
}

/// `face_normal_calc`, or `BM_face_calc_normal` with `bmesh`: the diagonals of
/// a quad, two edges of a triangle, else Newell's method. The BMesh
/// normalizes triangles by the reciprocal length, which rounds differently
/// from the mesh's division.
pub(super) fn blender_face_normal(len: usize, at: impl Fn(usize) -> [f32; 3], bmesh: bool) -> [f32; 3] {
    if len == 0 { return [0., 0., 1.]; }
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
    };
    let normal = match len {
        3 => cross(sub(at(0), at(1)), sub(at(1), at(2))),
        4 => cross(sub(at(0), at(2)), sub(at(1), at(3))),
        _ => {
            let mut normal = [0.; 3];
            let mut a = at(len.saturating_sub(1));
            for i in 0..len {
                let b = at(i);
                normal[0] += (a[1] - b[1]) * (a[2] + b[2]);
                normal[1] += (a[2] - b[2]) * (a[0] + b[0]);
                normal[2] += (a[0] - b[0]) * (a[1] + b[1]);
                a = b;
            }
            normal
        }
    };
    let unit = if len == 3 && !bmesh { normalize(normal) } else { normalize_reciprocal(normal) };
    if dot(unit, unit) > 0. { unit } else { [0., 0., 1.] }
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn for_corner_angle(positions: &[[f32; 3]], verts: &[i32], mut consume: impl FnMut(i32, f32)) {
    if let Some(&last) = verts.last() {
        let mut p = positions[verts[0] as usize];
        let closing = normalize(sub(p, positions[last as usize]));
        let mut incoming = closing.map(|value| -value);
        for (&vertex, &next) in verts.iter().zip(&verts[1..]) {
            let next = positions[next as usize];
            let outgoing = normalize(sub(next, p));
            consume(vertex, corner_angle(dot(incoming, outgoing)));
            incoming = outgoing.map(|value| -value);
            p = next;
        }
        consume(last, corner_angle(dot(incoming, closing)));
    }
}

fn compute_vertex_normals(
    positions: &[[f32; 3]],
    corner_verts: &[i32],
    face_offsets: &[i32],
    face_normals: &[[f32; 3]],
) -> Vec<[f32; 3]> {
    let finish = |index: usize, sum: Option<[f32; 3]>| {
        let normal = normalize(sum.unwrap_or(positions[index]));
        if dot(normal, normal) > 0. { normal } else { [0., 0., 1.] }
    };
    let mut sums = vec![[0f32; 3]; positions.len()];
    let mut used = vec![false; positions.len()];
    if corner_verts.len() >= 1 << 16 && face_offsets[0] == 0 {
        use rayon::prelude::*;
        let faces = face_offsets.len() - 1;
        let mut angles = vec![0f32; face_offsets[faces] as usize];
        let mut rest = angles.as_mut_slice();
        let runs: Vec<_> = (0..faces).step_by(FACE_RUN).map(|first| {
            let last = (first + FACE_RUN).min(faces);
            let (run, tail) = std::mem::take(&mut rest)
                .split_at_mut((face_offsets[last] - face_offsets[first]) as usize);
            rest = tail;
            (first..last, run)
        }).collect();
        runs.into_par_iter().for_each(|(range, out)| {
            let mut out = out.iter_mut();
            for face in range {
                let verts = &corner_verts[face_offsets[face] as usize..face_offsets[face + 1] as usize];
                for_corner_angle(positions, verts, |_, angle| {
                    *out.next().unwrap() = angle;
                });
            }
        });
        // Stream the corners once in polygon order. The sums retain the
        // original rounding without a per-corner face index or linked list.
        for (face, pair) in face_offsets.windows(2).enumerate() {
            let range = pair[0] as usize..pair[1] as usize;
            for (&vertex, &angle) in corner_verts[range.clone()].iter().zip(&angles[range]) {
                let vertex = vertex as usize;
                used[vertex] = true;
                for (sum, value) in sums[vertex].iter_mut().zip(face_normals[face]) {
                    *sum += value * angle;
                }
            }
        }
        sums.par_iter_mut().zip(used).enumerate().for_each(|(index, (sum, used))| {
            *sum = finish(index, used.then_some(*sum));
        });
        return sums;
    }
    for (face, pair) in face_offsets.windows(2).enumerate() {
        let verts = &corner_verts[pair[0] as usize..pair[1] as usize];
        for_corner_angle(positions, verts, |vertex, angle| {
            used[vertex as usize] = true;
            for (sum, value) in sums[vertex as usize].iter_mut().zip(face_normals[face]) {
                *sum += value * angle;
            }
        });
    }
    sums.into_iter()
        .zip(used)
        .enumerate()
        .map(|(index, (sum, used))| finish(index, used.then_some(sum)))
        .collect()
}

const CUSTOM_NORMAL_NONE: u32 = u32::MAX;
const CUSTOM_NORMAL_SHARP: u32 = CUSTOM_NORMAL_NONE - 1;

fn decode_corner_normal(
    n: [f32; 3],
    first: [f32; 3],
    last: [f32; 3],
    alpha: f32,
    pair: [i16; 2],
) -> [f32; 3] {
    use std::f32::consts::TAU;
    const LIMIT: f32 = 1. - 1e-4;
    let a = dot(n, first);
    let b = dot(n, last);
    if pair[0] == 0 || a.abs() >= LIMIT || b.abs() >= LIMIT || alpha == 0. {
        return n;
    }
    let x = normalize(sub(first, n.map(|v| v * a)));
    let y = normalize([
        n[1] * x[2] - n[2] * x[1],
        n[2] * x[0] - n[0] * x[2],
        n[0] * x[1] - n[1] * x[0],
    ]);
    let end = normalize(sub(last, n.map(|v| v * b)));
    let cos = dot(x, end);
    let beta = if cos >= LIMIT {
        TAU
    } else if dot(y, end) < 0. {
        TAU - corner_angle(cos)
    } else {
        corner_angle(cos)
    };
    let angle =
        |q: i16, limit: f32| f32::from(q) / 32767. * if q > 0 { limit } else { TAU - limit };
    let (sa, ca) = angle(pair[0], alpha).sin_cos();
    let (sb, cb) = angle(pair[1], beta).sin_cos();
    std::array::from_fn(|k| ca * n[k] + sa * (cb * x[k] + sb * y[k]))
}

/// Encode a unit custom normal into Blender's `INT16_2D` corner-normal-space
/// representation (`BKE_lnor_space_custom_normal_to_data`), the exact inverse
/// of `decode_corner_normal`.
fn encode_corner_normal(
    n: [f32; 3],
    first: [f32; 3],
    last: [f32; 3],
    ref_alpha: f32,
    custom: [f32; 3],
) -> [i16; 2] {
    use std::f32::consts::TAU;
    const LIMIT: f32 = 1. - 1e-4;
    let a = dot(n, first);
    let b = dot(n, last);
    if a.abs() >= LIMIT || b.abs() >= LIMIT || ref_alpha == 0. {
        return [0, 0];
    }
    // A zero vector, or one within 1e-4 of the fan normal, means no edit.
    if custom == [0.; 3] || n.iter().zip(custom).all(|(a, b)| (a - b).abs() <= 1e-4) {
        return [0, 0];
    }
    let cos_a = dot(n, custom);
    let x = normalize(sub(first, n.map(|v| v * a)));
    let y = normalize([
        n[1] * x[2] - n[2] * x[1],
        n[2] * x[0] - n[0] * x[2],
        n[0] * x[1] - n[1] * x[0],
    ]);
    let end = normalize(sub(last, n.map(|v| v * b)));
    let cos_end = dot(x, end);
    let ref_beta = if cos_end >= LIMIT {
        TAU
    } else if dot(y, end) < 0. {
        TAU - corner_angle(cos_end)
    } else {
        corner_angle(cos_end)
    };
    let alpha = corner_angle(cos_a);
    let proj = normalize(sub(custom, n.map(|v| v * cos_a)));
    let cos_b = dot(x, proj);
    let beta = if dot(proj, proj) == 0. || cos_b >= LIMIT {
        0.
    } else {
        if dot(y, proj) < 0. {
            TAU - corner_angle(cos_b)
        } else {
            corner_angle(cos_b)
        }
    };
    let quant = |ang: f32, limit: f32| -> i16 {
        let f = if ang <= limit {
            if limit > 0. { ang / limit } else { 0. }
        } else {
            let rem = TAU - limit;
            if rem > 0. { (ang - TAU) / rem } else { 0. }
        };
        (f * 32767. + 0.5).floor().clamp(-32767., 32767.) as i16
    };
    [quant(alpha, ref_alpha), quant(beta, ref_beta)]
}

/// Encode optional per-corner custom normals into Blender's smooth-fan
/// `INT16_2D` representation, average per smooth fan, and decode back to
/// unit corner normals (matching `BKE_lnor_space_custom_normal_to_data` +
/// `Mesh::corner_normals`, as used by `bevel_harden_normals`).
pub(super) fn roundtrip_fan_normals(
    m: &BlendMesh,
    custom: &[Option<[f32; 3]>],
    kept: Option<&[[i16; 2]]>,
) -> Result<Vec<[f32; 3]>> {
    let normals = |bmesh| -> Vec<[f32; 3]> {
        m.face_offsets
            .windows(2)
            .map(|face| {
                let verts = &m.corner_verts[face[0] as usize..face[1] as usize];
                blender_face_normal(verts.len(), |i| m.positions[verts[i] as usize], bmesh)
            })
            .collect()
    };
    fan_normals_inner(m, &normals(false), kept, Some((&normals(true), custom)))
}

/// Walk sharp-edge fans in Blender order, optionally decoding custom normals. Each signed short pair stores
/// angles relative to the ordered smooth fan at the corner, not an octahedral
/// direction; zero pairs are no-ops left to the normal shading path.
pub(super) fn fan_normals(
    m: &BlendMesh,
    face_normals: &[[f32; 3]],
    pairs: Option<&[[i16; 2]]>,
) -> Result<Vec<[f32; 3]>> {
    fan_normals_inner(m, face_normals, pairs, None)
}

struct FanTopology {
    owner: Vec<u32>,
    link: Vec<u32>,
    boundary: Vec<bool>,
}

fn fan_topology(m: &BlendMesh, encoded: bool) -> Result<FanTopology> {
    let count = m.corner_verts.len();
    // An evaluated cage may carry no edge domain. Plain fans only need to
    // know which corners share an edge, so number the vertex pairs.
    let numbered;
    let (corner_edges, edges): (&[i32], usize) = if m.corner_edges.len() == count {
        (&m.corner_edges, m.edges.len())
    } else if m.corner_edges.is_empty() && !encoded && !m.sharp_edge.contains(&true) {
        let mut ids = HashMap::new();
        let mut list = Vec::with_capacity(count);
        for pair in m.face_offsets.windows(2) {
            let (start, end) = (pair[0] as usize, pair[1] as usize);
            for c in start..end {
                let (a, b) = (
                    m.corner_verts[c],
                    m.corner_verts[if c + 1 == end { start } else { c + 1 }],
                );
                let next = ids.len() as i32;
                list.push(*ids.entry((a.min(b), a.max(b))).or_insert(next));
            }
        }
        numbered = list;
        (&numbered, ids.len())
    } else {
        bail!("missing custom normal topology");
    };
    let mut owner = vec![0u32; count];
    let mut sides = vec![[CUSTOM_NORMAL_NONE; 2]; edges];
    for (f, pair) in m.face_offsets.windows(2).enumerate() {
        let start = pair[0] as usize;
        let end = pair[1] as usize;
        owner[start..end].fill(f as u32);
        for (k, &edge) in corner_edges
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let c = start + k;
            let edge = edge as usize;
            let side = sides
                .get_mut(edge)
                .ok_or_else(|| anyhow!("invalid custom normal edge"))?;
            if m.sharp_face.get(f) == Some(&true)
                || m.sharp_edge.get(edge) == Some(&true)
                || side[1] != CUSTOM_NORMAL_NONE
            {
                *side = [CUSTOM_NORMAL_SHARP; 2];
            } else if side[0] == CUSTOM_NORMAL_NONE {
                side[0] = c as u32;
            } else {
                side[1] = c as u32;
            }
        }
    }
    let next = |c: usize| {
        let f = owner[c] as usize;
        if c + 1 == m.face_offsets[f + 1] as usize {
            m.face_offsets[f] as usize
        } else {
            c + 1
        }
    };
    // Link a corner across its incoming edge to the adjacent face. Walking
    // from an outgoing boundary gives Blender's reference edge; a closed fan
    // starts at the smallest corner number.
    let mut link = vec![CUSTOM_NORMAL_NONE; count];
    let mut boundary = vec![true; count];
    for [a, b] in sides {
        if b >= CUSTOM_NORMAL_SHARP {
            continue;
        }
        let (a, b) = (a as usize, b as usize);
        if m.corner_verts[a] == m.corner_verts[next(b)]
            && m.corner_verts[b] == m.corner_verts[next(a)]
        {
            link[next(a)] = b as u32;
            link[next(b)] = a as u32;
            boundary[a] = false;
            boundary[b] = false;
        }
    }
    Ok(FanTopology { owner, link, boundary })
}

fn fan_normals_inner(
    m: &BlendMesh,
    face_normals: &[[f32; 3]],
    pairs: Option<&[[i16; 2]]>,
    custom_in: Option<(&[[f32; 3]], &[Option<[f32; 3]>])>,
) -> Result<Vec<[f32; 3]>> {
    let count = m.corner_verts.len();
    ensure!(pairs.is_none_or(|p| p.len() == count), "missing custom normal topology");
    let FanTopology { owner, mut link, boundary } = fan_topology(m, pairs.is_some())?;
    let next = |c: usize| {
        let face = owner[c] as usize;
        if c + 1 == m.face_offsets[face + 1] as usize { m.face_offsets[face] as usize } else { c + 1 }
    };
    let prev = |c: usize| {
        let face = owner[c] as usize;
        if c == m.face_offsets[face] as usize { m.face_offsets[face + 1] as usize - 1 } else { c - 1 }
    };
    let point = |i: usize| m.positions[m.corner_verts[i] as usize];
    // Walking the links is cheap and ordered; each fan's normal is independent.
    let mut fans: Vec<u32> = Vec::with_capacity(count);
    let mut ends = Vec::new();
    for open in [true, false] {
        for (start, &outside) in boundary.iter().enumerate() {
            if outside != open || link[start] == CUSTOM_NORMAL_SHARP {
                continue;
            }
            let first = fans.len();
            let mut c = start;
            loop {
                fans.push(c as u32);
                let other = std::mem::replace(&mut link[c], CUSTOM_NORMAL_SHARP);
                if other == CUSTOM_NORMAL_NONE || other as usize == start {
                    break;
                }
                if other == CUSTOM_NORMAL_SHARP || fans.len() - first > count {
                    bail!("invalid corner fan");
                }
                c = other as usize;
            }
            ends.push(fans.len());
        }
    }
    let evaluate = |fan: &[u32]| {
        let corners = || fan.iter().map(|&i| i as usize);
        let (start, end) = (fan[0] as usize, fan[fan.len() - 1] as usize);
        let open = boundary[start];
        let center = point(start);
        let direction = |i: usize| normalize(sub(point(i), center));
        let mut n = [0.; 3];
        let mut sum = [0i64; 2];
        for c in corners() {
            let angle = corner_angle(dot(direction(prev(c)), direction(next(c))));
            let normal = face_normals[owner[c] as usize];
            for k in 0..3 {
                n[k] += normal[k] * angle;
            }
            if let Some(pairs) = pairs {
                for (s, q) in sum.iter_mut().zip(pairs[c]) {
                    *s += i64::from(q);
                }
            }
        }
        n = if fan.len() == 1 || dot(n, n) == 0. {
            face_normals[owner[start] as usize]
        } else {
            normalize(n)
        };
        let has_custom_in = custom_in.is_some_and(|(_, ci)| corners().any(|i| ci[i].is_some()));
        if sum == [0, 0] && !has_custom_in {
            return n;
        }
        let first = direction(next(start));
        let last = direction(prev(end));
        let mut alpha = corners()
            .map(|i| corner_angle(dot(n, direction(next(i)))))
            .sum::<f32>();
        if open {
            alpha += corner_angle(dot(n, last));
        }
        alpha /= (fan.len() + usize::from(open)) as f32;
        if let Some((bmesh_normals, ci)) = custom_in {
            // `bevel_harden_normals` encodes in the BMesh's spaces, which
            // differ from the mesh's in rounding.
            let edge = |i: usize| normalize_reciprocal(sub(point(i), center));
            let mut bn = bmesh_normals[owner[start] as usize];
            if fan.len() > 1 {
                let mut total = [0.; 3];
                for i in corners() {
                    let angle = corner_angle(dot(edge(prev(i)), edge(next(i))));
                    for k in 0..3 {
                        total[k] += bmesh_normals[owner[i] as usize][k] * angle;
                    }
                }
                if dot(total, total) != 0. {
                    bn = normalize_reciprocal(total);
                }
            }
            let (bfirst, blast) = (edge(next(start)), edge(prev(end)));
            let mut balpha = corners().map(|i| corner_angle(dot(bn, edge(next(i))))).sum::<f32>();
            if open {
                balpha += corner_angle(dot(bn, blast));
            }
            balpha /= (fan.len() + usize::from(open)) as f32;
            for i in corners() {
                if let Some(cn) = ci[i] {
                    let q = encode_corner_normal(bn, bfirst, blast, balpha, cn);
                    let old = pairs.map_or([0, 0], |pairs| pairs[i]);
                    sum[0] += i64::from(q[0]) - i64::from(old[0]);
                    sum[1] += i64::from(q[1]) - i64::from(old[1]);
                }
            }
            if sum == [0, 0] {
                return n;
            }
        }
        decode_corner_normal(n, first, last, alpha, sum.map(|x| (x / fan.len() as i64) as i16))
    };
    let fan = |k: usize| &fans[if k == 0 { 0 } else { ends[k - 1] }..ends[k]];
    let mut result = vec![[0.; 3]; count];
    if count < 16 * 1024 {
        for k in 0..ends.len() {
            let value = evaluate(fan(k));
            for &i in fan(k) {
                result[i as usize] = value;
            }
        }
    } else {
        use rayon::prelude::*;
        let values: Vec<_> = (0..ends.len()).into_par_iter().with_min_len(1024)
            .map(|k| evaluate(fan(k))).collect();
        for (k, value) in values.into_iter().enumerate() {
            for &i in fan(k) {
                result[i as usize] = value;
            }
        }
    }
    Ok(result)
}

/// Split triangle fans only at boundaries, non-manifold edges and creases.
pub fn smooth_by_angle(mesh: &mut ba_scene_graph::Mesh, degrees: f32) -> Result<()> {
    ensure!(
        mesh.indices.len() <= i32::MAX as usize / 3
            && mesh
                .indices
                .iter()
                .flatten()
                .all(|&i| (i as usize) < mesh.positions.len() && i <= i32::MAX as u32),
        "invalid smooth topology"
    );
    let mut m = BlendMesh {
        positions: std::mem::take(&mut mesh.positions).into_vec().into(),
        corner_verts: mesh.indices.iter().flatten().map(|&i| i as i32).collect(),
        face_offsets: (0..=mesh.indices.len()).map(|i| (3 * i) as i32).collect(),
        ..Default::default()
    };
    let faces = face_normals(&m, 1);
    let threshold = degrees.to_radians().cos();
    let mut edges = HashMap::new();
    for (f, &[i, j, k]) in mesh.indices.iter().enumerate() {
        for (a, b) in [(i, j), (j, k), (k, i)] {
            let (edge, other) = *edges.entry((a.min(b), a.max(b))).or_insert_with(|| {
                m.edges.push([a as i32, b as i32]);
                m.sharp_edge.push(false);
                (m.edges.len() - 1, f)
            });
            m.corner_edges.push(edge as i32);
            if f != other && glam::Vec3::from(faces[f]).dot(faces[other].into()) < threshold {
                m.sharp_edge[edge] = true;
            }
        }
    }
    let normals = fan_normals(&m, &faces, None);
    mesh.positions = m.positions.shared_vec().map(Into::into).unwrap_or_default();
    mesh.normals = normals?.into();
    mesh.corner_normals = true;
    mesh.tri_flags.fill(1);
    Ok(())
}

// Face normals do not share reductions. Partition only this independent
// phase: vertex sums below must still run in polygon order on every CPU.
pub(super) fn face_normals(m: &BlendMesh, workers: usize) -> Vec<[f32; 3]> {
    let count = m.face_count();
    let mut result = vec![[0.; 3]; count];
    let fill = |first: usize, output: &mut [[f32; 3]]| {
        for (i, normal) in output.iter_mut().enumerate() {
            let face = first + i;
            let start = m.face_offsets[face] as usize;
            let end = m.face_offsets[face + 1] as usize;
            *normal = polygon_normal(&m.positions, &m.corner_verts[start..end]);
        }
    };
    let workers = workers.clamp(1, 8).min(count);
    if workers <= 1 {
        fill(0, &mut result);
    } else {
        let chunk = count.div_ceil(workers);
        std::thread::scope(|scope| {
            let (first, rest) = result.split_at_mut(chunk);
            for (i, output) in rest.chunks_mut(chunk).enumerate() {
                scope.spawn(move || fill((i + 1) * chunk, output));
            }
            fill(0, first);
        });
    }
    result
}

/// Incident corners in Blender polygon order, for exact per-vertex reductions.
struct NormalIncidence {
    offsets: Vec<u32>,
    entries: Vec<(u32, u32, u32)>,
}

impl NormalIncidence {
    fn build(m: &BlendMesh) -> Option<Self> {
        let vertex_count = m.positions.len();
        let face_count = m.face_count();
        if vertex_count == 0 || face_count == 0 || vertex_count > u32::MAX as usize {
            return None;
        }
        let mut counts = vec![0u32; vertex_count];
        for pair in m.face_offsets.windows(2) {
            let start = usize::try_from(pair[0]).ok()?;
            let end = usize::try_from(pair[1]).ok()?;
            for &v in m.corner_verts.get(start..end)? {
                let vi = usize::try_from(v).ok()?;
                if vi >= vertex_count {
                    return None;
                }
                counts[vi] += 1;
            }
        }
        let mut csr_offsets = Vec::with_capacity(vertex_count + 1);
        let mut total = 0u32;
        for &c in &counts {
            csr_offsets.push(total);
            total = total.checked_add(c)?;
        }
        csr_offsets.push(total);
        counts.copy_from_slice(&csr_offsets[..vertex_count]);
        let mut csr_entries = vec![(0u32, 0u32, 0u32); total as usize];
        for (face, pair) in m.face_offsets.windows(2).enumerate() {
            let start = pair[0] as usize;
            let end = pair[1] as usize;
            let verts = &m.corner_verts[start..end];
            let len = verts.len();
            for (i, &v) in verts.iter().enumerate() {
                let vi = v as usize;
                let prev = verts[(i + len - 1) % len] as u32;
                let next = verts[(i + 1) % len] as u32;
                let pos = counts[vi] as usize;
                counts[vi] += 1;
                csr_entries[pos] = (face as u32, prev, next);
            }
        }
        Some(Self { offsets: csr_offsets, entries: csr_entries })
    }

    fn rows(&self, v: usize) -> &[(u32, u32, u32)] {
        &self.entries[self.offsets[v] as usize..self.offsets[v + 1] as usize]
    }

    fn lower(&self, positions: &[[f32; 3]], faces: &[[f32; 3]]) -> Vec<[f32; 3]> {
        use rayon::prelude::*;
        let normal = |(v, &p): (usize, &[f32; 3])| {
            let corners = self.rows(v);
            let mut sum = [0f32; 3];
            for &(face, prev, next) in corners {
                let a = normalize(sub(positions[prev as usize], p));
                let b = normalize(sub(positions[next as usize], p));
                let angle = corner_angle(dot(a, b));
                for (s, n) in sum.iter_mut().zip(faces[face as usize]) {
                    *s += n * angle;
                }
            }
            let n = normalize(if corners.is_empty() { p } else { sum });
            if dot(n, n) > 0. { n } else { [0., 0., 1.] }
        };
        if positions.len() >= 32_768 {
            positions.par_iter().enumerate().map(normal).collect()
        } else {
            positions.iter().enumerate().map(normal).collect()
        }
    }
}

/// Precomputed incidence and base triangulation for topology-preserving deformation.
pub(super) struct DeformTopologyCache {
    vertex_count: usize,
    face_count: usize,
    incidence: NormalIncidence,
    face_tri_offsets: Option<Vec<u32>>,
    prev_indices: ba_scene_graph::MeshArray<[u32; 3]>,
}

impl DeformTopologyCache {
    pub(super) fn build(m: &BlendMesh, base_indices: ba_scene_graph::MeshArray<[u32; 3]>) -> Option<Self> {
        let vertex_count = m.positions.len();
        let face_count = m.face_count();
        if (0..face_count).any(|f| !is_smooth(m, f)) || m.sharp_edge.contains(&true) {
            return None;
        }
        let incidence = NormalIncidence::build(m)?;
        // Check if every face is a triangle or quad with non-degenerate vertices so
        // per-face triangulation offsets are exact and 100% parallelizable.
        let mut tri_offsets = Vec::with_capacity(face_count + 1);
        let mut tri_cursor = 0u32;
        let mut all_simple = true;
        for pair in m.face_offsets.windows(2) {
            let start = pair[0] as usize;
            let end = pair[1] as usize;
            let n = end - start;
            tri_offsets.push(tri_cursor);
            if n == 3 {
                let v0 = m.corner_verts[start];
                let v1 = m.corner_verts[start + 1];
                let v2 = m.corner_verts[start + 2];
                if v0 == v1 || v1 == v2 || v0 == v2 {
                    all_simple = false;
                    break;
                }
                tri_cursor = tri_cursor.checked_add(1)?;
            } else if n == 4 {
                let v0 = m.corner_verts[start];
                let v1 = m.corner_verts[start + 1];
                let v2 = m.corner_verts[start + 2];
                let v3 = m.corner_verts[start + 3];
                if v0 == v1 || v0 == v2 || v0 == v3 || v1 == v2 || v1 == v3 || v2 == v3 {
                    all_simple = false;
                    break;
                }
                tri_cursor = tri_cursor.checked_add(2)?;
            } else {
                all_simple = false;
                break;
            }
        }
        tri_offsets.push(tri_cursor);
        let face_tri_offsets =
            (all_simple && tri_cursor as usize == base_indices.len()).then_some(tri_offsets);
        Some(Self {
            vertex_count,
            face_count,
            incidence,
            face_tri_offsets,
            prev_indices: base_indices,
        })
    }

    /// Re-evaluate only the normal fan of edited vertices, after the caller
    /// has proved that the preceding skin sample is the snapshot's position stream.
    pub(super) fn try_patch_skin_normals(
        &self,
        m: &BlendMesh,
        positions: &[[f32; 3]],
        ranges: &[std::ops::Range<usize>],
    ) -> Option<Vec<(usize, [f32; 3])>> {
        if positions.len() != self.vertex_count || m.face_count() != self.face_count {
            return None;
        }
        let tri_offsets = self.face_tri_offsets.as_ref()?;
        let incidents = |v| self.incidence.rows(v);
        let corners = |f: u32| {
            let i = f as usize;
            &m.corner_verts[m.face_offsets[i] as usize..m.face_offsets[i+1] as usize]
        };
        let mut faces = Vec::new();
        let mut vertices = Vec::new();
        for v in ranges.iter().flat_map(|rows| rows.clone()) {
            faces.extend(incidents(v).iter().map(|&(f, _, _)| f));
            vertices.push(v);
        }
        faces.sort_unstable();
        faces.dedup();
        let mut triangles = Vec::with_capacity(2);
        for f in faces {
            let verts = corners(f);
            if verts.len() == 3 {
                if self.prev_indices[tri_offsets[f as usize] as usize]
                    != [verts[0] as u32, verts[1] as u32, verts[2] as u32]
                {
                    return None;
                }
            } else {
                triangles.clear();
                if !corner_tris::corner_tris(4, |k| positions[verts[k] as usize], &mut triangles)
                    || triangles.len() != 2
                {
                    return None;
                }
                let start = tri_offsets[f as usize] as usize;
                if triangles.iter().enumerate().any(|(i, tri)| {
                    self.prev_indices[start+i] != tri.map(|k| verts[k] as u32)
                }) {
                    return None;
                }
            }
            vertices.extend(verts.iter().map(|&v| v as usize));
        }
        vertices.sort_unstable();
        vertices.dedup();
        if vertices.len() > self.vertex_count / 8 { return None; }
        let mut normals = Vec::with_capacity(vertices.len());
        let mut face_normals = std::collections::HashMap::new();
        for v in vertices {
            let p = positions[v];
            let mut sum = [0.; 3];
            let incident = incidents(v);
            for &(f, a, b) in incident {
                let a = normalize(sub(positions[a as usize], p));
                let b = normalize(sub(positions[b as usize], p));
                let angle = corner_angle(dot(a, b));
                let n = face_normals.entry(f).or_insert_with(|| polygon_normal(positions, corners(f)));
                for k in 0..3 { sum[k] += n[k] * angle; }
            }
            let n = normalize(if incident.is_empty() { p } else { sum });
            normals.push((v, if dot(n, n) > 0. { n } else { [0., 0., 1.] }));
        }
        Some(normals)
    }

    /// Attempt fast topology-preserving deformation lowering for `positions`.
    /// Returns `Some(vertex_normals)` if every face's Blender-exact triangulation
    /// matches `prev_indices` identically; returns `None` if any quad diagonal
    /// flipped (caller falls back seamlessly to full `geometry::lower`).
    pub(super) fn try_deform_normals(
        &self,
        m: &BlendMesh,
        positions: &[[f32; 3]],
    ) -> Option<Vec<[f32; 3]>> {
        if positions.len() != self.vertex_count || m.face_count() != self.face_count {
            return None;
        }
        let tri_offsets = self.face_tri_offsets.as_ref()?;
        let workers = if self.vertex_count >= 32_768 {
            std::thread::available_parallelism()
                .map_or(1, usize::from)
                .clamp(1, 16)
        } else {
            1
        };

        // 1) Parallel check that triangulation is bit-identical to `prev_indices`
        //    AND compute face normals in the same pass!
        let mut f_normals = vec![[0.0f32; 3]; self.face_count];
        let corner_verts = m.corner_verts.as_slice();
        let face_offsets = m.face_offsets.as_slice();
        let prev_indices = self.prev_indices.as_slice();
        let tri_ok = {
            let run_chunk = |first_face: usize, out: &mut [[f32; 3]]| -> bool {
                let mut tris = Vec::with_capacity(2);
                for (i, fn_slot) in out.iter_mut().enumerate() {
                    let face = first_face + i;
                    let start = face_offsets[face] as usize;
                    let end = face_offsets[face + 1] as usize;
                    let verts = &corner_verts[start..end];
                    *fn_slot = polygon_normal(positions, verts);
                    let t0 = tri_offsets[face] as usize;
                    if verts.len() == 3 {
                        let expected = [verts[0] as u32, verts[1] as u32, verts[2] as u32];
                        if prev_indices[t0] != expected {
                            return false;
                        }
                    } else {
                        tris.clear();
                        if !corner_tris::corner_tris(
                            4,
                            |k| positions[verts[k] as usize],
                            &mut tris,
                        ) || tris.len() != 2
                        {
                            return false;
                        }
                        let e0 = [
                            verts[tris[0][0]] as u32,
                            verts[tris[0][1]] as u32,
                            verts[tris[0][2]] as u32,
                        ];
                        let e1 = [
                            verts[tris[1][0]] as u32,
                            verts[tris[1][1]] as u32,
                            verts[tris[1][2]] as u32,
                        ];
                        if prev_indices[t0] != e0 || prev_indices[t0 + 1] != e1 {
                            return false;
                        }
                    }
                }
                true
            };
            if workers <= 1 {
                run_chunk(0, &mut f_normals)
            } else {
                let chunk = self.face_count.div_ceil(workers);
                std::thread::scope(|scope| {
                    let (first, rest) = f_normals.split_at_mut(chunk);
                    let mut handles = Vec::with_capacity(workers);
                    for (i, slice) in rest.chunks_mut(chunk).enumerate() {
                        let first_face = (i + 1) * chunk;
                        handles.push(scope.spawn(move || run_chunk(first_face, slice)));
                    }
                    let mut ok = run_chunk(0, first);
                    for h in handles {
                        ok &= h.join().unwrap_or(false);
                    }
                    ok
                })
            }
        };
        if !tri_ok {
            return None;
        }

        Some(self.incidence.lower(positions, &f_normals))
    }
}

/// Adjacency for small edits to a validated triangle/quad mesh.
#[derive(Debug)]
pub(super) struct MeshRowPlan {
    vertex_offsets: Vec<u32>,
    incident_faces: Vec<u32>,
    triangle_offsets: Vec<u32>,
}

impl MeshRowPlan {
    pub(super) fn build(vertices: usize, corners: &[i32], offsets: &[i32]) -> Option<Self> {
        if vertices == 0 || offsets.len() < 2 || corners.len() > 4_194_304 {
            return None;
        }
        let mut vertex_offsets = vec![0u32; vertices + 1];
        let mut triangle_offsets = Vec::with_capacity(offsets.len());
        triangle_offsets.push(0u32);
        for pair in offsets.windows(2) {
            let face = corners.get(pair[0] as usize..pair[1] as usize)?;
            let n = face.len();
            if !(3..=4).contains(&n) {
                return None;
            }
            for (i, &vertex) in face.iter().enumerate() {
                if face[..i].contains(&vertex) {
                    return None;
                }
                *vertex_offsets.get_mut(usize::try_from(vertex).ok()? + 1)? += 1;
            }
            triangle_offsets.push(triangle_offsets.last()?.checked_add(n as u32 - 2)?);
        }
        for i in 1..vertex_offsets.len() {
            vertex_offsets[i] = vertex_offsets[i].checked_add(vertex_offsets[i - 1])?;
        }
        let mut cursor = vertex_offsets[..vertices].to_vec();
        let mut incident_faces = vec![0; corners.len()];
        for (face, pair) in offsets.windows(2).enumerate() {
            for &vertex in &corners[pair[0] as usize..pair[1] as usize] {
                let at = &mut cursor[vertex as usize];
                incident_faces[*at as usize] = face as u32;
                *at += 1;
            }
        }
        Some(Self { vertex_offsets, incident_faces, triangle_offsets })
    }

    pub(super) fn faces(&self, vertex: usize) -> &[u32] {
        &self.incident_faces[self.vertex_offsets[vertex] as usize..self.vertex_offsets[vertex + 1] as usize]
    }

    pub(super) fn normal_rows(
        &self, previous: &SceneMesh, position: impl Fn(usize) -> [f32; 3], corners: &[i32],
        offsets: &[i32], rows: impl Iterator<Item = usize>, flat_geometric_normals: bool,
    ) -> Option<Vec<(usize, [f32; 3])>> {
        let flat = previous.corner_normals;
        if (flat && (!flat_geometric_normals || previous.normals.len() != 3 * previous.indices.len()))
            || (!flat && previous.normals.len() != previous.positions.len())
            || self.triangle_offsets.last().copied()? as usize != previous.indices.len()
        {
            return None;
        }
        let mut faces = rustc_hash::FxHashSet::default();
        let mut adjacent = rustc_hash::FxHashSet::default();
        for vertex in rows {
            faces.extend(self.faces(vertex).iter().copied());
            if !flat { adjacent.insert(vertex); }
        }
        let face_vertices = |face| &corners[offsets[face] as usize..offsets[face + 1] as usize];
        let triangle_span = |face| self.triangle_offsets[face] as usize..self.triangle_offsets[face + 1] as usize;
        let mut triangles = Vec::with_capacity(2);
        for &face in &faces {
            let face = face as usize;
            let verts = face_vertices(face);
            triangles.clear();
            if !corner_tris::corner_tris(verts.len(), |i| position(verts[i] as usize), &mut triangles) {
                return None;
            }
            let previous = &previous.indices[triangle_span(face)];
            if !triangles.iter().map(|tri| tri.map(|i| verts[i] as u32)).eq(previous.iter().copied()) {
                return None;
            }
        }
        let mut normals = Vec::new();
        if flat {
            for face in faces {
                let face = face as usize;
                let span = triangle_span(face);
                let normal = polygon_normal_at(&position, face_vertices(face));
                normals.extend((3 * span.start..3 * span.end).map(|row| (row, normal)));
            }
            normals.sort_unstable_by_key(|(row, _)| *row);
            return Some(normals);
        }
        for face in faces {
            adjacent.extend(face_vertices(face as usize).iter().map(|&v| v as usize));
        }
        for vertex in adjacent {
            let normal = ba_blend::mesh::incident_vertex_normal_with(
                |i| Ok(position(i as usize)), corners, offsets, vertex, self.faces(vertex),
            ).ok()?;
            normals.push((vertex, checked_normal(normal, "vertex normal").ok()?));
        }
        normals.sort_unstable_by_key(|(row, _)| *row);
        Some(normals)
    }
}

/// Lower a Blender polygon mesh to a validated BSG1 triangle mesh.
pub(super) fn lower(m: &BlendMesh, slots: Vec<Id>) -> Result<SceneMesh> {
    lower_with_uvs(m, &m.uvs, slots)
}

/// Lower a mesh as if `uvs` were its render UV layer.
pub(super) fn lower_with_uvs(m: &BlendMesh, uvs: &std::sync::Arc<Vec<[f32; 2]>>, slots: Vec<Id>) -> Result<SceneMesh> {
    let mut output = lower_attributes(m, uvs, slots, MeshColumn::default(), None)?;
    output.positions = m.positions.shared_vec().map(Into::into).unwrap_or_default();
    Ok(output)
}

/// The last modifier owns its evaluated positions. Move that allocation
/// into the scene after all corner and face lookups finish.
pub(super) fn lower_owned(mut m: BlendMesh, slots: Vec<Id>) -> Result<SceneMesh> {
    lower_moving_positions(&mut m, slots)
}

pub(super) fn lower_moving_positions(m: &mut BlendMesh, slots: Vec<Id>) -> Result<SceneMesh> {
    let owned_normals = std::mem::take(&mut m.normals);
    let mut output = lower_attributes(m, &m.uvs, slots, owned_normals, None)?;
    output.positions = m.positions.shared_vec().map(Into::into).unwrap_or_default();
    m.positions.clear();
    Ok(output)
}

fn validate_mesh_positions(m: &BlendMesh, bounded_positions: bool) -> Result<()> {
    if m.positions.len() > i32::MAX as usize {
        bail!("mesh too large");
    }
    if if bounded_positions {
        !m.positions.iter().flatten().copied().all(ba_blend::mesh::safe_local_position)
    } else {
        m.positions.iter().flatten().any(|value| !value.is_finite())
    } {
        bail!("non-finite vertex position");
    }
    Ok(())
}

fn validate_mesh_columns(
    m: &BlendMesh, uvs: &[[f32; 2]], slots: usize, bounded_positions: bool,
) -> Result<(usize, bool, usize)> {
    validate_mesh_positions(m, bounded_positions)?;
    let mut triangles = 0;
    let face_count = if m.face_offsets.is_empty() {
        if !m.corner_verts.is_empty() {
            bail!("missing face offsets");
        }
        0
    } else {
        if m.face_offsets.iter().any(|&offset| offset < 0) {
            bail!("negative face offset");
        }
        if m.face_offsets[0] != 0 {
            bail!("invalid face offsets");
        }
        let last = *m.face_offsets.last().unwrap();
        if last as usize != m.corner_verts.len() {
            bail!("invalid face offsets");
        }
        for pair in m.face_offsets.windows(2) {
            let count = pair[1] - pair[0];
            if count != 0 {
                if count < 3 { bail!("invalid face offset span"); }
                triangles += (count - 2) as usize;
            }
        }
        m.face_offsets.len() - 1
    };
    if face_count > 0 && slots == 0 {
        bail!("mesh has faces but no material slots");
    }
    if !m.material_indices.is_empty() && m.material_indices.len() != face_count {
        bail!("material index count does not match faces");
    }
    for &vertex in &m.corner_verts {
        if vertex < 0 || vertex as usize >= m.positions.len() {
            bail!("corner vertex index out of range");
        }
    }

    let has_uvs = !uvs.is_empty();
    if has_uvs {
        if uvs.len() != m.corner_verts.len() {
            bail!("uv count does not match corner count");
        }
        if uvs
            .iter()
            .any(|uv| uv.iter().any(|value| !value.is_finite()))
        {
            bail!("non-finite uv");
        }
    }

    if triangles > i32::MAX as usize / 3 {
        bail!("too many triangles");
    }
    Ok((face_count, has_uvs, triangles))
}

pub(super) fn cage_valid_without_lowering(m: &BlendMesh) -> bool {
    let Ok((faces, _, _)) = validate_mesh_columns(m, &m.uvs, 1, true) else { return false };
    let finite = |values: &[[f32; 3]]| values.iter().flatten().all(|v| v.is_finite());
    let sharp = &m.sharp_face[..m.sharp_face.len().min(faces)];
    let all_flat = sharp.len() == faces && sharp.iter().all(|&bit| bit);
    let fan = |pairs| fan_normals(m, &face_normals(m, 1), pairs).is_ok();
    let auto = || all_flat || (!sharp.contains(&true) && !m.sharp_edge.contains(&true)) || fan(None);
    let check_point = || m.normals.is_empty() || (m.normals.len() == m.positions.len() && finite(&m.normals));
    // Explicit float normals don't depend on a fan. Check only the supplied
    // column; encoded or split normals must follow the original fan rules.
    match m.custom_normals.as_ref() {
        Some(CustomNormals::Float(MeshDomain::Point, values)) => values.len() == m.positions.len() && finite(values),
        Some(CustomNormals::Float(MeshDomain::Corner, values)) => {
            values.len() == m.corner_verts.len() && finite(values) && check_point()
        }
        Some(CustomNormals::Float(MeshDomain::Face, values)) => values.len() == faces && finite(values) && check_point(),
        Some(CustomNormals::Encoded(_, pairs)) if pairs.iter().all(|p| *p == [0, 0]) => auto() && check_point(),
        Some(CustomNormals::Encoded(MeshDomain::Corner, pairs)) => fan(Some(pairs)) && check_point(),
        None => auto() && check_point(),
        _ => false,
    }
}

/// Triangle rows of one run of faces, in polygon order.
struct TriangleRows {
    indices: Vec<[u32; 3]>,
    uvs: Vec<[f32; 2]>,
    material: Vec<u32>,
    flags: Vec<u8>,
    normals: Vec<[f32; 3]>,
    exact: bool,
}

/// Faces per parallel run. Shorter meshes stay on the calling thread.
const FACE_RUN: usize = 16_384;

fn joined<T: Copy + Send + Sync>(runs: &[TriangleRows], rows: impl Fn(&TriangleRows) -> &[T] + Sync) -> Vec<T> {
    let mut output = Vec::with_capacity(runs.iter().map(|run| rows(run).len()).sum());
    for run in runs {
        output.extend_from_slice(rows(run));
    }
    output
}

#[derive(Default)]
pub(super) struct TopologyCache {
    entries: std::sync::Mutex<TopologyEntries>,
}

#[derive(Default)]
struct TopologyEntries {
    entries: HashMap<usize, std::sync::Arc<TopologyEntry>>,
    bytes: usize,
}

struct TopologyEntry {
    input: BlendMesh,
    streams: SceneMesh,
    vertices: usize,
    slot_count: usize,
    // (corner offset, triangle offset) for faces whose tessellation can move.
    quads: Vec<(u32, u32)>,
    incidence: std::sync::OnceLock<Option<NormalIncidence>>,
    bytes: usize,
}

impl TopologyEntry {
    fn matches(&self, m: &BlendMesh, slots: usize) -> bool {
        m.positions.len() == self.vertices
            && slots == self.slot_count
            && m.corner_verts.shares_storage(&self.input.corner_verts)
            && m.face_offsets.shares_storage(&self.input.face_offsets)
            && m.material_indices.shares_storage(&self.input.material_indices)
            && m.sharp_face.shares_storage(&self.input.sharp_face)
            && std::sync::Arc::ptr_eq(&m.uvs, &self.input.uvs)
    }

    fn same_diagonals(&self, m: &BlendMesh) -> bool {
        self.quads.iter().all(|&(corner, tri)| {
            let vs = &m.corner_verts[corner as usize..][..4];
            let flip = corner_tris::quad_flips(|i| m.positions[vs[i] as usize]);
            // Distinct corners are guaranteed by full triangle count on admission.
            self.streams.indices[tri as usize][2] == vs[if flip { 3 } else { 2 }] as u32
        })
    }

    fn build(m: &BlendMesh, output: &SceneMesh, limit: usize) -> Option<Self> {
        let (mut triangles, mut quad_count) = (0, 0);
        for pair in m.face_offsets.windows(2) {
            match pair[1] - pair[0] {
                0 => (),
                3 => triangles += 1,
                4 => { triangles += 2; quad_count += 1; }
                _ => return None,
            }
        }
        if triangles != output.indices.len() { return None; }
        let bytes = size_of_val(output.indices.as_slice()) + size_of_val(output.uv.as_slice())
            + size_of_val(output.tri_material.as_slice()) + size_of_val(output.tri_flags.as_slice())
            + size_of_val(m.corner_verts.as_slice()) + size_of_val(m.face_offsets.as_slice())
            + size_of_val(m.material_indices.as_slice()) + size_of_val(m.sharp_face.as_slice())
            + if std::ptr::eq(output.uv.as_slice(), m.uvs.as_slice()) { 0 } else { size_of_val(m.uvs.as_slice()) }
            + quad_count * size_of::<(u32, u32)>()
            // Reserve room for the ordered normal incidence if later needed.
            + (m.positions.len() + 1) * size_of::<u32>()
            + m.corner_verts.len() * size_of::<(u32, u32, u32)>();
        if bytes > limit { return None; }
        let mut quads = Vec::with_capacity(quad_count);
        if quad_count != 0 {
            let mut tri = 0;
            for pair in m.face_offsets.windows(2) {
                match pair[1] - pair[0] {
                    3 => tri += 1,
                    4 => { quads.push((pair[0] as u32, tri)); tri += 2; }
                    _ => (),
                }
            }
        }
        Some(Self {
            input: BlendMesh {
                corner_verts: m.corner_verts.clone(),
                face_offsets: m.face_offsets.clone(),
                material_indices: m.material_indices.clone(),
                sharp_face: m.sharp_face.clone(),
                uvs: m.uvs.clone(),
                ..Default::default()
            },
            streams: SceneMesh {
                indices: output.indices.clone(),
                uv: output.uv.clone(),
                tri_material: output.tri_material.clone(),
                tri_flags: output.tri_flags.clone(),
                ..Default::default()
            },
            vertices: m.positions.len(),
            slot_count: output.slots.len(),
            quads,
            incidence: Default::default(),
            bytes,
        })
    }
}

impl TopologyCache {
    pub(super) fn clear(&self) {
        *self.entries.lock().unwrap_or_else(|e| e.into_inner()) = TopologyEntries::default();
    }

    pub(super) fn lower(&self, m: &BlendMesh, slots: Vec<Id>) -> Result<SceneMesh> {
        const LIMIT: usize = super::eval::evaluated_geometry_cache::MAX_BYTES;
        let key = m.corner_verts.as_ptr() as usize;
        let large = m.corner_verts.len() >= FACE_RUN;
        let cached = large.then(|| {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            entries.entries.get(&key).filter(|entry| entry.matches(m, slots.len())).cloned()
        }).flatten();
        let mut output = lower_attributes(m, &m.uvs, slots, MeshColumn::default(), cached.as_deref())?;
        if large && !output.corner_normals && cached.is_none() {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let reclaimed = entries.entries.get(&key).map_or(0, |entry| entry.bytes);
            let available = LIMIT - (entries.bytes - reclaimed);
            if let Some(entry) = TopologyEntry::build(m, &output, available) {
                entries.bytes = entries.bytes - reclaimed + entry.bytes;
                entries.entries.insert(key, std::sync::Arc::new(entry));
            }
        }
        output.positions = m.positions.shared_vec().map(Into::into).unwrap_or_default();
        Ok(output)
    }
}

fn lower_attributes(
    m: &BlendMesh, source_uvs: &std::sync::Arc<Vec<[f32; 2]>>, slots: Vec<Id>, owned_normals: MeshColumn<[f32; 3]>,
    cached: Option<&TopologyEntry>,
) -> Result<SceneMesh> {
    let validation = crate::dom::modal_phase("mesh-validate-columns");
    let (face_count, has_uvs, triangle_capacity) = if let Some(entry) = cached {
        // Immutable columns and equal vertex/slot counts prove the preceding
        // topology/UV validation. Position values are the only unchecked input.
        validate_mesh_positions(m, false)?;
        (m.face_count(), !source_uvs.is_empty(), entry.streams.indices.len())
    } else {
        validate_mesh_columns(m, source_uvs, slots.len(), false)?
    };
    drop(validation);
    let last_slot = slots.len().saturating_sub(1);
    let workers = if face_count >= 131_072 {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(face_count / 65_536)
    } else {
        1
    };
    let face_normals = std::cell::OnceCell::new();
    let faces = || face_normals.get_or_init(|| {
        let _phase = crate::dom::modal_phase("mesh-face-normals");
        self::face_normals(m, workers)
    });
    let normals_phase = crate::dom::modal_phase("mesh-normal-prep");

    let resolved_corner;
    let mut custom_corner = None;
    let mut custom_face = None;
    let mut custom_point = None;
    if let Some(custom) = m.custom_normals.as_ref() {
        match custom {
            CustomNormals::Float(MeshDomain::Corner, values) => {
                if values.len() != m.corner_verts.len() {
                    bail!("custom corner normal count mismatch");
                }
                custom_corner = Some(values.as_slice());
            }
            CustomNormals::Float(MeshDomain::Face, values) => {
                if values.len() != face_count {
                    bail!("custom face normal count mismatch");
                }
                custom_face = Some(values.as_slice());
            }
            CustomNormals::Float(MeshDomain::Point, values) => {
                if values.len() != m.positions.len() {
                    bail!("custom point normal count mismatch");
                }
                custom_point = Some(values.as_slice());
            }
            CustomNormals::Encoded(MeshDomain::Corner, pairs) => {
                if pairs.iter().any(|p| *p != [0, 0]) {
                    resolved_corner = fan_normals(m, faces(), Some(pairs))?;
                    custom_corner = Some(resolved_corner.as_slice());
                }
            }
            CustomNormals::Encoded(_, pairs) if pairs.iter().all(|p| *p == [0, 0]) => (),
            _ => bail!("unsupported split-normal encoding"),
        }
    }

    let sharp = &m.sharp_face[..m.sharp_face.len().min(face_count)];
    let any_smooth = sharp.len() < face_count || sharp.contains(&false);
    let any_flat = sharp.contains(&true);
    let fans = if custom_point.is_none()
        && custom_corner.is_none()
        && custom_face.is_none()
        && (m.sharp_edge.contains(&true) || any_flat)
        && any_smooth
    {
        Some(fan_normals(m, faces(), None)?)
    } else {
        None
    };
    let corner_normals = face_count > 0
        && (any_flat || fans.is_some() || custom_corner.is_some() || custom_face.is_some());
    let use_vertex_normals = !corner_normals || custom_point.is_some();
    let vertex_normals = if !use_vertex_normals {
        // Explicit vertex normals still own their normal-count and finite
        // diagnostics, even when no triangle will read a vertex normal.
        let supplied = if owned_normals.is_empty() { &m.normals } else { &owned_normals };
        if !supplied.is_empty() {
            ensure!(supplied.len() == m.positions.len(), "normal count does not match vertices");
            ensure!(supplied.as_flattened().iter().all(|v| v.is_finite()), "non-finite vertex normal");
        }
        Vec::new()
    } else if custom_point.is_none() && !owned_normals.is_empty() {
        if owned_normals.len() != m.positions.len() {
            bail!("normal count does not match vertices");
        }
        let mut normals = owned_normals.into_vec();
        for normal in &mut normals {
            *normal = checked_normal(*normal, "vertex normal")?;
        }
        normals
    } else if let Some(values) =
        custom_point.or_else(|| (!m.normals.is_empty()).then_some(m.normals.as_slice()))
    {
        if values.len() != m.positions.len() {
            bail!("normal count does not match vertices");
        }
        values
            .iter()
            .map(|&normal| checked_normal(normal, "vertex normal"))
            .collect::<Result<Vec<_>>>()?
    } else if let Some(incidence) = cached
        .and_then(|entry| entry.incidence.get_or_init(|| NormalIncidence::build(m)).as_ref())
    {
        incidence.lower(&m.positions, faces())
    } else {
        compute_vertex_normals(&m.positions, &m.corner_verts, &m.face_offsets, faces())
    };

    drop(normals_phase);
    let _phase = crate::dom::modal_phase("mesh-triangulate-and-pack");
    if !corner_normals
        && let Some(cached) = cached
        && cached.same_diagonals(m)
    {
        return Ok(SceneMesh {
            indices: cached.streams.indices.clone(),
            uv: cached.streams.uv.clone(),
            tri_material: cached.streams.tri_material.clone(),
            tri_flags: cached.streams.tri_flags.clone(),
            normals: vertex_normals.into(),
            slots,
            ..Default::default()
        });
    }
    let needs_flat = any_flat && custom_corner.is_none() && custom_face.is_none() && custom_point.is_none();
    let precomputed_faces = face_normals.get().map(Vec::as_slice);
    let flat_normal = |face: usize, verts: &[i32]| {
        if let Some(normals) = precomputed_faces {
            normals[face]
        } else {
            polygon_normal(&m.positions, verts)
        }
    };
    let triangle_normals = |face, flat_normal, corners: [usize; 3], verts: [i32; 3]| -> Result<_> {
        Ok(if let Some(normal) = flat_normal {
            [normal; 3]
        } else if let Some(values) = custom_face {
            [checked_normal(values[face], "face normal")?; 3]
        } else if let Some(values) = custom_corner {
            [
                checked_normal(values[corners[0]], "corner normal")?,
                checked_normal(values[corners[1]], "corner normal")?,
                checked_normal(values[corners[2]], "corner normal")?,
            ]
        } else if let Some(values) = &fans {
            corners.map(|corner| values[corner])
        } else {
            verts.map(|vertex| vertex_normals[vertex as usize])
        })
    };
    // Blender permits stale indices after slot removal.
    let face_material = |face| (m.material_indices.get(face).copied().unwrap_or(0).max(0) as usize)
        .min(last_slot) as u32;
    // A dense triangle list is already in wire order. Fill final streams,
    // including explicit or flat corner normals, without run buffers.
    if face_count >= 2 * FACE_RUN && triangle_capacity == face_count
        && m.corner_verts.len() == 3 * face_count
        && m.face_offsets.windows(2).all(|w| w[1] - w[0] == 3)
    {
        use rayon::prelude::*;
        let triangles = m.corner_verts.as_chunks::<3>().0;
        if triangles.par_iter().all(|&[a, b, c]| a != b && b != c && a != c) {
            let (indices, (tri_material, tri_flags)) = rayon::join(
                || triangles.par_iter().map(|triangle| triangle.map(|v| v as u32)).collect::<Vec<_>>(),
                || rayon::join(
                    || (0..face_count).into_par_iter().map(face_material).collect::<Vec<_>>(),
                    || (0..face_count).into_par_iter().map(|f| u8::from(is_smooth(m, f))).collect::<Vec<_>>(),
                ),
            );
            let normals = if needs_flat && !any_smooth {
                let mut normals: Vec<[[f32; 3]; 3]> = Vec::new();
                normals.try_reserve_exact(face_count)?;
                triangles.par_iter().enumerate().map(|(face, verts)| [flat_normal(face, verts); 3])
                    .collect_into_vec(&mut normals);
                normals.into_flattened()
            } else if corner_normals {
                let mut normals = Vec::new();
                normals.try_reserve_exact(3 * face_count)?;
                normals.resize(3 * face_count, [0.; 3]);
                normals.par_chunks_exact_mut(3).enumerate().try_for_each(|(face, dst)| -> Result<()> {
                    let flat = (needs_flat && tri_flags[face] == 0).then(|| flat_normal(face, &triangles[face]));
                    let first = face * 3;
                    dst.copy_from_slice(&triangle_normals(face, flat, [first, first + 1, first + 2], triangles[face])?);
                    Ok(())
                })?;
                normals
            } else {
                vertex_normals
            };
            return Ok(SceneMesh {
                indices: indices.into(),
                normals: normals.into(),
                corner_normals,
                uv: if has_uvs { std::sync::Arc::clone(source_uvs).into() } else { Default::default() },
                tri_material: tri_material.into(),
                tri_flags: tri_flags.into(),
                slots,
                ..Default::default()
            });
        }
    }
    let pack = |range: std::ops::Range<usize>, capacity: usize, exact: bool| -> Result<TriangleRows> {
        let mut rows = TriangleRows {
            indices: Vec::with_capacity(capacity),
            uvs: Vec::new(),
            material: Vec::with_capacity(capacity),
            flags: Vec::with_capacity(capacity),
            normals: Vec::new(),
            exact,
        };
        if has_uvs {
            rows.uvs.try_reserve_exact(capacity * 3)?;
        }
        if corner_normals {
            rows.normals.try_reserve_exact(capacity * 3)?;
        }
        let mut triangles = Vec::new();
        for face in range {
            let start = m.face_offsets[face] as usize;
            let end = m.face_offsets[face + 1] as usize;
            let smooth = is_smooth(m, face);
            let flag = u8::from(smooth);
            let material = face_material(face);
            let flat_normal = (needs_flat && !smooth).then(|| flat_normal(face, &m.corner_verts[start..end]));
            triangulate(
                end - start,
                |i| m.positions[m.corner_verts[start + i] as usize],
                &mut triangles,
                &mut rows.exact,
            )?;
            for triangle in &triangles {
                let corners = triangle.map(|i| start + i);
                let Some(verts) = triangle_vertices(&m.corner_verts, corners) else {
                    continue;
                };
                rows.indices.push(verts.map(|vertex| vertex as u32));
                rows.material.push(material);
                rows.flags.push(flag);
                if has_uvs {
                    rows.uvs.extend_from_slice(&corners.map(|corner| source_uvs[corner]));
                }
                if corner_normals {
                    rows.normals.extend_from_slice(&triangle_normals(face, flat_normal, corners, verts)?);
                }
            }
        }
        Ok(rows)
    };
    let parallel = (face_count >= 2 * FACE_RUN).then(|| {
        use rayon::prelude::*;
        let pack_run = |run: usize, exact| {
            let range = run * FACE_RUN..face_count.min((run + 1) * FACE_RUN);
            let corners = (m.face_offsets[range.end] - m.face_offsets[range.start]) as usize;
            let capacity = corners.saturating_sub(2 * range.len());
            pack(range, capacity, exact)
        };
        let count = face_count.div_ceil(FACE_RUN);
        let mut runs: Vec<_> = (0..count).into_par_iter().map(|run| pack_run(run, true)).collect();
        // Once one face gives up on exact clipping, so do all later faces. The
        // runs cannot know that about each other: repeat the later ones.
        if let Some(first) = runs.iter().take_while(|run| run.is_ok()).flatten().position(|run| !run.exact) {
            runs.truncate(first + 1);
            runs.par_extend((first + 1..count).into_par_iter().map(|run| pack_run(run, false)));
        }
        let runs = runs.into_iter().collect::<Result<Vec<_>>>()?;
        let ((indices, uvs), (normals, (material, flags))) = rayon::join(
            || rayon::join(|| joined(&runs, |run| &run.indices), || joined(&runs, |run| &run.uvs)),
            || rayon::join(
                || joined(&runs, |run| &run.normals),
                || (joined(&runs, |run| &run.material), joined(&runs, |run| &run.flags)),
            ),
        );
        Ok::<_, anyhow::Error>(TriangleRows { indices, uvs, material, flags, normals, exact: true })
    }).transpose()?;
    let TriangleRows { indices, uvs, material: tri_material, flags: tri_flags, normals: corner_normal_values, .. } =
        match parallel {
            Some(rows) => rows,
            None => pack(0..face_count, triangle_capacity, true)?,
        };

    let normals = if corner_normals {
        corner_normal_values
    } else {
        vertex_normals
    };
    Ok(SceneMesh {
        positions: Default::default(),
        indices: indices.into(),
        normals: normals.into(),
        corner_normals,
        uv: uvs.into(),
        tri_material: tri_material.into(),
        tri_flags: tri_flags.into(),
        attrs: Vec::new(),
        slots,
        author_topology: ba_scene_graph::NULL,
        deform: ba_scene_graph::NULL,
    })
}

// BSG1 raw float slabs require positive zero, just like Codec::put.
pub(super) fn color_bytes(v: f32) -> [u8; 4] {
    (if v == 0. { 0. } else { v }).to_le_bytes()
}

fn encode_color_stream(
    mesh: &BlendMesh,
    lowered: &SceneMesh,
    color: &ba_blend::mesh::ColorAttribute,
    loops: &mut Option<Vec<usize>>,
) -> Result<Option<(u16, Vec<u8>)>> {
    if color.values.is_empty() || !color.values.iter().flatten().all(|v| v.is_finite()) {
        return Ok(None);
    }
    Ok(Some(match color.domain {
        MeshDomain::Point if color.values.len() == lowered.positions.len() => (
            1,
            color
                .values
                .iter()
                .flatten()
                .copied()
                .flat_map(color_bytes)
                .collect(),
        ),
        MeshDomain::Corner if color.values.len() == mesh.corner_verts.len() => {
            if loops.is_none() {
                let mut indices = Vec::with_capacity(lowered.indices.len() * 3);
                let mut triangles = Vec::new();
                let mut exact = true;
                for pair in mesh.face_offsets.windows(2) {
                    let start = pair[0] as usize;
                    triangulate(
                        (pair[1] - pair[0]) as usize,
                        |i| lowered.positions[mesh.corner_verts[start + i] as usize],
                        &mut triangles,
                        &mut exact,
                    )?;
                    indices.extend(triangles.iter().filter_map(|triangle| {
                        let indices = triangle.map(|i| start + i);
                        triangle_vertices(&mesh.corner_verts, indices).map(|_| indices)
                    }).flatten());
                }
                *loops = Some(indices);
            }
            (
                4,
                loops
                    .as_ref()
                    .unwrap()
                    .iter()
                    .flat_map(|&i| color.values[i])
                    .flat_map(color_bytes)
                    .collect(),
            )
        }
        MeshDomain::Face if color.values.len() == mesh.face_count() => {
            let mut bytes = Vec::with_capacity(lowered.indices.len() * 3 * 16);
            let mut triangles = Vec::new();
            let mut exact = true;
            for (face_idx, pair) in mesh.face_offsets.windows(2).enumerate() {
                let start = pair[0] as usize;
                triangulate(
                    (pair[1] - pair[0]) as usize,
                    |i| lowered.positions[mesh.corner_verts[start + i] as usize],
                    &mut triangles,
                    &mut exact,
                )?;
                let c = color.values[face_idx];
                let cb: [[u8; 4]; 4] = c.map(color_bytes);
                for triangle in &triangles {
                    if triangle_vertices(&mesh.corner_verts, triangle.map(|i| start + i)).is_some() {
                        for _ in 0..3 {
                            for word in cb {
                                bytes.extend_from_slice(&word);
                            }
                        }
                    }
                }
            }
            if bytes.len() != lowered.indices.len() * 3 * 16 {
                return Ok(None);
            }
            (4, bytes)
        }
        _ => return Ok(None),
    }))
}

fn push_color_attribute(
    lowered: &mut SceneMesh,
    resources: &mut ba_scene_graph::Resources,
    name: &str,
    domain: u16,
    bytes: Vec<u8>,
) -> Result<()> {
    use ba_scene_graph::Attribute;
    lowered.attrs.push(Attribute {
        name: resources.string(name)?,
        domain,
        format: 8,
        semantic: 0,
        flags: 0,
        count: if domain == 1 {
            lowered.positions.len() as u64
        } else {
            3 * lowered.indices.len() as u64
        },
        data: resources.raw(8, bytes)?,
    });
    Ok(())
}

pub(super) fn island_attribute(
    edges: &[[i32; 2]],
    size: usize,
    lowered: &mut SceneMesh,
    materials: &std::collections::BTreeMap<Id, ba_scene_graph::MaterialGraph>,
    resources: &mut ba_scene_graph::Resources,
) -> Result<()> {
    use super::surface::shader_attributes::RANDOM_PER_ISLAND;
    use ba_scene_graph::{Attribute, shader::Value};
    if lowered.indices.is_empty() || !lowered.slots.iter().any(|id|
        materials.get(id).is_some_and(|graph| graph.nodes.values().any(|node|
            node.ty == "attribute" && matches!(node.params.get("attribute"), Some(Value::Str(name)) if name == RANDOM_PER_ISLAND)
        ))
    ) {
        return Ok(());
    }

    fn root(parents: &mut [u32], mut v: u32) -> u32 {
        let mut r = v;
        while parents[r as usize] != r {
            r = parents[r as usize];
        }
        while v != r {
            let next = parents[v as usize];
            parents[v as usize] = r;
            v = next;
        }
        r
    }

    // Cycles hashes the disjoint-set representative, so visit the original
    // edges in order (including loose edges), not the tessellated triangle edges.
    if size != lowered.positions.len() {
        bail!("vertex count changed while staging Random Per Island");
    }
    let mut parents: Vec<_> = (0..u32::try_from(size)?).collect();
    let mut rank = vec![0u8; size];
    for &[a, b] in edges {
        if a < 0 || b < 0 || a as usize >= size || b as usize >= size {
            bail!("edge vertex index out of range");
        }
        let mut a = root(&mut parents, a as u32) as usize;
        let mut b = root(&mut parents, b as u32) as usize;
        if a == b {
            continue;
        }
        if rank[a] < rank[b] {
            std::mem::swap(&mut a, &mut b);
        }
        parents[b] = a as u32;
        rank[a] += u8::from(rank[a] == rank[b]);
    }
    let bytes = lowered.indices.iter().flat_map(|tri| {
        let r = root(&mut parents, tri[0]);
        color_bytes(super::eval::node_noise::uint_to_float_01(super::eval::node_noise::hash1(r)))
    }).collect();
    lowered.attrs.push(Attribute {
        name: resources.string(RANDOM_PER_ISLAND)?,
        domain: 5,
        format: 5,
        semantic: 0,
        flags: 0,
        count: lowered.indices.len() as u64,
        data: resources.raw(5, bytes)?,
    });
    lowered.attrs.sort_unstable_by_key(|a| a.name);
    Ok(())
}

/// Color attributes are optional. Gather named corner streams in the
/// same loop order as the final triangles, including split seams.
#[allow(dead_code)]
pub(super) fn colors(
    mesh: &BlendMesh,
    lowered: &mut SceneMesh,
    scene: &mut ba_scene_graph::Scene,
) -> Result<()> {
    colors_with_default(mesh,None,None,lowered,&scene.materials,&mut scene.resources)
}

pub(super) fn workbench_active_color(mesh: Option<ba_blend::Value<'_>>) -> Option<&str> {
    let mesh = mesh?;
    ["active_color_attribute","default_color_attribute"].into_iter().map(|key| mesh.string(key)).find(|name| !name.is_empty())
}

/// Map resident triangle corners back to their polygons and ordered
/// smoothing fans. The four words are integer metadata carried in finite
/// float bit patterns by the existing corner-domain wire stream.
type VelocityFans = (Vec<u8>, Vec<u8>);

fn velocity_fans(mesh: &BlendMesh, lowered: &SceneMesh) -> Result<Option<VelocityFans>> {
    if mesh.corner_verts.len() > lowered.indices.len() * 3 {
        return Ok(None);
    }
    let pairs = match &mesh.custom_normals {
        Some(CustomNormals::Encoded(MeshDomain::Corner, pairs))
            if pairs.iter().any(|&v| v != [0, 0]) => Some(pairs.as_slice()),
        _ => None,
    };
    let FanTopology { owner, mut link, boundary } = fan_topology(mesh, pairs.is_some())?;
    let mut fans = vec![(0u32, 0u32); owner.len()];
    let mut rank = 0;
    for open in [true, false] {
        for (start, &outside) in boundary.iter().enumerate() {
            if outside != open || link[start] == CUSTOM_NORMAL_SHARP { continue; }
            let mut corner = start;
            loop {
                fans[corner] = (start as u32, rank);
                rank += 1;
                let other = std::mem::replace(&mut link[corner], CUSTOM_NORMAL_SHARP);
                if other == CUSTOM_NORMAL_NONE || other as usize == start { break; }
                ensure!(other != CUSTOM_NORMAL_SHARP, "invalid corner fan");
                corner = other as usize;
            }
        }
    }

    let encode = |n: u32| {
        ((n >> 1) + (n & 1) * 0x8000_0001).to_le_bytes()
    };
    let mut bytes = Vec::with_capacity(lowered.indices.len() * 48);
    let mut encoded = Vec::new();
    if pairs.is_some() { encoded.reserve_exact(bytes.capacity()); }
    let mut triangles = Vec::new();
    let mut exact = true;
    let mut indices = lowered.indices.iter();
    for (face, offsets) in mesh.face_offsets.windows(2).enumerate() {
        let (start, end) = (offsets[0] as usize, offsets[1] as usize);
        triangulate(end - start, |i| mesh.positions[mesh.corner_verts[start + i] as usize],
            &mut triangles, &mut exact)?;
        for &triangle in &triangles {
            let loops = triangle.map(|i| start + i);
            let verts = loops.map(|i| mesh.corner_verts[i] as u32);
            if verts[0] == verts[1] || verts[1] == verts[2] || verts[2] == verts[0] { continue; }
            if indices.next() != Some(&verts) { return Ok(None); }
            for i in loops {
                let (fan, rank) = fans[i];
                bytes.extend([i as u32, face as u32, fan, rank]
                    .into_iter().flat_map(encode));
                if let Some(pairs) = pairs {
                    let [a, b] = pairs[i].map(f32::from);
                    for v in [a, b, f32::from(u8::from(boundary[fan as usize])), 0.] {
                        encoded.extend(v.to_le_bytes());
                    }
                }
            }
        }
    }
    Ok(indices.next().is_none().then_some((bytes, encoded)))
}

pub(super) fn colors_with_default(
    mesh: &BlendMesh,
    preferred_default: Option<&str>,
    active_color: Option<&str>,
    lowered: &mut SceneMesh,
    materials: &std::collections::BTreeMap<Id, ba_scene_graph::MaterialGraph>,
    resources: &mut ba_scene_graph::Resources,
) -> Result<()> {
    use ba_scene_graph::shader::Value;
    if let Some(velocity) = mesh.colors.iter().find(|a| {
        a.name == ".ba_pv.velocity" && a.domain == MeshDomain::Point
            && !a.values.is_empty() && a.values.len() == lowered.positions.len()
    }) && velocity.values.iter().all(|v| v[..3].iter().all(|x| x.is_finite())) {
        // The fourth lane is metadata, not alpha. Explicit float normals
        // are fixed during Blender's velocity-driven motion sampling.
        let normal_policy = match &mesh.custom_normals {
            Some(ba_blend::mesh::CustomNormals::Float(MeshDomain::Point, _)) => 2.,
            Some(ba_blend::mesh::CustomNormals::Float(..)) => 1.,
            _ => 0.,
        };
        let bytes = velocity.values.iter().flat_map(|&[x, y, z, _]| {
            [x, y, z, normal_policy].into_iter().flat_map(color_bytes)
        }).collect();
        push_color_attribute(lowered, resources, &velocity.name, 1, bytes)?;
        if lowered.corner_normals && normal_policy == 0.
            && let Some((fans, pairs)) = velocity_fans(mesh, lowered)?
        {
            push_color_attribute(lowered, resources, ".ba_pn.velocity", 4, fans)?;
            if !pairs.is_empty() {
                push_color_attribute(lowered, resources, ".ba_pn.encoded", 4, pairs)?;
            }
        }
    }
    let mut requested = std::collections::HashSet::new();
    for id in &lowered.slots {
        let material = materials.get(id).ok_or_else(|| anyhow!("missing material"))?;
        for node in material.nodes.values() {
            if let Some(Value::Str(name)) = node.params.get("attribute") {
                requested.insert(name.as_str());
            }
        }
    }
    let wants_default = requested.remove(".cycles.default_color");
    let default_index = wants_default
        .then(|| {
            preferred_default
                .and_then(|preferred| {
                    mesh.colors
                        .iter()
                        .position(|color| !color.name.starts_with(".ba_") && color.name == preferred)
                })
                .or_else(|| {
                    mesh.colors
                        .iter()
                        .position(|color| !color.name.starts_with(".ba_"))
                })
        })
        .flatten();
    let active_index = active_color.and_then(|name| mesh.colors.iter().position(|color| color.name == name));
    let mut loops = None;
    for (index,color) in mesh.colors.iter().enumerate() {
        let default = default_index == Some(index);
        let active = active_index == Some(index);
        if requested.is_empty() && !default && !active
            && default_index.is_none_or(|i| index > i) && active_index.is_none_or(|i| index > i)
        { break; }
        let named = requested.remove(color.name.as_str());
        if !named && !default && !active {
            continue;
        }
        if color.name.starts_with(".ba_") || color.values.is_empty() {
            continue;
        }
        let Some((domain, bytes)) = encode_color_stream(mesh, lowered, color, &mut loops)? else {
            continue;
        };
        let label = if named { color.name.as_str() } else if default { ".cycles.default_color" } else { ".baku.workbench_color" };
        push_color_attribute(lowered,resources,label,domain,bytes)?;
        let stream = lowered.attrs.last().expect("color stream").clone();
        for alias in [default.then_some(".cycles.default_color"),active.then_some(".baku.workbench_color")].into_iter().flatten() {
            if alias != label {
                let mut attr = stream.clone();
                attr.name = resources.string(alias)?;
                lowered.attrs.push(attr);
            }
        }
    }
    lowered.attrs.sort_by_key(|a| a.name);
    lowered.attrs.dedup_by_key(|a| a.name);
    Ok(())
}

fn decode_f32_le(bytes: &[u8]) -> f32 {
    f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Convert a BSG1 triangle mesh into geometry for Blender's 5.3 writer.
///
/// `slot_map` maps the mesh's local material slot index to the global material
/// index of the file being written.
pub(super) fn fresh(m: &MeshView<'_>, slot_map: &[i32]) -> Result<Geometry> {
    let vertex_count = m.positions.len();
    let triangle_count = m.indices.len();
    if vertex_count > i32::MAX as usize || triangle_count > (i32::MAX as usize) / 3 {
        bail!("mesh too large");
    }
    if m.tri_material.len() != triangle_count {
        bail!("material index count does not match triangles");
    }

    let mut positions = Vec::new();
    positions.try_reserve_exact(vertex_count)?;
    for index in 0..vertex_count {
        positions.push(
            m.position(index)
                .ok_or_else(|| anyhow!("invalid vertex position"))?,
        );
    }

    let mut face_offsets = Vec::new();
    let mut corner_verts = Vec::new();
    let mut edges = Vec::new();
    let mut edge_lookup = HashMap::new();
    if let Some(raw) = m.uv
        && raw.len() != triangle_count * 3
    {
        bail!("uv count does not match triangle corners");
    }
    let mut material_indices = Vec::with_capacity(triangle_count);
    let mut uvs = Vec::new();
    if m.uv.is_some() {
        uvs.try_reserve_exact(triangle_count * 3)?;
    }
    for triangle_index in 0..triangle_count {
        let triangle = m
            .triangle(triangle_index)
            .ok_or_else(|| anyhow!("invalid triangle indices"))?;
        if triangle[0] == triangle[1] || triangle[1] == triangle[2] || triangle[0] == triangle[2] {
            continue;
        }
        let mut indices = [0i32; 3];
        for (corner, &vertex) in triangle.iter().enumerate() {
            if vertex as usize >= vertex_count {
                bail!("triangle vertex index out of range");
            }
            indices[corner] = i32::try_from(vertex).map_err(|_| anyhow!("mesh too large"))?;
        }
        let row = m.tri_material[triangle_index];
        let local = usize::try_from(u32::from_le_bytes(row))
            .map_err(|_| anyhow!("material slot index out of range"))?;
        let global = *slot_map
            .get(local)
            .ok_or_else(|| anyhow!("local material slot out of range"))?;
        if global < 0 {
            bail!("negative global material index");
        }
        if face_offsets.is_empty() {
            face_offsets.push(0);
        }
        corner_verts.extend_from_slice(&indices);
        for [a, b] in [
            [indices[0], indices[1]],
            [indices[1], indices[2]],
            [indices[2], indices[0]],
        ] {
            let key = if a < b { (a, b) } else { (b, a) };
            if let Entry::Vacant(slot) = edge_lookup.entry(key) {
                let edge_index =
                    i32::try_from(edges.len()).map_err(|_| anyhow!("mesh too large"))?;
                slot.insert(edge_index);
                edges.push([a, b]);
            }
        }
        face_offsets
            .push(i32::try_from(corner_verts.len()).map_err(|_| anyhow!("mesh too large"))?);
        material_indices.push(global);
        if let Some(raw) = m.uv {
            for corner in 0..3 {
                let row = &raw[triangle_index * 3 + corner];
                let uv = [decode_f32_le(&row[..4]), decode_f32_le(&row[4..])];
                if uv.iter().any(|value| !value.is_finite()) {
                    bail!("non-finite uv");
                }
                uvs.push(uv);
            }
        }
    }

    Ok(Geometry {
        positions,
        edges,
        face_offsets,
        corner_verts,
        uvs,
        material_indices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_scene_graph::{MeshRecord, NULL};

    fn id(value: u8) -> Id {
        [value; 16]
    }

    fn encode3(values: &[[f32; 3]]) -> Vec<[u8; 12]> {
        values
            .iter()
            .map(|value| {
                let mut bytes = [0u8; 12];
                for (chunk, number) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(value) {
                    chunk.copy_from_slice(&number.to_le_bytes());
                }
                bytes
            })
            .collect()
    }

    fn encode2(values: &[[f32; 2]]) -> Vec<[u8; 8]> {
        values
            .iter()
            .map(|value| {
                let mut bytes = [0u8; 8];
                for (chunk, number) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(value) {
                    chunk.copy_from_slice(&number.to_le_bytes());
                }
                bytes
            })
            .collect()
    }

    fn triangle_indices(values: &[[u32; 3]]) -> Vec<[u8; 12]> {
        values
            .iter()
            .map(|value| {
                let mut bytes = [0u8; 12];
                for (chunk, number) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(value) {
                    chunk.copy_from_slice(&number.to_le_bytes());
                }
                bytes
            })
            .collect()
    }

    fn quad_mesh() -> BlendMesh {
        BlendMesh {
            name: "Quad".into(),
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]].into(),
            edges: vec![[0, 1], [1, 2], [2, 3], [3, 0]].into(),
            corner_verts: vec![0, 1, 2, 3].into(),
            corner_edges: vec![0, 1, 2, 3].into(),
            face_offsets: vec![0, 4].into(),
            uvs: vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.]].into(),
            material_indices: vec![1].into(),
            sharp_face: vec![false].into(),
            normals: vec![[0., 0., 1.]; 4].into(),
            ..Default::default()
        }
    }

    #[test]
    fn topology_cache_reuses_validated_streams_until_quad_diagonal_flips() {
        let mut m = quad_mesh();
        let triangles = FACE_RUN / 3;
        m.corner_verts.extend((0..triangles).flat_map(|_| [0, 2, 3]));
        m.face_offsets.extend((1..=triangles).map(|i| (4 + 3 * i) as i32));
        m.material_indices.clear();
        m.sharp_face.clear();
        m.normals.clear();
        m.uvs = vec![[0.5, 0.5]; m.corner_verts.len()].into();
        let cache = TopologyCache::default();
        let slots = || vec![id(1), id(2)];
        let base = cache.lower(&m, slots()).unwrap();
        let check = |mesh: &BlendMesh| {
            let reused = cache.lower(mesh, slots()).unwrap();
            let full = lower(mesh, slots()).unwrap();
            assert_eq!(reused.normals.iter().map(|n| n.map(f32::to_bits)).collect::<Vec<_>>(),
                full.normals.iter().map(|n| n.map(f32::to_bits)).collect::<Vec<_>>());
            let mut slabs = ba_scene_graph::Resources::default();
            let expected = slabs.stage_mesh(id(3), full).unwrap();
            assert_eq!(slabs.stage_mesh(id(4), reused.clone()).unwrap(), expected);
            reused
        };
        m.positions[2][2] = 0.25;
        let deformed = check(&m);
        assert!(deformed.indices.is_shared_with(&base.indices));
        assert!(deformed.uv.is_shared_with(&base.uv));
        assert!(deformed.tri_material.is_shared_with(&base.tri_material));
        assert!(deformed.tri_flags.is_shared_with(&base.tri_flags));
        m.positions[1] = [0.25, 0.75, 0.0];
        m.positions[2][2] = 0.0;
        let flipped = check(&m);
        assert_eq!(&flipped.indices[..2], &[[0, 1, 3], [1, 2, 3]]);
        assert!(!flipped.indices.is_shared_with(&base.indices));
    }

    #[test]
    fn lower_smooth_quad_triangulates_and_carries_attributes() {
        let m = quad_mesh();
        let slots = vec![id(1), id(2)];
        let out = lower(&m, slots.clone()).unwrap();
        assert_eq!(out.positions.as_slice(), m.positions.as_slice());
        assert_eq!(out.indices, vec![[0, 1, 2], [0, 2, 3]]);
        assert_eq!(
            out.uv,
            vec![[0., 0.], [1., 0.], [1., 1.], [0., 0.], [1., 1.], [0., 1.]]
        );
        assert_eq!(out.tri_material, vec![1, 1]);
        assert_eq!(out.tri_flags, vec![1, 1]);
        assert!(!out.corner_normals);
        assert_eq!(out.normals.as_slice(), m.normals.as_slice());
        assert_eq!(out.slots, slots);
        assert!(out.attrs.is_empty());
        assert_eq!(out.author_topology, NULL);
        assert_eq!(out.deform, NULL);
    }

    #[test]
    fn dense_smooth_normals_keep_polygon_order_and_angle_bits() {
        let positions = [[0., 0., 0.], [1., 0.2, 0.], [0.1, 1., 0.], [0.3, -0.4, 0.9], [1., 1., 1.]];
        let verts = [0, 1, 2, 1, 0, 3, 2, 1, 1].repeat(8_000);
        let offsets: Vec<_> = (0..=verts.len() as i32).step_by(3).collect();
        let faces: Vec<_> = verts.chunks_exact(3).map(|face| polygon_normal(&positions, face)).collect();
        let mut sums = [[0.; 3]; 4];
        for (&normal, face) in faces.iter().zip(verts.chunks_exact(3)) {
            for i in 0..3 {
                let p = positions[face[i] as usize];
                let a = normalize(sub(positions[face[(i + 2) % 3] as usize], p));
                let b = normalize(sub(positions[face[(i + 1) % 3] as usize], p));
                let angle = corner_angle(dot(a, b));
                for (sum, value) in sums[face[i] as usize].iter_mut().zip(normal) {
                    *sum += value * angle;
                }
            }
        }
        let expected: Vec<_> = sums.into_iter().chain([positions[4]]).map(|sum| {
            let n = normalize(sum);
            if dot(n, n) > 0. { n } else { [0., 0., 1.] }
        }).map(|n| n.map(f32::to_bits)).collect();
        let actual: Vec<_> = compute_vertex_normals(&positions, &verts, &offsets, &faces)
            .into_iter().map(|n| n.map(f32::to_bits)).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn dense_corner_normal_streams_match_serial_triangle_rows() {
        let mut mesh = BlendMesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]].into(),
            corner_verts: vec![0, 1, 2, 1, 0, 3].into(),
            face_offsets: vec![0, 3, 6].into(),
            uvs: vec![[0., 0.], [1., 0.], [0., 1.], [0., 1.], [1., 1.], [1., 0.]].into(),
            sharp_face: vec![true, false].into(),
            material_indices: vec![1, 0].into(),
            custom_normals: Some(CustomNormals::Float(MeshDomain::Corner, vec![
                [0., 0., 1.], [0., 1., 0.], [1., 0., 0.],
                [0., 1., 0.], [1., 0., 0.], [0., 0., -1.],
            ].into())),
            ..Default::default()
        };
        let reference = lower(&mesh, vec![id(1), id(2)]).unwrap();
        let count = FACE_RUN;
        mesh.corner_verts = mesh.corner_verts.repeat(count).into();
        mesh.face_offsets = (0..=(6 * count) as i32).step_by(3).collect();
        mesh.uvs = mesh.uvs.repeat(count).into();
        mesh.sharp_face = mesh.sharp_face.repeat(count).into();
        mesh.material_indices = mesh.material_indices.repeat(count).into();
        let Some(CustomNormals::Float(_, values)) = &mut mesh.custom_normals else { unreachable!() };
        *values = values.repeat(count).into();

        let dense = lower(&mesh, vec![id(1), id(2)]).unwrap();
        assert!(dense.corner_normals);
        assert_eq!(dense.indices.as_slice(), reference.indices.repeat(count));
        assert_eq!(dense.uv.as_slice(), reference.uv.repeat(count));
        assert!(std::ptr::eq(dense.uv.as_slice(), mesh.uvs.as_slice()));
        assert_eq!(dense.tri_flags.as_slice(), reference.tri_flags.repeat(count));
        assert_eq!(dense.tri_material.as_slice(), reference.tri_material.repeat(count));
        assert_eq!(dense.normals.as_slice(), reference.normals.repeat(count));

        mesh.normals = vec![[f32::NAN, 0., 0.]; 4].into();
        assert_eq!(lower_moving_positions(&mut mesh, vec![id(1), id(2)]).unwrap_err().to_string(),
            "non-finite vertex normal");
    }

    #[test]
    fn lower_flat_face_uses_corner_face_normals() {
        let m = BlendMesh {
            positions: vec![
                [0., 0., 0.],
                [1., 0., 0.],
                [1., 1., 0.],
                [0., 1., 0.],
                [0., 0., 1.],
            ].into(),
            corner_verts: vec![0, 1, 2, 3, 0, 1, 4].into(),
            face_offsets: vec![0, 4, 7].into(),
            sharp_face: vec![false, true].into(),
            normals: vec![[0., 0., 1.]; 5].into(),
            material_indices: vec![0, 0].into(),
            ..Default::default()
        };
        let out = lower(&m, vec![id(1)]).unwrap();
        assert_eq!(out.indices, vec![[0, 1, 2], [0, 2, 3], [0, 1, 4]]);
        assert_eq!(out.tri_flags, vec![1, 1, 0]);
        assert!(out.corner_normals);
        assert_eq!(out.normals.len(), 9);
        // First quad is smooth and keeps supplied vertex normals.
        for normal in &out.normals[..6] {
            assert_eq!(*normal, [0., 0., 1.]);
        }
        // Flat face normal from (0,0,0),(1,0,0),(0,0,1) points along -Y.
        for normal in &out.normals[6..] {
            assert!((normal[0]).abs() < 1e-6);
            assert!((normal[1] + 1.).abs() < 1e-6);
            assert!((normal[2]).abs() < 1e-6);
        }
    }

    #[test]
    fn moving_a_flat_vertex_updates_only_its_polygon_normals() {
        let mut m = BlendMesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.],
                            [2., 0., 0.], [3., 0., 0.], [2., 1., 0.]].into(),
            corner_verts: vec![0, 1, 2, 3, 4, 5].into(),
            face_offsets: vec![0, 3, 6].into(),
            sharp_face: vec![true, true].into(),
            ..Default::default()
        };
        let previous = lower(&m, vec![id(1)]).unwrap();
        let plan = MeshRowPlan::build(m.positions.len(), &m.corner_verts, &m.face_offsets).unwrap();
        m.positions[2][2] = 1.;
        let rows = plan.normal_rows(
            &previous, |i| m.positions[i], &m.corner_verts, &m.face_offsets, 2..3, true,
        ).unwrap();
        let mut normals = previous.normals.to_vec();
        for (i, value) in rows { normals[i] = value; }
        let n = std::f32::consts::FRAC_1_SQRT_2;
        for normal in &normals[..3] {
            assert!((normal[1] + n).abs() < 1e-7);
            assert!((normal[2] - n).abs() < 1e-7);
        }
        assert_eq!(normals[3..], [[0., 0., 1.]; 3]);
        assert_eq!(normals, lower(&m, vec![id(1)]).unwrap().normals);
    }

    #[test]
    fn lower_missing_sharp_face_is_smooth_in_blender_5_3() {
        let mut m = quad_mesh();
        m.sharp_face.clear();
        let out = lower(&m, vec![id(1), id(2)]).unwrap();
        assert_eq!(out.tri_flags, vec![1, 1]);
        assert!(!out.corner_normals);
    }

    #[test]
    fn lower_defaults_missing_uv_material_and_normals() {
        let m = BlendMesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]].into(),
            corner_verts: vec![0, 1, 2].into(),
            face_offsets: vec![0, 3].into(),
            ..Default::default()
        };
        let out = lower(&m, vec![id(5)]).unwrap();
        assert_eq!(out.indices, vec![[0, 1, 2]]);
        assert!(out.uv.is_empty());
        assert_eq!(out.tri_material, vec![0]);
        assert_eq!(out.tri_flags, vec![1]);
        assert_eq!(out.normals, vec![[0., 0., 1.]; 3]);
    }

    #[test]
    fn lower_empty_mesh_has_no_triangles() {
        let m = BlendMesh::default();
        let out = lower(&m, Vec::new()).unwrap();
        assert!(out.indices.is_empty());
        assert!(out.normals.is_empty());
        assert!(out.uv.is_empty());
        assert!(out.tri_material.is_empty());
        assert!(out.tri_flags.is_empty());
        assert!(!out.corner_normals);
    }

    #[test]
    fn lower_clamps_out_of_range_material_indices() {
        let mut m = quad_mesh();
        m.material_indices[0] = 7;
        let out = lower(&m, vec![id(1), id(2)]).unwrap();
        assert_eq!(out.tri_material, vec![1, 1]);

        m.material_indices[0] = -3;
        let out = lower(&m, vec![id(1), id(2)]).unwrap();
        assert_eq!(out.tri_material, vec![0, 0]);

        m.material_indices[0] = 4;
        let out = lower(&m, vec![id(1)]).unwrap();
        assert_eq!(out.tri_material, vec![0, 0]);
    }

    #[test]
    fn lower_decodes_encoded_corner_normals() {
        let m = BlendMesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]].into(),
            edges: vec![[0, 1], [1, 2], [2, 0], [2, 3], [3, 0]].into(),
            corner_verts: vec![0, 1, 2, 0, 2, 3].into(),
            corner_edges: vec![0, 1, 2, 2, 3, 4].into(),
            face_offsets: vec![0, 3, 6].into(),
            custom_normals: Some(CustomNormals::Encoded(
                MeshDomain::Corner,
                vec![
                    [32767, 32767],
                    [0, 0],
                    [0, 0],
                    [32767, 32767],
                    [0, 0],
                    [0, 0],
                ],
            )),
            ..Default::default()
        };
        let out = lower(&m, vec![id(1)]).unwrap();
        assert!(out.corner_normals);
        assert_eq!(out.normals.len(), 6);
        assert_eq!(out.normals[0], out.normals[3]);
        assert!(out.normals[0][1] > 0.99999);
        assert_eq!(out.normals[1], [0., 0., 1.]);
    }

    #[test]
    fn lower_ignores_zero_encoded_corner_normals() {
        let mut m = quad_mesh();
        m.custom_normals = Some(CustomNormals::Encoded(MeshDomain::Corner, vec![[0, 0]; 4]));
        let out = lower(&m, vec![id(1), id(2)]).unwrap();
        assert!(!out.corner_normals);
        assert_eq!(out.normals.as_slice(), m.normals.as_slice());
    }

    #[test]
    fn lower_uses_custom_corner_normals() {
        let m = BlendMesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]].into(),
            corner_verts: vec![0, 1, 2].into(),
            face_offsets: vec![0, 3].into(),
            normals: vec![[0., 0., 1.]; 3].into(),
            custom_normals: Some(CustomNormals::Float(
                MeshDomain::Corner,
                vec![[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            )),
            ..Default::default()
        };
        let out = lower(&m, vec![id(1)]).unwrap();
        assert!(out.corner_normals);
        assert_eq!(out.normals, vec![[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]);
    }

    #[test]
    fn sharp_edge_separates_smooth_fans_and_free_normals_override_flat_faces() {
        let mut mesh = BlendMesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]].into(),
            edges: vec![[0, 1], [1, 2], [2, 0], [0, 3], [3, 1]].into(),
            corner_verts: vec![0, 1, 2, 1, 0, 3].into(),
            corner_edges: vec![0, 1, 2, 0, 3, 4].into(),
            face_offsets: vec![0, 3, 6].into(),
            sharp_edge: vec![true, false, false, false, false].into(),
            normals: vec![[1., 0., 0.]; 4].into(),
            ..Default::default()
        };
        let split = lower(&mesh, vec![id(1)]).unwrap();
        assert_eq!(split.normals[0], [0., 0., 1.]);
        assert_eq!(split.normals[4], [0., 1., 0.]);
        mesh.sharp_face = vec![true, true].into();
        mesh.custom_normals = Some(CustomNormals::Float(
            MeshDomain::Point,
            vec![[-1., 0., 0.]; 4],
        ));
        let override_mesh = lower(&mesh, vec![id(1)]).unwrap();
        assert_eq!(override_mesh.normals, vec![[-1., 0., 0.]; 6]);
    }
    #[test]
    fn lower_rejects_malformed_meshes() {
        let mut m = quad_mesh();
        m.positions[0][0] = f32::NAN;
        assert!(lower(&m, vec![id(1), id(2)]).is_err());

        let mut m = quad_mesh();
        m.corner_verts[1] = 9;
        assert!(lower(&m, vec![id(1), id(2)]).is_err());

        let mut m = quad_mesh();
        m.material_indices.push(0);
        assert!(lower(&m, vec![id(1), id(2)]).is_err());

        let m = quad_mesh();
        assert!(lower(&m, Vec::new()).is_err());

        let mut m = quad_mesh();
        m.uvs = vec![[0., 0.]].into();
        assert!(lower(&m, vec![id(1), id(2)]).is_err());

        let mut m = quad_mesh();
        m.normals.pop();
        assert!(lower(&m, vec![id(1), id(2)]).is_err());

        let mut m = quad_mesh();
        m.corner_verts = vec![0, 0, 2, 3].into();
        let degenerate = lower(&m, vec![id(1), id(2)]).unwrap();
        assert!(
            degenerate
                .indices
                .iter()
                .all(|tri| tri[0] != tri[1] && tri[1] != tri[2] && tri[0] != tri[2])
        );
    }

    fn fresh_view<'a>(
        positions: &'a [[u8; 12]],
        indices: &'a [[u8; 12]],
        uv: Option<&'a [[u8; 8]]>,
        tri_material: &'a [[u8; 4]],
        tri_flags: &'a [u8],
        slots: &'a [Id],
    ) -> MeshView<'a> {
        MeshView {
            record: MeshRecord {
                subtype: 1,
                flags: 0,
                vertices: positions.len() as u32,
                triangles: indices.len() as u32,
                positions: NULL,
                indices: NULL,
                normals: NULL,
                uv: NULL,
                tri_material: NULL,
                tri_flags: NULL,
                attrs: NULL,
                slots: NULL,
                author_topology: NULL,
                deform: NULL,
            },
            positions,
            indices,
            normals: None,
            uv,
            tri_material,
            tri_flags,
            slots,
        }
    }

    #[test]
    fn fresh_converts_triangles_uv_materials_and_edges() {
        let positions = encode3(&[[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]]);
        let indices = triangle_indices(&[[0, 1, 2], [0, 2, 3]]);
        let uvs = encode2(&[[0., 0.], [1., 0.], [1., 1.], [0., 0.], [1., 1.], [0., 1.]]);
        let materials = [[0u8; 4], 1u32.to_le_bytes()];
        let flags = [1u8, 0];
        let slots = [id(1), id(2)];
        let view = fresh_view(&positions, &indices, Some(&uvs), &materials, &flags, &slots);
        let geometry = fresh(&view, &[10, 20]).unwrap();
        assert_eq!(
            geometry.positions,
            vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]]
        );
        assert_eq!(geometry.face_offsets, vec![0, 3, 6]);
        assert_eq!(geometry.corner_verts, vec![0, 1, 2, 0, 2, 3]);
        assert_eq!(geometry.edges, vec![[0, 1], [1, 2], [2, 0], [2, 3], [3, 0]]);
        assert_eq!(geometry.material_indices, vec![10, 20]);
        assert_eq!(
            geometry.uvs,
            vec![[0., 0.], [1., 0.], [1., 1.], [0., 0.], [1., 1.], [0., 1.]]
        );
    }

    #[test]
    fn fresh_handles_empty_and_optional_uv() {
        let positions = encode3(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]]);
        let indices = triangle_indices(&[[0, 1, 2]]);
        let materials = [[0u8; 4]];
        let flags = [1u8];
        let view = fresh_view(&positions, &indices, None, &materials, &flags, &[]);
        let geometry = fresh(&view, &[7]).unwrap();
        assert!(geometry.uvs.is_empty());
        assert_eq!(geometry.material_indices, vec![7]);

        let empty_pos: Vec<[u8; 12]> = Vec::new();
        let empty_indices: Vec<[u8; 12]> = Vec::new();
        let empty_materials: Vec<[u8; 4]> = Vec::new();
        let empty_flags: Vec<u8> = Vec::new();
        let view = fresh_view(
            &empty_pos,
            &empty_indices,
            None,
            &empty_materials,
            &empty_flags,
            &[],
        );
        let geometry = fresh(&view, &[]).unwrap();
        assert!(geometry.positions.is_empty());
        assert!(geometry.edges.is_empty());
        assert!(geometry.face_offsets.is_empty());
        assert!(geometry.corner_verts.is_empty());
        assert!(geometry.uvs.is_empty());
        assert!(geometry.material_indices.is_empty());
    }

    #[test]
    fn fresh_rejects_invalid_views() {
        let positions = encode3(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]]);
        let indices = triangle_indices(&[[0, 1, 2]]);
        let materials = [[0u8; 4]];
        let flags = [1u8];

        let view = fresh_view(&positions, &indices, None, &materials, &flags, &[]);
        assert!(fresh(&view, &[]).is_err());
        assert!(fresh(&view, &[-1]).is_err());

        let bad_indices = triangle_indices(&[[0, 1, 3]]);
        let view = fresh_view(&positions, &bad_indices, None, &materials, &flags, &[]);
        assert!(fresh(&view, &[0]).is_err());

        let bad_uvs = encode2(&[[0., 0.]]);
        let view = fresh_view(
            &positions,
            &indices,
            Some(&bad_uvs),
            &materials,
            &flags,
            &[],
        );
        assert!(fresh(&view, &[0]).is_err());
    }

    #[test]
    fn triangulate_completes_stalled_ring_without_a_work_limit() {
        let pentagon = [
            [0., 0., 0.],
            [2., 0., 0.],
            [3., 2., 0.],
            [1., 3., 0.],
            [-1., 2., 0.],
        ];
        let mut triangles = Vec::new();
        let mut exact = true;
        triangulate(5, |i| pentagon[i], &mut triangles, &mut exact).unwrap();
        assert_eq!(triangles, [[4, 0, 1], [1, 2, 3], [1, 3, 4]]);
        let mut stalled: Vec<[f32; 3]> = Vec::new();
        for i in 0..400 {
            let (high, middle) = (0.255 - i as f32 / 32768., 0.19 - i as f32 / 65536.);
            stalled.extend([[high, high, 0.], [0.125, 0.125, 0.], [middle, middle, 0.]]);
        }
        for _ in 0..1000 {
            stalled.extend([[0., 0., 0.], [0.5, 0.51, 0.], [15., 15., 0.]]);
        }
        for i in 0..3900 {
            let (sin, cos) = (std::f32::consts::TAU * i as f32 / 390.).sin_cos();
            stalled.push([2. + 0.5 * cos, 3.5 + 0.5 * sin, 0.]);
        }
        triangulate(stalled.len(), |i| stalled[i], &mut triangles, &mut exact).unwrap();
        assert!(exact);
        assert_eq!(triangles.len(), stalled.len() - 2);
        triangulate(5, |i| pentagon[i], &mut triangles, &mut exact).unwrap();
        assert_eq!(triangles, [[4, 0, 1], [1, 2, 3], [1, 3, 4]]);
    }
}
