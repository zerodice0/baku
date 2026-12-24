use super::{Corner, Edge, Face, Mesh, Selection, attrs::AttrElem, key};
use anyhow::{Result, ensure};
use glam::Vec3;
use serde_json::Value;
use std::collections::HashMap;

const INVALID: f32 = f32::INFINITY;

// BLI_heap bubbles up an equal insertion, but does not sink an equal
// replacement. The tie order controls both the output face slots and loops.
struct Heap {
    tree: Vec<usize>,
    indices: Vec<usize>,
    cost: Vec<f32>,
}
impl Heap {
    fn new(size: usize) -> Self {
        Self {
            tree: Vec::with_capacity(size),
            indices: vec![usize::MAX; size],
            cost: vec![INVALID; size],
        }
    }
    fn swap(&mut self, a: usize, b: usize) {
        self.tree.swap(a, b);
        self.indices[self.tree[a]] = a;
        self.indices[self.tree[b]] = b;
    }
    fn up(&mut self, mut i: usize) {
        while i > 0 {
            let p = (i - 1) / 2;
            if self.cost[self.tree[p]] < self.cost[self.tree[i]] {
                break;
            }
            self.swap(i, p);
            i = p;
        }
    }
    fn down(&mut self, mut i: usize) {
        loop {
            let mut next = i;
            for j in [2 * i + 1, 2 * i + 2] {
                if j < self.tree.len() && self.cost[self.tree[j]] < self.cost[self.tree[next]] {
                    next = j;
                }
            }
            if i == next {
                break;
            }
            self.swap(i, next);
            i = next;
        }
    }
    fn insert(&mut self, id: usize, cost: f32) {
        let i = self.tree.len();
        self.indices[id] = i;
        self.cost[id] = cost;
        self.tree.push(id);
        self.up(i);
    }
    fn update(&mut self, id: usize, cost: f32) {
        let i = self.indices[id];
        if i == usize::MAX {
            return;
        }
        let old = std::mem::replace(&mut self.cost[id], cost);
        if cost < old {
            self.up(i);
        }
        if cost > old {
            self.down(i);
        }
    }
    fn top(&self, limit: f32) -> Option<usize> {
        self.tree
            .first()
            .copied()
            .filter(|&id| self.cost[id] < limit)
    }
    fn pop(&mut self) {
        self.swap(0, self.tree.len() - 1);
        self.indices[self.tree.pop().unwrap()] = usize::MAX;
        self.down(0);
    }
}

#[derive(Clone, Copy)]
struct Loop {
    corner: Corner,
    origin: (usize, usize),
    edge: usize,
}
struct Polygon {
    loops: Vec<Loop>,
    origin: usize,
    normal: Vec3,
}
impl Polygon {
    fn pairs(&self) -> impl Iterator<Item = (Loop, Loop)> + '_ {
        self.loops
            .iter()
            .copied()
            .zip(self.loops.iter().copied().cycle().skip(1))
    }
    fn normal(&mut self, positions: &[Vec3]) {
        if let Some(first) = self.loops.first() {
            let origin = positions[first.corner.vertex];
            self.normal = self
                .pairs()
                .map(|(a, b)| {
                    (positions[a.corner.vertex] - origin).cross(positions[b.corner.vertex] - origin)
                })
                .sum::<Vec3>()
                .normalize_or_zero();
        }
    }
}
struct Radial {
    verts: Edge,
    faces: Vec<usize>,
    source: Edge,
    wire: bool,
    removed: bool,
}
impl Radial {
    fn other(&self, vertex: usize) -> usize {
        if self.verts[0] == vertex {
            self.verts[1]
        } else {
            self.verts[0]
        }
    }
}

