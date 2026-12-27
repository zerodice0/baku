//! `bmo_triangle_fill` over a port of `BLI_scanfill`, and `bmo_beautify_fill`.
use super::{Editor, FACE_MARK, FACE_NEW, NIL};
use crate::bmesh::Heap;
use glam::{Vec2, Vec3};
use std::collections::{HashMap, HashSet};

const EDGE_FILL_INPUT: u8 = 32;
const EDGE_FILL_NEW: u8 = 64;
const SF_EPSILON: f32 = 0.00003;

#[derive(Clone, Copy, PartialEq)]
enum VertState {
    New,
    Available,
}

struct SfVert {
    xy: Vec2,
    poly: usize,
    edges: i32,
    state: VertState,
    alive: bool,
}

struct SfEdge {
    v: [usize; 2],
    poly: usize,
    /// Made while filling, not part of the input boundary.
    internal: bool,
    alive: bool,
}

struct Sweep {
    vert: usize,
    edges: Vec<usize>,
}

struct Poly {
    edges: usize,
    verts: usize,
    min: Vec2,
    max: Vec2,
    /// Some vertex joins more than two edges.
    branched: bool,
}

struct ScanFill {
    verts: Vec<SfVert>,
    edges: Vec<SfEdge>,
    faces: Vec<[usize; 3]>,
}

/// `vergscdata`: top to bottom, then left to right.
fn sweep_order(a: Vec2, b: Vec2) -> std::cmp::Ordering {
    b.y.partial_cmp(&a.y)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
}

/// Is `p` right of `a -> b`, or on it without being an end?
fn edge_side(a: Vec2, b: Vec2, p: Vec2) -> bool {
    let value = (b.x - a.x) * (a.y - p.y) + (a.y - b.y) * (a.x - p.x);
    value > 0. || value == 0. && p != a && p != b
}

fn corner_cos(a: Vec2, b: Vec2, c: Vec2) -> f32 {
    (b - a).normalize_or_zero().dot((c - b).normalize_or_zero())
}

impl ScanFill {
    fn add_edge(&mut self, a: usize, b: usize, poly: usize, internal: bool) -> usize {
        self.edges.push(SfEdge { v: [a, b], poly, internal, alive: true });
        self.edges.len() - 1
    }

    fn slope(&self, from: Vec2, to: usize) -> f32 {
        let p = self.verts[to].xy;
        let rise = p.y - from.y;
        if rise == 0. { 1.0e10 * (p.x - from.x) } else { (from.x - p.x) / rise }
    }

    /// `addedgetoscanlist`: `Some(at)` when the vertex at `at` already has this edge.
    fn link(&mut self, sweep: &mut [Sweep], edge: usize) -> Option<usize> {
        let [a, b] = self.edges[edge].v.map(|v| self.verts[v].xy);
        if a.y == b.y && a.x > b.x || a.y != b.y && a.y < b.y {
            self.edges[edge].v.swap(0, 1);
        }
        let [top, end] = self.edges[edge].v;
        let key = self.verts[top].xy;
        let (mut lo, mut hi) = (0, sweep.len());
        let at = loop {
            if lo >= hi {
                return None;
            }
            let mid = (lo + hi) / 2;
            match sweep_order(key, self.verts[sweep[mid].vert].xy) {
                std::cmp::Ordering::Less => hi = mid,
                std::cmp::Ordering::Greater => lo = mid + 1,
                std::cmp::Ordering::Equal => break mid,
            }
        };
        let slope = self.slope(key, end);
        let mut insert = sweep[at].edges.len();
        for (i, &other) in sweep[at].edges.iter().enumerate() {
            let other_end = self.edges[other].v[1];
            if other_end == end {
                return Some(at);
            }
            if self.slope(key, other_end) > slope {
                insert = i;
                break;
            }
        }
        sweep[at].edges.insert(insert, edge);
        None
    }

    fn uncount(&mut self, edge: usize) {
        for v in self.edges[edge].v {
            self.verts[v].edges -= 1;
        }
    }

