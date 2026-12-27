//! `mesh.vert_connect_path`: the edit operator of `editmesh_tools.cc` over
//! `bmo_connect_vert_pair` and `bmo_connect_verts`.
use super::{Editor, NIL, V3, VERT_MARK, alive, dot, unit};
use super::super::sub;
use glam::{Vec2, Vec3};
use std::collections::{HashSet, VecDeque};

const EDGE_PATH: u8 = 32;
const EDGE_ADJACENT: u8 = 64;
const FACE_EXCLUDED: u8 = 16;
const CONNECT_EPS: f32 = 0.0001;

/// Selection the operator reads, in input rows.
pub(crate) struct ConnectInput<'a> {
    /// `vert_connect_path` follows the selection history, `vert_connect` does not.
    pub path: bool,
    /// Visible selected vertices, ascending.
    pub verts: &'a [usize],
    /// Visible selected edges.
    pub edges: &'a [usize],
    /// `[domain, row]` in selection order.
    pub history: &'a [[usize; 2]],
    pub hidden_verts: &'a [usize],
    pub hidden_faces: &'a [usize],
}

#[derive(Clone, Copy, PartialEq)]
enum Element {
    Vert(u32),
    Edge(u32),
    Face(u32),
    None,
}

#[derive(Clone, Copy)]
struct Link {
    element: Element,
    /// The face or edge the path came through.
    from: Element,
    next: usize,
}

#[derive(Clone, Copy)]
struct State {
    link: usize,
    dist: f32,
    previous: Vec3,
}

/// `BLI_heapsimple`: an equal value does not move above its parent.
#[derive(Default)]
struct HeapSimple {
    tree: Vec<(f32, State)>,
}
impl HeapSimple {
    fn insert(&mut self, state: State) {
        let value = state.dist;
        let mut i = self.tree.len();
        self.tree.push((value, state));
        while i > 0 {
            let p = (i - 1) / 2;
            if value >= self.tree[p].0 {
                break;
            }
            self.tree[i] = self.tree[p];
            i = p;
        }
        self.tree[i] = (value, state);
    }
    fn pop(&mut self) -> Option<State> {
        let last = self.tree.pop()?;
        if self.tree.is_empty() {
            return Some(last.1);
        }
        let top = self.tree[0].1;
        let size = self.tree.len();
        let mut i = 0;
        loop {
            let (l, r) = (2 * i + 1, 2 * i + 2);
            let mut smallest = i;
            let mut value = last.0;
            if l < size && self.tree[l].0 < value {
                (smallest, value) = (l, self.tree[l].0);
            }
            if r < size && self.tree[r].0 < value {
                smallest = r;
            }
            if smallest == i {
                break;
            }
            self.tree[i] = self.tree[smallest];
            i = smallest;
        }
        self.tree[i] = last;
        Some(top)
    }
}

/// The two nearest crossings on either side of the first one found in a face.
struct MinDistDir {
    dist: [f32; 2],
    dir: Vec3,
}
impl MinDistDir {
    fn new() -> Self {
        Self { dist: [f32::MAX; 2], dir: Vec3::ZERO }
    }
    fn test(&self, dir: Vec3, dist: f32) -> Option<usize> {
        if self.dist[0] == f32::MAX {
            return Some(0);
        }
        if dir.dot(self.dir) > 0. {
            (dist < self.dist[0]).then_some(0)
        } else {
            (dist < self.dist[1]).then_some(1)
        }
    }
    fn update(&mut self, dir: Vec3) {
        if self.dist[0] == f32::MAX {
            self.dir = dir;
        }
    }
}

struct PathSearch {
    /// Row of the cutting plane's basis that measures the signed distance.
    axis: Vec3,
    sep: f32,
    links: Vec<Link>,
    heap: HeapSimple,
    touched_verts: HashSet<u32>,
    touched_edges: HashSet<u32>,
}

