//! Blender's exact constrained Delaunay triangulation (`delaunay_2d.cc`), for
//! the `CDT_INSIDE` output. Edge and face allocation order is kept: it decides
//! the order in which the exact Boolean creates new vertices.
use super::{Edge, Point, exact, key};
use rustc_hash::FxHashMap;

const NONE: usize = usize::MAX;

/// One side of an edge; the other side is `e ^ 1`.
#[derive(Clone, Copy)]
struct HalfEdge {
    vertex: usize,
    face: usize,
    next: usize,
    rot: usize,
}

struct Face {
    deleted: bool,
    edge: usize,
    visit: u32,
    origins: Vec<u32>,
}

enum Stop {
    Vertex(usize),
    /// A point inside the edge `entry`, with the vertex made there once split.
    Cross(Box<Point>, usize),
    Skipped,
}

struct Crossing {
    stop: Stop,
    entry: usize,
    exit: usize,
}

struct Cdt {
    points: Vec<Point>,
    axes: [usize; 2],
    edges: Vec<HalfEdge>,
    constraint: Vec<Vec<u32>>,
    vertex_edge: Vec<usize>,
    vertex_visit: Vec<u32>,
    faces: Vec<Face>,
    outer: usize,
    visit: u32,
}

impl Cdt {
    fn vertex(&self, e: usize) -> usize { self.edges[e].vertex }
    fn next(&self, e: usize) -> usize { self.edges[e].next }
    fn rot(&self, e: usize) -> usize { self.edges[e].rot }
    fn face(&self, e: usize) -> usize { self.edges[e].face }
    fn prev(&self, e: usize) -> usize { self.rot(e) ^ 1 }
    fn end(&self, e: usize) -> usize { self.vertex(e ^ 1) }
    fn constrained(&self, e: usize) -> bool { !self.constraint[e / 2].is_empty() }

    fn orient(&self, a: usize, b: usize, c: usize) -> i8 {
        exact::orient2d([a, b, c].map(|i| &self.points[i]), self.axes)
    }

    fn in_circle(&self, a: usize, b: usize, c: usize, d: usize) -> bool {
        exact::in_circle([a, b, c, d].map(|i| &self.points[i]), self.axes)
    }

    fn add_vertex(&mut self, point: Point) -> usize {
        self.points.push(point);
        self.vertex_edge.push(NONE);
        self.vertex_visit.push(0);
        self.points.len() - 1
    }

    fn add_face(&mut self) -> usize {
        self.faces.push(Face { deleted: false, edge: NONE, visit: 0, origins: Vec::new() });
        self.faces.len() - 1
    }

    fn add_edge(&mut self, a: usize, b: usize, left: usize, right: usize) -> usize {
        let e = self.edges.len();
        self.edges.push(HalfEdge { vertex: a, face: left, next: NONE, rot: NONE });
        self.edges.push(HalfEdge { vertex: b, face: right, next: NONE, rot: NONE });
        self.constraint.push(Vec::new());
        if self.vertex_edge[a] == NONE { self.vertex_edge[a] = e; }
        if self.vertex_edge[b] == NONE { self.vertex_edge[b] = e ^ 1; }
        e
    }

    fn set(&mut self, e: usize, next: usize, rot: usize) {
        self.edges[e].next = next;
        self.edges[e].rot = rot;
    }

    fn add_diagonal(&mut self, a: usize, b: usize) -> usize {
        let old = self.face(a);
        let new = self.add_face();
        let (p, q) = (self.prev(a), self.prev(b));
        let (p_sym, q_sym) = (p ^ 1, q ^ 1);
        let e = self.add_edge(self.vertex(a), self.vertex(b), new, old);
        self.set(e, b, p_sym);
        self.set(e ^ 1, a, q_sym);
        self.edges[q].next = e ^ 1;
        self.edges[p].next = e;
        self.edges[a].rot = e;
        self.edges[b].rot = e ^ 1;
        let mut s = b;
        while s != e {
            self.edges[s].face = new;
            s = self.next(s);
        }
        self.faces[new].origins = self.faces[old].origins.clone();
        e
    }

