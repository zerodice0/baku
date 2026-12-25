//! Modifier collapse policy (unweighted face quadrics, one legal collapse at a time).
use super::{EdgeInfo, Face, NONE, Quadric, cross, dot, edge_key, face_geometries, legal_link, sub, v3};
use anyhow::{Result, ensure};
use glam::Vec3;
use std::collections::HashMap;

const OUT_OF_HEAP: usize = usize::MAX;

#[derive(Clone, Copy)]
struct Candidate {
    cost: f32,
    target: [f64; 3],
}

struct EdgeHeap {
    tree: Vec<usize>,
    slots: Vec<usize>,
    candidates: Vec<Candidate>,
}

impl EdgeHeap {
    fn new(capacity: usize) -> Self {
        Self {
            tree: Vec::with_capacity(capacity),
            slots: vec![OUT_OF_HEAP; capacity],
            candidates: vec![
                Candidate {
                    cost: f32::INFINITY,
                    target: [0.; 3]
                };
                capacity
            ],
        }
    }

    fn cost(&self, slot: usize) -> f32 {
        self.candidates[self.tree[slot]].cost
    }

    fn swap(&mut self, i: usize, j: usize) {
        self.tree.swap(i, j);
        self.slots[self.tree[i]] = i;
        self.slots[self.tree[j]] = j;
    }

    fn up(&mut self, mut slot: usize) {
        while slot != 0 {
            let p = (slot - 1) / 2;
            // Equal insertions rise in Blender's heap; updates of equal keys stay put.
            if self.cost(p) < self.cost(slot) {
                break;
            }
            self.swap(p, slot);
            slot = p;
        }
    }

    fn down(&mut self, mut slot: usize) {
        while 2 * slot + 1 < self.tree.len() {
            let left = 2 * slot + 1;
            let mut smallest = if self.cost(left) < self.cost(slot) {
                left
            } else {
                slot
            };
            if left + 1 < self.tree.len() && self.cost(left + 1) < self.cost(smallest) {
                smallest = left + 1;
            }
            if smallest == slot {
                break;
            }
            self.swap(slot, smallest);
            slot = smallest;
        }
    }

    fn set(&mut self, edge: usize, candidate: Candidate) {
        let old = std::mem::replace(&mut self.candidates[edge], candidate);
        let slot = self.slots[edge];
        if slot == OUT_OF_HEAP {
            self.slots[edge] = self.tree.len();
            self.tree.push(edge);
            self.up(self.tree.len() - 1);
        } else if candidate.cost < old.cost {
            self.up(slot);
        } else if candidate.cost > old.cost {
            self.down(slot);
        }
    }

    fn pop(&mut self) -> Option<(usize, Candidate)> {
        let edge = *self.tree.first()?;
        let last = self.tree.pop().unwrap();
        self.slots[edge] = OUT_OF_HEAP;
        if !self.tree.is_empty() {
            self.tree[0] = last;
            self.slots[last] = 0;
            self.down(0);
        }
        Some((edge, self.candidates[edge]))
    }

    fn remove(&mut self, edge: usize) {
        let mut slot = self.slots[edge];
        if slot == OUT_OF_HEAP {
            return;
        }
        while slot != 0 {
            let parent = (slot - 1) / 2;
            self.swap(slot, parent);
            slot = parent;
        }
        self.pop();
    }
}

fn candidate(
    ends: [u32; 2],
    positions: &[[f32; 3]],
    quadric: &[Quadric],
    normals: &[Vec3],
    weights: Option<&[f32]>,
    factor: f32,
) -> Option<Candidate> {
    let [u, v] = ends.map(|v| v as usize);
    if weights.is_some_and(|w| w[u] == 0. || w[v] == 0.) {
        return None;
    }
    let [a, b] = [v3(positions[u]), v3(positions[v])];
    let [qa, qb] = [quadric[u], quadric[v]];
    let mut q = qa;
    q.add(&qb);
    let target = q
        .optimal()
        .unwrap_or_else(|| std::array::from_fn(|i| (a[i] + b[i]) * 0.5));
    let mut cost = ((qa.eval(target) + qb.eval(target)) as f32).abs();
    let d2 = Vec3::from(positions[u]).distance_squared(Vec3::from(positions[v]));
    if cost < 1e-12 {
        let size = if weights.is_some() { d2.sqrt() } else { d2 };
        cost = -normals[u].dot(normals[v]).abs() / size.max(f32::EPSILON) - cost;
        if let Some(w) = weights {
            cost *= 1. + (w[u] + w[v]) * factor;
        }
    } else if let Some(w) = weights {
        cost += d2.sqrt() * (2. - (w[u] + w[v])) * factor;
    }
    cost.is_finite().then_some(Candidate { cost, target })
}

