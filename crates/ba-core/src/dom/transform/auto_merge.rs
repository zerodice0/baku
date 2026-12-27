use super::super::{Handle, NativeEngine, Result};
use super::super::geom::bvh::{BoxBvh, segment_segment_closest};
use crate::bmesh::{EditSelection, Mesh, attrs::AttrElem};
use glam::{DVec3, Vec2, Vec3};

#[derive(Clone, Copy)]
enum Endpoint {
    Vert(usize),
    Edge(usize, f64),
}

struct OverlapLeaf {
    id: usize,
    min: Vec3,
    max: Vec3,
}

/// Blender's k-DOP balance partitions the leaves by upper bound, not centroid.
fn partition_leaves(leaves: &mut [OverlapLeaf], mut lo: usize, mut hi: usize, nth: usize, axis: usize) {
    while hi - lo > 3 {
        let [a, b, c] = [lo, (lo + hi) / 2, hi - 1].map(|i| leaves[i].max[axis]);
        let pivot = a.max(b).min(a.min(b).max(c));
        let (mut i, mut j) = (lo, hi);
        loop {
            while leaves[i].max[axis] < pivot { i += 1; }
            j -= 1;
            while pivot < leaves[j].max[axis] { j -= 1; }
            if i >= j { break; }
            leaves.swap(i, j);
            i += 1;
        }
        if i <= nth { lo = i; } else { hi = i; }
    }
    for i in lo + 1..hi {
        let mut j = i;
        while j > lo && leaves[j].max[axis] < leaves[j - 1].max[axis] {
            leaves.swap(j, j - 1);
            j -= 1;
        }
    }
}

struct OverlapLayout {
    count: usize,
    width: usize,
    partial: usize,
}

impl OverlapLayout {
    fn boundary(&self, width: usize, node: usize) -> usize {
        let index = width * node;
        if index <= self.partial { index }
        else if width < 4 { self.partial }
        else { self.count - (self.width / width - node) * (width / 4) }
    }

    fn balance(&self, leaves: &mut [OverlapLeaf], width: usize, node: usize) {
        let lo = self.boundary(width, node);
        let hi = self.boundary(width, node + 1);
        if hi - lo <= 1 { return; }
        let (min, max) = leaves[lo..hi].iter().fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(min, max), leaf| (min.min(leaf.min), max.max(leaf.max)));
        let extent = max - min;
        let axis = if extent.x > extent.y && extent.x > extent.z { 0 }
            else if extent.y > extent.z { 1 } else { 2 };
        let next = width / 4;
        let base = node * 4;
        let boundaries: [usize; 5] = std::array::from_fn(|i| self.boundary(next, base + i));
        for pair in boundaries.windows(2).take(3) {
            if pair[0] >= hi { break; }
            partition_leaves(leaves, pair[0], hi, pair[1], axis);
        }
        for (child, &start) in boundaries[..4].iter().enumerate() {
            if start >= hi { break; }
            self.balance(leaves, next, base + child);
        }
    }

    fn rank(leaves: &mut [OverlapLeaf], ranks: &mut [[usize; 2]]) {
        let count = leaves.len();
        if count == 0 { return; }
        if count == 1 {
            ranks[leaves[0].id] = [0, 0];
            return;
        }
        let mut width = 4;
        while width < count { width *= 4; }
        let rest = count - width / 4;
        let layout = Self { count, width, partial: rest + rest.div_ceil(3) };
        layout.balance(leaves, width, 0);
        let ends = [1, 2, 3].map(|i| layout.boundary(width / 4, i));
        for (i, leaf) in leaves.iter().enumerate() {
            // Blender's release build puts every small-tree callback in bucket zero.
            let bucket = if count > 1024 { ends.partition_point(|&end| end <= i) } else { 0 };
            ranks[leaf.id] = [bucket, i];
        }
    }
}

fn overlap_ranks(
    count: usize, threshold: f32, bounds: impl Iterator<Item = (usize, bool, Vec3, Vec3)>,
) -> Vec<[usize; 2]> {
    let mut groups = [Vec::new(), Vec::new()];
    let pad = Vec3::splat((threshold * 0.5).max(f32::EPSILON));
    for (id, active, a, b) in bounds {
        groups[usize::from(active)].push(OverlapLeaf { id, min: a.min(b) - pad, max: a.max(b) + pad });
    }
    let mut ranks = vec![[0, 0]; count];
    for group in &mut groups { OverlapLayout::rank(group, &mut ranks); }
    ranks
}

