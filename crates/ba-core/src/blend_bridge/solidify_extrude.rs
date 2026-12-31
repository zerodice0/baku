//! `MOD_solidify_extrude.cc` (Solidify, Simple mode), element for element.
use super::{Mesh, Object, charge, solidify_nonmanifold::{Finish, Output, Sources, face_normal, finish}, stack_geometry};
use anyhow::{Result, ensure};
use ba_blend::{Value, mesh::{AttributeLayer, MeshDomain}};
use glam::Vec3;
use std::f32::consts::PI;

const RIM: i64 = 1 << 0;
const EVEN: i64 = 1 << 1;
const NORMAL_CALC: i64 = 1 << 2;
const VGROUP_INV: i64 = 1 << 3;
const FLIP: i64 = 1 << 5;
const NOSHELL: i64 = 1 << 6;
const ANGLE_CLAMP: i64 = 1 << 7;

const UNUSED: usize = usize::MAX;
const PAIR: usize = usize::MAX - 1;

fn normalize(v: Vec3) -> Vec3 {
    let d = v.length_squared();
    if d > 1.0e-35 { v * d.sqrt().recip() } else { Vec3::ZERO }
}

fn angle_normalized(a: Vec3, b: Vec3) -> f32 {
    let half = |v: Vec3| 2.0 * (v.length() / 2.0).clamp(-1.0, 1.0).asin();
    if a.dot(b) >= 0.0 { half(a - b) } else { PI - half(a + b) }
}

/// The angle from `a` to `b` around `axis`, in `0..2π`.
fn angle_signed_on_axis(a: Vec3, b: Vec3, axis: Vec3) -> f32 {
    let project = |v: Vec3| v - axis * v.dot(axis);
    let (a, b) = (project(a), project(b));
    let angle = angle_normalized(normalize(a), normalize(b));
    if b.cross(a).dot(axis) < 0.0 { 2.0 * PI - angle } else { angle }
}

/// Angle-weighted vertex normals; vertices without faces point away from the origin.
fn vertex_normals(mesh: &Mesh, face_normals: &[Vec3]) -> Vec<Vec3> {
    let at = |v: i32| Vec3::from(mesh.positions[v as usize]);
    let mut sums = vec![Vec3::ZERO; mesh.positions.len()];
    for (f, w) in mesh.face_offsets.windows(2).enumerate() {
        let verts = &mesh.corner_verts[w[0] as usize..w[1] as usize];
        let n = verts.len();
        for (i, &v) in verts.iter().enumerate() {
            let a = normalize(at(verts[(i + n - 1) % n]) - at(v));
            let b = normalize(at(verts[(i + 1) % n]) - at(v));
            sums[v as usize] += face_normals[f] * a.dot(b).clamp(-1.0, 1.0).acos();
        }
    }
    sums.into_iter()
        .zip(&mesh.positions)
        .map(|(sum, &position)| {
            let normal = normalize(sum);
            if normal == Vec3::ZERO { normalize(Vec3::from(position)) } else { normal }
        })
        .collect()
}

/// `mesh_calc_hq_normal`: vertex normals from angle-weighted edge normals. Marks
/// edges of three or more faces in `nonmanifold`.
fn quality_normals(mesh: &Mesh, face_normals: &[Vec3], nonmanifold: &mut [bool]) -> Vec<Vec3> {
    let mut faces = vec![None::<[usize; 2]>; mesh.edges.len()];
    for (f, w) in mesh.face_offsets.windows(2).enumerate() {
        for &e in &mesh.corner_edges[w[0] as usize..w[1] as usize] {
            let e = e as usize;
            match &mut faces[e] {
                slot @ None => *slot = Some([f, UNUSED]),
                Some([first, second]) if *first != UNUSED && *second == UNUSED => *second = f,
                Some(pair) => {
                    *pair = [UNUSED, UNUSED];
                    nonmanifold[e] = true;
                }
            }
        }
    }
    let mut sums = vec![Vec3::ZERO; mesh.positions.len()];
    for (&[a, b], pair) in mesh.edges.iter().zip(&faces) {
        let Some([first, second]) = *pair else { continue };
        if first == UNUSED { continue; }
        let normal = if second == UNUSED {
            face_normals[first]
        } else {
            let sum = face_normals[first] + face_normals[second];
            let length = sum.length();
            normalize(sum) * (std::f32::consts::FRAC_2_PI * 2.0 * (length / 2.0).clamp(-1.0, 1.0).acos())
        };
        sums[a as usize] += normal;
        sums[b as usize] += normal;
    }
    let fallback = vertex_normals(mesh, face_normals);
    sums.into_iter()
        .zip(fallback)
        .map(|(sum, fallback)| {
            let normal = normalize(sum);
            if normal == Vec3::ZERO { fallback } else { normal }
        })
        .collect()
}

