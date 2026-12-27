use super::*;
use crate::dom::{MeshAttributeColumn, NativeEngine, geom::bvh::closest_point_on_triangle};
use std::{cmp::Ordering, collections::BinaryHeap};

fn root(parent: &mut [usize], mut face: usize) -> usize {
    while parent[face] != face {
        parent[face] = parent[parent[face]];
        face = parent[face];
    }
    face
}

fn partition(mesh: &Mesh, seams: &[i32]) -> (Vec<usize>, usize) {
    let mut parent: Vec<_> = (0..mesh.face_count()).collect();
    let mut adjacent = vec![usize::MAX; mesh.edges.len()];
    let synthesized = (mesh.corner_edges.len() != mesh.corner_verts.len()).then(|| {
        mesh.edges.iter().enumerate().map(|(i, &[a,b])| ([a.min(b),a.max(b)], i))
            .collect::<std::collections::HashMap<_, _>>()
    });
    for (face, range) in mesh.face_offsets.windows(2).enumerate() {
        let (start, end) = (range[0] as usize, range[1] as usize);
        for c in start..end {
            let edge = if let Some(indices) = &synthesized {
                let a = mesh.corner_verts[c];
                let b = mesh.corner_verts[if c + 1 == end { start } else { c + 1 }];
                let Some(&edge) = indices.get(&[a.min(b),a.max(b)]) else { continue; };
                edge
            } else {
                mesh.corner_edges[c] as usize
            };
            if seams.get(edge).is_some_and(|&v| v != 0) { continue; }
            if let Some(other) = adjacent.get_mut(edge) {
                if *other == usize::MAX { *other = face; }
                else {
                    let a = root(&mut parent, face);
                    let b = root(&mut parent, *other);
                    parent[a.max(b)] = a.min(b);
                }
            }
        }
    }
    let mut roots = vec![usize::MAX; parent.len()];
    let mut count = 0;
    let ids = (0..parent.len()).map(|face| {
        let base = root(&mut parent, face);
        if roots[base] == usize::MAX { roots[base] = count; count += 1; }
        roots[base]
    }).collect();
    (ids, count)
}

struct Vertices {
    ids: Vec<usize>,
    nearest: PointBvh,
}

fn find_vertex_loop(
    src: &Mesh, vertex: usize, island: usize, face_island: &[usize], face_at_corner: &[usize],
    incident: &[usize], center: Vec3, src_centers: &[Vec3], fnors: &[[f32; 3]],
    lnors: Option<&[[f32; 3]]>, normal: Vec3,
) -> Option<(usize, f32)> {
    let mut best = None;
    let mut dot_best = -2.0;
    let mut center_d2 = f32::INFINITY;
    for &corner in incident {
        debug_assert_eq!(src.corner_verts[corner] as usize, vertex);
        let face = face_at_corner[corner];
        if face_island[face] != island { continue; }
        let dot = Vec3::from_array(lnors.map_or_else(|| fnors[face], |n| n[corner])).dot(normal);
        if dot > dot_best - 1e-6 {
            let dist = center.distance_squared(src_centers[face]);
            if dot > dot_best + 1e-6 || dist < center_d2 {
                best = Some(corner);
                (dot_best, center_d2) = (dot, dist);
            }
        }
    }
    best.map(|c| (c, (dot_best + 1.0) * 0.5))
}

#[derive(Clone, Copy)]
struct Visit {
    seen: usize,
    cost: f32,
    previous: usize,
    border: bool,
    steps: usize,
}

#[derive(Clone, Copy)]
struct QueueEntry(f32, usize);
impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.total_cmp(&self.0).then_with(|| other.1.cmp(&self.1))
    }
}
impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}
impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool { self.cmp(other) == Ordering::Equal }
}
impl Eq for QueueEntry {}

struct InnerCuts {
    link_offsets: Vec<usize>,
    links: Vec<(usize, bool)>,
    visited: Vec<Visit>,
    heap: BinaryHeap<QueueEntry>,
    stamp: usize,
    max_steps: usize,
}