impl PathSearch {
    fn distance(&self, co: Vec3) -> f32 {
        self.axis.dot(co) - self.sep
    }
    fn side(&self, co: Vec3) -> i8 {
        let d = self.distance(co);
        if d.abs() < CONNECT_EPS { 0 } else if d < 0. { -1 } else { 1 }
    }
    fn crosses(&self, a: Vec3, b: Vec3) -> bool {
        let (x, y) = (self.side(a), self.side(b));
        x != 0 && y != 0 && x != y
    }
    fn exact(&self, co: Vec3) -> bool {
        self.distance(co).abs() <= CONNECT_EPS
    }
    fn factor(&self, a: Vec3, b: Vec3) -> f32 {
        let (x, y) = (self.distance(a).abs(), self.distance(b).abs());
        if x + y > f32::EPSILON { x / (x + y) } else { 0.5 }
    }
}

fn loop_crosses(a: Vec2, b: Vec2, c: Vec2, d: Vec2) -> bool {
    let div = (b.x - a.x) * (d.y - c.y) - (b.y - a.y) * (d.x - c.x);
    if div == 0. {
        return false;
    }
    let lambda = ((a.y - c.y) * (d.x - c.x) - (a.x - c.x) * (d.y - c.y)) / div;
    let mu = ((a.y - c.y) * (b.x - a.x) - (a.x - c.x) * (b.y - a.y)) / div;
    lambda > 0. && lambda < 1. && mu > 0. && mu < 1.
}

/// `angle_signed_v2v2_pos`.
fn angle_signed_positive(a: Vec2, b: Vec2) -> f32 {
    let angle = (a.y * b.x - a.x * b.y).atan2(a.dot(b));
    if angle < 0. { angle + std::f32::consts::TAU } else { angle }
}

fn convex(points: &[Vec2]) -> bool {
    let n = points.len();
    let mut signs = 0;
    let mut previous = points[n - 1];
    let mut dir = points[n - 2] - previous;
    for &point in points {
        let next = previous - point;
        let cross = dir.perp_dot(next);
        if cross < 0. {
            signs |= 1;
        } else if cross > 0. {
            signs |= 2;
        }
        if signs == 3 {
            return false;
        }
        dir = next;
        previous = point;
    }
    true
}

impl Editor {
    fn position(&self, v: u32) -> Vec3 {
        Vec3::from_array(self.co(v))
    }

    pub(super) fn ortho_basis(n: Vec3) -> [Vec3; 2] {
        crate::bmesh::ortho_basis(n)
    }

    /// `BM_vert_normal_update`: face normals weighted by the corner angle.
    pub(super) fn vert_normal(&self, v: u32) -> V3 {
        let mut sum = [0.; 3];
        for l in self.bm.loops_of_vert(v) {
            let corner = self.co(v);
            let a = unit(sub(self.co(self.loop_vert(self.prev(l))), corner));
            let b = unit(sub(self.co(self.loop_vert(self.next(l))), corner));
            let angle = dot(a, b).clamp(-1., 1.).acos();
            let n = self.face_calc_normal(self.loop_face(l));
            sum = [0, 1, 2].map(|i| sum[i] + n[i] * angle);
        }
        if dot(sum, sum) == 0. { unit(self.co(v)) } else { unit(sum) }
    }