    /// Drop the sweep edges at `at` that lead into dead ends.
    fn drop_loose(&mut self, list: &mut Vec<usize>, entry: bool) {
        let mut i = 0;
        while i < list.len() {
            let edge = list[i];
            let [a, b] = self.edges[edge].v;
            let dead = |n: i32| if entry { n == 1 } else { n < 2 };
            if dead(self.verts[a].edges) || dead(self.verts[b].edges) {
                list.remove(i);
                for v in [a, b] {
                    if self.verts[v].edges > 1 {
                        self.verts[v].edges -= 1;
                    }
                }
            } else {
                if entry {
                    self.verts[b].state = VertState::Available;
                }
                i += 1;
            }
        }
    }

    /// One polygon group of `scanfill()`.
    fn fill(&mut self, poly: usize, two_connected: bool) {
        let mut sweep: Vec<Sweep> = Vec::new();
        for (v, vert) in self.verts.iter_mut().enumerate() {
            if vert.alive && vert.poly == poly {
                vert.state = VertState::New;
                sweep.push(Sweep { vert: v, edges: Vec::new() });
            }
        }
        sweep.sort_by(|a, b| sweep_order(self.verts[a.vert].xy, self.verts[b.vert].xy));
        for e in 0..self.edges.len() {
            let edge = &self.edges[e];
            if edge.alive && edge.poly == poly && edge.v[0] != edge.v[1] {
                self.link(&mut sweep, e);
            }
        }
        let count = sweep.len();
        let max_faces = 2 * count;
        let mut total = 0;
        for a in 0..count {
            let mut list = std::mem::take(&mut sweep[a].edges);
            self.drop_loose(&mut list, true);
            sweep[a].edges = list;
            while let Some(&first) = sweep[a].edges.first() {
                if total >= max_faces {
                    return;
                }
                let Some(&second) = sweep[a].edges.get(1) else {
                    sweep[a].edges.clear();
                    let end = self.edges[first].v[1];
                    self.verts[end].state = VertState::New;
                    self.uncount(first);
                    break;
                };
                let (v1, v2, v3) = (self.edges[first].v[1], self.edges[first].v[0], self.edges[second].v[1]);
                if v1 == v2 || v2 == v3 {
                    break;
                }
                let [p1, p2, p3] = [v1, v2, v3].map(|v| self.verts[v].xy);
                let lowest = p1.y.min(p3.y);
                let mut best: Option<usize> = None;
                let mut best_cos = None;
                for b in a + 1..count {
                    let vert = &self.verts[sweep[b].vert];
                    if vert.state != VertState::New {
                        continue;
                    }
                    let p = vert.xy;
                    if p.y <= lowest {
                        break;
                    }
                    if edge_side(p1, p2, p) && edge_side(p2, p3, p) && edge_side(p3, p1, p) {
                        match best {
                            None => best = Some(sweep[b].vert),
                            Some(current) => {
                                let reference = *best_cos.get_or_insert_with(|| corner_cos(p2, p1, self.verts[current].xy));
                                let cos = corner_cos(p2, p1, p);
                                if cos > reference {
                                    best = Some(sweep[b].vert);
                                    best_cos = Some(cos);
                                }
                            }
                        }
                    }
                }
                if let Some(inner) = best {
                    let diagonal = self.add_edge(v2, inner, poly, true);
                    sweep[a].edges.insert(1, diagonal);
                    self.verts[inner].state = VertState::Available;
                    self.verts[v2].edges += 1;
                    self.verts[inner].edges += 1;
                } else {
                    self.faces.push([v1, v2, v3]);
                    total += 1;
                    sweep[a].edges.remove(0);
                    self.verts[v1].state = VertState::New;
                    self.uncount(first);
                    if !self.edges[second].internal && two_connected {
                        sweep[a].edges.retain(|&e| e != second);
                        self.verts[v3].state = VertState::New;
                        self.uncount(second);
                    }
                    let closing = self.add_edge(v1, v3, poly, true);
                    self.verts[v1].edges += 1;
                    self.verts[v3].edges += 1;
                    if let Some(at) = self.link(&mut sweep, closing) {
                        self.uncount(closing);
                        let found = sweep[at].edges.iter().position(|&e| {
                            let v = self.edges[e].v;
                            v == [v1, v3] || v == [v3, v1]
                        });
                        if let Some(i) = found
                            && two_connected
                        {
                            let edge = sweep[at].edges.remove(i);
                            self.uncount(edge);
                        }
                    }
                }
                let mut list = std::mem::take(&mut sweep[a].edges);
                self.drop_loose(&mut list, false);
                sweep[a].edges = list;
            }
        }
    }