    /// Attach the free vertex `v` to the lone edge `se`.
    fn add_tail(&mut self, v: usize, se: usize) -> usize {
        let (turn, face) = (self.rot(se), self.face(se));
        let turn_sym = turn ^ 1;
        let e = self.add_edge(v, self.vertex(se), face, face);
        self.set(e, se, e);
        self.set(e ^ 1, e, turn);
        self.edges[se].rot = e ^ 1;
        self.edges[turn_sym].next = e ^ 1;
        e
    }

    fn connect(&mut self, a: usize, b: usize) -> usize {
        let (p, q) = (self.rot(a), self.rot(b));
        let e = self.add_edge(self.vertex(a), self.vertex(b), self.outer, self.outer);
        self.set(e, b, p);
        self.set(e ^ 1, a, q);
        self.edges[a].rot = e;
        self.edges[b].rot = e ^ 1;
        self.edges[p ^ 1].next = e;
        self.edges[q ^ 1].next = e ^ 1;
        e
    }

    fn split_edge(&mut self, se: usize, point: Point) -> usize {
        let sym = se ^ 1;
        let v = self.add_vertex(point);
        let (end, after) = (self.end(se), self.next(se));
        let before_sym = self.prev(sym);
        let before_sym_sym = before_sym ^ 1;
        let e = self.add_edge(v, end, self.face(se), self.face(sym));
        self.edges[sym].vertex = v;
        self.edges[se].next = e;
        self.set(e, after, sym);
        self.edges[e ^ 1].next = sym;
        self.edges[sym].rot = e;
        self.edges[after].rot = e ^ 1;
        self.edges[e ^ 1].rot = before_sym_sym;
        self.edges[before_sym].next = e ^ 1;
        if self.vertex_edge[end] == sym { self.vertex_edge[end] = e ^ 1; }
        self.constraint[e / 2] = self.constraint[se / 2].clone();
        v
    }

    fn delete(&mut self, se: usize) {
        let sym = se ^ 1;
        let (a, b) = (self.vertex(se), self.vertex(sym));
        let (left, right) = (self.face(se), self.face(sym));
        let (f, h, i, j) = (self.next(se), self.prev(se), self.next(sym), self.prev(sym));
        let (j_sym, h_sym) = (j ^ 1, h ^ 1);
        let (a_alone, b_alone) = (i == se, f == sym);
        if !a_alone {
            self.edges[h].next = i;
            self.edges[i].rot = h_sym;
        }
        if !b_alone {
            self.edges[j].next = f;
            self.edges[f].rot = j_sym;
        }
        if !a_alone && !b_alone && left != right {
            let mut k = i;
            while k != f {
                self.edges[k].face = left;
                k = self.next(k);
            }
        }
        if a_alone { self.vertex_edge[a] = NONE; } else if self.vertex_edge[a] == se { self.vertex_edge[a] = i; }
        if b_alone { self.vertex_edge[b] = NONE; } else if self.vertex_edge[b] == sym { self.vertex_edge[b] = f; }
        self.set(se, NONE, NONE);
        self.set(sym, NONE, NONE);
        if !a_alone && !b_alone && left != right {
            self.faces[right].deleted = true;
            if self.outer == right { self.outer = left; }
        } else if a_alone && b_alone {
            if left == self.outer {
                if self.faces[left].edge == se || self.faces[left].edge == sym { self.faces[left].edge = NONE; }
            } else {
                self.faces[left].deleted = true;
            }
        }
    }