impl InnerCuts {
    fn new(src: &Mesh, islands: &[usize], seams: &[i32], precision: f32) -> Option<Self> {
        if precision <= 0.0 || !seams.iter().any(|&v| v != 0)
            || src.corner_edges.len() != src.corner_verts.len() { return None; }
        let mut incidence = Vec::with_capacity(src.corner_edges.len());
        for (face, range) in src.face_offsets.windows(2).enumerate() {
            incidence.extend(src.corner_edges[range[0] as usize..range[1] as usize]
                .iter().map(|&edge| (edge as usize, face)));
        }
        incidence.sort_unstable();
        incidence.dedup();
        let groups = || incidence.chunk_by(|a, b| a.0 == b.0);
        let cut = |edge: usize| seams.get(edge).is_some_and(|&x| x != 0);
        let any_inner_cut = groups().any(|edges| {
            cut(edges[0].0) && edges.iter().enumerate().any(|(i, &(_, a))| {
                edges[..i].iter().any(|&(_, b)| islands[a] == islands[b])
            })
        });
        if !any_inner_cut { return None; }
        let pairs = || groups().flat_map(|faces| {
            let border = cut(faces[0].0);
            faces.iter().enumerate().flat_map(move |(i, &(_, a))| {
                faces[..i].iter().filter_map(move |&(_, b)| (islands[a] == islands[b]).then_some((a, b, border)))
            })
        });
        let mut link_offsets = vec![0; src.face_count() + 1];
        for (a, b, _) in pairs() {
            link_offsets[a + 1] += 1;
            link_offsets[b + 1] += 1;
        }
        for i in 1..link_offsets.len() { link_offsets[i] += link_offsets[i - 1]; }
        let mut links = vec![(0, false); link_offsets.last().copied().unwrap_or(0)];
        let mut next = link_offsets[..src.face_count()].to_vec();
        for (a, b, border) in pairs() {
            links[next[a]] = (b, border);
            links[next[b]] = (a, border);
            next[a] += 1;
            next[b] += 1;
        }
        Some(Self {
            link_offsets, links,
            visited: vec![Visit { seen: 0, cost: 0.0, previous: usize::MAX, border: false, steps: 0 }; src.face_count()],
            heap: BinaryHeap::new(), stamp: 0, max_steps: ((64.0 * precision + 0.499) as usize).max(1),
        })
    }

    fn before_cut(&mut self, center: &[Vec3], from: usize, to: usize) -> Option<usize> {
        if from == to { return None; }
        self.stamp += 1;
        self.heap.clear();
        self.visited[from] = Visit { seen: self.stamp, cost: 0.0, previous: usize::MAX, border: false, steps: 0 };
        self.heap.push(QueueEntry(center[from].distance(center[to]), from));
        while let Some(QueueEntry(estimate, face)) = self.heap.pop() {
            let here = self.visited[face];
            if here.steps > self.max_steps || estimate > here.cost + center[face].distance(center[to]) { continue; }
            if face == to {
                let mut cut = None;
                let mut node = face;
                while node != from {
                    let link = self.visited[node];
                    if link.border { cut = Some(link.previous); }
                    node = link.previous;
                }
                return cut;
            }
            for &(next, border) in &self.links[self.link_offsets[face]..self.link_offsets[face + 1]] {
                let cost = here.cost + center[face].distance(center[next]);
                let old = self.visited[next];
                if old.seen != self.stamp || cost < old.cost {
                    self.visited[next] = Visit { seen: self.stamp, cost, steps: here.steps + 1, previous: face, border };
                    self.heap.push(QueueEntry(cost + center[next].distance(center[to]), next));
                }
            }
        }
        None
    }
}

fn nearest_corner(src: &Mesh, face: usize, point: [f64; 3]) -> usize {
    let start = src.face_offsets[face] as usize;
    let end = src.face_offsets[face + 1] as usize;
    let point = glam::DVec3::from_array(point);
    let distance = |c: usize| Vec3::from_array(src.positions[src.corner_verts[c] as usize])
        .as_dvec3().distance_squared(point);
    (start..end).min_by(|&a, &b| distance(a).total_cmp(&distance(b))).unwrap()
}

fn score(quality: f32, distance: f64) -> f32 {
    let distance = distance as f32;
    if distance == 0.0 { 1e18 } else { quality / distance }
}

#[derive(Clone, Copy)]
enum Candidate {
    Corner(usize),
    Face(SrcTri, [f64; 3]),
}