    /// `testvertexnearedge`: attach open ends that touch another edge.
    fn weld_open_ends(&mut self) {
        for v in 0..self.verts.len() {
            if self.verts[v].edges != 1 {
                continue;
            }
            let Some(mine) = self.edges.iter().position(|e| e.v.contains(&v)) else { continue };
            if self.edges[mine].v[0] == v {
                self.edges[mine].v.swap(0, 1);
            }
            let p = self.verts[v].xy;
            for i in 0..self.edges.len() {
                let [a, b] = self.edges[i].v;
                let poly = self.edges[i].poly;
                if a == v || b == v || self.verts[v].poly != poly {
                    continue;
                }
                let [pa, pb] = [self.verts[a].xy, self.verts[b].xy];
                let near = |q: Vec2| (p - q).abs().max_element() <= SF_EPSILON;
                if near(pa) || near(pb) {
                    let target = if near(pa) { a } else { b };
                    self.edges[mine].v[1] = target;
                    self.verts[target].edges += 1;
                    self.verts[v].edges = 0;
                    break;
                }
                if p.cmpge(pa.min(pb)).all() && p.cmple(pa.max(pb)).all() {
                    let along = pb - pa;
                    let t = if along.length_squared() == 0. { 0. } else { (p - pa).dot(along) / along.length_squared() };
                    if (pa + along * t).distance_squared(p) < SF_EPSILON * SF_EPSILON {
                        self.add_edge(a, v, poly, false);
                        self.edges[i].v[0] = v;
                        self.verts[v].edges = 3;
                        break;
                    }
                }
            }
        }
    }