fn sides([a, b, c]: [u32; 3]) -> [[u32; 3]; 3] {
    [[a, b, c], [b, c, a], [c, a, b]]
}

/// Edge IDs are stable even if a collapse rewires an edge. The heap uses these
/// IDs for updates and tie order; only the incident triangles are rewritten.
struct CollapseTopology {
    index: HashMap<u64, usize>,
    ends: Vec<[u32; 2]>,
    users: Vec<u32>,
    vertex_faces: Vec<Vec<u32>>,
    face_edges: Vec<[usize; 3]>,
}

impl CollapseTopology {
    fn new(edges: &[[u32; 2]], triangles: &[[u32; 3]], points: usize) -> (Self, Vec<(usize, usize)>) {
        let mut topo = Self {
            index: edges
                .iter()
                .enumerate()
                .map(|(i, &[a, b])| (edge_key(a, b), i))
                .collect(),
            ends: edges.to_vec(),
            users: vec![0; edges.len()],
            vertex_faces: vec![Vec::new(); points],
            face_edges: Vec::with_capacity(triangles.len()),
        };
        let mut surface = Vec::with_capacity(edges.len());
        for (i, &vertices) in triangles.iter().enumerate() {
            for v in vertices {
                topo.vertex_faces[v as usize].push(i as u32);
            }
            let ids = sides(vertices).map(|[a, b, _]| {
                let id = *topo.index.entry(edge_key(a, b)).or_insert_with(|| {
                    let id = topo.ends.len();
                    topo.ends.push([a.min(b), a.max(b)]);
                    topo.users.push(0);
                    id
                });
                if topo.users[id] == 0 {
                    surface.push((id, i));
                }
                topo.users[id] += 1;
                id
            });
            topo.face_edges.push(ids);
        }
        (topo, surface)
    }

    fn vertex_faces(&self, v: u32) -> &[u32] {
        &self.vertex_faces[v as usize]
    }

    fn legal(&self, id: usize, faces: &[Face]) -> bool {
        if !(1..=2).contains(&self.users[id]) {
            return false;
        }
        let [a, b] = self.ends[id];
        let (u, v) = (a.min(b), a.max(b));
        let mut edge = EdgeInfo {
            u,
            v,
            count: 0,
            opp: [NONE; 2],
            faces: [NONE; 2],
        };
        let ring = if self.vertex_faces(u).len() <= self.vertex_faces(v).len() {
            self.vertex_faces(u)
        } else {
            self.vertex_faces(v)
        };
        let mut previous = NONE;
        for &fi in ring {
            if fi == previous {
                continue;
            }
            previous = fi;
            for [a, b, opposite] in sides(faces[fi as usize].verts) {
                if a.min(b) == u && a.max(b) == v {
                    edge.add_face(fi, opposite);
                }
            }
            if edge.count == self.users[id] as u16 {
                break;
            }
        }
        legal_link(
            faces,
            &edge,
            |v| self.vertex_faces(v),
            |a, b| self.index.get(&edge_key(a, b)).is_some_and(|&e| self.users[e] != 0),
        )
    }

    fn collapse(
        &mut self,
        id: usize,
        heap: &mut EdgeHeap,
        faces: &mut [Face],
        ring: &mut Vec<u32>,
    ) -> usize {
        let [keep, remove] = self.ends[id];
        // Iterate the removed faces in source order, matching the insertion
        // and removal order of the original heap for equal priorities.
        std::mem::swap(ring, &mut self.vertex_faces[remove as usize]);
        ring.sort_unstable();
        ring.dedup();
        for &fi in &*ring {
            for &v in &faces[fi as usize].verts {
                if v == keep || v == remove {
                    continue;
                }
                if let Some(id) = self.index.remove(&edge_key(remove, v)) {
                    let key = edge_key(keep, v);
                    if let std::collections::hash_map::Entry::Vacant(slot) = self.index.entry(key) {
                        slot.insert(id);
                        self.ends[id] = self.ends[id].map(|v| if v == remove { keep } else { v });
                    } else {
                        heap.remove(id);
                        self.ends[id] = [keep; 2];
                    }
                }
            }
        }
        self.index.remove(&edge_key(keep, remove));
        self.ends[id] = [keep; 2];

        let mut removed = 0;
        for fi in ring.drain(..) {
            let face = &mut faces[fi as usize];
            let edges = &mut self.face_edges[fi as usize];
            for &id in edges.iter() {
                self.users[id] -= 1;
            }
            if face.verts.contains(&keep) {
                face.alive = false;
                removed += 1;
                for v in face.verts {
                    if v != remove {
                        self.vertex_faces[v as usize].retain(|&f| f != fi);
                    }
                }
            } else {
                for v in &mut face.verts {
                    if *v == remove {
                        *v = keep;
                        self.vertex_faces[keep as usize].push(fi);
                    }
                }
                *edges = sides(face.verts).map(|[a, b, _]| {
                    let id = self.index[&edge_key(a, b)];
                    self.users[id] += 1;
                    id
                });
            }
        }
        removed
    }
}

