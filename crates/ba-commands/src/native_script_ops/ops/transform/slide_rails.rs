//! Edge-slide directions of each selected vertex, as Blender builds them from the BMesh.

use super::super::viewport::Viewport;
use super::*;
use ba_core::bmesh::Mesh;
use glam::{Vec2, Vec3};
use std::collections::HashMap;

const NONE: usize = usize::MAX;

pub(super) struct EdgeRails {
    /// Selected vertex and its two slide offsets.
    pub(super) rails: Vec<(usize, [Vec3; 2])>,
    /// The vertex whose rail drives even mode and the mouse value.
    pub(super) current: usize,
}

/// Where the slide is seen from: the region pixel of the pointer and the object transform.
pub(super) struct SlideView {
    pub(super) view: Option<Viewport>,
    pub(super) world: DMat4,
    pub(super) pointer: Vec2,
    pub(super) occlude: bool,
}

#[derive(Clone, Copy, Default)]
struct Side { face: Option<usize>, to: Option<usize>, at: Vec3 }

#[derive(Clone, Copy)]
struct Step { i: usize, edge: Option<usize>, inner: bool, sides: [Side; 2] }

impl Step {
    const EMPTY: Self = Self { i: NONE, edge: None, inner: false, sides: [Side { face: None, to: None, at: Vec3::ZERO }; 2] };
}

/// Loops are `(face, corner)`; a radial list is in face order, BMesh iterates it from the last one.
struct Topology<'a> {
    mesh: &'a Mesh,
    points: &'a [Vec3],
    radial: Vec<Vec<(usize, usize)>>,
    vertex_edges: Vec<Vec<usize>>,
    edge_of: HashMap<[usize; 2], usize>,
}

impl Topology<'_> {
    fn vertex(&self, (f, c): (usize, usize)) -> usize { self.mesh.faces[f].corners[c].vertex }
    fn step(&self, (f, c): (usize, usize), by: usize) -> (usize, usize) { (f, (c + by) % self.mesh.faces[f].corners.len()) }
    fn next(&self, l: (usize, usize)) -> (usize, usize) { self.step(l, 1) }
    fn prev(&self, l: (usize, usize)) -> (usize, usize) { self.step(l, self.mesh.faces[l.0].corners.len() - 1) }
    fn loop_edge(&self, l: (usize, usize)) -> usize {
        let [a, b] = [self.vertex(l), self.vertex(self.next(l))];
        self.edge_of[&[a.min(b), a.max(b)]]
    }
    fn radial_next(&self, l: (usize, usize)) -> (usize, usize) {
        let ring = &self.radial[self.loop_edge(l)];
        ring[(ring.iter().position(|&o| o == l).unwrap_or(0) + 1) % ring.len()]
    }
    fn boundary_between(&self, a: usize, b: usize) -> bool {
        self.edge_of.get(&[a.min(b), a.max(b)]).is_some_and(|&e| self.radial[e].len() == 1)
    }
    fn inner(&self, v: usize) -> bool {
        self.vertex_edges[v].len() == 2 && self.vertex_edges[v].iter().all(|&e| self.radial[e].len() != 1)
    }

    /// Where a slide across the face of `l` ends for this corner.
    fn across(&self, l: (usize, usize)) -> Vec3 {
        if self.mesh.faces[l.0].corners.len() == 4 { return self.points[self.vertex(self.step(l, 2))]; }
        let [previous, here, next] = [self.prev(l), l, self.next(l)].map(|l| self.points[self.vertex(l)]);
        let normal = ((here - previous).normalize_or_zero() + (next - here).normalize_or_zero()).normalize_or_zero();
        let last = self.prev(l);
        let mut at = self.next(l);
        let mut best = None::<(f32, Vec3)>;
        loop {
            let [a, b] = [at, self.next(at)].map(|l| self.points[self.vertex(l)]);
            let denominator = (b - a).dot(normal);
            if denominator.abs() > f32::EPSILON {
                let factor = (here - a).dot(normal) / denominator;
                if factor > -f32::EPSILON && factor < 1. + f32::EPSILON {
                    let hit = a + (b - a) * factor;
                    let distance = hit.distance_squared(here);
                    if best.is_none_or(|(d, _)| distance < d) { best = Some((distance, hit)); }
                }
            }
            at = self.next(at);
            if at == last { break; }
        }
        best.map_or_else(|| (previous + next) * 0.5, |(_, hit)| hit)
    }

    /// Which of the two slide directions of `here` the face `f` continues.
    fn best_side(&self, here: &Step, other: &Step, vertex: usize, l: (usize, usize), to: usize) -> (usize, bool) {
        let f = l.0;
        for side in 0..2 {
            if other.sides[side].face == Some(f) || other.sides[side].to == Some(to) { return (side, false); }
        }
        if other.sides.iter().any(|s| s.face.is_some()) {
            let edge_loop = if self.vertex(self.next(l)) == to { l } else { self.prev(l) };
            let mut at = self.radial_next(edge_loop);
            while at.0 != edge_loop.0 {
                if other.sides[0].face == Some(at.0) { return (0, true); }
                if other.sides[1].face == Some(at.0) { return (1, true); }
                at = self.radial_next(if self.vertex(at) == vertex { self.prev(at) } else { self.next(at) });
            }
        }
        if here.sides.iter().any(|s| s.face.is_none()) { return (usize::from(here.sides[0].face.is_some()), false); }
        let boundary = here.sides.map(|s| s.to.is_some_and(|to| self.boundary_between(vertex, to)));
        if boundary[0] != boundary[1] { return (usize::from(boundary[1]), true); }
        let from = self.points[vertex];
        let current = self.points[to] - from;
        let dots = here.sides.map(|s| current.dot((s.at - from).normalize_or_zero()));
        (usize::from(dots[0] < dots[1]), true)
    }
}