    /// Guibas-Stolfi divide and conquer over lexicographically sorted sites,
    /// returning the hull edges at the leftmost and rightmost sites.
    fn divide(&mut self, sites: &[usize]) -> (usize, usize) {
        if sites.len() <= 3 {
            let e = self.add_edge(sites[0], sites[1], self.outer, self.outer);
            self.set(e, e ^ 1, e);
            self.set(e ^ 1, e, e ^ 1);
            let Some(&c) = sites.get(2) else { return (e, e ^ 1); };
            let g = self.add_tail(c, e ^ 1);
            return match self.orient(sites[0], sites[1], c) {
                1 => {
                    self.add_diagonal(g, e);
                    (e, g)
                }
                -1 => {
                    self.add_diagonal(e, g);
                    (self.rot(e), self.rot(g))
                }
                _ => (e, g),
            };
        }
        let (left, right) = sites.split_at(sites.len() / 2);
        let (mut ldo, mut ldi) = self.divide(left);
        let (mut rdi, mut rdo) = self.divide(right);
        loop {
            if self.orient(self.vertex(rdi), self.vertex(ldi), self.end(ldi)) > 0 {
                ldi = self.next(ldi);
            } else if self.orient(self.vertex(ldi), self.end(rdi), self.vertex(rdi)) > 0 {
                rdi = self.rot(rdi ^ 1);
            } else {
                break;
            }
        }
        let mut base = self.connect(self.next(rdi ^ 1), ldi);
        if self.vertex(ldi) == self.vertex(ldo) { ldo = base ^ 1; }
        if self.vertex(rdi) == self.vertex(rdo) { rdo = base; }
        loop {
            let base_sym = base ^ 1;
            let mut l = self.rot(base_sym);
            let mut r = self.next(base_sym);
            let above = |cdt: &Self, se: usize| cdt.orient(cdt.end(se), cdt.vertex(base_sym), cdt.vertex(base)) > 0;
            if above(self, l) {
                while self.in_circle(self.vertex(base_sym), self.vertex(base), self.end(l), self.end(self.rot(l))) {
                    let next = self.rot(l);
                    self.delete(l ^ 1);
                    l = next;
                }
            }
            if above(self, r) {
                while self.in_circle(self.vertex(base_sym), self.vertex(base), self.end(r), self.end(self.next(r ^ 1))) {
                    let next = self.next(r ^ 1);
                    self.delete(r);
                    r = next;
                }
            }
            let (l_valid, r_valid) = (above(self, l), above(self, r));
            if !l_valid && !r_valid { break; }
            base = if !l_valid
                || r_valid && self.in_circle(self.end(l), self.vertex(l), self.vertex(r), self.end(r))
            {
                self.add_diagonal(self.next(r), base_sym)
            } else {
                self.add_diagonal(self.next(base_sym), l ^ 1)
            };
        }
        (ldo, rdo)
    }

    fn between(&self, a: usize, b: usize) -> Option<usize> {
        let first = self.vertex_edge[a];
        if first == NONE { return None; }
        let mut t = first;
        loop {
            if self.end(t) == b { return Some(t); }
            t = self.rot(t);
            if t == first { return None; }
        }
    }

    fn with_face(&self, v: usize, face: usize) -> Option<usize> {
        let first = self.vertex_edge[v];
        let mut t = first;
        loop {
            if self.face(t) == face { return Some(t); }
            t = self.rot(t);
            if t == first { return None; }
        }
    }

    fn redelaunay(&mut self, base: usize, work: &mut Vec<usize>) {
        work.clear();
        work.push(base);
        // Depth first in the order of the recursion: `bc` before `ca`.
        while let Some(se) = work.pop() {
            if self.face(se) == self.outer || self.face(se ^ 1) == self.outer { continue; }
            let second = self.next(se);
            let first = self.next(second);
            if self.next(first) == se { continue; }
            let (a, b) = (self.vertex(se), self.vertex(second));
            let mut corner = first;
            let mut s = self.next(first);
            while s != se {
                if self.in_circle(a, b, self.vertex(corner), self.vertex(s)) { corner = s; }
                s = self.next(s);
            }
            let c = self.vertex(corner);
            let bc = self.between(b, c).is_none().then(|| self.add_diagonal(second, corner));
            let ca = self.between(c, a).is_none().then(|| self.add_diagonal(corner, se));
            if let Some(ca) = ca { work.push(ca ^ 1); }
            if let Some(bc) = bc { work.push(bc ^ 1); }
        }
    }

    fn through(&self, v: usize, exit: usize, at: &mut Crossing) -> Crossing {
        let mut next = Crossing { stop: Stop::Vertex(v), entry: NONE, exit: NONE };
        if matches!(at.stop, Stop::Vertex(_)) {
            at.exit = exit;
        } else {
            let mut se = at.entry ^ 1;
            if self.vertex(se) != v {
                se = self.next(se);
                if self.vertex(se) != v { se = self.next(se); }
            }
            next.entry = se;
        }
        next
    }

