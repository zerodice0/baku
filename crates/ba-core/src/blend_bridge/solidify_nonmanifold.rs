//! `MOD_solidify_nonmanifold.cc` (Solidify, Complex mode). Edge and face
//! orders, merge rules and offsets follow the Blender implementation.
use super::{Mesh, Object, stack_geometry};
use anyhow::{Context, Result, ensure};
use ba_blend::Value;
use ba_blend::mesh::{AttributeLayer, ColorAttribute, CustomNormals, Float2Attribute, MeshDomain};
use glam::{Mat3, Vec3};
use std::f32::consts::PI;

const EMPTY: u32 = u32::MAX;
const NONE: usize = usize::MAX;

const RIM: i64 = 1 << 0;
const VGROUP_INV: i64 = 1 << 3;
const FLIP: i64 = 1 << 5;
const NOSHELL: i64 = 1 << 6;
const ANGLE_CLAMP: i64 = 1 << 7;
const FLAT_FACES: i64 = 1 << 8;

const OFFSET_EVEN: i64 = 1;
const OFFSET_CONSTRAINTS: i64 = 2;
const BOUNDARY_NONE: i64 = 0;
const BOUNDARY_FLAT: i64 = 2;

struct Settings {
    flag: i64,
    offset: f32,
    offset_fac: f32,
    offset_fac_vg: f32,
    offset_clamp: f32,
    offset_mode: i64,
    boundary_mode: i64,
    mat_ofs: i64,
    mat_ofs_rim: i64,
    mat_count: i64,
    merge_tolerance: f32,
    bevel_convex: f32,
}

/// Faces around an original edge; shared by edges that collapsed together.
struct EdgeFaces {
    faces: Vec<u32>,
    reversed: Vec<bool>,
    used: u32,
}

/// One new edge between two consecutive face sides around an original edge.
struct NewEdge {
    old_edge: usize,
    /// Face sides: `face * 2 + reversed`.
    faces: [Option<usize>; 2],
    groups: [usize; 2],
    angle: f32,
    new_edge: u32,
}

struct EdgeGroup {
    edges: Vec<usize>,
    open_face_edge: u32,
    is_orig_closed: bool,
    is_even_split: bool,
    split: u32,
    is_singularity: bool,
    topo_group: u32,
    co: Vec3,
    new_vert: u32,
}

impl EdgeGroup {
    fn new(edges: Vec<usize>, topo_group: u32) -> Self {
        Self {
            edges,
            open_face_edge: EMPTY,
            is_orig_closed: true,
            is_even_split: false,
            split: 0,
            is_singularity: false,
            topo_group,
            co: Vec3::ZERO,
            new_vert: EMPTY,
        }
    }
}

/// Source element of every output element.
#[derive(Default)]
pub(super) struct Sources {
    pub(super) point: Vec<usize>,
    pub(super) edge: Vec<usize>,
    pub(super) face: Vec<usize>,
    pub(super) corner: Vec<usize>,
}

pub(super) struct Output {
    pub(super) edges: Vec<[i32; 2]>,
    pub(super) sources: Sources,
    pub(super) face_offsets: Vec<i32>,
    pub(super) corner_verts: Vec<i32>,
    pub(super) corner_edges: Vec<i32>,
    pub(super) materials: Vec<i32>,
    pub(super) crease: Vec<f32>,
    pub(super) bevel: Vec<f32>,
    pub(super) shell_verts: Vec<bool>,
    pub(super) rim_verts: Vec<bool>,
}

impl Output {
    fn corner(&mut self, source: usize, vert: u32, edge: u32) {
        self.sources.corner.push(source);
        self.corner_verts.push(vert as i32);
        self.corner_edges.push(edge as i32);
    }

    fn face(&mut self, source: usize, material: i64, max: i64) {
        self.face_offsets.push(self.corner_verts.len() as i32);
        self.sources.face.push(source);
        self.materials.push(material.clamp(0, max) as i32);
    }
}

pub(super) fn apply(raw: Value<'_>, object: &Object, mesh: &Mesh, has_deform: bool) -> Result<Mesh> {
    let settings = Settings {
        flag: raw.int("flag"),
        offset: raw.float("offset"),
        offset_fac: raw.float("offset_fac"),
        offset_fac_vg: raw.float("offset_fac_vg"),
        offset_clamp: raw.float("offset_clamp"),
        offset_mode: raw.int("nonmanifold_offset_mode"),
        boundary_mode: raw.int("nonmanifold_boundary_mode"),
        mat_ofs: raw.int("mat_ofs"),
        mat_ofs_rim: raw.int("mat_ofs_rim"),
        mat_count: object.material_slots.len().max(1) as i64,
        merge_tolerance: raw.float("merge_tolerance"),
        bevel_convex: raw.float("bevel_convex"),
    };
    if mesh.face_count() == 0 && !mesh.positions.is_empty() {
        return Ok(mesh.clone());
    }
    let mut input = mesh.clone();
    stack_geometry::edges(&mut input)?;
    let group = |name: &str| {
        (!name.is_empty())
            .then(|| input.vertex_groups.iter().position(|g| g == name))
            .flatten()
            .map(|g| g as u32)
    };
    let names = [raw.string("defgrp_name"), raw.string("shell_defgrp_name"), raw.string("rim_defgrp_name")];
    let thickness_group = group(names[0]).filter(|_| has_deform);
    let shell_group = group(names[1]);
    let rim_group = group(names[2]);
    let vertex_weight = |v: usize| -> f32 {
        let weight = thickness_group.map_or(0.0, |g| {
            input.weights.get(v).and_then(|row| row.iter().find(|w| w.0 == g)).map_or(0.0, |w| w.1)
        });
        if settings.flag & VGROUP_INV != 0 { 1.0 - weight } else { weight }
    };
    build(&input, &settings, thickness_group.is_some(), &vertex_weight, shell_group, rim_group)
}

pub(super) fn face_normal(positions: &[[f32; 3]], verts: &[i32]) -> Vec3 {
    let at = |v: i32| Vec3::from(positions[v as usize]);
    let normal = match *verts {
        [a, b, c] => (at(a) - at(b)).cross(at(b) - at(c)),
        [a, b, c, d] => (at(a) - at(c)).cross(at(b) - at(d)),
        _ => {
            let mut n = Vec3::ZERO;
            let mut prev = verts.last().map_or(Vec3::ZERO, |&v| at(v));
            for &v in verts {
                let curr = at(v);
                n.x += (prev.y - curr.y) * (prev.z + curr.z);
                n.y += (prev.z - curr.z) * (prev.x + curr.x);
                n.z += (prev.x - curr.x) * (prev.y + curr.y);
                prev = curr;
            }
            n
        }
    };
    let normal = normalize(normal).0;
    if normal == Vec3::ZERO { Vec3::Z } else { normal }
}

/// `normalize_v3`: the unit vector and the length.
fn normalize(v: Vec3) -> (Vec3, f32) {
    let d = v.dot(v);
    if d > 1.0e-35 {
        let length = d.sqrt();
        (v * (1.0 / length), length)
    } else {
        (Vec3::ZERO, 0.0)
    }
}

fn clamp_nonzero(value: f32, epsilon: f32) -> f32 {
    if value < 0.0 { value.min(-epsilon) } else { value.max(epsilon) }
}

fn saasin(value: f32) -> f32 {
    value.clamp(-1.0, 1.0).asin()
}

/// `angle_v3v3v3`.
fn corner_angle(a: Vec3, b: Vec3, c: Vec3) -> f32 {
    let (u, v) = (normalize(b - a).0, normalize(b - c).0);
    if u.dot(v) >= 0.0 {
        2.0 * saasin(u.distance(v) / 2.0)
    } else {
        PI - 2.0 * saasin((u + v).length() / 2.0)
    }
}

fn invert(columns: [Vec3; 3]) -> Mat3 {
    let m = Mat3::from_cols(columns[0], columns[1], columns[2]);
    let determinant = m.determinant();
    let adjoint = Mat3::from_cols(
        columns[1].cross(columns[2]),
        columns[2].cross(columns[0]),
        columns[0].cross(columns[1]),
    )
    .transpose();
    if determinant != 0.0 { adjoint * (1.0 / determinant) } else { adjoint }
}