/// The point midway between the closest points of two lines, when they meet inside the cone of
/// the two inner destinations seen from `origin`.
fn fork_destination(origin: Vec3, [a0, a1, b0, b1]: [Vec3; 4]) -> Vec3 {
    let fallback = (a1 + b0) * 0.5;
    let (u, v) = (a1 - a0, b1 - b0);
    let w = a0 - b0;
    let n = u.cross(v);
    let size = n.length_squared();
    if size == 0. { return fallback; }
    let first = a0 + u * (v.cross(w).dot(n) / size);
    let second = b0 + v * (u.cross(w).dot(n) / size);
    let [d1, d2] = [a1, b0].map(|p| (p - origin).normalize_or_zero());
    let normal = d1.cross(d2);
    let length = normal.length();
    if length < f32::EPSILON { return fallback; }
    let normal = normal / length;
    let planes = [normal.cross(d1), d2.cross(normal)];
    if planes.iter().any(|p| p.length() < f32::EPSILON) { return fallback; }
    let inside = |p: Vec3| planes.iter().all(|plane| (p - origin).dot(plane.normalize_or_zero()) > 0.);
    if inside(first) && ((first - second).length_squared() <= f32::EPSILON || inside(second)) { (first + second) * 0.5 }
    else { fallback }
}

fn ray_triangle(origin: Vec3, direction: Vec3, [a, b, c]: [Vec3; 3]) -> Option<f32> {
    let (ab, ac) = (b - a, c - a);
    let p = direction.cross(ac);
    let determinant = ab.dot(p);
    if determinant.abs() < 1e-12 { return None; }
    let s = origin - a;
    let u = s.dot(p) / determinant;
    let q = s.cross(ab);
    let v = direction.dot(q) / determinant;
    let t = ac.dot(q) / determinant;
    (u >= 0. && v >= 0. && u + v <= 1. && t >= 0.).then_some(t)
}

impl Topology<'_> {
    /// `BMBVH_EdgeVisible`: rays from the edge ends and middle towards the region's view origin.
    fn edge_visible(&self, edge: usize, origin: Vec3, hidden: &[i32]) -> bool {
        let [a, b] = self.mesh.edges[edge].map(|v| self.points[v]);
        let middle = (a + b) * 0.5;
        let blocked = |from: Vec3| {
            let mut limit = (origin - from).length();
            let direction = (origin - from).normalize_or_zero();
            let from = from + direction * 0.01;
            let mut hit = None;
            for (f, face) in self.mesh.faces.iter().enumerate() {
                if hidden.get(f).is_some_and(|&h| h != 0) { continue; }
                let corner = |i: usize| self.points[face.corners[i].vertex];
                for i in 1..face.corners.len() - 1 {
                    if let Some(t) = ray_triangle(from, direction, [corner(0), corner(i), corner(i + 1)])
                        && t < limit {
                        limit = t;
                        hit = Some(f);
                    }
                }
            }
            hit.is_some_and(|f| !self.radial[edge].iter().any(|&(o, _)| o == f))
        };
        !blocked(middle + (a - middle) * 0.99) || !blocked(middle) || !blocked(middle + (b - middle) * 0.99)
    }
}