struct Dissolve<'a> {
    input: &'a Mesh,
    faces: Vec<Option<Polygon>>,
    edges: Vec<Radial>,
    free_faces: Vec<usize>,
    flags: u8,
    remaining: usize,
}
impl Dissolve<'_> {
    fn face(&self, i: usize) -> &Polygon {
        self.faces[i].as_ref().unwrap()
    }
    fn charge(&mut self, loops: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(loops)
            .ok_or_else(|| anyhow::anyhow!("limited dissolve work limit"))?;
        Ok(())
    }
    fn edge_cost(&self, edge: usize) -> f32 {
        let radial = &self.edges[edge];
        let &[a, b] = radial.faces.as_slice() else {
            return INVALID;
        };
        let (a, b) = (self.face(a), self.face(b));
        let (Some(al), Some(bl)) = (
            a.pairs().find(|(l, _)| l.edge == edge),
            b.pairs().find(|(l, _)| l.edge == edge),
        ) else {
            return INVALID;
        };
        let contiguous = al.0.corner.vertex != bl.0.corner.vertex;
        let marked = |name| {
            self.input.attrs.edge_attrs.iter().any(|attr| {
                attr.name == name && attr.values.get(&radial.source) == Some(&AttrElem::Bool(true))
            })
        };
        if (self.flags & 1 != 0 && !contiguous)
            || (self.flags & 2 != 0
                && self.input.faces[a.origin].material != self.input.faces[b.origin].material)
            || (self.flags & 4 != 0 && (marked("uv_seam") || marked(".uv_seam")))
            || (self.flags & 8 != 0 && marked("sharp_edge"))
            || (self.flags & 16 != 0
                && ((al.0.corner.uv, al.1.corner.uv)
                    != if contiguous {
                        (bl.1.corner.uv, bl.0.corner.uv)
                    } else {
                        (bl.0.corner.uv, bl.1.corner.uv)
                    }))
        {
            return INVALID;
        }
        a.normal.dot(b.normal) * if contiguous { -1. } else { 1. }
    }
    fn join(&mut self, edge: usize) -> Result<Option<usize>> {
        let &[a, b] = self.edges[edge].faces.as_slice() else {
            return Ok(None);
        };
        self.charge(self.face(a).loops.len() + self.face(b).loops.len())?;
        let (pa, pb) = (self.face(a), self.face(b));
        let mut boundary = HashMap::with_capacity(pa.loops.len() + pb.loops.len());
        let mut first = None;
        let pair = |p: &Polygon| {
            p.loops
                .iter()
                .find(|l| l.edge == edge)
                .map(|l| l.corner.vertex)
        };
        let reverse_b = pair(pa) == pair(pb);
        for (p, reverse) in [(pa, false), (pb, reverse_b)] {
            for (l, end) in p.pairs().map(|(l, next)| {
                if reverse {
                    (
                        Loop {
                            edge: l.edge,
                            ..next
                        },
                        l.corner.vertex,
                    )
                } else {
                    (l, next.corner.vertex)
                }
            }) {
                let uses = &self.edges[l.edge].faces;
                let shared = uses.contains(&a) && uses.contains(&b);
                if shared {
                    if uses.len() > 2 {
                        return Ok(None);
                    }
                    continue;
                }
                if first.is_none() {
                    first = Some(l.corner.vertex);
                }
                if boundary.insert(l.corner.vertex, (l, end)).is_some() {
                    return Ok(None);
                }
            }
        }
        let Some(start) = first else {
            return Ok(None);
        };
        let mut loops = Vec::with_capacity(boundary.len());
        let mut vertex = start;
        while let Some((l, end)) = boundary.remove(&vertex) {
            loops.push(l);
            vertex = end;
        }
        if vertex != start || !boundary.is_empty() || loops.len() < 3 {
            return Ok(None);
        }
        let mut new = Polygon {
            loops,
            origin: pa.origin,
            normal: Vec3::ZERO,
        };
        new.normal(&self.input.positions);
        let id = if let Some(i) = self.free_faces.pop() {
            self.faces[i] = Some(new);
            i
        } else {
            let i = self.faces.len();
            self.faces.push(Some(new));
            i
        };
        for l in &self.faces[id].as_ref().unwrap().loops {
            self.edges[l.edge].faces.insert(0, id);
        }
        for f in [a, b] {
            for l in self.faces[f].take().unwrap().loops {
                self.edges[l.edge].faces.retain(|&other| other != f);
            }
            self.free_faces.push(f);
        }
        Ok(Some(id))
    }
    fn vertex_cost(&self, v: usize, disk: &[Vec<usize>]) -> f32 {
        let &[a, b] = disk[v].as_slice() else {
            return INVALID;
        };
        let side = |e: usize| {
            (self.input.positions[self.edges[e].other(v)] - self.input.positions[v])
                .normalize_or_zero()
        };
        let angle = (-side(a).dot(side(b))).clamp(-1., 1.).acos();
        let cost = self.edge_cost(a);
        if cost.is_finite() && self.edge_cost(b).is_finite() {
            angle * (-cost).clamp(-1., 1.).acos() / std::f32::consts::FRAC_PI_2
        } else {
            angle
        }
    }
    fn collapse(&mut self, v: usize, disk: &mut [Vec<usize>]) -> Result<Option<[usize; 2]>> {
        let &[kill, keep] = disk[v].as_slice() else {
            return Ok(None);
        };
        let target = self.edges[kill].other(v);
        let other = self.edges[keep].other(v);
        if target == other
            || disk[target]
                .iter()
                .any(|&e| self.edges[e].other(target) == other)
        {
            return Ok(None);
        }
        let radial = &self.edges[kill].faces;
        let loops = radial.iter().map(|&f| self.face(f).loops.len()).sum();
        self.charge(loops)?;
        let radial = &self.edges[kill].faces;
        if radial.iter().any(|&f| self.face(f).loops.len() <= 3) {
            return Ok(None);
        }
        for &fi in radial {
            let f = self.faces[fi].as_mut().unwrap();
            let i = f.loops.iter().position(|l| l.edge == kill).unwrap();
            let next = (i + 1) % f.loops.len();
            if f.loops[next].corner.vertex == v {
                f.loops[next].corner = f.loops[i].corner;
                f.loops[next].origin = f.loops[i].origin;
            }
            f.loops.remove(i);
            f.normal(&self.input.positions);
        }
        self.edges[kill].removed = true;
        let edge = &mut self.edges[keep].verts;
        edge[usize::from(edge[0] != v)] = target;
        disk[v].clear();
        disk[target].push(keep);
        disk[target].retain(|&e| e != kill);
        Ok(Some([target, other]))
    }
}