    /// `bm_vert_pair_to_matrix`, reduced to the one row the search reads.
    fn pair_axis(&self, pair: [u32; 2], normals: [V3; 2]) -> Vec3 {
        const EPS: f32 = 1e-8;
        let dir = (self.position(pair[0]) - self.position(pair[1])).normalize_or_zero();
        let [a, b] = normals.map(|n| {
            let n = Vec3::from_array(n);
            n - dir * n.dot(dir)
        });
        let mut nor = (a + if a.dot(b) < 0. { -b } else { b }).normalize_or_zero();
        let mut tmp = dir.cross(nor);
        if tmp.length() < EPS {
            let best = pair.map(|v| {
                let mut best = (-f32::MAX, Vec3::ZERO);
                for l in self.bm.loops_of_vert(v) {
                    let n = Vec3::from_array(self.face_calc_normal(self.loop_face(l)));
                    let projected = dir - n * dir.dot(n);
                    if projected.length() > EPS {
                        let projected = projected.normalize();
                        let cos = projected.dot(dir);
                        if cos > best.0 {
                            best = (cos, projected);
                        }
                    }
                }
                best
            });
            nor = best[usize::from(best[0].0 < best[1].0)].1;
            nor -= dir * nor.dot(dir);
            tmp = dir.cross(nor);
            if tmp.length() < EPS {
                // `ortho_v3_v3`.
                let abs = dir.abs();
                nor = if abs.x >= abs.y && abs.x >= abs.z {
                    Vec3::new(-dir.y - dir.z, dir.x, dir.x)
                } else if abs.y >= abs.z {
                    Vec3::new(dir.y, -dir.x - dir.z, dir.y)
                } else {
                    Vec3::new(dir.z, dir.z, -dir.x - dir.y)
                }
                .normalize_or_zero();
                tmp = dir.cross(nor);
            }
        }
        let tmp = tmp.normalize_or_zero();
        // First row of the inverse of the matrix with columns `tmp`, `dir`, `nor`.
        let row = dir.cross(nor);
        let det = tmp.dot(row);
        if det == 0. { Vec3::X } else { row / det }
    }

    /// `state_link_add`.
    fn path_add(&self, search: &mut PathSearch, state: &mut State, element: Element, from: Element) {
        let co = match element {
            Element::Vert(v) => {
                search.touched_verts.insert(v);
                self.position(v)
            }
            Element::Edge(e) => {
                search.touched_edges.insert(e);
                let [a, b] = [self.position(self.vert(e, 0)), self.position(self.vert(e, 1))];
                a.lerp(b, search.factor(a, b))
            }
            _ => unreachable!("a path runs over vertices and edges"),
        };
        if from != Element::None {
            state.dist += state.previous.distance(co);
        }
        state.previous = co;
        search.links.push(Link { element, from, next: state.link });
        state.link = search.links.len() - 1;
    }

    /// `state_link_add_test`: the first step extends `state`, later ones fork it.
    fn path_step_to(&self, search: &mut PathSearch, state: &mut State, origin: State, element: Element, from: Element) {
        if state.link != origin.link {
            let mut fork = origin;
            self.path_add(search, &mut fork, element, from);
            search.heap.insert(fork);
        } else {
            self.path_add(search, state, element, from);
        }
    }

    /// Walk the loops from `l` up to `last` for edges or vertices the plane crosses.
    #[allow(clippy::too_many_arguments)]
    fn path_face(&self, search: &mut PathSearch, state: &mut State, origin: State, mut l: u32, last: u32, verts: bool, mddir: &mut MinDistDir) {
        let mut best = [NIL; 2];
        loop {
            let a = self.position(self.loop_vert(l));
            let hit = if verts {
                search.exact(a).then_some(a)
            } else {
                let b = self.position(self.loop_vert(self.next(l)));
                search.crosses(a, b).then(|| a.lerp(b, search.factor(a, b)))
            };
            if let Some(co) = hit {
                let dir = co - origin.previous;
                let dist = dir.length_squared();
                if let Some(side) = mddir.test(dir, dist) {
                    let touched = if verts {
                        search.touched_verts.contains(&self.loop_vert(l))
                    } else {
                        search.touched_edges.contains(&self.loop_edge(l))
                    };
                    if !self.f.test(self.loop_face(l), FACE_EXCLUDED) && !touched {
                        mddir.update(dir);
                        mddir.dist[side] = dist;
                        best[side] = l;
                    }
                }
            }
            l = self.next(l);
            if l == last {
                break;
            }
        }
        for l in best.into_iter().filter(|&l| l != NIL) {
            let element = if verts { Element::Vert(self.loop_vert(l)) } else { Element::Edge(self.loop_edge(l)) };
            self.path_step_to(search, state, origin, element, Element::Face(self.loop_face(l)));
        }
    }