pub struct CollapseResult {
    pub positions: Vec<[f32; 3]>,
    /// Final original point index for every original point.
    pub parent: Vec<u32>,
    /// Source triangulated face and its three final point indices.
    pub triangles: Vec<(usize, [u32; 3])>,
    /// Point attribute interpolation, in collapse order: keep, remove, fraction.
    pub steps: Vec<(usize, usize, f32)>,
}

pub fn modifier_collapse(
    positions: &[[f32; 3]],
    triangles: &[[u32; 3]],
    edges: &[[u32; 2]],
    ratio: f32,
    mut weights: Option<Vec<f32>>,
    weight_factor: f32,
) -> Result<CollapseResult> {
    ensure!(
        ratio.is_finite() && (0.0..=1.0).contains(&ratio),
        "invalid decimate ratio"
    );
    let n = positions.len();
    let mut pos = positions.to_vec();
    let mut faces: Vec<_> = triangles
        .iter()
        .copied()
        .map(|verts| Face {
            verts,
            material: 0,
            uvs: [[0.; 2]; 3],
            alive: true,
        })
        .collect();
    let mut parent: Vec<_> = (0..n as u32).collect();
    let mut steps = Vec::new();
    let mut quads = vec![Quadric::default(); n];
    let (mut topo, surface) = CollapseTopology::new(edges, triangles, n);
    let geom = face_geometries(&faces, &pos);
    let mut normals = vec![Vec3::ZERO; n];
    for (face, plane) in faces.iter().zip(&geom) {
        for (i, &v) in face.verts.iter().enumerate() {
            let j = v as usize;
            quads[j].add_plane(plane.normal, plane.d, 1.);
            let p = Vec3::from(pos[j]);
            let a = (Vec3::from(pos[face.verts[(i + 1) % 3] as usize]) - p).normalize_or_zero();
            let b = (Vec3::from(pos[face.verts[(i + 2) % 3] as usize]) - p).normalize_or_zero();
            let angle = a.dot(b).clamp(-1., 1.).acos();
            normals[j] += Vec3::from(plane.normal.map(|x| x as f32)) * angle;
        }
    }
    normals.iter_mut().for_each(|n| *n = n.normalize_or_zero());
    for (id, first_face) in surface {
        if topo.users[id] != 1 {
            continue;
        }
        let [a, b] = topo.ends[id];
        let (u, v) = (a.min(b), a.max(b));
        let a = v3(pos[u as usize]);
        let b = v3(pos[v as usize]);
        let mut normal = cross(sub(b, a), geom[first_face].normal);
        let len = dot(normal, normal).sqrt();
        if len <= f32::EPSILON as f64 {
            continue;
        }
        normal = normal.map(|v| v / len);
        for v in [u, v] {
            quads[v as usize].add_plane(normal, -dot(normal, a), 100.);
        }
    }
    let target = (triangles.len() as f32 * ratio) as usize;
    let mut alive = faces.len();
    let mut heap = EdgeHeap::new(topo.ends.len());
    for (id, &[u, v]) in topo.ends.iter().enumerate() {
        if (1..=2).contains(&topo.users[id])
            && let Some(c) = candidate(
                [u, v],
                &pos,
                &quads,
                &normals,
                weights.as_deref(),
                weight_factor,
            )
        {
            heap.set(id, c);
        }
    }
    let mut affected = Vec::new();
    let mut ring = Vec::new();
    while alive > target {
        let Some((id, mut picked)) = heap.pop() else {
            break;
        };
        if !picked.cost.is_finite() {
            break;
        }
        if topo.users[id] == 0 {
            continue;
        }
        let [keep, remove] = topo.ends[id];
        let x = picked.target;
        if !topo.legal(id, &faces) || flipped(&topo, &faces, &pos, [keep, remove], x) {
            picked.cost = f32::INFINITY;
            heap.set(id, picked);
            continue;
        }
        alive -= topo.collapse(id, &mut heap, &mut faces, &mut ring);
        let a = v3(pos[keep as usize]);
        let d = sub(v3(pos[remove as usize]), a);
        let t = if dot(d, d) > 0. {
            (dot(sub(x, a), d) / dot(d, d)) as f32
        } else {
            0.5
        };
        parent[remove as usize] = keep;
        steps.push((keep as usize, remove as usize, t));
        pos[keep as usize] = x.map(|v| v as f32);
        normals[keep as usize] = normals[keep as usize]
            .lerp(normals[remove as usize], t)
            .normalize_or_zero();
        let q = quads[remove as usize];
        quads[keep as usize].add(&q);
        if let Some(w) = &mut weights {
            let (k, r) = (keep as usize, remove as usize);
            w[k] = (w[k] + (w[r] - w[k]) * t).clamp(0., 1.);
        }
        affected.clear();
        for &fi in topo.vertex_faces(keep) {
            affected.extend_from_slice(&topo.face_edges[fi as usize]);
        }
        affected.sort_unstable();
        affected.dedup();
        for &id in &affected {
            let [u, v] = topo.ends[id];
            if (1..=2).contains(&topo.users[id])
                && let Some(c) = candidate(
                    [u, v],
                    &pos,
                    &quads,
                    &normals,
                    weights.as_deref(),
                    weight_factor,
                )
            {
                heap.set(id, c);
            } else {
                heap.remove(id);
            }
        }
    }
    for i in 0..n {
        let mut root = parent[i] as usize;
        while parent[root] as usize != root {
            parent[root] = parent[parent[root] as usize];
            root = parent[root] as usize;
        }
        parent[i] = root as u32;
    }
    Ok(CollapseResult {
        positions: pos,
        parent,
        steps,
        triangles: faces
            .into_iter()
            .enumerate()
            .filter_map(|(i, f)| f.alive.then_some((i, f.verts)))
            .collect(),
    })
}