    /// The crossing of the ray from `from` to `to` with the side `t`.
    fn cross(&self, from: &Point, to: usize, t: usize, at: &mut Crossing) -> Crossing {
        let (va, vb) = (self.vertex(t), self.vertex(self.next(t)));
        let back = self.next(self.next(t));
        let side_b = self.next(t) ^ 1;
        let (a, b, to_point) = (&self.points[va], &self.points[vb], &self.points[to]);
        match exact::line_crossing([a, b], [from, to_point], self.axes) {
            exact::Crossing::Start => self.through(va, back, at),
            exact::Crossing::End => self.through(vb, side_b, at),
            exact::Crossing::Parallel => {
                let xy = |p: &Point| {
                    let p = p.to_double();
                    glam::DVec2::new(p[self.axes[0]], p[self.axes[1]])
                };
                if xy(a).distance_squared(xy(to_point)) <= xy(b).distance_squared(xy(to_point)) {
                    self.through(va, back, at)
                } else {
                    self.through(vb, side_b, at)
                }
            }
            exact::Crossing::Inside(point) => {
                if matches!(at.stop, Stop::Vertex(_)) { at.exit = back; }
                Crossing { stop: Stop::Cross(point, NONE), entry: t, exit: NONE }
            }
        }
    }

    fn crossing_from_vertex(&self, at: &mut Crossing, v: usize, to: usize) -> Option<Crossing> {
        let first = self.vertex_edge[v];
        let mut t = first;
        loop {
            let va = self.end(t);
            let vb = self.vertex(self.next(self.next(t)));
            let side = self.orient(self.vertex(t), va, to);
            if side == 0 && exact::between_2d([&self.points[v], &self.points[va], &self.points[to]], self.axes) {
                return Some(self.through(va, t, at));
            }
            if self.face(t) != self.outer && side > 0 && self.orient(v, vb, to) < 0 {
                return Some(self.cross(&self.points[v], to, self.next(t), at));
            }
            t = self.rot(t);
            if t == first { return None; }
        }
    }

    fn crossing_from_edge(&self, at: &mut Crossing, to: usize) -> Crossing {
        let Stop::Cross(point, _) = &at.stop else { unreachable!("edge crossing") };
        let point = point.clone();
        let ac = self.next(at.entry ^ 1);
        let c = self.vertex(self.next(ac));
        match exact::orient2d([&point, &self.points[to], &self.points[c]], self.axes) {
            -1 => self.cross(&point, to, self.next(ac), at),
            1 => self.cross(&point, to, ac, at),
            _ => Crossing { stop: Stop::Vertex(c), entry: self.next(ac), exit: NONE },
        }
    }

    /// Make the segment `v1`-`v2` a constraint, returning its first edge.
    fn constrain(&mut self, v1: usize, v2: usize, id: u32, work: &mut Vec<usize>) -> Option<usize> {
        fn mark(ids: &mut Vec<u32>, id: u32) {
            if !ids.contains(&id) { ids.push(id); }
        }
        if v1 == v2 { return None; }
        if let Some(t) = self.between(v1, v2) {
            mark(&mut self.constraint[t / 2], id);
            return Some(t / 2 * 2);
        }
        self.visit += 1;
        let visit = self.visit;
        let mut path = vec![Crossing { stop: Stop::Vertex(v1), entry: NONE, exit: NONE }];
        while !matches!(path.last().unwrap().stop, Stop::Vertex(v) if v == v2) {
            if path.len() == 100_000 { return None; }
            let at = path.last_mut().unwrap();
            let next = match at.stop {
                Stop::Vertex(v) => self.crossing_from_vertex(at, v, v2)?,
                _ => self.crossing_from_edge(at, v2),
            };
            if let Stop::Vertex(v) = next.stop {
                if self.vertex_visit[v] == visit { return None; }
                self.vertex_visit[v] = visit;
            }
            path.push(next);
        }
        // An edge crossing next to a later vertex on that edge collapses onto it.
        for i in 2..path.len() {
            let Stop::Vertex(v) = path[i].stop else { continue; };
            let mut j = i - 1;
            while j > 0 {
                match path[j].stop {
                    Stop::Vertex(u) if u != v => break,
                    Stop::Cross(..) if self.vertex(path[j].entry) != v && self.end(path[j].entry) != v => break,
                    _ => {}
                }
                path[j].stop = Stop::Skipped;
                j -= 1;
            }
            if j < i - 1 {
                match path[j].stop {
                    Stop::Vertex(u) => {
                        path[j].exit = self.between(u, v)?;
                        path[i].entry = NONE;
                    }
                    _ => {
                        let face = self.face(path[j].entry ^ 1);
                        path[i].entry = self.with_face(v, face)?;
                    }
                }
            }
        }
        for crossing in &mut path {
            if !self.constrained_crossing(crossing) { continue; }
            let entry = crossing.entry;
            let Stop::Cross(point, made) = &mut crossing.stop else { unreachable!("edge crossing") };
            *made = self.split_edge(entry, (**point).clone());
        }
        for crossing in &path {
            if matches!(crossing.stop, Stop::Cross(..)) && !self.constrained(crossing.entry) {
                self.delete(crossing.entry);
            }
        }
        let mut first = None;
        let mut start = path[0].exit;
        for i in 1..path.len() {
            let (mut t, mut after) = (NONE, NONE);
            match path[i].stop {
                Stop::Skipped => continue,
                Stop::Cross(_, made) => {
                    if made != NONE {
                        t = self.vertex_edge[made];
                        after = self.next(t ^ 1);
                    }
                }
                Stop::Vertex(_) => {
                    t = path[i].entry;
                    after = path[i].exit;
                    if t == NONE {
                        let before = path[..i].iter().rfind(|c| !matches!(c.stop, Stop::Skipped))?;
                        let edge = before.exit / 2 * 2;
                        mark(&mut self.constraint[edge / 2], id);
                        first.get_or_insert(edge);
                    }
                }
            }
            if t != NONE {
                let edge = if self.end(start) == self.vertex(t) {
                    start / 2 * 2
                } else {
                    self.add_diagonal(start, t)
                };
                mark(&mut self.constraint[edge / 2], id);
                first.get_or_insert(edge);
                self.redelaunay(edge, work);
                self.redelaunay(edge ^ 1, work);
            }
            if i < path.len() - 1 && after != NONE { start = after; }
        }
        first
    }