    fn path_step(&self, search: &mut PathSearch, state: &mut State, hidden_verts: &HashSet<u32>) -> bool {
        let origin = *state;
        let link = search.links[origin.link];
        match link.element {
            Element::Edge(e) => {
                for start in self.bm.loops_of_edge(e) {
                    let face = self.loop_face(start);
                    if link.from != Element::Face(face) && !self.f.test(face, FACE_EXCLUDED) {
                        let mut mddir = MinDistDir::new();
                        self.path_face(search, state, origin, self.next(start), start, false, &mut mddir);
                        self.path_face(search, state, origin, self.next(self.next(start)), start, true, &mut mddir);
                    }
                }
            }
            Element::Vert(v) => {
                for start in self.bm.loops_of_vert(v) {
                    let face = self.loop_face(start);
                    if link.from != Element::Face(face) && !self.f.test(face, FACE_EXCLUDED) {
                        let mut mddir = MinDistDir::new();
                        self.path_face(search, state, origin, self.next(start), self.prev(start), false, &mut mddir);
                        if self.face_len(face) > 3 {
                            self.path_face(search, state, origin, self.next(self.next(start)), self.prev(start), true, &mut mddir);
                        }
                    }
                }
                for e in self.bm.edges_of_vert(v) {
                    let other = self.bm.edge_other_vert(e, v);
                    if link.from != Element::Edge(e) && !hidden_verts.contains(&other)
                        && search.exact(self.position(other)) && !search.touched_verts.contains(&other)
                    {
                        self.path_step_to(search, state, origin, Element::Vert(other), Element::Edge(e));
                    }
                }
            }
            _ => {}
        }
        origin.link != state.link
    }

    /// `bmo_connect_vert_pair`: cut a path across faces between two vertices.
    /// Returns `edges.out`.
    fn connect_pair(&mut self, pair: [u32; 2], normals: [V3; 2], hidden_verts: &HashSet<u32>) -> Vec<u32> {
        let axis = self.pair_axis(pair, normals);
        let mut search = PathSearch {
            axis,
            sep: axis.dot(self.position(pair[0])),
            links: Vec::new(),
            heap: HeapSimple::default(),
            touched_verts: HashSet::new(),
            touched_edges: HashSet::new(),
        };
        let mut start = State { link: usize::MAX, dist: 0., previous: Vec3::ZERO };
        self.path_add(&mut search, &mut start, Element::Vert(pair[0]), Element::None);
        search.heap.insert(start);
        let mut found = None;
        while let Some(mut state) = search.heap.pop() {
            if search.links[state.link].element == Element::Vert(pair[1]) {
                found = Some(state.link);
                break;
            }
            if self.path_step(&mut search, &mut state, hidden_verts) {
                search.heap.insert(state);
            }
        }
        let Some(mut link) = found else { return Vec::new() };
        let mut verts = vec![pair[0], pair[1]];
        while link != usize::MAX {
            match search.links[link].element {
                Element::Edge(e) => {
                    let [a, b] = self.bm.edges.items[e as usize].v;
                    let factor = search.factor(self.position(a), self.position(b));
                    verts.push(self.split_edge(e, a, factor));
                }
                Element::Vert(v) => verts.push(v),
                _ => {}
            }
            link = search.links[link].next;
        }
        verts.sort_unstable();
        verts.dedup();
        self.connect_verts(&verts, true).0
    }

    /// `bmo_connect_verts`. Returns `edges.out` and whether every face could be split.
    fn connect_verts(&mut self, verts: &[u32], check_degenerate: bool) -> (Vec<u32>, bool) {
        for v in alive(&self.bm.verts).collect::<Vec<_>>() {
            self.v.unset(v, VERT_MARK);
        }
        for e in alive(&self.bm.edges).collect::<Vec<_>>() {
            self.e.unset(e, EDGE_PATH | EDGE_ADJACENT);
        }
        let mut seen = HashSet::new();
        let mut faces = Vec::new();
        for &v in verts {
            self.v.set(v, VERT_MARK);
            for l in self.bm.loops_of_vert(v) {
                let f = self.loop_face(l);
                if !self.f.test(f, FACE_EXCLUDED) && seen.insert(f) && self.face_len(f) > 3 {
                    faces.push(f);
                }
                if self.v.test(self.loop_vert(self.prev(l)), VERT_MARK) {
                    self.e.set(self.loop_edge(self.prev(l)), EDGE_ADJACENT);
                }
                if self.v.test(self.loop_vert(self.next(l)), VERT_MARK) {
                    self.e.set(self.loop_edge(l), EDGE_ADJACENT);
                }
            }
        }
        let mut complete = true;
        while let Some(f) = faces.pop() {
            complete &= self.connect_face_verts(f, check_degenerate);
        }
        let out = alive(&self.bm.edges).filter(|&e| self.e.test(e, EDGE_PATH | EDGE_ADJACENT)).collect();
        (out, complete)
    }