fn order_intersections(
    pairs: &mut [[Endpoint; 2]], edge_active: impl Fn(usize) -> bool, active: &[bool],
    edges: &[[usize; 2]], hidden: &[Vec<i32>; 3], point: impl Fn(usize) -> DVec3, threshold: f32,
) {
    if pairs.len() < 2 { return; }
    let limit = f64::from(threshold).powi(2);
    let edge_ranks = overlap_ranks(edges.len(), threshold,
        edges.iter().enumerate().filter_map(|(i, &[u, v])| {
            let (a, b) = (point(u), point(v));
            (hidden[1][i] == 0 && a.distance_squared(b) > limit)
                .then(|| (i, edge_active(i), a.as_vec3(), b.as_vec3()))
        }));
    let vertex_ranks = if pairs.iter().any(|p| matches!(p[1], Endpoint::Vert(_))) {
        overlap_ranks(active.len(), threshold, active.iter().enumerate().filter_map(|(i, &selected)| {
            (selected || hidden[0][i] == 0).then(|| {
                let p = point(i).as_vec3();
                (i, selected, p, p)
            })
        }))
    } else { Vec::new() };
    pairs.sort_unstable_by_key(|&[first, second]| {
        let Endpoint::Edge(a, _) = first else { unreachable!() };
        let [bucket, rank] = edge_ranks[a];
        // Overlap traverses source-tree leaves first, then the other tree.
        let (stage, other_rank) = match second {
            Endpoint::Edge(b, _) => (usize::from(!edge_active(a)), edge_ranks[b][1]),
            Endpoint::Vert(b) => (
                if !edge_active(a) { 4 } else if active[b] { 2 } else { 3 },
                vertex_ranks[b][1],
            ),
        };
        (bucket, stage, rank, other_rank)
    });
}


fn root(map: &mut [usize], mut i: usize) -> usize {
    while map[i] != i {
        map[i] = map[map[i]];
        i = map[i];
    }
    i
}

/// `BM_edge_split` never copies selection to the vertex and edge it creates.
fn deselect_split(mesh: &mut Mesh, from: usize, vert: usize) {
    for layer in mesh.attrs.point_attrs.iter_mut().filter(|a| a.name == ".select_vert") {
        layer.values[vert] = AttrElem::Bool(false);
    }
    for layer in mesh.attrs.edge_attrs.iter_mut().filter(|a| a.name == ".select_edge") {
        layer.values.insert([from.min(vert), from.max(vert)], AttrElem::Bool(false));
    }
}

fn edge_key([a, b]: [usize; 2]) -> [usize; 2] { [a.min(b), a.max(b)] }