fn seam_flags(data: Value<'_>, mesh: &Mesh) -> Option<Vec<i32>> {
    let Some(MeshAttributeColumn::Ints(flags)) = NativeEngine::mesh_attribute_column(data, "uv_seam").ok().flatten()
        .or_else(|| NativeEngine::mesh_attribute_column(data, ".uv_seam").ok().flatten())
    else { return None; };
    if !flags.iter().any(|&bit| bit != 0) { return None; }
    let Some(MeshAttributeColumn::Ints(authored)) =
        NativeEngine::mesh_attribute_column(data, ".edge_verts").ok().flatten()
    else { return None; };
    let key = |a: i32, b: i32| [a.min(b), a.max(b)];
    if authored.len() == flags.len() * 2 && flags.len() == mesh.edges.len() && authored.chunks_exact(2)
        .zip(&mesh.edges).all(|(ab, &[a,b])| key(ab[0], ab[1]) == key(a,b))
    {
        return Some(flags);
    }
    // Evaluated reads can reconstruct edges in a different order. The endpoint map
    // applies only if vertex indices still describe the same authored vertex domain.
    if data.int("verts_num") as usize != mesh.positions.len() { return None; }
    let source: std::collections::HashSet<_> = authored.chunks_exact(2).zip(flags)
        .filter_map(|(ab, seam)| (seam != 0).then(|| key(ab[0], ab[1]))).collect();
    Some(mesh.edges.iter().map(|&[a,b]| i32::from(source.contains(&key(a,b)))).collect())
}