#[allow(clippy::too_many_lines)]
fn build(
    mesh: &Mesh,
    s: &Settings,
    use_weights: bool,
    vertex_weight: &dyn Fn(usize) -> f32,
    shell_group: Option<u32>,
    rim_group: Option<u32>,
) -> Result<Mesh> {
    let verts_num = mesh.positions.len();
    let edges_num = mesh.edges.len();
    let faces_num = mesh.face_count();
    let mat_max = s.mat_count - 1;
    let mat_ofs = if s.mat_count > 1 { s.mat_ofs } else { 0 };
    let mat_ofs_rim = if s.mat_count > 1 { s.mat_ofs_rim } else { 0 };
    let ofs_front = (s.offset_fac + 1.0) * 0.5 * s.offset;
    let ofs_back = ofs_front - s.offset * s.offset_fac;
    let ofs_front_clamped = clamp_nonzero(ofs_front, 1e-5);
    let ofs_back_clamped = clamp_nonzero(ofs_back, 1e-5);
    let offset_fac_vg_inv = 1.0 - s.offset_fac_vg;
    let clamp_offset = s.offset.abs() * s.offset_clamp;
    let do_angle_clamp = s.flag & ANGLE_CLAMP != 0;
    let do_flip = (s.flag & FLIP != 0) == (s.offset > 0.0);
    let do_rim = s.flag & RIM != 0;
    let do_shell = !(s.flag & RIM != 0 && s.flag & NOSHELL != 0);
    let do_clamp = s.offset_clamp != 0.0;
    let constraints = s.offset_mode == OFFSET_CONSTRAINTS;
    let do_flat_faces = use_weights && s.flag & FLAT_FACES != 0;

    let index = |v: i32, count: usize| usize::try_from(v).ok().filter(|&v| v < count);
    let mut corner_vert = Vec::with_capacity(mesh.corner_verts.len());
    for &v in &mesh.corner_verts {
        corner_vert.push(index(v, verts_num).context("corner vertex out of range")?);
    }
    let mut corner_edge = Vec::with_capacity(mesh.corner_edges.len());
    for &e in &mesh.corner_edges {
        corner_edge.push(index(e, edges_num).context("corner edge out of range")?);
    }
    let mut orig_edges = Vec::with_capacity(edges_num);
    for &[a, b] in &mesh.edges {
        orig_edges.push([
            index(a, verts_num).context("edge vertex out of range")?,
            index(b, verts_num).context("edge vertex out of range")?,
        ]);
    }
    let mut face_range = Vec::with_capacity(faces_num);
    for pair in mesh.face_offsets.windows(2) {
        let (start, end) = (pair[0] as usize, pair[1] as usize);
        ensure!(start + 3 <= end && end <= corner_vert.len(), "invalid face");
        face_range.push(start..end);
    }
    let layer_floats = |name: &str, domain: MeshDomain| {
        mesh.layer(name).filter(|l| l.domain == domain).map(AttributeLayer::floats).filter(|v| !v.is_empty())
    };
    let vert_bweight = layer_floats("bevel_weight_vert", MeshDomain::Point);
    let edge_bweight = layer_floats("bevel_weight_edge", MeshDomain::Edge);
    let edge_crease = (mesh.crease_edges.len() == edges_num && edges_num != 0).then_some(&mesh.crease_edges);
    let vert_crease =
        (mesh.crease_vertices.len() == verts_num && verts_num != 0).then_some(&mesh.crease_vertices);

    let face_nors: Vec<Vec3> = face_range
        .iter()
        .map(|r| face_normal(&mesh.positions, &mesh.corner_verts[r.clone()]))
        .collect();
    let largest = face_range.iter().map(std::ops::Range::len).max().unwrap_or(3).max(3);

    let mut edge_adj_len = vec![0u32; edges_num];
    for range in &face_range {
        for &edge in &corner_edge[range.clone()] {
            edge_adj_len[edge] += 1;
        }
    }
    let mut vm: Vec<usize> = (0..verts_num).collect();
    let mut co: Vec<Vec3> = mesh.positions.iter().map(|&p| p.into()).collect();
    let mut lengths = vec![0.0f32; edges_num];
    let mut vert_edges: Vec<Vec<usize>> = vec![Vec::new(); verts_num];
    let mut refs: Vec<EdgeFaces> = Vec::new();
    let mut edge_ref: Vec<usize> = vec![NONE; edges_num];

    for (i, range) in face_range.iter().enumerate() {
        for corner in range.clone() {
            let (vert, edge) = (corner_vert[corner], corner_edge[corner]);
            let reversed = orig_edges[edge][1] != vert;
            if edge_ref[edge] == NONE {
                let len = edge_adj_len[edge] as usize;
                let mut faces = vec![EMPTY; len];
                let mut flags = vec![false; len];
                faces[0] = i as u32;
                flags[0] = reversed;
                edge_ref[edge] = refs.len();
                refs.push(EdgeFaces { faces, reversed: flags, used: 1 });
            } else {
                let entry = &mut refs[edge_ref[edge]];
                if let Some(k) = (1..entry.faces.len()).find(|&k| entry.faces[k] == EMPTY) {
                    entry.faces[k] = i as u32;
                    entry.reversed[k] = reversed;
                }
            }
        }
    }

    // Edge lengths, merging vertices closer than the tolerance.
    let mut vert_edges_len = vec![0usize; verts_num];
    {
        let merge_sqr = s.merge_tolerance * s.merge_tolerance;
        let mut combined = vec![0u32; verts_num];
        for i in 0..edges_num {
            if edge_adj_len[i] == 0 {
                continue;
            }
            let edge = orig_edges[i];
            let (mut v1, mut v2) = (vm[edge[0]], vm[edge[1]]);
            if v1 == v2 {
                continue;
            }
            if v2 < v1 {
                std::mem::swap(&mut v1, &mut v2);
            }
            let mut edgedir = co[v2] - co[v1];
            lengths[i] = edgedir.dot(edgedir);
            if lengths[i] > merge_sqr {
                lengths[i] = lengths[i].sqrt();
                vert_edges_len[v1] += 1;
                vert_edges_len[v2] += 1;
                continue;
            }
            // Merging must not create faces with duplicate edges.
            let pair = |v: usize| v == v1 || v == v2;
            let mut can_merge = true;
            for k in 0..edges_num {
                if !can_merge {
                    break;
                }
                if k == i || edge_adj_len[k] == 0 || pair(vm[orig_edges[k][0]]) == pair(vm[orig_edges[k][1]]) {
                    continue;
                }
                for &face in &refs[edge_ref[k]].faces {
                    if !can_merge {
                        break;
                    }
                    if face == EMPTY {
                        continue;
                    }
                    let range = face_range[face as usize].clone();
                    let (mut changes, mut multiple, mut other) = (0, false, NONE);
                    let mut cur = range.len() - 1;
                    let mut next = 0;
                    while next < range.len() && changes <= 2 {
                        let cur_v = vm[corner_vert[range.start + cur]];
                        let next_v = vm[corner_vert[range.start + next]];
                        changes += u32::from(pair(cur_v) != pair(next_v));
                        if !pair(cur_v) {
                            if other == NONE {
                                other = cur_v;
                            } else if other != cur_v {
                                multiple = true;
                            }
                        }
                        cur = next;
                        next += 1;
                    }
                    can_merge = changes <= 2 && !(changes == 2 && !multiple);
                }
            }
            if !can_merge {
                lengths[i] = 0.0;
                vert_edges_len[v1] += 1;
                vert_edges_len[v2] += 1;
                continue;
            }
            edgedir *= (combined[v2] + 1) as f32 / (combined[v1] + combined[v2] + 2) as f32;
            co[v1] += edgedir;
            for j in v2..verts_num {
                if vm[j] == v2 {
                    vm[j] = v1;
                }
            }
            vert_edges_len[v1] += vert_edges_len[v2];
            vert_edges_len[v2] = 0;
            combined[v1] += combined[v2] + 1;
            edge_adj_len[i] = 0;
            edge_ref[i] = NONE;
        }
        // Drop edges whose end points collapsed together.
        for i in 0..edges_num {
            if vm[orig_edges[i][0]] == vm[orig_edges[i][1]] && edge_ref[i] != NONE {
                edge_adj_len[i] = 0;
                edge_ref[i] = NONE;
            }
        }
    }

    // Vertex to edge adjacency, merging edges between the same two vertices.
    {
        let mut i = 0;
        while i < edges_num {
            if edge_adj_len[i] == 0 {
                i += 1;
                continue;
            }
            let vs = [vm[orig_edges[i][0]], vm[orig_edges[i][1]]];
            let mut invalid = None;
            let mut invalid_reversed = false;
            for j in 0..2 {
                let vert = vs[j];
                let len = vert_edges_len[vert];
                if len == 0 {
                    continue;
                }
                let list = &mut vert_edges[vert];
                if list.is_empty() {
                    list.push(i);
                    continue;
                }
                let mut k = 0;
                while k < len && k <= list.len() {
                    if k == list.len() {
                        list.push(i);
                        break;
                    }
                    let edge = list[k];
                    if vm[orig_edges[edge][0]] == vs[1 - j] {
                        invalid = Some(edge);
                        invalid_reversed = j == 0;
                        break;
                    }
                    if vm[orig_edges[edge][1]] == vs[1 - j] {
                        invalid = Some(edge);
                        invalid_reversed = j == 1;
                        break;
                    }
                    k += 1;
                }
                if invalid.is_some() {
                    if j == 1 {
                        vert_edges[vs[0]].pop();
                    }
                    break;
                }
            }
            if let Some(kept) = invalid {
                let dropped = i;
                let (a, b) = (edge_ref[kept], edge_ref[dropped]);
                ensure!(a != NONE && b != NONE, "solidify lost the faces of an edge");
                for k in 0..refs[a].faces.len() {
                    for l in 0..refs[b].faces.len() {
                        if refs[a].faces[k] == refs[b].faces[l] && refs[a].faces[k] != EMPTY {
                            refs[a].faces[k] = EMPTY;
                            refs[b].faces[l] = EMPTY;
                        }
                    }
                }
                let mut faces = Vec::new();
                let mut reversed = Vec::new();
                for (&f, &r) in refs[a].faces.iter().zip(&refs[a].reversed) {
                    if f != EMPTY {
                        faces.push(f);
                        reversed.push(r);
                    }
                }
                for (&f, &r) in refs[b].faces.iter().zip(&refs[b].reversed) {
                    if f != EMPTY {
                        faces.push(f);
                        reversed.push(invalid_reversed != r);
                    }
                }
                edge_adj_len[dropped] = 0;
                edge_adj_len[kept] = faces.len() as u32;
                let used = refs[b].used;
                refs[a].faces = faces;
                refs[a].reversed = reversed;
                refs[a].used += used;
                edge_ref[dropped] = a;
            }
            i += 1;
        }
    }

    // Remove duplicate faces.
    for i in 0..edges_num {
        let own = edge_ref[i];
        if edge_adj_len[i] == 0 || own == NONE {
            continue;
        }
        let mut adj_len = refs[own].faces.len();
        if adj_len <= 1 {
            continue;
        }
        let mut j = 0;
        while j < adj_len && j < refs[own].faces.len() {
            let face = refs[own].faces[j];
            if face == EMPTY {
                j += 1;
                continue;
            }
            let range = face_range[face as usize].clone();
            let total = range.len();
            let first = vm[corner_vert[range.start]];
            let mut k = j + 1;
            while k < adj_len && k < refs[own].faces.len() {
                let Some(other) = face_range.get(refs[own].faces[k] as usize).cloned() else {
                    k += 1;
                    continue;
                };
                if other.len() != total {
                    k += 1;
                    continue;
                }
                let Some(l) = (0..total).find(|&l| vm[corner_vert[other.start + l]] == first) else {
                    k += 1;
                    continue;
                };
                let reversed = refs[own].reversed[j] != refs[own].reversed[k];
                let mut n = l + total;
                let mut equal = true;
                for m in 0..total {
                    if vm[corner_vert[range.start + m]] != vm[corner_vert[other.start + n % total]] {
                        equal = false;
                        break;
                    }
                    n = if reversed { n - 1 } else { n + 1 };
                }
                if !equal {
                    k += 1;
                    continue;
                }
                for m in 0..total {
                    let e = corner_edge[range.start + m];
                    let r = edge_ref[e];
                    if r == NONE {
                        continue;
                    }
                    let at = if r != own {
                        let Some(at) = refs[r].faces.iter().position(|&f| f == face) else { continue };
                        at
                    } else {
                        adj_len = adj_len.saturating_sub(1);
                        j
                    };
                    if at < refs[r].faces.len() {
                        refs[r].faces.remove(at);
                        refs[r].reversed.remove(at);
                    }
                    if edge_adj_len[e] > 0 {
                        edge_adj_len[e] -= 1;
                        if edge_adj_len[e] == 0 {
                            refs[r].used = refs[r].used.saturating_sub(1);
                            edge_ref[e] = NONE;
                        }
                    } else if refs[r].used > 1 {
                        if let Some(n) = (0..edges_num).find(|&n| edge_ref[n] == r && edge_adj_len[n] > 0) {
                            edge_adj_len[n] -= 1;
                            if edge_adj_len[n] == 0 {
                                refs[r].used = refs[r].used.saturating_sub(1);
                                edge_ref[n] = NONE;
                            }
                        }
                    }
                }
                break;
            }
            j += 1;
        }
    }

    // New edges around every original edge.
    let mut new_edges: Vec<NewEdge> = Vec::new();
    let mut lists: Vec<Vec<usize>> = Vec::new();
    // The original edge each list was built for.
    let mut list_owner: Vec<usize> = Vec::new();
    let mut edge_list: Vec<usize> = vec![NONE; edges_num];
    let side_start: Vec<usize> = face_range
        .iter()
        .flat_map(|r| [2 * r.start, 2 * r.start + r.len()])
        .collect();
    let mut link = vec![NONE; 2 * corner_vert.len()];
    let mut edgedir = Vec3::ZERO;
    for i in 0..edges_num {
        if edge_adj_len[i] == 0 || edge_ref[i] == NONE {
            continue;
        }
        let (v1, v2) = (vm[orig_edges[i][0]], vm[orig_edges[i][1]]);
        if lengths[i] > f32::EPSILON {
            edgedir = (co[v2] - co[v1]) * (1.0 / lengths[i]);
        } else {
            let pos = co[v2];
            let around = |v: usize| {
                let mut sum = Vec3::ZERO;
                for &e in &vert_edges[v] {
                    if edge_adj_len[e] > 0 && e != i {
                        let other = if vm[orig_edges[e][0]] == v { orig_edges[e][1] } else { orig_edges[e][0] };
                        sum += co[vm[other]] - pos;
                    }
                }
                sum
            };
            let first = around(v1);
            let second = around(v2);
            let (dir, length) = normalize(second - first);
            edgedir = if length == 0.0 { Vec3::Z } else { dir };
        }
        let own = edge_ref[i];
        let adj_len = refs[own].faces.len();
        if adj_len == 0 {
            continue;
        }
        let side_of = |j: usize| refs[own].faces[j] as usize * 2 + usize::from(refs[own].reversed[j]);
        let mut sorted: Vec<(f32, usize)> = Vec::with_capacity(adj_len);
        let new_len;
        if adj_len > 1 {
            new_len = adj_len;
            let mut reference = Vec3::ZERO;
            for j in 0..adj_len {
                let face = refs[own].faces[j] as usize;
                let mut nor = if refs[own].reversed[j] { -face_nors[face] } else { face_nors[face] };
                let mut d = 1.0;
                if face_range[face].len() > 3 {
                    d = nor.dot(edgedir);
                    nor -= edgedir * d;
                    if d != 0.0 {
                        let (unit, length) = normalize(nor);
                        nor = unit;
                        d = length;
                    } else {
                        d = 1.0;
                    }
                }
                let angle = if d == 0.0 {
                    0.0
                } else if j == 0 {
                    reference = nor;
                    0.0
                } else {
                    let mut angle = nor.dot(reference).clamp(-1.0, 1.0).acos();
                    if nor.cross(reference).dot(edgedir) >= 0.0 {
                        angle = 2.0 * PI - angle;
                    }
                    -angle
                };
                sorted.push((angle, side_of(j)));
            }
            sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        } else {
            new_len = 2;
            sorted.push((0.0, side_of(0)));
        }
        let list = lists.len();
        lists.push(Vec::with_capacity(new_len));
        list_owner.push(i);
        for j in 0..new_len {
            let (faces, angle) = if adj_len > 1 {
                let next = if j + 1 == adj_len { 0 } else { j + 1 };
                let mut angle = sorted[next].0 - sorted[j].0;
                if angle < 0.0 {
                    angle = (f64::from(angle) + 2.0 * std::f64::consts::PI) as f32;
                }
                ([Some(sorted[j].1), Some(sorted[next].1 ^ 1)], angle)
            } else {
                ([Some(sorted[0].1 ^ j), None], 0.0)
            };
            let id = new_edges.len();
            new_edges.push(NewEdge {
                old_edge: i,
                faces,
                groups: [NONE; 2],
                angle,
                new_edge: if do_shell || (adj_len == 1 && do_rim) { 0 } else { EMPTY },
            });
            lists[list].push(id);
            for side in faces.into_iter().flatten() {
                let range = face_range[side / 2].clone();
                for l in 0..range.len() {
                    let edge = corner_edge[range.start + l];
                    if edge_ref[edge] == own {
                        if edge != i && edge_list[edge] == NONE {
                            edge_list[edge] = list;
                        }
                        link[side_start[side] + l] = id;
                        break;
                    }
                }
            }
        }
        edge_list[i] = list;
    }

    // Sorted edge groups of every vertex.
    let mut groups: Vec<EdgeGroup> = Vec::new();
    let mut vert_groups: Vec<std::ops::Range<usize>> = vec![0..0; verts_num];
    let mut has_singularities = false;
    let mut new_verts_num = 0u32;
    for i in 0..verts_num {
        if vert_edges[i].len() < 2 {
            continue;
        }
        let mut unassigned: Vec<Option<usize>> = vert_edges[i]
            .iter()
            .filter(|&&e| edge_list[e] != NONE)
            .flat_map(|&e| lists[edge_list[e]].iter().map(|&n| Some(n)))
            .collect();
        let total = unassigned.len();
        let mut local: Vec<EdgeGroup> = Vec::new();
        let mut long = false;
        let mut topo = 0u32;
        let mut assigned = 0;
        let mut last_open: Option<usize> = None;
        let mut track: [Option<usize>; 2] = [None, None];
        while assigned < total {
            let mut found = None;
            let mut at_start = false;
            if local.last().is_some_and(|g| g.edges.is_empty()) {
                let mut j = 0;
                let mut edge = None;
                while edge.is_none() && j < total {
                    edge = unassigned[j];
                    j += 1;
                    if let (Some(e), Some(open)) = (edge, last_open)
                        && (new_edges[e].faces[0] != Some(open) || new_edges[e].faces[1].is_some())
                    {
                        edge = None;
                    }
                }
                let current = local.len() - 1;
                if edge.is_none() && last_open.is_some() {
                    topo += 1;
                    last_open = None;
                    local[current].topo_group += 1;
                    j = 0;
                    while edge.is_none() && j < total {
                        edge = unassigned[j];
                        j += 1;
                    }
                } else if last_open.is_none() && current > 0 {
                    topo += 1;
                    local[current].topo_group += 1;
                }
                let e = edge.context("solidify edge group without an edge")?;
                found = Some(j - 1);
                let new = &new_edges[e];
                if last_open.is_none() && vm[orig_edges[new.old_edge][0]] == i {
                    track = new.faces;
                    if new.faces[1].is_none() {
                        last_open = new.faces[0].map(|f| f ^ 1);
                    }
                } else {
                    track = [new.faces[1], new.faces[0]];
                }
            } else if !local.is_empty() {
                let current = local.len() - 1;
                for (k, slot) in unassigned.iter().enumerate() {
                    let Some(e) = *slot else { continue };
                    let [f0, f1] = new_edges[e].faces;
                    if f0 == track[1] {
                        at_start = false;
                        track[1] = f1;
                        found = Some(k);
                        if f1.is_none() {
                            local[current].is_orig_closed = false;
                            last_open = f0.map(|f| f ^ 1);
                        }
                        break;
                    }
                    if f0 == track[0] {
                        at_start = true;
                        track[0] = f1;
                        found = Some(k);
                        if f1.is_none() {
                            local[current].is_orig_closed = false;
                        }
                        break;
                    }
                    if f1.is_some() {
                        if f1 == track[1] {
                            at_start = false;
                            track[1] = f0;
                            found = Some(k);
                            break;
                        }
                        if f1 == track[0] {
                            at_start = true;
                            track[0] = f0;
                            found = Some(k);
                            break;
                        }
                    }
                }
            }
            match found {
                Some(k) => {
                    let e = unassigned[k].take().context("solidify edge assigned twice")?;
                    assigned += 1;
                    let group = local.last_mut().context("missing solidify edge group")?;
                    group.edges.insert(if at_start { 0 } else { group.edges.len() }, e);
                    if group.edges.last().is_some_and(|&e| new_edges[e].faces[1].is_some()) {
                        last_open = None;
                    }
                    long |= group.edges.len() > 3;
                }
                None => {
                    local.push(EdgeGroup::new(Vec::new(), topo));
                    track = [None, None];
                }
            }
        }

        // Split long self intersecting groups.
        if long {
            let mut split_groups = Vec::with_capacity(local.len());
            for g in local {
                let len = g.edges.len();
                let mut doubles = vec![false; len];
                if len > 3 {
                    for k in 0..len {
                        for l in k + 1..len {
                            if new_edges[g.edges[k]].old_edge == new_edges[g.edges[l]].old_edge {
                                doubles[k] = true;
                                doubles[l] = true;
                            }
                        }
                    }
                }
                if !doubles.contains(&true) {
                    split_groups.push(g);
                    continue;
                }
                let closed = g.is_orig_closed;
                let open_bit = u32::from(!closed);
                let mut pieces: Vec<EdgeGroup> = Vec::new();
                let mut unique_start: Option<usize> = None;
                let mut first_unique_end: Option<usize> = None;
                let mut last_split: Option<usize> = None;
                let mut first_split: Option<usize> = None;
                let mut first_even = false;
                let mut real_k = 0;
                while real_k < len
                    || (closed
                        && (real_k <= first_unique_end.unwrap_or(0) + len || first_split != last_split))
                {
                    let k = real_k % len;
                    if !doubles[k] {
                        if first_unique_end.is_some() && unique_start.is_none() {
                            unique_start = Some(real_k);
                        }
                    } else if first_unique_end.is_none() {
                        first_unique_end = Some(k);
                    } else if let Some(start) = unique_start {
                        let split = ((start + real_k + 1) / 2) % len;
                        let even = (start + real_k) & 1 != 0;
                        if let Some(last) = last_split {
                            let edges: Vec<usize> = if last > split {
                                g.edges[last..].iter().chain(&g.edges[..split]).copied().collect()
                            } else {
                                g.edges[last..split].to_vec()
                            };
                            let mut piece = EdgeGroup::new(edges, g.topo_group);
                            piece.is_orig_closed = closed;
                            piece.is_even_split = even;
                            piece.split = pieces.len() as u32 + 1 + open_bit;
                            pieces.push(piece);
                        }
                        last_split = Some(split);
                        if first_split.is_none() {
                            first_split = Some(split);
                            first_even = even;
                        }
                        unique_start = None;
                    }
                    real_k += 1;
                    ensure!(real_k <= 4 * len + 4, "solidify group splitting did not close");
                }
                let mut split_made = !pieces.is_empty();
                if let (Some(first), Some(last), false) = (first_split, last_split, closed) {
                    let mut a = EdgeGroup::new(g.edges[..first].to_vec(), g.topo_group);
                    a.is_orig_closed = closed;
                    a.is_even_split = first_even;
                    a.split = 1;
                    let mut b = EdgeGroup::new(g.edges[last..].to_vec(), g.topo_group);
                    b.is_orig_closed = closed;
                    b.split = pieces.len() as u32 + 2;
                    pieces.insert(0, a);
                    pieces.push(b);
                    split_made = true;
                }
                if split_made {
                    split_groups.extend(pieces);
                } else {
                    let mut g = g;
                    if first_unique_end.is_some() {
                        has_singularities = true;
                        g.is_singularity = true;
                    }
                    split_groups.push(g);
                }
            }
            local = split_groups;
        }

        let base = groups.len();
        for (k, g) in local.iter().enumerate() {
            for &e in &g.edges {
                let flip = usize::from(vm[orig_edges[new_edges[e].old_edge][1]] == i);
                new_edges[e].groups[flip] = base + k;
            }
        }
        for g in &mut local {
            if do_shell || (do_rim && !g.is_orig_closed) {
                g.new_vert = new_verts_num;
                new_verts_num += 1;
            }
        }
        groups.append(&mut local);
        vert_groups[i] = base..groups.len();
    }

    // Group vertex positions.
    let face_weight: Vec<f32> = if do_flat_faces {
        face_range
            .iter()
            .map(|range| {
                let least = range.clone().map(|c| vertex_weight(corner_vert[c])).fold(1.0f32, f32::min);
                s.offset_fac_vg + least * offset_fac_vg_inv
            })
            .collect()
    } else {
        Vec::new()
    };
    for i in 0..verts_num {
        for g in vert_groups[i].clone() {
            let position = if groups[g].is_singularity {
                co[i]
            } else {
                let group = &groups[g];
                let glen = group.edges.len();
                let mut nor = Vec3::ZERO;
                let mut move_nor = Vec3::ZERO;
                let mut disable_fix = s.boundary_mode == BOUNDARY_NONE || group.is_orig_closed || group.split != 0;
                let mut approximate = false;
                let cycle = (group.is_orig_closed && group.split == 0) || group.is_even_split;
                // The face sides bounding this group, without repeating a shared one.
                let mut sides: Vec<usize> = Vec::new();
                {
                    let mut first_edge: Option<usize> = None;
                    for (k, &e) in group.edges.iter().enumerate() {
                        if k & 1 == 0 || (!cycle && k == glen - 1) {
                            for side in new_edges[e].faces.into_iter().flatten() {
                                if first_edge.is_none_or(|f| {
                                    new_edges[f].faces[0] != Some(side) && new_edges[f].faces[1] != Some(side)
                                }) {
                                    sides.push(side);
                                }
                            }
                            if (cycle && k == 0) || (!cycle && k + 3 >= glen) {
                                first_edge = Some(e);
                            }
                        }
                    }
                }
                if constraints {
                    let mut planes: Vec<(Vec3, f32)> = Vec::with_capacity(sides.len());
                    for &side in &sides {
                        let face = side / 2;
                        let reversed = side & 1 != 0;
                        let mut ofs = if reversed { ofs_back_clamped } else { ofs_front_clamped };
                        if do_flat_faces {
                            ofs *= face_weight[face];
                        }
                        planes.push((if reversed { -face_nors[face] } else { face_nors[face] }, ofs));
                    }
                    if planes.len() > 2 {
                        // Put the two most different normals first, then the third.
                        let (mut min_p, mut n0, mut n1) = (2.0f32, 0, 0);
                        for k in 0..planes.len() {
                            for m in k + 1..planes.len() {
                                let p = planes[k].0.dot(planes[m].0);
                                if p < min_p {
                                    min_p = p;
                                    n0 = k;
                                    n1 = m;
                                }
                            }
                        }
                        if n1 != 0 {
                            planes.swap(n0, 0);
                            planes.swap(n1, 1);
                        } else {
                            planes.swap(n0, 1);
                        }
                        let (mut min_p, mut third) = (1.0f32, 2);
                        for k in 2..planes.len() {
                            let max_p = planes[0].0.dot(planes[k].0).max(planes[1].0.dot(planes[k].0));
                            if max_p <= min_p {
                                min_p = max_p;
                                third = k;
                            }
                        }
                        planes.swap(third, 2);
                    }
                    while planes.len() > 2 {
                        let (mut n0, mut n1, mut best, mut best_diff) = (0, 0, -1.0f32, 0.0f32);
                        for k in 0..planes.len() {
                            for m in k + 1..planes.len() {
                                let p = planes[m].0.dot(planes[k].0);
                                let diff = (planes[m].1 - planes[k].1).abs();
                                if p > best + f32::EPSILON || (p >= best && diff < best_diff) {
                                    best = p;
                                    best_diff = diff;
                                    n0 = k;
                                    n1 = m;
                                }
                            }
                        }
                        if best < 0.98 {
                            break;
                        }
                        let merged = normalize(planes[n0].0 + planes[n1].0).0;
                        planes[n0] = (merged, (planes[n0].1 + planes[n1].1) * 0.5);
                        planes.remove(n1);
                    }
                    let size = planes.len();
                    const THRESHOLD: f32 = 0.7;
                    if size > 3 {
                        let mut columns = [Vec3::ZERO; 3];
                        for (k, column) in columns.iter_mut().enumerate() {
                            for plane in &planes {
                                *column += plane.0 * plane.0[k];
                            }
                            column[k] += 5e-5;
                        }
                        let inverse = invert(columns);
                        for plane in &planes {
                            nor += plane.0 * plane.1;
                        }
                        nor = inverse * nor;
                        if !disable_fix {
                            let mut greatest = 1.0f32;
                            for k in 0..2 {
                                for m in 2..size {
                                    greatest = greatest.min(planes[m].0.dot(planes[k].0));
                                }
                            }
                            if greatest > THRESHOLD {
                                approximate = true;
                            } else {
                                disable_fix = true;
                            }
                        }
                    } else if size > 1 {
                        let stop = 0.999 - s.offset_fac.abs() * 0.05;
                        let q = planes[0].0.dot(planes[1].0);
                        let mut d = 1.0 - q * q;
                        move_nor = normalize(planes[0].0.cross(planes[1].0)).0;
                        let (w0, w1) = (planes[0].1, planes[1].1);
                        if d > f32::EPSILON * 10.0 && q < stop {
                            d = 1.0 / d;
                            planes[0].0 *= (w0 - w1 * q) * d;
                            planes[1].0 *= (w1 - w0 * q) * d;
                        } else {
                            d = 1.0 / (q.abs() + 1.0);
                            planes[0].0 *= w0 * d;
                            planes[1].0 *= w1 * d;
                        }
                        nor = planes[0].0 + planes[1].0;
                        if size == 3 {
                            let d = planes[2].0.dot(move_nor);
                            if d.abs() > 0.02 {
                                let tmp = nor - planes[2].0 * planes[2].1;
                                let tmp = move_nor * (planes[2].0.dot(tmp) / d);
                                nor -= tmp;
                                if d.abs() > 1.0 - THRESHOLD {
                                    disable_fix = true;
                                }
                            }
                        }
                        approximate = false;
                    } else if size == 1 {
                        nor = planes[0].0 * planes[0].1;
                        if glen > 2 {
                            disable_fix = true;
                            approximate = true;
                        }
                    } else {
                        disable_fix = true;
                    }
                } else {
                    let even = s.offset_mode == OFFSET_EVEN;
                    let (mut total, mut total_back) = (0.0f32, 0.0f32);
                    let mut back = Vec3::ZERO;
                    let (mut has_front, mut has_back) = (false, false);
                    for &side in &sides {
                        let face = side / 2;
                        let reversed = side & 1 != 0;
                        let mut angle = 1.0;
                        let mut ofs = if reversed { -ofs_back_clamped } else { ofs_front_clamped };
                        if do_flat_faces {
                            ofs *= face_weight[face];
                        }
                        if even {
                            let range = face_range[face].clone();
                            let len = range.len();
                            let corner = std::iter::once(len - 1)
                                .chain(0..len - 1)
                                .find(|&c| vm[corner_vert[range.start + c]] == i)
                                .unwrap_or(len - 1);
                            let at = |c: usize| co[vm[corner_vert[range.start + c % len]]];
                            angle = corner_angle(at(corner + len - 1), co[i], at(corner + 1));
                            if reversed {
                                total_back += angle * ofs * ofs;
                            } else {
                                total += angle * ofs * ofs;
                            }
                        } else if reversed {
                            total_back += 1.0;
                        } else {
                            total += 1.0;
                        }
                        let contribution = face_nors[face] * (angle * ofs);
                        if reversed {
                            back += contribution;
                            has_back = true;
                        } else {
                            nor += contribution;
                            has_front = true;
                        }
                    }
                    if even {
                        if has_front {
                            let length = nor.dot(nor);
                            if length > f32::EPSILON {
                                nor *= total / length;
                            }
                        }
                        if has_back {
                            let length = back.dot(back);
                            if length > f32::EPSILON {
                                back *= total_back / length;
                            }
                            if !has_front {
                                nor = back;
                            }
                        }
                        if has_front && has_back {
                            let (length, back_length) = (nor.length(), back.length());
                            let mut q = nor.dot(back);
                            if q.abs() > f32::EPSILON {
                                q /= length * back_length;
                            }
                            let mut d = 1.0 - q * q;
                            if d > f32::EPSILON {
                                d = 1.0 / d;
                                if length > f32::EPSILON {
                                    nor *= (1.0 - back_length * q / length) * d;
                                }
                                if back_length > f32::EPSILON {
                                    back *= (1.0 - length * q / back_length) * d;
                                }
                                nor += back;
                            } else {
                                nor *= 0.5;
                                back *= 0.5;
                                nor += back;
                            }
                        }
                    } else {
                        if has_front && total > f32::EPSILON {
                            nor *= 1.0 / total;
                        }
                        if has_back && total_back > f32::EPSILON {
                            back *= 1.0 / total_back;
                            nor += back;
                            if has_front && total > f32::EPSILON {
                                nor *= 0.5;
                            }
                        }
                    }
                    if !disable_fix && glen > 2 {
                        approximate = true;
                    } else {
                        disable_fix = true;
                    }
                }
                let other_end = |e: usize| {
                    let edge = orig_edges[new_edges[e].old_edge];
                    if vm[edge[0]] == i { edge[1] } else { edge[0] }
                };
                if approximate {
                    let mut k = 1;
                    while k + 1 < glen {
                        move_nor += co[other_end(group.edges[k])] - co[i];
                        k += 1;
                    }
                    if k == 1 {
                        disable_fix = true;
                    } else {
                        let (unit, length) = normalize(move_nor);
                        move_nor = unit;
                        disable_fix = length == 0.0;
                    }
                }
                if !disable_fix {
                    let (first, last) = (group.edges[0], group.edges[glen - 1]);
                    let e0 = co[other_end(first)] - co[i];
                    let e1 = co[other_end(last)] - co[i];
                    let constraint = if s.boundary_mode == BOUNDARY_FLAT {
                        normalize(e0.cross(e1)).0
                    } else {
                        let normal_of = |e: usize| {
                            let side = new_edges[e].faces[0].unwrap_or(0);
                            if side & 1 != 0 { -face_nors[side / 2] } else { face_nors[side / 2] }
                        };
                        let n0 = normalize(e0.cross(normal_of(first))).0;
                        let n1 = normalize(normal_of(last).cross(e1)).0;
                        normalize(n0 + n1).0
                    };
                    let d = constraint.dot(move_nor);
                    if d.abs() > 0.1 {
                        move_nor *= constraint.dot(nor) / d;
                        nor -= move_nor;
                    }
                }
                let mut scalar = 1.0;
                if use_weights && !do_flat_faces {
                    scalar = s.offset_fac_vg + vertex_weight(i) * offset_fac_vg_inv;
                }
                if do_clamp {
                    let least = group
                        .edges
                        .iter()
                        .map(|&e| lengths[new_edges[e].old_edge])
                        .fold(f32::INFINITY, f32::min);
                    if do_angle_clamp {
                        if glen > 2 {
                            let angle = group.edges.iter().map(|&e| new_edges[e].angle).fold(0.5 * PI, f32::max);
                            let cos = (angle * 0.5).cos();
                            if cos > 0.0 {
                                let max_off = least * 0.5 / cos;
                                if max_off < clamp_offset * 0.5 {
                                    scalar *= max_off / clamp_offset * 2.0;
                                }
                            }
                        }
                    } else if least < clamp_offset {
                        scalar *= least / clamp_offset;
                    }
                }
                nor * scalar + co[i]
            };
            groups[g].co = position;
        }
    }

    // Edges between singularities are shared.
    let canonical = |i: usize| -> Option<usize> {
        let list = edge_list[i];
        (list != NONE && (do_shell || edge_adj_len[i] == 1) && list_owner[list] == i).then_some(list)
    };
    let both_singular = |n: &NewEdge, groups: &[EdgeGroup]| {
        n.groups.iter().all(|&g| g != NONE && groups[g].is_singularity)
    };
    let pair_of = |n: &NewEdge, groups: &[EdgeGroup]| {
        let [a, b] = n.groups.map(|g| groups[g].new_vert);
        [a.min(b), a.max(b)]
    };
    let mut singular: Vec<[u32; 2]> = Vec::new();
    if has_singularities {
        for i in 0..edges_num {
            let Some(list) = canonical(i) else { continue };
            for &n in &lists[list] {
                if both_singular(&new_edges[n], &groups) {
                    let pair = pair_of(&new_edges[n], &groups);
                    if !singular.contains(&pair) {
                        singular.push(pair);
                    }
                }
            }
        }
    }

    let positions_count = new_verts_num as usize;
    let mut out = Output {
        edges: vec![[0; 2]; singular.len()],
        sources: Sources { point: vec![0; positions_count], edge: vec![0; singular.len()], ..Sources::default() },
        face_offsets: Vec::new(),
        corner_verts: Vec::new(),
        corner_edges: Vec::new(),
        materials: Vec::new(),
        crease: vec![0.0; singular.len()],
        bevel: vec![0.0; singular.len()],
        shell_verts: vec![false; positions_count],
        rim_verts: vec![false; positions_count],
    };
    let mut positions = vec![[0.0f32; 3]; positions_count];
    for i in 0..verts_num {
        for g in vert_groups[i].clone() {
            let v = groups[g].new_vert;
            if v != EMPTY {
                out.sources.point[v as usize] = i;
                positions[v as usize] = groups[g].co.to_array();
            }
        }
    }

    for i in 0..edges_num {
        let Some(list) = canonical(i) else { continue };
        for &n in &lists[list] {
            let edge = &new_edges[n];
            if edge.new_edge == EMPTY || edge.groups.contains(&NONE) {
                continue;
            }
            let [v1, v2] = edge.groups.map(|g| groups[g].new_vert);
            let shared = (!singular.is_empty() && both_singular(edge, &groups))
                .then(|| singular.iter().position(|&p| p == pair_of(edge, &groups)))
                .flatten();
            let insert = shared.unwrap_or_else(|| {
                out.edges.push([0; 2]);
                out.sources.edge.push(0);
                out.crease.push(0.0);
                out.bevel.push(0.0);
                out.edges.len() - 1
            });
            out.sources.edge[insert] = i;
            out.edges[insert] = [v1 as i32, v2 as i32];
            out.crease[insert] = edge_crease.map_or(0.0, |c| c[edge.old_edge]);
            let mut weight = edge_bweight.as_ref().map_or(0.0, |w| w[edge.old_edge]);
            if s.bevel_convex != 0.0 && edge.faces[1].is_some() {
                let add = if edge.angle > PI + f32::EPSILON {
                    s.bevel_convex.clamp(0.0, 1.0)
                } else if edge.angle < PI - f32::EPSILON {
                    s.bevel_convex.clamp(-1.0, 0.0)
                } else {
                    0.0
                };
                weight = (weight + add).clamp(0.0, 1.0);
            }
            out.bevel[insert] = weight;
            new_edges[n].new_edge = insert as u32;
        }
    }

    let material = |face: usize| i64::from(mesh.material_indices.get(face).copied().unwrap_or(0));

    // Rim faces around split or open vertices.
    for i in 0..verts_num {
        let range = vert_groups[i].clone();
        let mv_crease = vert_crease.map_or(0.0, |c| c[i]);
        let mv_bweight = vert_bweight.as_ref().map_or(0.0, |w| w[i]);
        let mut next_group = range.start;
        let mut count = 0usize;
        let mut last: Option<(usize, f32, f32)> = None;
        let mut first: Option<(usize, f32, f32)> = None;
        for g in range.clone() {
            let group = &groups[g];
            if (do_rim && !group.is_orig_closed) || (do_shell && group.split != 0) {
                let glen = group.edges.len();
                ensure!(glen >= 2, "solidify edge group is too short");
                let mut max_crease = 0.0f32;
                let mut max_bweight = 0.0f32;
                if glen == 2 {
                    if let Some(crease) = edge_crease {
                        max_crease = crease[new_edges[group.edges[0]].old_edge]
                            .min(crease[new_edges[group.edges[1]].old_edge]);
                    }
                } else {
                    for &e in &group.edges[1..glen - 1] {
                        let edge = &new_edges[e];
                        if let Some(crease) = edge_crease {
                            max_crease = max_crease.max(crease[edge.old_edge]);
                        }
                        if edge.new_edge != EMPTY {
                            max_bweight = max_bweight.max(out.bevel[edge.new_edge as usize]);
                        }
                    }
                }
                let open = edge_bweight.as_ref().map_or(0.0, |w| {
                    w[new_edges[group.edges[0]].old_edge].min(w[new_edges[group.edges[glen - 1]].old_edge])
                });
                if open > 0.0 {
                    max_bweight = max_bweight.min(open);
                } else if s.bevel_convex < 0.0 {
                    max_bweight = 0.0;
                }
                match last {
                    None => first = Some((g, max_crease, max_bweight)),
                    Some((previous, crease, bweight)) => {
                        groups[previous].open_face_edge = out.edges.len() as u32;
                        out.sources.edge.push(new_edges[groups[previous].edges[0]].old_edge);
                        out.edges.push([groups[previous].new_vert as i32, groups[g].new_vert as i32]);
                        out.crease.push(mv_crease.max(crease.min(max_crease)));
                        out.bevel.push(mv_bweight.max(bweight.min(max_bweight)));
                    }
                }
                last = Some((g, max_crease, max_bweight));
                count += 1;
            }
            if g + 1 < range.end && groups[g].topo_group == groups[g + 1].topo_group {
                continue;
            }
            if let (2, Some((previous, ..))) = (count, last) {
                groups[previous].open_face_edge = (out.edges.len() - 1) as u32;
            }
            if count > 2
                && let (Some((previous, crease, bweight)), Some((head, head_crease, head_bweight))) =
                    (last, first)
            {
                out.sources.edge.push(new_edges[groups[previous].edges[0]].old_edge);
                groups[previous].open_face_edge = out.edges.len() as u32;
                out.edges.push([groups[previous].new_vert as i32, groups[head].new_vert as i32]);
                out.crease.push(mv_crease.max(crease.min(head_crease)));
                out.bevel.push(mv_bweight.max(bweight.min(head_bweight)));

                // The material is the most common one around the vertex.
                let (mut best_material, mut best_face, mut best_count) = (0i64, 0usize, 0u32);
                for l in 0..s.mat_count {
                    let (mut matches, mut face, mut seen) = (0u32, 0usize, 0usize);
                    for g3 in next_group..range.end {
                        if seen >= count {
                            break;
                        }
                        let g3 = &groups[g3];
                        if (do_rim && !g3.is_orig_closed) || (do_shell && g3.split != 0) {
                            let head_side = new_edges[g3.edges[0]].faces[0].unwrap_or(0);
                            if material(head_side / 2) == l {
                                face = head_side / 2;
                                matches += 1;
                            }
                            let tail = &new_edges[g3.edges[g3.edges.len() - 1]];
                            match tail.faces {
                                [_, Some(side)] if material(side / 2) == l => {
                                    face = side / 2;
                                    matches += 1;
                                }
                                [Some(side), None] if material(side / 2) == l => {
                                    face = side / 2;
                                    matches += 1;
                                }
                                _ => {}
                            }
                            seen += 1;
                        }
                    }
                    if matches > best_count {
                        best_material = l;
                        best_face = face;
                        best_count = matches;
                    }
                }
                let offset = if groups[g].is_orig_closed || !do_rim { 0 } else { mat_ofs_rim };
                out.face(best_face, best_material + offset, mat_max);

                let mut corners = Vec::with_capacity(count);
                while next_group < range.end && corners.len() < count {
                    let g2 = &groups[next_group];
                    if (do_rim && !g2.is_orig_closed) || (do_shell && g2.split != 0) {
                        let side = new_edges[g2.edges[0]].faces[0].unwrap_or(0);
                        let corner = face_range[side / 2]
                            .clone()
                            .find(|&c| vm[corner_vert[c]] == i)
                            .context("solidify rim corner is missing")?;
                        corners.push(corner);
                    }
                    next_group += 1;
                }
                ensure!(corners.len() == count, "solidify rim groups are inconsistent");
                let edge_end = out.edges.len();
                if !do_flip {
                    for (k, &corner) in corners.iter().enumerate() {
                        let edge = edge_end - count + k;
                        out.corner(corner, out.edges[edge][0] as u32, edge as u32);
                    }
                } else {
                    for k in 1..=count {
                        let edge = edge_end - k;
                        out.corner(corners[count - k], out.edges[edge][1] as u32, edge as u32);
                    }
                }
            }
            count = 0;
            last = None;
            first = None;
        }
    }

    // Rim faces along boundary edges.
    if do_rim {
        for i in 0..edges_num {
            let list = edge_list[i];
            if edge_adj_len[i] != 1 || list == NONE || lists[list].len() < 2 {
                continue;
            }
            let (edge1, edge2) = (&new_edges[lists[list][0]], &new_edges[lists[list][1]]);
            if edge1.old_edge != i
                || edge1.groups.contains(&NONE)
                || edge2.groups.contains(&NONE)
                || edge1.new_edge == EMPTY
                || edge2.new_edge == EMPTY
            {
                continue;
            }
            let singular_end =
                |end: usize| groups[edge1.groups[end]].is_singularity && groups[edge2.groups[end]].is_singularity;
            let (v1_singular, v2_singular) = (singular_end(0), singular_end(1));
            if v1_singular && v2_singular {
                continue;
            }
            let face = edge1.faces[0].context("solidify boundary edge without a face")? / 2;
            out.face(face, material(face) + mat_ofs_rim, mat_max);
            let old = orig_edges[edge1.old_edge].map(|v| vm[v]);
            let (mut loop1, mut loop2) = (None, None);
            for c in face_range[face].clone() {
                let vert = vm[corner_vert[c]];
                if vert == old[0] {
                    loop1 = Some(c);
                } else if vert == old[1] {
                    loop2 = Some(c);
                }
            }
            let (loop1, loop2) = loop1.zip(loop2).context("solidify boundary corners are missing")?;
            let (new1, new2) = (edge1.new_edge as usize, edge2.new_edge as usize);
            let (ends1, ends2) = (out.edges[new1].map(|v| v as u32), out.edges[new2].map(|v| v as u32));
            // The open edge at one end of the boundary edge, checked against
            // the other side's vertex.
            let open = |own: &NewEdge, other: &NewEdge, end: usize, vert: u32, edges: &[[i32; 2]]| -> Result<u32> {
                let own_edge = groups[own.groups[end]].open_face_edge;
                match edges.get(own_edge as usize) {
                    Some(ends) if ends.contains(&(vert as i32)) => Ok(own_edge),
                    _ => {
                        let edge = groups[other.groups[end]].open_face_edge;
                        ensure!((edge as usize) < edges.len(), "solidify open edge is missing");
                        Ok(edge)
                    }
                }
            };
            let rim = &mut out.rim_verts;
            let mut mark = |v: u32| rim[v as usize] = true;
            let mut ring: Vec<(usize, u32, u32)> = Vec::with_capacity(4);
            if !do_flip {
                mark(ends1[0]);
                ring.push((loop1, ends1[0], new1 as u32));
                if !v2_singular {
                    mark(ends1[1]);
                    let edge = open(edge1, edge2, 1, ends2[1], &out.edges)?;
                    ring.push((loop2, ends1[1], edge));
                }
                mark(ends2[1]);
                ring.push((loop2, ends2[1], new2 as u32));
                if !v1_singular {
                    mark(ends2[0]);
                    let edge = open(edge2, edge1, 0, ends1[0], &out.edges)?;
                    ring.push((loop1, ends2[0], edge));
                }
            } else {
                if !v1_singular {
                    mark(ends1[0]);
                    let edge = open(edge1, edge2, 0, ends2[0], &out.edges)?;
                    ring.push((loop1, ends1[0], edge));
                }
                mark(ends2[0]);
                ring.push((loop1, ends2[0], new2 as u32));
                if !v2_singular {
                    mark(ends2[1]);
                    let edge = open(edge2, edge1, 1, ends1[1], &out.edges)?;
                    ring.push((loop2, ends2[1], edge));
                }
                mark(ends1[1]);
                ring.push((loop2, ends1[1], new1 as u32));
            }
            for (source, vert, edge) in ring {
                out.corner(source, vert, edge);
            }
        }
    }

    // Shell faces.
    if do_shell {
        let mut loops = vec![0usize; largest * 2];
        let mut verts = vec![0u32; largest * 2];
        let mut edges = vec![0u32; largest * 2];
        for side in 0..faces_num * 2 {
            let face = side / 2;
            let reversed = side & 1 != 0;
            let range = face_range[face].clone();
            let links = &link[side_start[side]..side_start[side] + range.len()];
            let usable = |n: usize| {
                n != NONE && new_edges[n].new_edge != EMPTY && !new_edges[n].groups.contains(&NONE)
            };
            let mut total = range.len();
            while total > 0 && !usable(links[total - 1]) {
                total -= 1;
            }
            if total == 0 {
                continue;
            }
            let mut prior = links[total - 1];
            let mut prior_flip = usize::from(
                vm[orig_edges[new_edges[prior].old_edge][0]] == vm[corner_vert[range.start + total - 1]],
            );
            let (mut k, mut valid) = (0, 0);
            for j in 0..total {
                let n = links[j];
                if !usable(n) {
                    continue;
                }
                valid += 1;
                let edge = &new_edges[n];
                let flip = usize::from(vm[orig_edges[edge.old_edge][1]] == vm[corner_vert[range.start + j]]);
                let v1 = groups[edge.groups[flip]].new_vert;
                let v2 = groups[edge.groups[1 - flip]].new_vert;
                if k == 0 || verts[k - 1] != v1 {
                    loops[k] = range.start + j;
                    edges[k] = if reversed {
                        groups[new_edges[prior].groups[prior_flip]].open_face_edge
                    } else {
                        groups[edge.groups[flip]].open_face_edge
                    };
                    verts[k] = v1;
                    k += 1;
                }
                prior = n;
                prior_flip = 1 - flip;
                if j < total - 1 || verts[0] != v2 {
                    loops[k] = range.start + (j + 1) % total;
                    edges[k] = edge.new_edge;
                    verts[k] = v2;
                    k += 1;
                } else {
                    edges[0] = edge.new_edge;
                }
            }
            if k <= 2 || valid <= 2 {
                continue;
            }
            let flipped = reversed != do_flip;
            out.face(face, material(face) + if flipped { mat_ofs } else { 0 }, mat_max);
            if flipped {
                for l in (0..k).rev() {
                    out.shell_verts[verts[l] as usize] = true;
                    out.corner(loops[l], verts[l], edges[l]);
                }
            } else {
                let mut l = k - 1;
                for next in 0..k {
                    out.corner(loops[l], verts[l], edges[next]);
                    l = next;
                }
            }
        }
    }
    ensure!(
        out.corner_edges.iter().all(|&e| (e as u32 as usize) < out.edges.len()),
        "solidify face edge is missing"
    );
    out.face_offsets.push(out.corner_verts.len() as i32);
    let crease_result = edge_crease.is_some() || vert_crease.is_some();
    Ok(finish(mesh, positions, out, Finish {
        crease: crease_result,
        drop_vert_crease: crease_result && do_rim,
        bevel: edge_bweight.is_some() || s.bevel_convex != 0.0 || vert_bweight.is_some(),
        shell_group,
        rim_group,
    }))
}