fn split_face_networks(mesh: &mut Mesh, other: &[Option<usize>], active: &[bool], hidden: &[i32], threshold: f32) {
    use std::collections::HashSet;
    let uses = mesh.edit_edge_uses();
    let mut edges = mesh.edges.iter().copied().map(edge_key).collect::<HashSet<_>>();
    let mut incident = vec![Vec::new(); mesh.positions.len()];
    let mut faces = vec![Vec::new(); mesh.positions.len()];
    let mut wire = Vec::with_capacity(mesh.edges.len());
    let mut tested = Vec::with_capacity(mesh.edges.len());
    for (i, &[a, b]) in mesh.edges.iter().enumerate() {
        incident[a].push(i);
        incident[b].push(i);
        wire.push(!uses.contains_key(&edge_key([a, b])));
        tested.push(hidden.get(i).is_some_and(|&x| x != 0));
    }
    for (i, face) in mesh.faces.iter().enumerate() {
        for c in &face.corners { faces[c.vertex].push(i); }
    }
    let shares_face = |faces: &[Vec<usize>], a: usize, b: usize| -> bool {
        faces[a].iter().any(|i| faces[b].contains(i))
    };
    let mut path = Vec::new();
    let mut net = Vec::new();
    let mut path_edges = Vec::new();
    for start in 0..mesh.edges.len() {
        if tested[start] { continue; }
        let [a, b] = mesh.edges[start];
        let (a, mut end) = if other[a].is_some() { (a, b) }
            else if other[b].is_some() { (b, a) } else { continue; };
        tested[start] = true;
        let a_dest = other[a].unwrap();
        if shares_face(&faces, a, a_dest) { continue; }
        path.clear();
        path.push(a);
        path_edges.clear();
        let mut edge = start;
        loop {
            let b_dest = other[end].unwrap_or(end);
            if (b_dest != end && shares_face(&faces, end, b_dest)) || a_dest == b_dest
                || path_edges.is_empty() && edges.contains(&edge_key([a_dest, b_dest]))
            {
                break;
            }
            path_edges.push(edge);
            path.push(end);
            let face = faces[a_dest].iter().copied().filter(|f| faces[b_dest].contains(f))
                .filter_map(|f| {
                    if path.len() == 2 {
                        return chord_inside(mesh, f, a_dest, b_dest).then_some((f, 0.));
                    }
                    network_face_score(mesh, f, a_dest, b_dest, &path[1..path.len() - 1], threshold)
                        .map(|score| (f, score))
                }).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(f, _)| f);
            if let Some(f) = face {
                path[0] = a_dest;
                *path.last_mut().unwrap() = b_dest;
                net.clear();
                net.extend(path.windows(2).map(|w| [w[0], w[1]]));
                let old_faces = mesh.faces.len();
                let old_verts = mesh.faces[f].corners.iter().map(|c| c.vertex).collect::<Vec<_>>();
                if mesh.split_face_edge_net_rooted(f, &net) != 0 {
                    for v in old_verts { faces[v].retain(|&i| i != f); }
                    for i in std::iter::once(f).chain(old_faces..mesh.faces.len()) {
                        for c in &mesh.faces[i].corners { faces[c.vertex].push(i); }
                    }
                    for (&source, &target) in path_edges.iter().zip(&net) {
                        let key = edge_key(target);
                        if edges.insert(key) {
                            let original = edge_key(mesh.edges[source]);
                            for attr in &mut mesh.attrs.edge_attrs {
                                if let Some(value) = attr.values.get(&original).cloned() {
                                    attr.values.insert(key, value);
                                }
                            }
                            mesh.edges.push(target);
                        } else if edge_key(mesh.edges[source]) == key {
                            wire[source] = false;
                        }
                    }
                }
                break;
            }
            let row = &incident[end];
            let pivot = row.iter().position(|&i| i == edge).unwrap();
            let next = row.iter().cycle().skip(pivot + 1).take(row.len() - 1).copied().find(|&i| {
                let [a, b] = mesh.edges[i];
                !path_edges.contains(&i) && if wire[i] { wire[edge] }
                    else { !tested[i] && (active[a] || active[b]) }
            });
            let Some(next) = next else { break; };
            if !wire[next] { tested[next] = true; }
            let [p, q] = mesh.edges[next];
            end = if p == end { q } else { p };
            if end == a { break; }
            edge = next;
        }
    }
}

fn network_face_score(mesh: &Mesh, index: usize, a: usize, b: usize, path: &[usize], threshold: f32) -> Option<f32> {
    let face = &mesh.faces[index];
    let normal = face.area(&mesh.positions).normalize_or_zero();
    let axis = (0..3).max_by(|&a, &b| normal[a].abs().total_cmp(&normal[b].abs())).unwrap();
    let project = |v: usize| Vec2::new(mesh.positions[v][(axis + 1) % 3], mesh.positions[v][(axis + 2) % 3]);
    let inside = |p: Vec2| face.pairs().fold(false, |inside, (a, b)| {
        let (a, b) = (project(a.vertex), project(b.vertex));
        inside ^ ((a.y > p.y) != (b.y > p.y) && p.x < a.x + (b.x - a.x) * (p.y - a.y) / (b.y - a.y))
    });
    if !path.iter().all(|&v| inside(project(v))) { return None; }
    let range = |values: &mut dyn Iterator<Item = usize>| {
        let (lo, hi) = values.map(|v| normal.dot(mesh.positions[v]))
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), x| (lo.min(x), hi.max(x)));
        hi - lo
    };
    let score = range(&mut [a, b].into_iter().chain(path.iter().copied()));
    let slack = range(&mut face.corners.iter().map(|c| c.vertex)) + 2. * threshold;
    (score <= slack).then_some(score)
}