/// The result has a `material_index` column even when every face uses slot 0.
pub(super) fn mark_material_index(mesh: &mut Mesh) {
    if mesh.layer("material_index").is_none() {
        let values = if mesh.material_indices.len() == mesh.face_count() {
            mesh.material_indices.to_vec()
        } else {
            vec![0; mesh.face_count()]
        };
        mesh.layers.push(AttributeLayer::from_ints("material_index", MeshDomain::Face, &values));
    }
}

/// The fields of `SolidifyModifierData` that Simple mode reads.
#[derive(Default)]
pub(super) struct Settings<'a> {
    pub flag: i64,
    pub offset: f32,
    pub offset_fac: f32,
    pub offset_fac_vg: f32,
    pub offset_clamp: f32,
    pub bevel_convex: f32,
    /// Rim, outer and inner crease.
    pub crease: [f32; 3],
    pub mat_ofs: i64,
    pub mat_ofs_rim: i64,
    pub vertex_group: &'a str,
    pub shell_group: &'a str,
    pub rim_group: &'a str,
}

pub(super) const RIM_FLAG: i64 = RIM;
pub(super) const EVEN_FLAG: i64 = EVEN;
pub(super) const FLIP_FLAG: i64 = FLIP;

pub(super) fn apply(
    raw: Value<'_>,
    object: &Object,
    mesh: &Mesh,
    has_deform: bool,
    remaining: &mut usize,
) -> Result<Mesh> {
    let settings = Settings {
        flag: raw.int("flag"),
        offset: raw.float("offset"),
        offset_fac: raw.float("offset_fac"),
        offset_fac_vg: raw.float("offset_fac_vg"),
        offset_clamp: raw.float("offset_clamp"),
        bevel_convex: raw.float("bevel_convex"),
        crease: [raw.float("crease_rim"), raw.float("crease_outer"), raw.float("crease_inner")],
        mat_ofs: raw.int("mat_ofs"),
        mat_ofs_rim: raw.int("mat_ofs_rim"),
        vertex_group: raw.string("defgrp_name"),
        shell_group: raw.string("shell_defgrp_name"),
        rim_group: raw.string("rim_defgrp_name"),
    };
    let material_max = object.material_slots.len().saturating_sub(1) as i64;
    build(&settings, material_max, mesh, has_deform, remaining)
}