    /// `BLI_scanfill_calc_ex` with holes, polygon grouping and loose edge removal.
    fn calculate(&mut self) {
        // Connected components, numbered by their first vertex.
        let mut roots: Vec<usize> = (0..self.verts.len()).collect();
        fn root(roots: &mut [usize], mut i: usize) -> usize {
            while roots[i] != i {
                roots[i] = roots[roots[i]];
                i = roots[i];
            }
            i
        }
        for e in &self.edges {
            let [a, b] = e.v.map(|v| root(&mut roots, v));
            roots[a.max(b)] = a.min(b);
        }
        let mut number = vec![usize::MAX; self.verts.len()];
        let mut count = 0;
        for v in 0..self.verts.len() {
            let r = root(&mut roots, v);
            if number[r] == usize::MAX {
                number[r] = count;
                count += 1;
            }
            self.verts[v].poly = number[r];
        }
        for e in &mut self.edges {
            e.poly = self.verts[e.v[0]].poly;
        }
        for i in 0..self.edges.len() {
            for v in self.edges[i].v {
                self.verts[v].edges += 1;
            }
        }
        if self.verts.iter().any(|v| v.edges > 250) {
            return;
        }
        self.weld_open_ends();
        // Peel dangling strings, sweeping the list from alternating ends.
        let mut pass = 0;
        loop {
            pass += 1;
            let mut removed = false;
            let n = self.edges.len();
            for step in 0..n {
                let i = if pass % 2 == 1 { step } else { n - 1 - step };
                if !self.edges[i].alive {
                    continue;
                }
                let [a, b] = self.edges[i].v;
                let (end, other) = if self.verts[a].edges == 1 {
                    (a, b)
                } else if self.verts[b].edges == 1 {
                    (b, a)
                } else {
                    continue;
                };
                self.verts[other].edges -= 1;
                self.verts[end].alive = false;
                self.edges[i].alive = false;
                removed = true;
            }
            if !removed {
                break;
            }
        }
        if !self.edges.iter().any(|e| e.alive) {
            return;
        }
        let mut polys: Vec<Poly> = (0..count)
            .map(|_| Poly { edges: 0, verts: 0, min: Vec2::splat(1.0e20), max: Vec2::splat(-1.0e20), branched: false })
            .collect();
        for e in self.edges.iter().filter(|e| e.alive) {
            polys[e.poly].edges += 1;
        }
        for v in self.verts.iter().filter(|v| v.alive) {
            let poly = &mut polys[v.poly];
            poly.verts += 1;
            poly.min = poly.min.min(v.xy);
            poly.max = poly.max.max(v.xy);
            poly.branched |= v.edges > 2;
        }
        // Join the groups whose bounds touch, so holes are swept with their outline.
        let mut target: Vec<usize> = (0..count).collect();
        fn spread(polys: &[Poly], into: usize, from: usize, target: &mut [usize]) {
            for b in into + 1..polys.len() {
                if target[b] != b {
                    continue;
                }
                let (x, y) = (&polys[from], &polys[b]);
                if x.edges != 0 && y.edges != 0 && x.max.cmpge(y.min).all() && x.min.cmple(y.max).all() {
                    target[b] = into;
                    spread(polys, into, b, target);
                }
            }
        }
        for a in 0..count {
            if target[a] == a {
                spread(&polys, a, a, &mut target);
            }
        }
        for a in 0..count {
            let into = target[a];
            if into == a {
                continue;
            }
            for v in &mut self.verts {
                if v.poly == a {
                    v.poly = into;
                }
            }
            for e in &mut self.edges {
                if e.poly == a {
                    e.poly = into;
                }
            }
            let (edges, verts, min, max, branched) =
                (polys[a].edges, polys[a].verts, polys[a].min, polys[a].max, polys[a].branched);
            let poly = &mut polys[into];
            poly.edges += edges;
            poly.verts += verts;
            poly.min = poly.min.min(min);
            poly.max = poly.max.max(max);
            poly.branched |= branched;
            (polys[a].edges, polys[a].verts) = (0, 0);
        }
        for (i, poly) in polys.iter().enumerate() {
            if poly.edges > 1 {
                self.fill(i, !poly.branched);
            }
        }
    }
}

impl Editor {
    /// `bmo_triangle_fill`: the new faces are flagged `FACE_NEW`, the new edges
    /// `EDGE_FILL_NEW`.
    fn triangle_fill(&mut self, input: &[u32]) {
        let mut verts: Vec<u32> = Vec::new();
        let mut lookup = HashMap::new();
        let mut scan = ScanFill { verts: Vec::new(), edges: Vec::new(), faces: Vec::new() };
        let mut calc_winding = false;
        for &e in input {
            self.e.set(e, EDGE_FILL_INPUT);
            calc_winding |= self.is_boundary(e);
            let ends = self.bm.edges.items[e as usize].v.map(|v| {
                *lookup.entry(v).or_insert_with(|| {
                    verts.push(v);
                    verts.len() - 1
                })
            });
            scan.add_edge(ends[0], ends[1], 0, false);
        }
        let normal = self.fill_normal(&verts);
        let [x, y] = Self::ortho_basis(-normal);
        scan.verts = verts
            .iter()
            .map(|&v| {
                let co = Vec3::from_array(self.co(v));
                SfVert { xy: Vec2::new(x.dot(co), y.dot(co)), poly: 0, edges: 0, state: VertState::New, alive: true }
            })
            .collect();
        scan.calculate();
        let mut triangles: Vec<[u32; 3]> = scan.faces.iter().map(|f| f.map(|i| verts[i])).collect();
        if calc_winding {
            let mut votes = 0;
            for tri in &triangles {
                for i in 0..3 {
                    let e = self.bm.edge_exists(tri[i], tri[(i + 2) % 3]);
                    if e != NIL && self.is_boundary(e) && self.e.test(e, EDGE_FILL_INPUT) {
                        votes += if self.loop_vert(self.first_loop(e)) == tri[i] { 1 } else { -1 };
                    }
                }
            }
            if votes < 0 {
                triangles.iter_mut().for_each(|t| t.swap(1, 2));
            }
        }
        for tri in triangles {
            let face = match self.face_exists(&tri, NIL) {
                Some(f) => f,
                None => {
                    let f = self.bm.face_create_verts(&tri);
                    self.f.reset(f);
                    f
                }
            };
            self.f.set(face, FACE_NEW);
            for l in self.bm.loops_of_face(face) {
                let e = self.loop_edge(l);
                if !self.e.test(e, EDGE_FILL_INPUT) {
                    self.e.set(e, EDGE_FILL_NEW);
                }
            }
        }
    }