fn chord_inside(mesh: &Mesh, face: usize, a: usize, b: usize) -> bool {
    let face = &mesh.faces[face];
    let normal = face.area(&mesh.positions).abs();
    let axis = (0..3).max_by(|&a, &b| normal[a].total_cmp(&normal[b])).unwrap();
    let project = |i: usize| Vec2::new(mesh.positions[i][(axis + 1) % 3], mesh.positions[i][(axis + 2) % 3]);
    let (p, q) = (project(a), project(b));
    let test = (p + q) * 0.5;
    let mut inside = false;
    for (c, d) in face.pairs() {
        let (u, v) = (project(c.vertex), project(d.vertex));
        if (u.y > test.y) != (v.y > test.y)
            && test.x < u.x + (v.x - u.x) * (test.y - u.y) / (v.y - u.y)
        {
            inside = !inside;
        }
        let det = (q - p).perp_dot(v - u);
        if det.abs() > f32::EPSILON {
            let t = (u - p).perp_dot(v - u) / det;
            let s = (u - p).perp_dot(q - p) / det;
            if t > f32::EPSILON && t < 1. - f32::EPSILON && (0. ..=1.).contains(&s) { return false; }
        }
    }
    inside
}

impl NativeEngine {
    pub fn transform_mesh_automerge(&mut self, object: Handle, threshold: f32, split: bool, mirrored: &[usize]) -> Result<()> {
        if threshold < 0. || !threshold.is_finite() { return Ok(()); }
        let Some(handle) = self.ptr(object, "data")? else { return Ok(()); };
        let mut mesh = self.bmesh_read(object)?;
        let state = self.mesh_edit_selection(object)?;
        let mut active = state.flags[0].iter().map(|&s| s != 0).collect::<Vec<_>>();
        for &i in mirrored { active[i] = true; }
        if !active.iter().any(|&a| a) { return Ok(()); }
        let shape = self.edit_transform_shape_coordinates(object, handle)?;
        let point = |mesh: &crate::bmesh::Mesh, i: usize| {
            shape.as_ref().map_or_else(|| mesh.positions[i].as_dvec3(), |coords| {
                DVec3::from_array(coords.as_chunks::<3>().0[i].map(f64::from))
            })
        };
        let dist = f64::from(threshold);
        let limit = dist * dist;
        let pad = DVec3::splat(dist);
        let points = BoxBvh::build((0..mesh.positions.len()).map(|i| {
            let p = point(&mesh, i).to_array(); (p, p)
        }));
        let mut pairs = Vec::new();
        let mut candidates = Vec::new();
        for (i, &selected) in active.iter().enumerate() {
            if !selected { continue; }
            let p = point(&mesh, i);
            points.overlap_candidates(((p - pad).to_array(), (p + pad).to_array()), &mut candidates);
            for j in candidates.drain(..) {
                if j == i || state.hidden[0][j] != 0 || active[j] && (!split || j <= i) { continue; }
                // The first of a pair is welded into the second: still vertices into moved
                // ones, and of two moved vertices the earlier into the later.
                if p.distance_squared(point(&mesh, j)) <= limit {
                    let ends = if active[j] { [i, j] } else { [j, i] };
                    pairs.push(ends.map(Endpoint::Vert));
                }
            }
        }
        if split {
            let first_edge_pair = pairs.len();
            let segment = |i: usize| mesh.edges[i].map(|v| point(&mesh, v));
            let edges = BoxBvh::build((0..mesh.edges.len()).map(|i| {
                let [a, b] = segment(i);
                (a.min(b).to_array(), a.max(b).to_array())
            }));
            let edge_active = |i: usize| mesh.edges[i].iter().any(|&v| active[v]);
            let parameter = |p: DVec3, a: DVec3, b: DVec3| (p - a).dot(b - a) / a.distance_squared(b);
            let interior = |t: f64, len2: f64| t > 0. && t < 1. && t.min(1. - t).powi(2) * len2 >= limit;
            for (i, &[v, w]) in mesh.edges.iter().enumerate() {
                if state.hidden[1][i] != 0 { continue; }
                let [a, b] = segment(i);
                let len2 = a.distance_squared(b);
                if len2 <= limit { continue; }
                let bounds = ((a.min(b) - pad).to_array(), (a.max(b) + pad).to_array());
                points.overlap_candidates(bounds, &mut candidates);
                for j in candidates.drain(..) {
                    if j == v || j == w || state.hidden[0][j] != 0 || !active[j] && !edge_active(i) { continue; }
                    let p = point(&mesh, j);
                    let u = parameter(p, a, b);
                    if interior(u, len2) && p.distance_squared(a.lerp(b, u)) <= limit {
                        pairs.push([Endpoint::Edge(i, u), Endpoint::Vert(j)]);
                    }
                }
                edges.overlap_candidates(bounds, &mut candidates);
                for j in candidates.drain(..) {
                    if j <= i || state.hidden[1][j] != 0 || !edge_active(i) && !edge_active(j) { continue; }
                    if mesh.edges[j].iter().any(|&k| k == v || k == w) { continue; }
                    let [c, d] = segment(j);
                    let len_other = c.distance_squared(d);
                    if len_other <= limit { continue; }
                    let (p, q) = segment_segment_closest(a.to_array(), b.to_array(), c.to_array(), d.to_array());
                    let (p, q) = (DVec3::from_array(p), DVec3::from_array(q));
                    if p.distance_squared(q) > limit { continue; }
                    let (u, t) = (parameter(p, a, b), parameter(q, c, d));
                    if interior(u, len2) && interior(t, len_other) {
                        let mut pair = [Endpoint::Edge(i, u), Endpoint::Edge(j, t)];
                        if edge_active(i) && !edge_active(j) { pair.swap(0, 1); }
                        pairs.push(pair);
                    }
                }
            }
            order_intersections(&mut pairs[first_edge_pair..], edge_active, &active, &mesh.edges,
                &state.hidden, |i| point(&mesh, i), threshold);
        }
        if pairs.is_empty() { return Ok(()); }
        let history = state.capture_history(&mesh, true);
        state.attach(&mut mesh);
        let mut cuts = pairs.iter().enumerate().flat_map(|(pair, ends)| {
            ends.iter().enumerate().filter_map(move |(slot, &end)| {
                if let Endpoint::Edge(edge, factor) = end { Some((edge, factor, pair, slot)) } else { None }
            })
        }).collect::<Vec<_>>();
        if cuts.len() > 1 {
            let mut groups = std::collections::HashMap::new();
            for &(edge, ..) in &cuts {
                let next = groups.len();
                groups.entry(edge).or_insert(next);
            }
            // Blender's split loop starts on the last edge map entry (left by
            // the collection pass), then visits the rest in discovery order.
            let last = groups.len() - 1;
            let order = |edge: usize| {
                let index = groups[&edge];
                if index == last { 0 } else { index + 1 }
            };
            cuts.sort_unstable_by(|a, b| order(a.0).cmp(&order(b.0)).then(a.1.total_cmp(&b.1)));
        }
        for cuts in cuts.chunk_by(|a, b| a.0 == b.0) {
            let edge = cuts[0].0;
            let [a, b] = mesh.edges[edge];
            let [pa, pb] = [a, b].map(|i| mesh.positions[i]);
            let [qa, qb] = [a, b].map(|i| point(&mesh, i));
            let len = qa.distance(qb);
            let (mut last, mut start) = (0., a);
            for &(_, factor, pair, slot) in cuts {
                if last == 0. || (factor - last) * len > dist {
                    let local = ((factor - last) / (1. - last)) as f32;
                    let from = start;
                    start = mesh.split_editor_edge(edge, from, local, Vec3::lerp(pa, pb, factor as f32));
                    active.push(active[a] || active[b]);
                    deselect_split(&mut mesh, from, start);
                    last = factor;
                }
                pairs[pair][slot] = Endpoint::Vert(start);
            }
        }
        let mut map = (0..mesh.positions.len()).collect::<Vec<_>>();
        let mut changed = false;
        for &[a, b] in &pairs {
            let (Endpoint::Vert(a), Endpoint::Vert(b)) = (a, b) else { unreachable!() };
            let (a, b) = (root(&mut map, a), root(&mut map, b));
            if a == b || !split && active[a] && active[b] { continue; }
            if split || (active[b], std::cmp::Reverse(b)) > (active[a], std::cmp::Reverse(a)) { map[a] = b; }
            else { map[b] = a; }
            changed = true;
        }
        if !changed { return Ok(()); }
        for i in 0..map.len() { map[i] = root(&mut map, i); }
        if split {
            let mut other = vec![None; map.len()];
            for [a, b] in pairs {
                let (Endpoint::Vert(a), Endpoint::Vert(b)) = (a, b) else { unreachable!() };
                let b = map[b];
                if a != b {
                    other[a] = Some(b);
                    other[b] = Some(a);
                }
            }
            split_face_networks(&mut mesh, &other, &active, &state.hidden[1], threshold);
        }
        mesh.weld_preserving_targets(&map);
        let mode = self.mesh_select_mode()?;
        let mut selection = EditSelection::from_mesh(&mesh);
        selection.reconcile(&mesh, mode);
        selection.remap_captured_history(&mesh, history);
        self.mesh_write_edit_geometry(object, mesh, &selection, false)
    }
}