    /// `bm_face_connect_verts`.
    fn connect_face_verts(&mut self, f: u32, check_degenerate: bool) -> bool {
        let loops = self.bm.loops_of_face(f);
        let adjacent = |ed: &Self, a: u32, b: u32| ed.next(a) == b || ed.prev(a) == b;
        let mut splits: Vec<Option<[u32; 2]>> = Vec::new();
        let (mut first, mut previous) = (NIL, NIL);
        for &l in &loops {
            let tagged = |ed: &Self, l: u32| ed.v.test(ed.loop_vert(l), VERT_MARK);
            if !tagged(self, l) || tagged(self, self.prev(l)) && tagged(self, self.next(l)) {
                continue;
            }
            if previous == NIL {
                (first, previous) = (l, l);
                continue;
            }
            if !adjacent(self, previous, l) {
                let e = self.bm.edge_exists(self.loop_vert(previous), self.loop_vert(l));
                if e == NIL || !self.e.test(e, EDGE_PATH) {
                    splits.push(Some([previous, l]));
                }
            }
            previous = l;
        }
        if splits.is_empty() {
            return true;
        }
        if !adjacent(self, first, previous) && splits[0] != Some([first, previous]) {
            splits.push(Some([first, previous]));
        }
        self.check_splits(f, &mut splits, check_degenerate);
        let pairs: Vec<[u32; 2]> = splits.iter().flatten().map(|pair| pair.map(|l| self.loop_vert(l))).collect();
        let mut face = f;
        let mut doubled = Vec::new();
        for [a, b] in pairs {
            let exists = self.bm.edge_exists(a, b) != NIL;
            let (la, lb) = (self.bm.face_vert_share_loop(face, a), self.bm.face_vert_share_loop(face, b));
            if la == NIL || lb == NIL {
                return false;
            }
            let (new_face, new_loop) = if exists {
                self.split_face_no_double(face, la, lb)
            } else {
                let (new_face, l) = self.bm.face_split(face, la, lb);
                self.f.reset(new_face);
                self.e.reset(self.loop_edge(l));
                (new_face, l)
            };
            if exists {
                for l in [la, lb] {
                    let f = self.loop_face(l);
                    if self.find_double(f).is_some() {
                        doubled.push(f);
                    }
                }
            }
            face = new_face;
            self.e.set(self.loop_edge(new_loop), EDGE_PATH);
        }
        for f in doubled {
            if self.bm.faces.alive[f as usize] {
                self.face_kill(f);
            }
        }
        true
    }