    /// The projection normal of a fill: corners of the boundary vote, the most
    /// bent one first.
    fn fill_normal(&self, verts: &[u32]) -> Vec3 {
        let mut fallback = Vec3::ZERO;
        let mut corners: Vec<(f32, Vec3)> = Vec::with_capacity(verts.len());
        for &v in verts {
            fallback += Vec3::from_array(self.vert_normal(v));
            let marked: Vec<u32> = self.bm.edges_of_vert(v).into_iter().filter(|&e| self.e.test(e, EDGE_FILL_INPUT)).collect();
            if let &[a, b] = marked.as_slice() {
                let co = Vec3::from_array(self.co(v));
                let [da, db] = [a, b].map(|e| co - Vec3::from_array(self.co(self.bm.edge_other_vert(e, v))));
                let n = da.cross(db);
                corners.push((n.length_squared(), if da.length_squared() > db.length_squared() { -n } else { n }));
            } else {
                corners.push((-1., Vec3::ZERO));
            }
        }
        let degenerate = corners.iter().all(|c| c.0 == -1.);
        let normal = if degenerate {
            fallback
        } else {
            corners.sort_by(|a, b| b.0.total_cmp(&a.0));
            let mut sum = corners[0].1;
            for &(value, mut n) in &corners {
                if value == -1. {
                    break;
                }
                if sum.dot(n) < 0. {
                    n = -n;
                }
                sum += n;
            }
            sum
        };
        normal.try_normalize().unwrap_or(Vec3::Z)
    }

    /// `BLI_polyfill_edge_calc_rotate_beauty__area` for the two triangles of `e`.
    fn rotate_beauty(&self, e: u32) -> f32 {
        const AREA_EPS: f32 = 1e-12;
        let l = self.first_loop(e);
        let r = self.radial_next(l);
        let quad = [self.prev(l), l, self.prev(r), self.next(l)].map(|l| Vec3::from_array(self.co(self.loop_vert(l))));
        let [v1, v2, v3, v4] = quad;
        let sum = (v2 - v3).cross(v3 - v4) + (v2 - v4).cross(v4 - v1);
        let scale = sum.length();
        if scale == 0. {
            return f32::MAX;
        }
        let [x, y] = Self::ortho_basis(sum / scale);
        let [p1, p2, p3, p4] = quad.map(|v| Vec2::new(x.dot(v), y.dot(v)));
        let area = |a: Vec2, b: Vec2, c: Vec2| (a - b).perp_dot(b - c);
        let sign = |value: f32| if value > 1e-5 { 1 } else if value < -1e-5 { -1 } else { 0 };
        let (a234, a241) = (area(p2, p3, p4), area(p2, p4, p1));
        if sign(a234 / scale) + sign(a241 / scale) == 0 {
            return f32::MAX;
        }
        let (a123, a134) = (area(p1, p2, p3), area(p1, p3, p4));
        if (a123 >= 0.) != (a134 >= 0.) || a123.abs() <= AREA_EPS || a134.abs() <= AREA_EPS {
            return f32::MAX;
        }
        if (a234 >= 0.) != (a241 >= 0.) {
            return f32::MAX;
        }
        if a234.abs() <= AREA_EPS || a241.abs() <= AREA_EPS {
            return -f32::MAX;
        }
        let (l12, l23, l34, l41) = (p1.distance(p2), p2.distance(p3), p3.distance(p4), p4.distance(p1));
        let (l13, l24) = (p1.distance(p3), p2.distance(p4));
        let current = a234.abs() / (l23 + l34 + l24) + a241.abs() / (l41 + l12 + l24);
        let rotated = a123.abs() / (l12 + l23 + l13) + a134.abs() / (l34 + l41 + l13);
        current - rotated
    }