    fn constrained_crossing(&self, crossing: &Crossing) -> bool {
        matches!(crossing.stop, Stop::Cross(..)) && self.constrained(crossing.entry)
    }

    fn label(&mut self, start: usize, face_id: u32, boundary: std::ops::Range<u32>, stack: &mut Vec<usize>) {
        self.visit += 1;
        let visit = self.visit;
        stack.clear();
        stack.push(start);
        while let Some(se) = stack.pop() {
            let f = self.face(se);
            let face = &mut self.faces[f];
            if face.visit == visit { continue; }
            face.visit = visit;
            if !face.origins.contains(&face_id) { face.origins.push(face_id); }
            let mut e = self.next(se);
            while e != se {
                if self.faces[self.face(e ^ 1)].visit != visit
                    && !self.constraint[e / 2].iter().any(|id| boundary.contains(id))
                {
                    stack.push(e ^ 1);
                }
                e = self.next(e);
            }
        }
    }

    fn dissolve(&mut self, mut se: usize) {
        if self.face(se ^ 1) == self.outer { se ^= 1; }
        let sym = se ^ 1;
        let outer = self.outer;
        if self.faces[outer].edge == se || self.faces[outer].edge == sym {
            let after = self.next(self.next(se));
            self.faces[outer].edge = if after == se { NONE } else { after };
        } else {
            let (a_alone, b_alone) = (self.next(sym) == se, self.next(se) == sym);
            let (left, right) = (self.face(se), self.face(sym));
            if self.faces[left].edge == se {
                self.faces[left].edge = if b_alone { self.prev(se) } else { self.next(se) };
            }
            if self.faces[right].edge == sym {
                self.faces[right].edge = if a_alone { self.prev(sym) } else { self.next(sym) };
            }
        }
        self.delete(se);
    }

    /// Flood the outside inwards up to the constraint edges (`CDT_INSIDE`).
    fn remove_outside(&mut self) {
        self.visit += 1;
        let visit = self.visit;
        self.faces[self.outer].visit = visit;
        let mut stack = Vec::new();
        let start = self.faces[self.outer].edge;
        if start == NONE { return; }
        let mut se = start;
        loop {
            let other = self.face(se ^ 1);
            if !self.constrained(se) && self.faces[other].visit != visit { stack.push(other); }
            se = self.next(se);
            if se == start { break; }
        }
        let mut dissolve = Vec::new();
        while let Some(f) = stack.pop() {
            if self.faces[f].visit == visit { continue; }
            self.faces[f].visit = visit;
            let start = self.faces[f].edge;
            let mut se = start;
            loop {
                if !self.constrained(se) {
                    let other = self.face(se ^ 1);
                    if self.faces[other].visit != visit { stack.push(other); } else { dissolve.push(se); }
                }
                se = self.next(se);
                if se == start { break; }
            }
            while let Some(se) = dissolve.pop() {
                if self.next(se) != NONE { self.dissolve(se); }
            }
        }
    }
}