    /// `BM_face_splits_check_legal`, or `_check_optimal` for faces known to be sound.
    fn check_splits(&self, f: u32, splits: &mut [Option<[u32; 2]>], legal: bool) {
        let loops = self.bm.loops_of_face(f);
        let n = Vec3::from_array(self.face_calc_normal(f));
        let [x, y] = Self::ortho_basis(n);
        let mut points: Vec<Vec2> = loops
            .iter()
            .map(|&l| {
                let co = self.position(self.loop_vert(l));
                Vec2::new(x.dot(co), y.dot(co))
            })
            .collect();
        if convex(&points) {
            return;
        }
        let len = points.len();
        let center = points.iter().copied().sum::<Vec2>() / len as f32;
        points.iter_mut().for_each(|p| *p -= center);
        let at = |l: u32| loops.iter().position(|&other| other == l).unwrap_or(0);
        let ends: Vec<[usize; 2]> = splits.iter().map(|s| s.map_or([0; 2], |pair| pair.map(at))).collect();
        if legal {
            for (split, pair) in splits.iter_mut().zip(&ends) {
                let co = pair.map(|i| points[i]);
                if co[0] == co[1] {
                    continue;
                }
                let along = (co[1] - co[0]).normalize_or_zero();
                for side in 0..2 {
                    let co = co[side];
                    let (mut prev, mut next) = ((pair[side] + len - 1) % len, (pair[side] + 1) % len);
                    for _ in 0..len.saturating_sub(3) {
                        if co != points[prev] { break; }
                        prev = (prev + len - 1) % len;
                    }
                    for _ in 0..len.saturating_sub(3) {
                        if co != points[next] { break; }
                        next = (next + 1) % len;
                    }
                    let other = if side == 0 { along } else { -along };
                    let to_prev = (points[prev] - co).normalize_or_zero();
                    let to_next = (points[next] - co).normalize_or_zero();
                    if angle_signed_positive(to_prev, other) > angle_signed_positive(to_prev, to_next) {
                        *split = None;
                        break;
                    }
                }
            }
        }
        let share = |a: [usize; 2], b: [usize; 2]| a.contains(&b[0]) || a.contains(&b[1]);
        for i in 0..len {
            let side = [(i + len - 1) % len, i];
            for (split, &pair) in splits.iter_mut().zip(&ends) {
                if split.is_some() && !share(side, pair)
                    && loop_crosses(points[side[0]], points[side[1]], points[pair[0]], points[pair[1]])
                {
                    *split = None;
                }
            }
        }
        for i in 0..splits.len() {
            if splits[i].is_none() {
                continue;
            }
            for j in i + 1..splits.len() {
                let (a, b) = (ends[i], ends[j]);
                if splits[j].is_some() && !share(a, b) && loop_crosses(points[a[0]], points[a[1]], points[b[0]], points[b[1]]) {
                    splits[i] = None;
                    break;
                }
            }
        }
    }