pub(super) struct Finish {
    pub(super) crease: bool,
    pub(super) drop_vert_crease: bool,
    pub(super) bevel: bool,
    pub(super) shell_group: Option<u32>,
    pub(super) rim_group: Option<u32>,
}

/// Gather the columns of the source elements each output element copies.
fn gather<T: Copy + Default>(column: &[T], map: &[usize], len: usize) -> Vec<T> {
    if column.len() != len {
        return Vec::new();
    }
    map.iter().map(|&i| column.get(i).copied().unwrap_or_default()).collect()
}

pub(super) fn finish(mesh: &Mesh, positions: Vec<[f32; 3]>, out: Output, finish: Finish) -> Mesh {
    let Sources { point, edge, face, corner } = &out.sources;
    let [verts, edges, faces, corners] =
        [mesh.positions.len(), mesh.edges.len(), mesh.face_count(), mesh.corner_verts.len()];
    let count = |domain: MeshDomain| match domain {
        MeshDomain::Point => Some((point, verts)),
        MeshDomain::Edge => Some((edge, edges)),
        MeshDomain::Face => Some((face, faces)),
        MeshDomain::Corner => Some((corner, corners)),
        MeshDomain::Other => None,
    };
    let float2 = |attr: &Float2Attribute| {
        let values = match count(attr.domain) {
            Some((map, len)) => gather(&attr.values, map, len).into(),
            None => attr.values.clone(),
        };
        Float2Attribute { name: attr.name.clone(), domain: attr.domain, values }
    };
    let mut weights: Vec<Vec<(u32, f32)>> = if mesh.weights.is_empty() {
        Vec::new()
    } else {
        point.iter().map(|&v| mesh.weights.get(v).unwrap_or_default().to_vec()).collect()
    };
    for (group, marked) in [(finish.shell_group, &out.shell_verts), (finish.rim_group, &out.rim_verts)] {
        let Some(group) = group else { continue };
        weights.resize(positions.len(), Vec::new());
        for (row, _) in weights.iter_mut().zip(marked).filter(|(_, marked)| **marked) {
            match row.iter_mut().find(|w| w.0 == group) {
                Some(w) => w.1 = 1.0,
                None => row.push((group, 1.0)),
            }
        }
    }
    let custom_normals = match &mesh.custom_normals {
        Some(CustomNormals::Encoded(domain, pairs)) => count(*domain)
            .map(|(map, len)| CustomNormals::Encoded(*domain, gather(pairs, map, len)))
            .filter(|n| !matches!(n, CustomNormals::Encoded(_, v) if v.is_empty())),
        _ => None,
    };
    let mut layers: Vec<AttributeLayer> = mesh
        .layers
        .iter()
        .filter(|layer| !(finish.drop_vert_crease && layer.name == "crease_vert"))
        .map(|layer| match count(layer.domain) {
            Some((map, _)) => layer.gather(map),
            None => layer.clone(),
        })
        .collect();
    let mut set = |layer: AttributeLayer| match layers.iter_mut().find(|l| l.name == layer.name) {
        Some(existing) => *existing = layer,
        None => layers.push(layer),
    };
    if finish.bevel {
        set(AttributeLayer::from_floats("bevel_weight_edge", MeshDomain::Edge, &out.bevel));
    }
    if finish.crease {
        set(AttributeLayer::from_floats("crease_edge", MeshDomain::Edge, &out.crease));
    }
    Mesh {
        old: mesh.old,
        name: mesh.name.clone(),
        positions: positions.into(),
        uvs: gather(&mesh.uvs, corner, corners).into(),
        uv_maps: mesh.uv_maps.iter().map(float2).collect(),
        float2_attributes: mesh.float2_attributes.iter().map(float2).collect(),
        material_indices: out.materials.into(),
        evaluated_material_slots: mesh.evaluated_material_slots.clone(),
        sharp_face: gather(&mesh.sharp_face, face, faces).into(),
        sharp_edge: gather(&mesh.sharp_edge, edge, edges).into(),
        crease_edges: (if finish.crease { out.crease } else { Vec::new() }).into(),
        crease_vertices: (if finish.drop_vert_crease {
            Vec::new()
        } else {
            gather(&mesh.crease_vertices, point, verts)
        }).into(),
        vertex_groups: mesh.vertex_groups.clone(),
        weights: weights.into(),
        custom_normals,
        normals: Default::default(),
        colors: mesh
            .colors
            .iter()
            .map(|color| ColorAttribute {
                name: color.name.clone(),
                domain: color.domain,
                values: match count(color.domain) {
                    Some((map, len)) => gather(&color.values, map, len),
                    None => color.values.clone(),
                },
            })
            .collect(),
        layers,
        edges: out.edges.into(),
        corner_verts: out.corner_verts.into(),
        corner_edges: out.corner_edges.into(),
        face_offsets: out.face_offsets.into(),
    }
}