pub(super) fn build(
    settings: &Settings<'_>,
    material_max: i64,
    mesh: &Mesh,
    has_deform: bool,
    remaining: &mut usize,
) -> Result<Mesh> {
    charge(remaining, mesh.corner_verts.len().max(mesh.positions.len()))?;
    let mut input = mesh.clone();
    stack_geometry::edges(&mut input)?;
    let mesh = &input;
    let &Settings { flag, offset, offset_fac, offset_fac_vg, offset_clamp, bevel_convex, .. } = settings;
    ensure!(offset.is_finite() && offset_fac.is_finite(), "solidify settings must be finite");

    let [verts, edges, faces, corners] =
        [mesh.positions.len(), mesh.edges.len(), mesh.face_count(), mesh.corner_verts.len()];
    let (shell_material, rim_material) =
        if material_max != 0 { (settings.mat_ofs, settings.mat_ofs_rim) } else { (0, 0) };

    let ofs_orig = -(((-offset_fac + 1.0) * 0.5) * offset);
    let ofs_new = offset + ofs_orig;
    let do_flip = flag & FLIP != 0;
    let do_clamp = offset_clamp != 0.0;
    let do_angle_clamp = do_clamp && flag & ANGLE_CLAMP != 0;
    let do_bevel_convex = bevel_convex != 0.0;
    let do_rim = flag & RIM != 0;
    let do_shell = !(do_rim && flag & NOSHELL != 0);
    let stride = if do_shell { 2 } else { 1 };

    let group = |name: &str| {
        (!name.is_empty())
            .then(|| mesh.vertex_groups.iter().position(|g| g == name))
            .flatten()
            .map(|g| g as u32)
    };
    let thickness_group = group(settings.vertex_group).filter(|_| has_deform);
    let weight = |group: u32, v: usize| {
        let w = mesh.weights.get(v).and_then(|row| row.iter().find(|w| w.0 == group)).map_or(0.0, |w| w.1);
        let w = if flag & VGROUP_INV != 0 { 1.0 - w } else { w };
        offset_fac_vg + w * (1.0 - offset_fac_vg)
    };

    let face_range = |f: usize| mesh.face_offsets[f] as usize..mesh.face_offsets[f + 1] as usize;
    let face_normals: Vec<Vec3> = (0..faces)
        .map(|f| face_normal(&mesh.positions, &mesh.corner_verts[face_range(f)]))
        .collect();

    // Boundary edges and their end points: the face of each, `+ faces` when the
    // edge runs against it, and the corner position of the edge's end.
    let mut edge_users = vec![UNUSED; if do_rim { edges } else { 0 }];
    let mut edge_order = vec![0usize; edge_users.len()];
    let mut rim_edges = Vec::new();
    let mut rim_verts_old = Vec::new();
    let mut old_vert = vec![UNUSED; verts];
    if do_rim {
        for f in 0..faces {
            let range = face_range(f);
            let mut previous = range.end - 1;
            for (j, corner) in range.enumerate() {
                let (v, prev) = (mesh.corner_verts[corner], mesh.corner_verts[previous]);
                let e = mesh.corner_edges[previous] as usize;
                if edge_users[e] == UNUSED {
                    let edge = mesh.edges[e];
                    edge_users[e] = if (prev > v) == (edge[0] < edge[1]) { f } else { f + faces };
                    edge_order[e] = j;
                } else {
                    edge_users[e] = PAIR;
                }
                previous = corner;
            }
        }
        let mut tagged = vec![false; verts];
        for (e, &user) in edge_users.iter().enumerate() {
            if user != UNUSED && user != PAIR {
                for v in mesh.edges[e] {
                    tagged[v as usize] = true;
                }
                rim_edges.push(e);
            }
        }
        for (v, _) in tagged.iter().enumerate().filter(|&(_, &t)| t) {
            old_vert[v] = rim_verts_old.len();
            rim_verts_old.push(v);
        }
    }
    let rim_count = rim_verts_old.len();
    let new_polys = rim_edges.len();
    let (new_verts, new_edges) = if do_shell { (0, 0) } else { (rim_count, new_polys) };
    let out_verts = verts * stride + new_verts;
    let out_edges = edges * stride + new_edges + rim_count;
    let out_faces = faces * stride + new_polys;
    let out_corners = corners * stride + new_polys * 4;
    ensure!(out_verts <= i32::MAX as usize && out_corners <= i32::MAX as usize, "solidify result is too large");
    charge(remaining, out_corners.max(out_verts))?;

    let mut point = Vec::with_capacity(out_verts);
    let mut positions = Vec::with_capacity(out_verts);
    point.extend(0..verts);
    if do_shell {
        point.extend(0..verts);
    } else {
        point.extend_from_slice(&rim_verts_old);
    }
    positions.extend(point.iter().map(|&v| mesh.positions[v]));

    let mut out = Output {
        edges: Vec::with_capacity(out_edges),
        sources: Sources {
            point,
            edge: Vec::with_capacity(out_edges),
            face: Vec::with_capacity(out_faces),
            corner: Vec::with_capacity(out_corners),
        },
        face_offsets: Vec::with_capacity(out_faces + 1),
        corner_verts: Vec::with_capacity(out_corners),
        corner_edges: Vec::with_capacity(out_corners),
        materials: Vec::with_capacity(out_faces),
        crease: Vec::new(),
        bevel: Vec::new(),
        shell_verts: Vec::new(),
        rim_verts: Vec::new(),
    };
    let v = verts as i32;
    let rim_vert = |i: i32| old_vert[i as usize] as i32;
    out.edges.extend_from_slice(&mesh.edges);
    out.sources.edge.extend(0..edges);
    if do_shell {
        out.edges.extend(mesh.edges.iter().map(|&[a, b]| [a + v, b + v]));
        out.sources.edge.extend(0..edges);
    } else {
        for &e in &rim_edges {
            let [a, b] = mesh.edges[e];
            out.edges.push([rim_vert(a) + v, rim_vert(b) + v]);
            out.sources.edge.push(e);
        }
    }

    let material = |f: usize| i64::from(mesh.material_indices.get(f).copied().unwrap_or(0));
    out.corner_verts.extend_from_slice(&mesh.corner_verts);
    out.corner_edges.extend_from_slice(&mesh.corner_edges);
    out.sources.corner.extend(0..corners);
    for f in 0..faces {
        out.face_offsets.push(mesh.face_offsets[f]);
        out.sources.face.push(f);
        out.materials.push(material(f) as i32);
    }
    if do_shell {
        // Reversed loops that keep the first vertex, so triangulations match.
        for f in 0..faces {
            let range = face_range(f);
            let n = range.len();
            out.face_offsets.push((range.start + corners) as i32);
            out.sources.face.push(f);
            let shifted = material(f) + shell_material;
            out.materials.push(if shell_material != 0 { shifted.clamp(0, material_max) } else { shifted } as i32);
            for k in 0..n {
                let source = range.start + (n - k) % n;
                out.sources.corner.push(source);
                out.corner_verts.push(mesh.corner_verts[source] + v);
                out.corner_edges.push(mesh.corner_edges[range.start + n - 1 - k] + edges as i32);
            }
        }
    }

    // Offsets. `shell(test)` picks the copy each offset moves.
    let targets = |test: bool| {
        if ((ofs_new >= ofs_orig) == do_flip) == test {
            (verts, true, 0)
        } else if do_shell {
            (verts, true, verts)
        } else {
            (new_verts, false, verts)
        }
    };
    let shortest_edge_sq = || {
        let mut lengths = vec![f32::MAX; verts];
        for &[a, b] in &mesh.edges {
            let (a, b) = (a as usize, b as usize);
            let length = Vec3::from(mesh.positions[a]).distance_squared(Vec3::from(mesh.positions[b]));
            lengths[a] = lengths[a].min(length);
            lengths[b] = lengths[b].min(length);
        }
        lengths
    };
    // The faces on each side of an edge, `PAIR` once an edge is non-manifold.
    let face_pairs = || {
        let mut pairs = vec![[UNUSED; 2]; edges];
        for f in 0..faces {
            let range = face_range(f);
            let mut previous = range.end - 1;
            for corner in range {
                let (v, prev) = (mesh.corner_verts[corner], mesh.corner_verts[previous]);
                let e = mesh.corner_edges[previous] as usize;
                let edge = mesh.edges[e];
                let side = usize::from((prev > v) == (edge[0] < edge[1]));
                if pairs[e][side] == UNUSED {
                    pairs[e][side] = f;
                } else {
                    pairs[e] = [PAIR, PAIR];
                }
                previous = corner;
            }
        }
        pairs
    };
    let paired = |pair: &[usize; 2]| pair.iter().all(|&f| f != UNUSED && f != PAIR);
    let edge_direction = |e: usize| {
        let [a, b] = mesh.edges[e];
        normalize(Vec3::from(mesh.positions[a as usize]) - Vec3::from(mesh.positions[b as usize]))
    };
    let mut edge_angles = vec![None::<f32>; if do_bevel_convex { edges } else { 0 }];

    let mut nonmanifold = vec![false; if flag & NORMAL_CALC != 0 { edges } else { 0 }];
    let quality = (flag & NORMAL_CALC != 0).then(|| quality_normals(mesh, &face_normals, &mut nonmanifold));
    let normals = quality.unwrap_or_else(|| vertex_normals(mesh, &face_normals));
    let mut shift = |index: usize, v: usize, amount: f32| {
        positions[index] = (Vec3::from(positions[index]) + normals[v] * amount).to_array();
    };

    if flag & EVEN == 0 {
        let clamp = offset.abs() * offset_clamp;
        let lengths = if do_clamp { shortest_edge_sq() } else { Vec::new() };
        let mut vert_angles = vec![0.5 * PI; if do_angle_clamp { verts } else { 0 }];
        if do_angle_clamp || do_bevel_convex {
            for (e, pair) in face_pairs().iter().enumerate() {
                if !paired(pair) { continue; }
                let angle = angle_signed_on_axis(face_normals[pair[0]], face_normals[pair[1]], edge_direction(e));
                if do_angle_clamp {
                    for v in mesh.edges[e] {
                        vert_angles[v as usize] = vert_angles[v as usize].max(angle);
                    }
                }
                if do_bevel_convex {
                    edge_angles[e] = Some(angle);
                }
            }
        }
        for (amount, test) in [(ofs_new, false), (ofs_orig, true)] {
            if amount == 0.0 { continue; }
            let (end, aligned, mut index) = targets(test);
            for i_orig in 0..end {
                let i = if aligned { i_orig } else { rim_verts_old[i_orig] };
                let mut scaled = thickness_group.map_or(amount, |g| weight(g, i) * amount);
                if do_clamp && clamp > f32::EPSILON {
                    if do_angle_clamp {
                        let cos = if test {
                            (vert_angles[i_orig] * 0.5).cos()
                        } else {
                            ((2.0 * PI - vert_angles[i]) * 0.5).cos()
                        };
                        if cos > 0.0 {
                            let max = lengths[i].sqrt() * 0.5 / cos;
                            if max < clamp * 0.5 {
                                scaled *= max / clamp * 2.0;
                            }
                        }
                    } else if lengths[i] < clamp * clamp {
                        scaled *= lengths[i].sqrt() / clamp;
                    }
                }
                shift(index, i, scaled);
                index += 1;
            }
        }
    } else {
        let mut vert_angles = vec![0.0f32; verts];
        let mut accumulated = vec![0.0f32; verts];
        let at = |v: i32| Vec3::from(mesh.positions[v as usize]);
        for f in 0..faces {
            let range = face_range(f);
            let face_verts = &mesh.corner_verts[range.clone()];
            let face_edges = &mesh.corner_edges[range];
            let n = face_verts.len();
            let mut current = n - 1;
            let mut previous = normalize(at(face_verts[current - 1]) - at(face_verts[current]));
            for next in 0..n {
                let along = normalize(at(face_verts[current]) - at(face_verts[next]));
                let angle = angle_normalized(previous, along).max(f32::EPSILON);
                let v = face_verts[current] as usize;
                accumulated[v] += angle;
                let skip = !nonmanifold.is_empty()
                    && (nonmanifold[face_edges[current] as usize] || nonmanifold[face_edges[next] as usize]);
                vert_angles[v] += if skip {
                    angle
                } else {
                    let cos = normals[v].dot(face_normals[f]).abs();
                    angle * if cos < 1.0e-8 { 1.0 } else { 1.0 / cos }
                };
                previous = along;
                current = next;
            }
        }
        if let Some(group) = thickness_group {
            for (v, angle) in vert_angles.iter_mut().enumerate() {
                *angle *= weight(group, v);
            }
        }
        let mut clamp_angles = vec![0.5 * PI; if do_angle_clamp { verts } else { 0 }];
        if do_angle_clamp || do_bevel_convex {
            for (e, pair) in face_pairs().iter().enumerate() {
                if !paired(pair) { continue; }
                let (a, b) = (face_normals[pair[0]], face_normals[pair[1]]);
                if do_angle_clamp {
                    let angle = PI - angle_normalized(a, b);
                    for v in mesh.edges[e] {
                        clamp_angles[v as usize] = clamp_angles[v as usize].max(angle);
                    }
                }
                if do_bevel_convex {
                    edge_angles[e] = Some(angle_signed_on_axis(a, b, edge_direction(e)));
                }
            }
        }
        if do_clamp {
            let factor = 1.0 + if do_angle_clamp { offset_fac.abs() } else { 0.0 };
            let clamp = offset.abs() * offset_clamp * factor;
            if clamp > f32::EPSILON {
                let lengths = shortest_edge_sq();
                for v in 0..verts {
                    if do_angle_clamp {
                        let cos = (clamp_angles[v] * 0.5).cos();
                        if cos > 0.0 {
                            let max = lengths[v].sqrt() * 0.5 / cos;
                            if max < clamp * 0.5 {
                                vert_angles[v] *= max / clamp * 2.0;
                            }
                        }
                    } else if lengths[v] < clamp * clamp {
                        vert_angles[v] *= lengths[v].sqrt() / clamp;
                    }
                }
            }
        }
        for (amount, test) in [(ofs_new, false), (ofs_orig, true)] {
            if amount == 0.0 { continue; }
            let (end, aligned, mut index) = targets(test);
            for i_orig in 0..end {
                let i = if aligned { i_orig } else { rim_verts_old[i_orig] };
                if accumulated[i] != 0.0 {
                    shift(index, i, amount * (vert_angles[i] / accumulated[i]));
                }
                index += 1;
            }
        }
    }

    // Rim edges and faces.
    let rim_edge_start = edges * stride + new_edges;
    for (i, &old) in rim_verts_old.iter().enumerate() {
        let other = if do_shell { old as i32 } else { i as i32 } + v;
        out.edges.push([old as i32, other]);
        out.sources.edge.push(UNUSED);
    }
    for (i, &e) in rim_edges.iter().enumerate() {
        let user = edge_users[e];
        let (f, flipped) = if user >= faces { (user - faces, true) } else { (user, false) };
        let [a, b] = mesh.edges[e];
        let (a, b) = if flipped { (b, a) } else { (a, b) };
        let range = face_range(f);
        let n = range.len();
        let k1 = range.start + (edge_order[e] + n - 1) % n;
        let k2 = range.start + edge_order[e];
        out.face_offsets.push(out.corner_verts.len() as i32);
        out.sources.face.push(f);
        let shifted = material(f) + rim_material;
        out.materials.push(if rim_material != 0 { shifted.clamp(0, material_max) } else { shifted } as i32);
        out.sources.corner.extend([k2, k1, k1, k2]);
        let copy = |x: i32| if do_shell { x + v } else { rim_vert(x) + v };
        let upright = |x: i32| (rim_edge_start + old_vert[x as usize]) as i32;
        let opposite = ((if do_shell { e } else { i }) + edges) as i32;
        out.corner_verts.extend([a, b, copy(b), copy(a)]);
        out.corner_edges.extend([e as i32, upright(b), opposite, upright(a)]);
    }
    out.face_offsets.push(out.corner_verts.len() as i32);

    // Attributes the modifier writes.
    let layer_floats = |name: &str, domain: MeshDomain| {
        mesh.layer(name).filter(|layer| layer.domain == domain).and_then(|layer| layer.float_components())
    };
    let vert_bweight = layer_floats("bevel_weight_vert", MeshDomain::Point);
    let edge_bweight = layer_floats("bevel_weight_edge", MeshDomain::Edge);
    let gathered = |values: &[f32], map: &[usize]| -> Vec<f32> {
        map.iter().map(|&i| values.get(i).copied().unwrap_or(0.0)).collect()
    };
    let has_bevel = edge_bweight.is_some() || do_bevel_convex || vert_bweight.is_some();
    if has_bevel {
        out.bevel = edge_bweight.as_deref().map_or_else(|| vec![0.0; out.edges.len()], |w| gathered(w, &out.sources.edge));
        for (e, angle) in edge_angles.iter().enumerate() {
            let Some(angle) = *angle else { continue };
            let convex = bevel_convex.clamp(0.0, 1.0);
            let concave = bevel_convex.clamp(-1.0, 0.0);
            out.bevel[e] = (out.bevel[e] + if angle < PI { convex } else { concave }).clamp(0.0, 1.0);
            if do_shell {
                out.bevel[e + edges] =
                    (out.bevel[e + edges] + if angle > PI { convex } else { concave }).clamp(0.0, 1.0);
            }
        }
        if do_rim && let Some(weights) = &vert_bweight {
            for (i, &old) in rim_verts_old.iter().enumerate() {
                out.bevel[rim_edge_start + i] = weights[old];
            }
        }
    }
    let creases = settings.crease;
    let writes_crease = do_rim && creases.iter().any(|&c| c != 0.0);
    let has_crease = writes_crease || mesh.crease_edges.len() == edges && edges != 0;
    if has_crease {
        out.crease = gathered(&mesh.crease_edges, &out.sources.edge);
        if writes_crease {
            let [rim, outer, inner] = creases;
            if rim != 0.0 {
                out.crease[rim_edge_start..].fill(rim);
            }
            for (i, &e) in rim_edges.iter().enumerate() {
                if outer != 0.0 {
                    out.crease[e] = (out.crease[e] + outer).min(1.0);
                }
                if inner != 0.0 {
                    let copy = edges + if do_shell { e } else { i };
                    out.crease[copy] = (out.crease[copy] + inner).min(1.0);
                }
            }
        }
    }

    let shell_group = group(settings.shell_group);
    let rim_group = group(settings.rim_group);
    if !mesh.weights.is_empty() {
        out.shell_verts = (0..out_verts).map(|i| i >= verts).collect();
        out.rim_verts = vec![false; out_verts];
        for (i, &old) in rim_verts_old.iter().enumerate() {
            out.rim_verts[old] = true;
            out.rim_verts[if do_shell { old } else { i } + verts] = true;
        }
    }
    let deforms = !mesh.weights.is_empty();
    let mut result = finish(mesh, positions, out, Finish {
        crease: has_crease,
        drop_vert_crease: false,
        bevel: has_bevel,
        shell_group: shell_group.filter(|_| deforms),
        rim_group: rim_group.filter(|_| deforms),
    });
    mark_material_index(&mut result);
    Ok(result)
}