impl Mesh {
    pub(super) fn dissolve_planar(&mut self, op: &Value, sel: &Selection) -> Result<()> {
        let angle = super::number(op, "angle_limit", 5_f32.to_radians());
        ensure!(
            (0. ..=std::f32::consts::PI).contains(&angle),
            "invalid dissolve angle"
        );
        let angle = angle.min(std::f32::consts::FRAC_PI_2);
        if angle == 0. {
            return Ok(());
        }
        let mut flags = 0;
        for (i, name) in super::MESH_DELIMIT_FLAGS.iter().enumerate() {
            if op["delimit"]
                .as_array()
                .is_some_and(|items| items.iter().any(|v| v == *name))
            {
                flags |= 1 << i;
            }
        }
        let indices: HashMap<_, _> = self
            .edges
            .iter()
            .enumerate()
            .map(|(i, &[a, b])| (key(a, b), i))
            .collect();
        let mut edges: Vec<_> = self
            .edges
            .iter()
            .map(|&[a, b]| Radial {
                verts: [a, b],
                faces: Vec::new(),
                source: key(a, b),
                wire: false,
                removed: false,
            })
            .collect();
        let mut faces = Vec::with_capacity(self.faces.len() + 1);
        for (i, f) in self.faces.iter().enumerate() {
            let loops = f
                .pairs()
                .enumerate()
                .map(|(j, (a, b))| {
                    let edge = indices[&key(a.vertex, b.vertex)];
                    edges[edge].faces.insert(0, i);
                    Loop {
                        corner: a,
                        origin: (i, j),
                        edge,
                    }
                })
                .collect();
            let mut face = Polygon {
                loops,
                origin: i,
                normal: Vec3::ZERO,
            };
            face.normal(&self.positions);
            faces.push(Some(face));
        }
        for edge in &mut edges {
            edge.wire = edge.faces.is_empty();
        }
        let mut work = Dissolve {
            input: self,
            faces,
            edges,
            free_faces: Vec::new(),
            flags,
            remaining: 64_000_000,
        };
        let mut changed = false;
        let mut heap = Heap::new(work.edges.len());
        for (id, edge) in work.edges.iter().enumerate() {
            if edge.verts.iter().all(|v| sel.ids.contains(v)) {
                heap.insert(id, work.edge_cost(id));
            }
        }
        while let Some(edge) = heap.top(-angle.cos()) {
            if let Some(f) = work.join(edge)? {
                changed = true;
                heap.pop();
                for l in &work.face(f).loops {
                    heap.update(l.edge, work.edge_cost(l.edge));
                }
            } else {
                heap.update(edge, INVALID);
            }
        }
        let mut disk = vec![Vec::new(); self.positions.len()];
        let mut keep = vec![true; self.positions.len()];
        for (i, edge) in work.edges.iter_mut().enumerate() {
            if edge.wire || !edge.faces.is_empty() {
                for v in edge.verts {
                    disk[v].push(i);
                }
            } else {
                edge.removed = true;
            }
        }
        for edge in work.edges.iter().filter(|e| e.removed) {
            for v in edge.verts {
                if disk[v].is_empty() {
                    keep[v] = false;
                }
            }
        }
        heap = Heap::new(disk.len());
        for &v in &sel.ids {
            if !disk[v].is_empty() {
                heap.insert(v, work.vertex_cost(v, &disk));
            }
        }
        while let Some(v) = heap.top(angle) {
            if let Some([a, b]) = work.collapse(v, &mut disk)? {
                changed = true;
                keep[v] = false;
                heap.pop();
                for v in [a, b] {
                    heap.update(v, work.vertex_cost(v, &disk));
                }
            } else {
                heap.update(v, INVALID);
            }
        }
        if !changed {
            return Ok(());
        }
        let faces: Vec<_> = work.faces.into_iter().flatten().collect();
        let edges = work.edges;
        let map: Vec<_> = keep
            .iter()
            .scan(0usize, |next, &keep| {
                let result = *next;
                *next += usize::from(keep);
                Some(result)
            })
            .collect();
        let mut i = 0;
        self.positions.retain(|_| {
            let live = keep[i];
            i += 1;
            live
        });
        self.attrs.compact_verts(&keep);
        for attr in &mut self.attrs.face_attrs {
            attr.values = faces.iter().map(|f| attr.values[f.origin]).collect();
        }
        for attr in &mut self.attrs.corner_attrs {
            attr.values = faces
                .iter()
                .map(|f| {
                    f.loops
                        .iter()
                        .map(|l| attr.values[l.origin.0][l.origin.1])
                        .collect()
                })
                .collect();
        }
        for attr in &mut self.attrs.edge_attrs {
            attr.values = edges
                .iter()
                .filter(|e| !e.removed)
                .filter_map(|e| {
                    let [a, b] = e.verts;
                    attr.values
                        .get(&e.source)
                        .map(|&v| (key(map[a], map[b]), v))
                })
                .collect();
        }
        self.edges = edges
            .into_iter()
            .filter(|e| !e.removed)
            .map(|e| e.verts.map(|v| map[v]))
            .collect();
        self.faces = faces
            .into_iter()
            .map(|f| Face {
                corners: f
                    .loops
                    .into_iter()
                    .map(|l| Corner {
                        vertex: map[l.corner.vertex],
                        ..l.corner
                    })
                    .collect(),
                material: self.faces[f.origin].material,
                smooth: self.faces[f.origin].smooth,
            })
            .collect();
        Ok(())
    }
}