    /// `edbm_vert_connect_path_exec`. Returns the edges to select, or why it failed.
    pub(super) fn connect_path(&mut self, input: ConnectInput<'_>) -> Result<Vec<u32>, &'static str> {
        let hidden_verts: HashSet<u32> = input.hidden_verts.iter().map(|&v| v as u32).collect();
        for &f in input.hidden_faces {
            self.f.set(f as u32, FACE_EXCLUDED);
        }
        let verts: Vec<u32> = input.verts.iter().map(|&v| v as u32).collect();
        if verts.is_empty() {
            return Ok(Vec::new());
        }
        if !input.path || verts.len() == 2 {
            if verts.len() < 2 {
                return Err("Could not connect vertices");
            }
            let shares = self.bm.loops_of_vert(verts[0]).into_iter().any(|l| {
                let f = self.loop_face(l);
                !self.f.test(f, FACE_EXCLUDED) && self.bm.face_vert_share_loop(f, verts[1]) != NIL
            });
            let (out, complete) = if shares {
                let (out, complete) = self.connect_verts(&verts, false);
                // Only the pair search selects what it cut; here the flush decides.
                ((!out.is_empty()).then(Vec::new), complete)
            } else if verts.len() > 2 {
                let (out, complete) = self.connect_verts(&verts, true);
                ((!out.is_empty()).then(Vec::new), complete)
            } else {
                let pair = [verts[0], verts[1]];
                let normals = pair.map(|v| self.vert_normal(v));
                let out = self.connect_pair(pair, normals, &hidden_verts);
                ((!out.is_empty()).then_some(out), true)
            };
            return match out {
                Some(out) if complete => Ok(out),
                _ => Err("Could not connect vertices"),
            };
        }
        let domains = input.history.iter().fold(0u8, |mask, &[domain, _]| mask | 1 << domain);
        if domains.count_ones() > 1 {
            return Err("Could not connect mixed selection types");
        }
        if domains & 4 != 0 {
            return Err("Could not connect a face selection");
        }
        let path: Vec<u32> = if domains == 2 && input.history.len() == input.edges.len() {
            self.edge_history_path(input.history)
        } else {
            input.history.iter().filter(|&&[domain, _]| domain == 0).map(|&[_, v]| v as u32).collect()
        };
        if path.len() < 2 || verts.len() <= 2 {
            return Err("Invalid selection order");
        }
        let open = |ed: &Self, selected: &HashSet<u32>| {
            [path[0], path[path.len() - 1]]
                .iter()
                .all(|&v| ed.bm.edges_of_vert(v).iter().filter(|e| selected.contains(e)).count() == 1)
        };
        let mut selected: HashSet<u32> = input.edges.iter().map(|&e| e as u32).collect();
        let wire = path.iter().any(|&v| {
            let edges = self.bm.edges_of_vert(v);
            edges.iter().all(|&e| self.first_loop(e) == NIL)
        });
        let mut out = Vec::new();
        if wire {
            for pair in path.windows(2) {
                if self.bm.edge_exists(pair[0], pair[1]) == NIL {
                    let e = self.bm.edge_create(pair[0], pair[1]);
                    self.e.reset(e);
                    selected.insert(e);
                    out.push(e);
                }
            }
            if out.is_empty() && open(self, &selected) {
                let (a, b) = (path[0], path[path.len() - 1]);
                if self.bm.edge_exists(a, b) == NIL {
                    let e = self.bm.edge_create(a, b);
                    self.e.reset(e);
                    out.push(e);
                }
            }
            return Ok(out);
        }
        if path.len() != verts.len() {
            return Err("Invalid selection order");
        }
        // Cuts change the normals the later searches would read.
        let normals: Vec<V3> = path.iter().map(|&v| self.vert_normal(v)).collect();
        for (i, pair) in path.windows(2).enumerate() {
            if self.bm.edge_exists(pair[0], pair[1]) == NIL {
                let cut = self.connect_pair([pair[0], pair[1]], [normals[i], normals[i + 1]], &hidden_verts);
                selected.extend(cut.iter().copied());
                out.extend(cut);
            }
        }
        if out.is_empty() && open(self, &selected) {
            let pair = [path[0], path[path.len() - 1]];
            let normals = pair.map(|v| self.vert_normal(v));
            out = self.connect_pair(pair, normals, &hidden_verts);
        }
        if out.is_empty() {
            return Err("Invalid selection order");
        }
        out.retain(|&e| self.bm.edges.alive[e as usize]);
        Ok(out)
    }

    /// `bm_vert_connect_select_history_edge_to_vert_path`: two ordered runs around
    /// the first selected edge.
    fn edge_history_path(&self, history: &[[usize; 2]]) -> Vec<u32> {
        let mut path = VecDeque::new();
        let mut side = 0;
        let mut previous = None;
        for &[_, e] in history {
            let e = e as u32;
            if let Some(p) = previous {
                let shared = self
                    .bm
                    .loops_of_edge(e)
                    .into_iter()
                    .filter_map(|l| {
                        let f = self.loop_face(l);
                        let other = self.bm.face_edge_share_loop(f, p);
                        (other != NIL).then_some((self.face_len(f), l, other))
                    })
                    .min_by_key(|&(len, ..)| len);
                match shared {
                    Some((_, l, other)) => {
                        if (self.vert(e, 0) != self.loop_vert(l)) == (self.vert(p, 0) != self.loop_vert(other)) {
                            side ^= 1;
                        }
                    }
                    None => {
                        let quad = [self.vert(e, 0), self.vert(e, 1), self.vert(p, 1), self.vert(p, 0)].map(|v| self.position(v));
                        let d = [0, 1, 2, 3].map(|i| quad[i] - quad[(i + 1) % 4]);
                        let turn = |i: usize| d[i].cross(d[(i + 1) % 4]);
                        if turn(0).dot(turn(2)) < 0. || turn(1).dot(turn(3)) < 0. {
                            side ^= 1;
                        }
                    }
                }
            }
            let tail = self.vert(e, side);
            if path.back() != Some(&tail) {
                path.push_back(tail);
            }
            let head = self.vert(e, side ^ 1);
            if path.front() != Some(&head) {
                path.push_front(head);
            }
            previous = Some(e);
        }
        path.into_iter().collect()
    }
}
