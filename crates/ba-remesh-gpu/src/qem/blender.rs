//! Modifier collapse policy (unweighted face quadrics, one legal collapse at a time).
use super::{
    Face, Quadric, Topology, cross, dot, edge_key, face_geometries, link_condition, sub, v3,
};
use anyhow::{Context, Result, ensure};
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
    budget: &mut usize,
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
    let mut topology_edges = edges.to_vec();
    let mut index: HashMap<_, _> = edges
        .iter()
        .copied()
        .enumerate()
        .map(|(i, [a, b])| (edge_key(a, b), i))
        .collect();
    let mut topo = Topology::build(&faces, n);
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
    for edge in &topo.edges {
        index.entry(edge_key(edge.u, edge.v)).or_insert_with(|| {
            let i = topology_edges.len();
            topology_edges.push([edge.u, edge.v]);
            i
        });
        if edge.count != 1 {
            continue;
        }
        let a = v3(pos[edge.u as usize]);
        let b = v3(pos[edge.v as usize]);
        let mut normal = cross(sub(b, a), geom[edge.faces[0] as usize].normal);
        let len = dot(normal, normal).sqrt();
        if len <= f32::EPSILON as f64 {
            continue;
        }
        normal = normal.map(|v| v / len);
        for v in [edge.u, edge.v] {
            quads[v as usize].add_plane(normal, -dot(normal, a), 100.);
        }
    }
    let target = (triangles.len() as f32 * ratio) as usize;
    let mut alive = faces.len();
    let mut heap = EdgeHeap::new(topology_edges.len());
    for (id, &[u, v]) in topology_edges.iter().enumerate() {
        let Some(e) = topo.table.find(edge_key(u, v)) else {
            continue;
        };
        if topo.edges[e].count <= 2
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
    while alive > target {
        let Some((id, mut picked)) = heap.pop() else {
            break;
        };
        if !picked.cost.is_finite() {
            break;
        }
        let [keep, remove] = topology_edges[id];
        let Some(e) = topo.table.find(edge_key(keep, remove)) else {
            continue;
        };
        let e = &topo.edges[e];
        let x = picked.target;
        *budget = budget
            .checked_sub(topo.vertex_faces(keep).len() + topo.vertex_faces(remove).len())
            .context("decimate work budget exceeded")?;
        if !link_condition(&topo, &faces, e) || flipped(&topo, &faces, &pos, [keep, remove], x) {
            picked.cost = f32::INFINITY;
            heap.set(id, picked);
            continue;
        }
        *budget = budget
            .checked_sub(topo.edges.len().saturating_add(alive))
            .context("decimate work budget exceeded")?;
        affected.clear();
        for &fi in topo.vertex_faces(remove) {
            for &v in &faces[fi as usize].verts {
                if v == keep || v == remove {
                    continue;
                }
                let from = edge_key(remove, v);
                if let Some(id) = index.remove(&from) {
                    if index.contains_key(&edge_key(keep, v)) {
                        heap.remove(id);
                        topology_edges[id] = [keep, keep];
                    } else {
                        index.insert(edge_key(keep, v), id);
                        topology_edges[id] =
                            topology_edges[id].map(|p| if p == remove { keep } else { p });
                    }
                }
            }
        }
        index.remove(&edge_key(keep, remove));
        topology_edges[id] = [keep, keep];
        let a = v3(pos[keep as usize]);
        let d = sub(v3(pos[remove as usize]), a);
        let t = if dot(d, d) > 0. {
            (dot(sub(x, a), d) / dot(d, d)) as f32
        } else {
            0.5
        };
        for &fi in topo.vertex_faces(remove) {
            let face = &mut faces[fi as usize];
            if face.verts.contains(&keep) {
                face.alive = false;
                alive -= 1;
            } else {
                for w in &mut face.verts {
                    if *w == remove {
                        *w = keep;
                    }
                }
            }
        }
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
        topo = Topology::build(&faces, n);
        for &fi in topo.vertex_faces(keep) {
            let t = faces[fi as usize].verts;
            for [a, b] in [[t[0], t[1]], [t[1], t[2]], [t[2], t[0]]] {
                affected.push(index[&edge_key(a, b)]);
            }
        }
        affected.sort_unstable();
        affected.dedup();
        for &id in &affected {
            let [u, v] = topology_edges[id];
            if topo
                .table
                .find(edge_key(u, v))
                .is_some_and(|e| topo.edges[e].count <= 2)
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
        let mut root = parent[i];
        while parent[root as usize] != root {
            root = parent[root as usize];
        }
        parent[i] = root;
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
    topo: &Topology,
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