fn flipped(
    topo: &CollapseTopology,
    faces: &[Face],
    pos: &[[f32; 3]],
    endpoints: [u32; 2],
    x: [f64; 3],
) -> bool {
    let x = Vec3::from(x.map(|v| v as f32));
    for (v, other) in [(endpoints[0], endpoints[1]), (endpoints[1], endpoints[0])] {
        for &f in topo.vertex_faces(v) {
            let face = faces[f as usize].verts;
            if face.contains(&other) {
                continue;
            }
            let i = face.iter().position(|&p| p == v).unwrap();
            let a = Vec3::from(pos[face[(i + 1) % 3] as usize]);
            let b = Vec3::from(pos[face[(i + 2) % 3] as usize]);
            let before = (a - b).cross(a - Vec3::from(pos[v as usize]));
            let after = (a - b).cross(a - x);
            if before.dot(after) <= 0.01 * (before.length_squared() + after.length_squared()) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qem::{Topology, link_condition};

    #[test]
    fn successive_collapses_match_rebuilt_adjacency() {
        let mut faces = Vec::new();
        let width = 7;
        for y in 0..width - 1 {
            for x in 0..width - 1 {
                let a = y * width + x;
                faces.extend([[a, a + 1, a + width], [a + 1, a + width + 1, a + width]]);
            }
        }
        // A third user of a shared edge must remain non-manifold until
        // an adjacent collapse actually removes one of its triangles.
        faces.push([1, width, width * width]);
        let n = (width * width + 1) as usize;
        let (mut live, _) = CollapseTopology::new(&[], &faces, n);
        let mut faces: Vec<_> = faces.into_iter().map(|verts| Face {
            verts,
            alive: true,
            ..Face::default()
        }).collect();
        let mut heap = EdgeHeap::new(live.ends.len());
        let mut ring = Vec::new();
        for iteration in 0..24 {
            let rebuilt = Topology::build(&faces, n);
            for vertex in 0..n as u32 {
                let mut incident = live.vertex_faces(vertex).to_vec();
                incident.sort_unstable();
                assert_eq!(incident, rebuilt.vertex_faces(vertex));
            }
            for (id, &[a, b]) in live.ends.iter().enumerate() {
                let edge = rebuilt.table.find(edge_key(a, b));
                if live.users[id] == 0 {
                    if edge.is_some() {
                        assert_ne!(live.index.get(&edge_key(a, b)), Some(&id));
                    }
                } else {
                    let edge = &rebuilt.edges[edge.unwrap()];
                    assert_eq!(live.users[id].min(3), u32::from(edge.count));
                    assert_eq!(live.legal(id, &faces), link_condition(&rebuilt, &faces, edge));
                }
            }
            let id = (0..live.ends.len()).cycle().skip(iteration * 17).take(live.ends.len())
                .find(|&id| live.legal(id, &faces)).unwrap();
            assert!((1..=2).contains(&live.collapse(id, &mut heap, &mut faces, &mut ring)));
        }
    }
}