    /// The edge's vertices and the two opposite it, each pair sorted.
    fn rotation_state(&self, e: u32) -> [[u32; 2]; 2] {
        let l = self.first_loop(e);
        let mut ends = self.bm.edges.items[e as usize].v;
        let mut tips = [self.loop_vert(self.prev(l)), self.loop_vert(self.prev(self.radial_next(l)))];
        ends.sort_unstable();
        tips.sort_unstable();
        [ends, tips]
    }

    /// `BM_mesh_beautify_fill`: rotate the edges between triangles until none improves.
    fn beautify(&mut self, mut edges: Vec<u32>) {
        let mut heap = Heap::new(edges.len());
        let mut seen: Vec<HashSet<[[u32; 2]; 2]>> = vec![HashSet::new(); edges.len()];
        let mut index = HashMap::new();
        for (i, &e) in edges.iter().enumerate() {
            index.insert(e, i);
            let cost = self.rotate_beauty(e);
            if cost < 0. {
                heap.insert(i, cost);
            }
        }
        while let Some(i) = heap.top(f32::INFINITY) {
            heap.pop();
            let old = edges[i];
            let Some(e) = self.rotate_edge(old, false, false) else { continue };
            index.remove(&old);
            index.insert(e, i);
            edges[i] = e;
            seen[i].insert(self.rotation_state(e));
            self.e.set(e, EDGE_FILL_NEW);
            let l = self.first_loop(e);
            let r = self.radial_next(l);
            for f in [self.loop_face(l), self.loop_face(r)] {
                self.f.set(f, FACE_MARK | FACE_NEW);
            }
            for side in [self.next(l), self.prev(l), self.next(r), self.prev(r)] {
                let other = self.loop_edge(side);
                let Some(&j) = index.get(&other) else { continue };
                heap.remove(j);
                if self.face_pair(other).is_none() {
                    continue;
                }
                let [ends, tips] = self.rotation_state(other);
                if seen[j].contains(&[tips, ends]) {
                    continue;
                }
                let cost = self.rotate_beauty(other);
                if cost < 0. {
                    heap.insert(j, cost);
                }
            }
        }
    }

    /// The `triangle_fill` of `mesh.fill`. Returns `geom.out` edges.
    pub(super) fn fill_edges(&mut self, input: &[u32], beauty: bool) -> Vec<u32> {
        self.triangle_fill(input);
        if beauty {
            for f in super::alive(&self.bm.faces).collect::<Vec<_>>() {
                if self.f.test(f, FACE_NEW) && self.face_len(f) == 3 {
                    self.f.set(f, FACE_MARK);
                }
            }
            // Every edge that is not part of the filled boundary.
            let rotatable = super::alive(&self.bm.edges)
                .filter(|&e| !self.e.test(e, EDGE_FILL_INPUT))
                .filter(|&e| self.rotate_check(e))
                .filter(|&e| self.face_pair(e).is_some_and(|f| f.iter().all(|&f| self.f.test(f, FACE_MARK))))
                .collect();
            self.beautify(rotatable);
        }
        super::alive(&self.bm.edges).filter(|&e| self.e.test(e, EDGE_FILL_NEW)).collect()
    }
}