pub(super) struct Triangulation {
    /// The input points followed by those made where constraints cross.
    pub points: Vec<Point>,
    /// Faces in allocation order with the input faces covering each.
    pub faces: Vec<(Vec<usize>, Vec<u32>)>,
    /// The constraint ids of each output edge: loose edge `i` is `i`, side `j`
    /// of input face `f` is `(f + 1) * face_edge_offset + j`.
    pub edges: FxHashMap<Edge, Vec<u32>>,
    pub face_edge_offset: u32,
}

pub(super) fn triangulate(
    points: Vec<Point>,
    axes: [usize; 2],
    constraints: &[[usize; 2]],
    faces: &[Vec<usize>],
) -> Triangulation {
    let n = points.len();
    let mut order: Vec<_> = (0..n).collect();
    order.sort_by(|&a, &b| {
        points[a].cmp_axis(&points[b], axes[0])
            .then_with(|| points[a].cmp_axis(&points[b], axes[1]))
            .then(a.cmp(&b))
    });
    let mut merge: Vec<_> = (0..n).collect();
    let mut sites = Vec::with_capacity(n);
    for &v in &order {
        match sites.last() {
            Some(&site)
                if axes.iter().all(|&axis| points[v].cmp_axis(&points[site], axis).is_eq()) => merge[v] = site,
            _ => sites.push(v),
        }
    }
    let mut cdt = Cdt {
        points,
        axes,
        edges: Vec::with_capacity(n * 6),
        constraint: Vec::with_capacity(n * 3),
        vertex_edge: vec![NONE; n],
        vertex_visit: vec![0; n],
        faces: Vec::new(),
        outer: 0,
        visit: 0,
    };
    cdt.add_face();
    if sites.len() > 1 { cdt.divide(&sites); }
    let mut work = Vec::new();
    for (i, &[a, b]) in constraints.iter().enumerate() {
        cdt.constrain(merge[a], merge[b], i as u32, &mut work);
    }
    let face_edge_offset = faces.iter().map(Vec::len).fold(constraints.len(), usize::max) as u32;
    let mut stack = Vec::new();
    let mut start = None;
    for (f, face) in faces.iter().enumerate() {
        if face.len() <= 2 { continue; }
        let first = (f as u32 + 1) * face_edge_offset;
        let mut area = 0.0;
        for i in 0..face.len() {
            let [a, b] = [merge[face[i]], merge[face[(i + 1) % face.len()]]];
            let [p, q] = [a, b].map(|v| cdt.points[v].to_double());
            area += p[axes[0]] * q[axes[1]] - p[axes[1]] * q[axes[0]];
            if let Some(edge) = cdt.constrain(a, b, first + i as u32, &mut work) {
                start = Some(if cdt.vertex(edge) == a { edge } else { edge ^ 1 });
            }
        }
        // Clockwise faces would label their surroundings.
        if let Some(start) = start && area >= 0.0 {
            cdt.label(start, f as u32, first..first + face.len() as u32, &mut stack);
        }
    }
    for e in 0..cdt.edges.len() {
        if cdt.next(e) == NONE { continue; }
        let f = cdt.face(e);
        if cdt.faces[f].edge == NONE { cdt.faces[f].edge = e; }
    }
    if !cdt.edges.is_empty() { cdt.remove_outside(); }
    let mut out = Vec::new();
    for (f, face) in cdt.faces.iter().enumerate() {
        if face.deleted || f == cdt.outer || face.edge == NONE { continue; }
        let mut vertices = Vec::with_capacity(3);
        let mut se = face.edge;
        loop {
            vertices.push(cdt.vertex(se));
            se = cdt.next(se);
            if se == face.edge { break; }
        }
        out.push((vertices, face.origins.clone()));
    }
    let edges = cdt.edges.chunks_exact(2).zip(cdt.constraint)
        .filter(|(half, _)| half[0].next != NONE)
        .map(|(half, ids)| (key(half[0].vertex, half[1].vertex), ids))
        .collect();
    Triangulation { points: cdt.points, faces: out, edges, face_edge_offset }
}