/// `None` when the selection is not a set of edge chains Blender can slide.
pub(super) fn edge_rails(mesh: &Mesh, points: &[Vec3], selected_verts: &[usize], selected_edges: &[usize],
    hidden_edges: &[i32], hidden_faces: &[i32], single: bool, view: &SlideView) -> Option<EdgeRails> {
    let mut edge_of = HashMap::with_capacity(mesh.edges.len());
    let mut vertex_edges = vec![Vec::new(); points.len()];
    for (e, &[a, b]) in mesh.edges.iter().enumerate() {
        edge_of.insert([a.min(b), a.max(b)], e);
        vertex_edges[a].push(e);
        vertex_edges[b].push(e);
    }
    let mut radial = vec![Vec::new(); mesh.edges.len()];
    for (f, face) in mesh.faces.iter().enumerate() {
        let n = face.corners.len();
        for c in 0..n {
            let [a, b] = [face.corners[c].vertex, face.corners[(c + 1) % n].vertex];
            radial[*edge_of.get(&[a.min(b), a.max(b)])?].push((f, c));
        }
    }
    let topology = Topology { mesh, points, radial, vertex_edges, edge_of };
    let mut slot = vec![NONE; points.len()];
    for (i, &v) in selected_verts.iter().enumerate() { slot[v] = i; }
    let mut connected = vec![[NONE; 2]; selected_verts.len()];
    let mut selected_edge = vec![false; mesh.edges.len()];
    for &e in selected_edges {
        selected_edge[e] = true;
        if !matches!(topology.radial[e].len(), 1 | 2) { return None; }
        let [a, b] = mesh.edges[e].map(|v| slot[v]);
        if a == NONE || b == NONE { continue; }
        for (from, to) in [(a, b), (b, a)] { let slot = usize::from(connected[from][0] != NONE); connected[from][slot] = to; }
    }
    if selected_verts.is_empty() || selected_verts.iter()
        .any(|&v| !matches!(topology.vertex_edges[v].iter().filter(|&&e| selected_edge[e]).count(), 1 | 2)) { return None; }

    let other = |i: usize, not: usize| if connected[i][0] != not { connected[i][0] } else { connected[i][1] };
    let step = |i: usize| {
        let mut step = Step::EMPTY;
        step.i = i;
        if i != NONE { step.inner = topology.inner(selected_verts[i]); }
        step
    };
    let between = |a: usize, b: usize| {
        let [a, b] = [selected_verts[a], selected_verts[b]];
        topology.edge_of.get(&[a.min(b), a.max(b)]).copied()
    };
    let mut directions = vec![[Vec3::ZERO; 2]; selected_verts.len()];
    let mut group = vec![NONE; selected_verts.len()];
    let mut groups = 0;
    for start in 0..selected_verts.len() {
        if group[start] != NONE { continue; }
        let mut first = start;
        let mut before = connected[start][1];
        while before != NONE && before != start {
            let following = other(before, first);
            first = before;
            before = following;
        }
        let mut next = step(other(first, before));
        let mut current = step(first);
        if next.i != NONE { current.edge = between(current.i, next.i); }
        let mut previous = Step::EMPTY;
        let mut visits = 0;
        while current.i != NONE && visits <= selected_verts.len() + 1 {
            visits += 1;
            let mut following = Step::EMPTY;
            if next.i != NONE {
                following = step(other(next.i, current.i));
                if following.i != NONE { next.edge = between(next.i, following.i); }
                let linked = current;
                let ring = &topology.radial[current.edge?];
                let vertex = selected_verts[current.i];
                // BMesh starts at the most recently added loop.
                let count = ring.len();
                for k in 0..count {
                    let l = ring[(k + count - 1) % count];
                    let forward = topology.vertex(l) == vertex;
                    let (l1, l2) = if forward { (l, topology.next(l)) } else { (topology.next(l), l) };
                    let next_edge = topology.loop_edge(if forward { l2 } else { topology.prev(l2) });
                    let (to, far) = if forward {
                        (topology.vertex(topology.prev(l1)), topology.vertex(topology.next(l2)))
                    } else {
                        (topology.vertex(topology.next(l1)), topology.vertex(topology.prev(l2)))
                    };
                    let destination = points[to];
                    let (side, fork) = topology.best_side(&current, &linked, vertex, l1, to);
                    if current.sides[side].face.is_none() {
                        current.sides[side].face = Some(l.0);
                        if current.inner {
                            current.sides[side].at = topology.across(l1);
                        } else {
                            current.sides[side].to = Some(to);
                            current.sides[side].at = destination;
                        }
                    }
                    next.sides[side].face = Some(l.0);
                    if Some(next_edge) == next.edge || next.inner {
                        next.sides[side].to = None;
                        next.sides[side].at = topology.across(l2);
                    } else {
                        next.sides[side].to = Some(far);
                        next.sides[side].at = points[far];
                    }
                    if fork {
                        current.sides[side].at = fork_destination(points[vertex],
                            [previous.sides[side].at, current.sides[side].at, destination, next.sides[side].at]);
                    }
                }
            }
            let at = points[selected_verts[current.i]];
            for side in 0..2 {
                if current.sides[side].face.is_some() { directions[current.i][side] = current.sides[side].at - at; }
            }
            group[current.i] = groups;
            if before != NONE && previous.i == before { break; }
            previous = current;
            current = next;
            next = following;
        }
        groups += 1;
    }

    if single {
        let mut sums = vec![[0f32; 2]; groups];
        for (i, rail) in directions.iter().enumerate() {
            for side in 0..2 { sums[group[i]][side] += rail[side].length(); }
        }
        for (i, rail) in directions.iter_mut().enumerate() {
            if sums[group[i]][1] > sums[group[i]][0] { rail[0] = rail[1]; }
            rail[1] = Vec3::ZERO;
        }
    }

    let project = |p: Vec3| match &view.view {
        Some(v) => {
            let clip = v.clip(view.world.transform_point3(p.as_dvec3()).as_vec3());
            (Vec2::new(clip.x, clip.y) / clip.w + Vec2::ONE) * v.size * 0.5
        }
        None => Vec2::new(p.x, p.y) + Vec2::ONE,
    };
    let mut candidates: Vec<(f32, Vec2, usize)> = selected_verts.iter().enumerate().map(|(i, &v)| {
        let [a, b] = directions[i].map(|d| project(points[v] + d));
        let along = a - b;
        let length = along.length_squared();
        let t = if length > 0. { ((view.pointer - b).dot(along) / length).clamp(0., 1.) } else { 0. };
        ((b + along * t).distance_squared(view.pointer), b - a, i)
    }).collect();
    let mut group_direction = vec![(f32::MAX, Vec2::ZERO); groups];
    for &(distance, direction, i) in &candidates {
        if distance < group_direction[group[i]].0 { group_direction[group[i]] = (distance, direction); }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
    let origin = view.view.as_ref().filter(|_| view.occlude).map(|v| {
        view.world.inverse().transform_point3(v.unproject(v.size * 0.5, -1.).as_dvec3()).as_vec3()
    });
    let best = candidates.iter().find(|&&(_, direction, i)| direction.length_squared() > 0.1 && origin.is_none_or(|origin| {
        topology.vertex_edges[selected_verts[i]].iter().any(|&e| !selected_edge[e]
            && hidden_edges.get(e).is_none_or(|&h| h == 0) && topology.edge_visible(e, origin, hidden_faces))
    }));
    let (global, current) = best.map_or((Vec2::ZERO, 0), |&(_, direction, i)| (direction, i));
    if !single {
        for (i, rail) in directions.iter_mut().enumerate() {
            if group_direction[group[i]].1.dot(global) < 0. { rail.swap(0, 1); }
        }
    }
    Some(EdgeRails {
        current: selected_verts[current],
        rails: selected_verts.iter().copied().zip(directions).collect(),
    })
}