pub(super) fn remap(
    data: Option<Value<'_>>, settings: &Settings, xform: &SpaceXform, dst: &Mesh, src: &Mesh,
    surface: Option<&SrcSurface>, sf: &[[f32; 3]], sl: Option<&[[f32; 3]]>,
    df: &[[f32; 3]], dl: Option<&[[f32; 3]]>,
) -> Option<Vec<RemapEntry>> {
    let mode = settings.lmap_mode;
    if mode == MREMAP_MODE_TOPOLOGY || src.face_count() == 0 { return None; }
    // Polygon-domain edits transport Bool attributes as edge color columns.
    // Prefer the evaluated column, including an all-clear column, over the
    // authored edge order and flags.
    let seams = super::find_layer(src, ba_blend::mesh::MeshDomain::Edge, "uv_seam", 0)
        .map(|i| src.layers[i].bools().into_iter().map(i32::from).collect())
        .or_else(|| src.colors.iter().find(|layer|
            matches!(layer.name.as_str(), ".ba_pb..uv_seam" | ".ba_pb.uv_seam")
                && layer.domain == ba_blend::mesh::MeshDomain::Edge
                && layer.values.len() == src.edges.len())
            .map(|layer| layer.values.iter().map(|value| i32::from(value[0] != 0.0)).collect()))
        .or_else(|| data.and_then(|data| seam_flags(data, src)));
    let seams = seams.as_deref().unwrap_or(&[]);
    let (face_island, count) = partition(src, seams);
    let from_vert = matches!(mode, MREMAP_MODE_LOOP_NEAREST_LOOPNOR | MREMAP_MODE_LOOP_NEAREST_POLYNOR);
    let mut cuts = InnerCuts::new(src, &face_island, seams, settings.islands_precision);
    let mut point_trees = Vec::new();
    let mut surfaces = Vec::new();
    let mut offset = Vec::new();
    let mut by_vertex = Vec::new();
    let mut face_at_corner = Vec::new();
    let mut centers = Vec::new();
    if from_vert || cuts.is_some() {
        face_at_corner.resize(src.corner_verts.len(), 0usize);
        for (f, r) in src.face_offsets.windows(2).enumerate() {
            let (start, end) = (r[0] as usize, r[1] as usize);
            face_at_corner[start..end].fill(f);
            centers.push(Vec3::from_array(face_center(&src.positions, &src.corner_verts[start..end])));
        }
    }
    if from_vert {
        let mut points = vec![Vec::new(); count];
        offset.resize(src.positions.len() + 1, 0usize);
        for (f, r) in src.face_offsets.windows(2).enumerate() {
            let (start, end) = (r[0] as usize, r[1] as usize);
            for &v in &src.corner_verts[start..end] {
                points[face_island[f]].push(v as usize);
                offset[v as usize + 1] += 1;
            }
        }
        for i in 1..offset.len() { offset[i] += offset[i - 1]; }
        let mut next = offset[..offset.len() - 1].to_vec();
        by_vertex.resize(src.corner_verts.len(), 0usize);
        for (c, &v) in src.corner_verts.iter().enumerate() {
            let v = v as usize;
            by_vertex[next[v]] = c;
            next[v] += 1;
        }
        for mut ids in points {
            ids.sort_unstable();
            ids.dedup();
            let nearest = PointBvh::from_points(ids.iter().map(|&i| src.positions[i]));
            point_trees.push(Vertices { ids, nearest });
        }
    } else if count > 1 {
        let surface = surface?;
        let mut by_island = vec![Vec::new(); count];
        for &tri in &surface.tris { by_island[face_island[tri.face]].push(tri); }
        surfaces = by_island.into_iter().map(|tris| surface.subset(tris)).collect();
    }
    let island_surface = |i: usize| surfaces.get(i).or(surface);

    let max_dist = settings.max_distance;
    let radius = settings.ray_radius;
    let mut out = vec![RemapEntry::None; dst.corner_verts.len()];
    let mut query = Vec::new();
    let mut candidate = Vec::new();
    let mut selected = Vec::new();
    for (face, range) in dst.face_offsets.windows(2).enumerate() {
        let (start, end) = (range[0] as usize, range[1] as usize);
        let verts = &dst.corner_verts[start..end];
        query.clear();
        query.extend(verts.iter().map(|&v| xform.point_to_src(dst.positions[v as usize])));
        let center = if from_vert { Vec3::from_array(face_center(&dst.positions, verts)) } else { Vec3::ZERO };
        let mut best_island = None;
        let mut best_score = 0.0;
        for i in 0..count {
            let mut sum = 0.0;
            candidate.clear();
            for (corner, &p) in (start..end).zip(&query) {
                let map = if from_vert {
                    point_trees[i].nearest.nearest(p, max_dist).and_then(|(local, _)| {
                        let v = point_trees[i].ids[local];
                        // Blender recomputes the distance to the selected vertex
                        // in float before comparing the island factors.
                        let d = Vec3::from_array(p.map(|x| x as f32))
                            .distance(Vec3::from_array(src.positions[v]));
                        let normal = if mode == MREMAP_MODE_LOOP_NEAREST_LOOPNOR { dl?[corner] } else { df[face] };
                        let normal = Vec3::from_array(xform.dir_to_src(normal).map(|c| c as f32));
                        let loop_normals = (mode == MREMAP_MODE_LOOP_NEAREST_LOOPNOR).then_some(sl).flatten();
                        find_vertex_loop(src, v, i, &face_island, &face_at_corner,
                            &by_vertex[offset[v]..offset[v + 1]], center, &centers, sf, loop_normals, normal)
                            .map(|(c, w)| (Candidate::Corner(c), score(w, f64::from(d))))
                    })
                } else if mode == MREMAP_MODE_LOOP_POLYINTERP_LNORPROJ {
                    let d = xform.dir_to_src(dl?[corner]);
                    island_surface(i)?.approximate_ray(p, d, max_dist, radius)
                        .map(|(tri, hit, weight)| (Candidate::Face(tri, hit.point), score(1.0, hit.t) * weight))
                } else {
                    island_surface(i)?.closest(p, max_dist)
                        .map(|(tri, hit)| (Candidate::Face(tri, hit.point), score(1.0, hit.distance)))
                };
                candidate.push(map.map(|(entry, weight)| { sum += weight; entry }));
            }
            let sum = sum / (end - start) as f32;
            if sum > best_score {
                best_score = sum;
                best_island = Some(i);
                std::mem::swap(&mut candidate, &mut selected);
            }
        }
        if let Some(i) = best_island {
            let mut previous = None;
            for ((slot, entry), &point) in out[start..end].iter_mut().zip(selected.drain(..)).zip(&query) {
                let entry = entry.or_else(|| {
                    if mode != MREMAP_MODE_LOOP_POLYINTERP_LNORPROJ { return None; }
                    island_surface(i)?.closest(point, max_dist).map(|(tri, hit)| Candidate::Face(tri, hit.point))
                });
                let Some(entry) = entry else { continue; };
                let face = match entry { Candidate::Corner(c) => face_at_corner[c], Candidate::Face(t, _) => t.face };
                let correction = previous.and_then(|from| cuts.as_mut()?.before_cut(&centers, from, face));
                previous = Some(correction.unwrap_or(face));
                *slot = match entry {
                    Candidate::Corner(c) => RemapEntry::One(correction.map_or(c, |valid| nearest_corner(src, valid, point))),
                    Candidate::Face(tri, mut p) => {
                        let surface = island_surface(i)?;
                        if let Some(valid) = correction {
                            let tris = &surface.tris;
                            let first = tris.partition_point(|t| t.face < valid);
                            let end = first + tris[first..].partition_point(|t| t.face == valid);
                            let query = glam::DVec3::from_array(point);
                            if let Some(hit) = tris[first..end].iter().rev()
                                .map(|t| closest_point_on_triangle(point, t.verts.map(|v| surface.positions_f64[v])))
                                .min_by(|&a, &b| {
                                    query.distance_squared(a.into()).total_cmp(&query.distance_squared(b.into()))
                                })
                            {
                                p = hit;
                            }
                        }
                        if mode == MREMAP_MODE_LOOP_POLY_NEAREST {
                            RemapEntry::One(nearest_corner(src, tri.face, p))
                        } else {
                            surface.interpolate(src, tri, p, true)
                        }
                    }
                };
            }
        }
    }
    Some(out)
}
