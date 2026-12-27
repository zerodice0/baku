//! `mesh.edge_face_add`: `edbm_add_edge_face_exec` over `bmo_contextual_create`
//! with `bmo_edgenet_prepare`, `BM_mesh_edgenet`, `bmo_face_attribute_fill`,
//! `bmo_edgeloop_fill` and `bmo_recalc_face_normals`.

use super::super::{cross, normalize, sub};
use super::{Editor, FACE_NEW, Flags, NIL, V3, alive, angle_unit, dot, length_squared, unit};
use crate::bmesh::EditSelection;
use std::collections::{HashMap, HashSet};

/// Selection by pool slot while the operator runs.
pub(super) struct SlotSelection {
    select: [Vec<bool>; 3],
    hidden: [Vec<bool>; 3],
    /// `[domain, slot]`, oldest first.
    history: Vec<[usize; 2]>,
    /// Geometry was added or removed.
    pub changed: bool,
}

#[derive(Clone, Copy, Default)]
struct NetVert {
    prev: u32,
    pass: i32,
    face: u32,
    mixed: bool,
}

struct Net {
    verts: Vec<NetVert>,
    tag: Flags,
}

const MARK: u8 = 1;

fn normal_tri(a: V3, b: V3, c: V3) -> V3 {
    unit(cross(sub(a, b), sub(b, c)))
}

fn add_newell(n: &mut V3, prev: V3, curr: V3) {
    n[0] += (prev[1] - curr[1]) * (prev[2] + curr[2]);
    n[1] += (prev[2] - curr[2]) * (prev[0] + curr[0]);
    n[2] += (prev[0] - curr[0]) * (prev[1] + curr[1]);
}

fn project_plane(p: V3, unit_normal: V3) -> V3 {
    let f = dot(p, unit_normal);
    std::array::from_fn(|k| p[k] - unit_normal[k] * f)
}

/// `angle_signed_on_axis_v3v3_v3`, in `0..2π`.
fn angle_on_axis(a: V3, b: V3, axis: V3) -> f32 {
    let (a, b) = (project_plane(a, axis), project_plane(b, axis));
    let angle = angle_unit(unit(a), unit(b));
    if dot(cross(b, a), axis) < 0. { std::f32::consts::TAU - angle } else { angle }
}

impl SlotSelection {
    fn selected(&self, domain: usize, slot: u32) -> bool {
        self.select[domain].get(slot as usize).copied().unwrap_or(false)
    }

    fn hidden(&self, domain: usize, slot: u32) -> bool {
        self.hidden[domain].get(slot as usize).copied().unwrap_or(false)
    }

    fn put(flags: &mut Vec<bool>, slot: u32, value: bool) {
        let slot = slot as usize;
        if flags.len() <= slot {
            flags.resize(slot + 1, false);
        }
        flags[slot] = value;
    }

    /// `BM_elem_select_set` of one element, which skips hidden ones.
    fn set(&mut self, domain: usize, slot: u32, value: bool) {
        if !self.hidden(domain, slot) {
            Self::put(&mut self.select[domain], slot, value);
        }
    }

    fn unhide(&mut self, domain: usize, slot: u32) {
        Self::put(&mut self.hidden[domain], slot, false);
    }

    fn history_store(&mut self, domain: usize, slot: u32) {
        let entry = [domain, slot as usize];
        if !self.history.contains(&entry) {
            self.history.push(entry);
        }
    }
}

impl Editor {
    fn select_edge(&self, sel: &mut SlotSelection, e: u32) {
        if sel.hidden(1, e) {
            return;
        }
        sel.set(1, e, true);
        for i in 0..2 {
            sel.set(0, self.vert(e, i), true);
        }
    }

    fn select_face(&self, sel: &mut SlotSelection, f: u32) {
        if sel.hidden(2, f) {
            return;
        }
        sel.set(2, f, true);
        for l in self.bm.loops_of_face(f) {
            sel.set(0, self.loop_vert(l), true);
            self.select_edge(sel, self.loop_edge(l));
        }
    }

    fn unhide_face(&self, sel: &mut SlotSelection, f: u32) {
        sel.unhide(2, f);
        for l in self.bm.loops_of_face(f) {
            sel.unhide(0, self.loop_vert(l));
            sel.unhide(1, self.loop_edge(l));
        }
    }

    fn vert_has_selected_edge(&self, sel: &SlotSelection, v: u32, other: u32) -> bool {
        self.bm.edges_of_vert(v).into_iter().any(|e| e != other && sel.selected(1, e))
    }

    /// `BM_face_select_set(f, false)`.
    fn deselect_face(&self, sel: &mut SlotSelection, f: u32, mode: u8) {
        if sel.hidden(2, f) {
            return;
        }
        sel.set(2, f, false);
        let loops = self.bm.loops_of_face(f);
        if mode & 1 != 0 {
            for &l in &loops {
                sel.set(0, self.loop_vert(l), false);
                sel.set(1, self.loop_edge(l), false);
            }
            return;
        }
        for &l in &loops {
            let shared = mode & 2 == 0
                && self.bm.loops_of_edge(self.loop_edge(l)).into_iter()
                    .any(|r| r != l && sel.selected(2, self.loop_face(r)));
            if !shared {
                sel.set(1, self.loop_edge(l), false);
            }
        }
        for &l in &loops {
            let v = self.loop_vert(l);
            if !self.vert_has_selected_edge(sel, v, self.loop_edge(l)) {
                sel.set(0, v, false);
            }
        }
    }

    fn deselect_edge(&self, sel: &mut SlotSelection, e: u32, mode: u8) {
        if sel.hidden(1, e) {
            return;
        }
        sel.set(1, e, false);
        for i in 0..2 {
            let v = self.vert(e, i);
            if mode & 1 != 0 || !self.vert_has_selected_edge(sel, v, e) {
                sel.set(0, v, false);
            }
        }
    }

    fn share_face(&self, a: u32, b: u32) -> bool {
        let faces: Vec<u32> = self.bm.loops_of_edge(a).into_iter().map(|l| self.loop_face(l)).collect();
        self.bm.loops_of_edge(b).into_iter().any(|l| faces.contains(&self.loop_face(l)))
    }

    /// The visible edges of `v` but `used` that `test` accepts, at most `len`.
    fn vert_edges(&self, sel: &SlotSelection, v: u32, used: u32, len: usize, test: fn(&Self, u32) -> bool) -> Vec<u32> {
        self.bm.edges_of_vert(v).into_iter()
            .filter(|&e| e != used && !sel.hidden(1, e) && test(self, e))
            .take(len)
            .collect()
    }

    /// Extend a single vertex or edge selection so that it makes a face; the
    /// element is returned to move the selection on afterwards.
    fn extend_selection(&self, sel: &mut SlotSelection) -> Option<(usize, u32)> {
        let count = |domain: usize, sel: &SlotSelection| sel.select[domain].iter().filter(|&&s| s).count();
        let counts = [count(0, sel), count(1, sel), count(2, sel)];
        let wire = |ed: &Self, e: u32| ed.first_loop(e) == NIL;
        let boundary = |ed: &Self, e: u32| ed.is_boundary(e);
        if counts == [1, 0, 0] {
            let v = alive(&self.bm.verts).find(|&v| sel.selected(0, v))?;
            let pair = [wire as fn(&Self, u32) -> bool, boundary].into_iter().find_map(|test| {
                let edges = self.vert_edges(sel, v, NIL, 3, test);
                (edges.len() == 2 && !self.share_face(edges[0], edges[1])).then(|| [edges[0], edges[1]])
            })?;
            let other = self.bm.edge_exists(self.bm.edge_other_vert(pair[0], v), self.bm.edge_other_vert(pair[1], v));
            self.select_edge(sel, pair[0]);
            self.select_edge(sel, pair[1]);
            if other != NIL {
                self.select_edge(sel, other);
            }
            return Some((0, v));
        }
        if counts == [2, 1, 0] {
            let e = alive(&self.bm.edges).find(|&e| sel.selected(1, e))?;
            let [a, b] = [self.vert(e, 0), self.vert(e, 1)];
            type Test = fn(&Editor, u32) -> bool;
            let (wire, boundary) = (wire as Test, boundary as Test);
            let pair = [[wire, wire], [wire, boundary], [boundary, wire], [boundary, boundary]]
                .into_iter()
                .find_map(|[first, second]| {
                    let p = self.vert_edges(sel, a, e, 2, first);
                    let q = self.vert_edges(sel, b, e, 2, second);
                    (p.len() == 1 && q.len() == 1 && !self.share_face(e, p[0]) && !self.share_face(e, q[0]))
                        .then(|| [p[0], q[0]])
                })?;
            let (va, vb) = (self.bm.edge_other_vert(pair[0], a), self.bm.edge_other_vert(pair[1], b));
            let other = if va != vb { self.bm.edge_exists(va, vb) } else { NIL };
            self.select_edge(sel, pair[0]);
            self.select_edge(sel, pair[1]);
            if other != NIL {
                self.select_edge(sel, other);
            }
            return Some((1, e));
        }
        None
    }

    fn edge_between(&mut self, a: u32, b: u32) -> u32 {
        let e = self.bm.edge_exists(a, b);
        if e != NIL {
            return e;
        }
        let e = self.bm.edge_create(a, b);
        self.e.reset(e);
        e
    }

    fn set_face_normal(&mut self, f: u32) {
        self.bm.faces.items[f as usize].no = self.face_calc_normal(f);
    }

    /// `BM_face_normal_flip`.
    fn face_flip(&mut self, f: u32) {
        self.loop_reverse(f);
        let no = &mut self.bm.faces.items[f as usize].no;
        *no = [-no[0], -no[1], -no[2]];
    }

    /// `bmo_edgenet_prepare`: close one open chain, or join two.
    fn edgenet_prepare(&mut self, input: &[u32], new: &mut Flags) {
        let degree = |ed: &Self, v: u32, new: &Flags| {
            ed.bm.edges_of_vert(v).into_iter().filter(|&e| new.test(e, MARK)).count()
        };
        if input.iter().any(|&e| (0..2).any(|i| degree(self, self.vert(e, i), new) > 2)) {
            return;
        }
        let mut visited = HashSet::new();
        let mut chains: [Vec<u32>; 2] = Default::default();
        for chain in &mut chains {
            let Some(&start) = input.iter().find(|&&e| {
                !visited.contains(&e) && (0..2).any(|i| degree(self, self.vert(e, i), new) == 1)
            }) else {
                break;
            };
            let mut next = Some(start);
            while let Some(e) = next {
                visited.insert(e);
                chain.push(e);
                next = (0..2).find_map(|i| {
                    self.bm.edges_of_vert(self.vert(e, i)).into_iter()
                        .find(|&o| o != e && new.test(o, MARK) && !visited.contains(&o))
                });
            }
        }
        let [mut first, mut second] = chains;
        let closed = |ed: &Self, chain: &[u32]| {
            chain.len() > 2 && {
                let last = chain[chain.len() - 1];
                (0..2).any(|i| ed.edge_has(last, ed.vert(chain[0], i)))
            }
        };
        if closed(self, &first) {
            if closed(self, &second) {
                return;
            }
            first = std::mem::take(&mut second);
        }
        if closed(self, &second) {
            second.clear();
        }
        // The two verts a chain ends on.
        let ends = |ed: &Self, chain: &[u32]| {
            let far = |e: u32, next: u32| {
                let [a, b] = [ed.vert(e, 0), ed.vert(e, 1)];
                if ed.edge_has(next, a) { b } else { a }
            };
            let n = chain.len();
            if n == 1 {
                [ed.vert(chain[0], 0), ed.vert(chain[0], 1)]
            } else {
                [far(chain[0], chain[1]), far(chain[n - 1], chain[n - 2])]
            }
        };
        if !first.is_empty() && !second.is_empty() {
            let [v1, v2] = ends(self, &first);
            let [mut v3, mut v4] = ends(self, &second);
            // Avoid bow tie quads by taking the most planar triangle pair.
            let co = |v: u32| self.co(v);
            let dot_24 = dot(normal_tri(co(v1), co(v2), co(v4)), normal_tri(co(v1), co(v4), co(v3)));
            let dot_13 = dot(normal_tri(co(v1), co(v2), co(v3)), normal_tri(co(v1), co(v3), co(v4)));
            if dot_24 < dot_13 {
                std::mem::swap(&mut v3, &mut v4);
            }
            for (a, b) in [(v1, v3), (v2, v4)] {
                let e = self.edge_between(a, b);
                new.set(e, MARK);
            }
        } else if first.len() > 1 {
            let [v1, v2] = ends(self, &first);
            let e = self.edge_between(v1, v2);
            new.set(e, MARK);
        }
    }

    fn net_step_ok(&self, net: &Net, e: u32) -> bool {
        net.tag.test(e, MARK) && {
            let l = self.first_loop(e);
            l == NIL || self.radial_next(l) == l
        }
    }

    fn net_chain(&self, net: &Net, mut v: u32, out: &mut Vec<u32>) {
        let pass = net.verts[v as usize].pass;
        loop {
            out.push(v);
            v = net.verts[v as usize].prev;
            if net.verts[v as usize].pass != pass {
                break;
            }
        }
    }

    /// `BM_face_exists_overlap_subset`.
    fn overlap_subset(&self, verts: &[u32]) -> bool {
        let inside: HashSet<u32> = verts.iter().copied().collect();
        let mut seen = HashSet::new();
        let mut overlap = false;
        for &v in verts {
            for l in self.bm.loops_of_vert(v) {
                let f = self.loop_face(l);
                if self.face_len(f) as usize <= verts.len() && !seen.contains(&f) {
                    overlap = self.face_verts(f).iter().all(|v| inside.contains(v));
                    if overlap {
                        break;
                    }
                    seen.insert(f);
                }
            }
        }
        overlap
    }

    /// `bm_edgenet_path_step`: the edge that closes a path, if `v` reaches one.
    fn net_step(&self, net: &mut Net, mut v: u32, next: &mut Vec<u32>) -> Option<u32> {
        loop {
            let (mut count, mut pushed) = (0, 0);
            let current = net.verts[v as usize];
            for e in self.bm.edges_of_vert(v) {
                let other = self.bm.edge_other_vert(e, v);
                if other == current.prev {
                    continue;
                }
                if self.net_step_ok(net, e) {
                    let target = net.verts[other as usize];
                    if current.pass != target.pass {
                        if current.pass == -target.pass {
                            if current.mixed || target.mixed {
                                let mut chain = Vec::new();
                                self.net_chain(net, v, &mut chain);
                                self.net_chain(net, other, &mut chain);
                                chain.reverse();
                                if !self.overlap_subset(&chain) {
                                    return Some(e);
                                }
                            }
                        } else {
                            let l = self.first_loop(e);
                            let face = if l == NIL { NIL } else { self.loop_face(l) };
                            net.verts[other as usize] = NetVert {
                                prev: v,
                                pass: current.pass,
                                face,
                                mixed: current.mixed || face == NIL || face != current.face,
                            };
                            next.push(other);
                            pushed += 1;
                        }
                    }
                }
                count += 1;
            }
            // Walk on along wire paths.
            if pushed == 1 && count == 1 {
                v = next.pop()?;
                continue;
            }
            return None;
        }
    }

    /// `bm_edgenet_path_calc`: the vert cycle and the search depth it took.
    fn net_path(&self, net: &mut Net, e: u32, pass: i32, max: u32) -> Option<(Vec<u32>, u32)> {
        let [a, b] = [self.vert(e, 0), self.vert(e, 1)];
        let l = self.first_loop(e);
        let face = if l == NIL { NIL } else { self.loop_face(l) };
        net.verts[a as usize] = NetVert { prev: b, pass, face, mixed: face == NIL };
        net.verts[b as usize] = NetVert { prev: a, pass: -pass, face, mixed: face == NIL };
        let mut previous = vec![a, b];
        let mut next = Vec::new();
        let mut cost = 0;
        loop {
            let mut found = false;
            if cost >= max {
                return None;
            }
            while let Some(v) = previous.pop() {
                let len = next.len();
                if let Some(closing) = self.net_step(net, v, &mut next) {
                    let mut head = Vec::new();
                    self.net_chain(net, self.vert(closing, 0), &mut head);
                    let mut path = Vec::new();
                    self.net_chain(net, self.vert(closing, 1), &mut path);
                    path.reverse();
                    path.extend(head);
                    return Some((path, cost));
                }
                found |= next.len() != len;
            }
            cost += 1;
            std::mem::swap(&mut previous, &mut next);
            if !found {
                break;
            }
        }
        net.tag.unset(e, MARK);
        None
    }

    /// `bm_edgenet_path_calc_best`: no edge of the cycle may have a shorter one.
    fn net_best(&self, net: &mut Net, e: u32, pass: &mut i32) -> Option<Vec<u32>> {
        let first = self.net_path(net, e, *pass, u32::MAX);
        *pass += 1;
        let (mut path, mut cost) = first?;
        if cost < 1 {
            return Some(path);
        }
        let verts = path.clone();
        let mut prev = verts.len() - 1;
        for i in 0..verts.len() {
            let other = self.bm.edge_exists(verts[i], verts[prev]);
            if other != e && other != NIL {
                let test = self.net_path(net, other, *pass, cost);
                *pass += 1;
                if let Some((shorter, at)) = test {
                    path = shorter;
                    cost = at;
                }
            }
            prev = i;
        }
        Some(path)
    }

    /// `BM_mesh_edgenet` over the tagged edges of `input`, in slot order.
    fn edgenet(&mut self, input: &[u32]) -> Vec<u32> {
        let mut net = Net { verts: vec![NetVert::default(); self.bm.verts.len()], tag: Flags::default() };
        for &e in input {
            net.tag.set(e, MARK);
        }
        let mut queue: Vec<u32> = Vec::new();
        let mut cursor = 0;
        let mut pass = 1;
        let mut faces = Vec::new();
        loop {
            let mut start = None;
            while let Some(e) = queue.pop() {
                if self.net_step_ok(&net, e) {
                    start = Some(e);
                    break;
                }
            }
            if start.is_none() {
                // An edge that stops being usable never becomes usable again.
                while cursor < input.len() && !self.net_step_ok(&net, input[cursor]) {
                    cursor += 1;
                }
                start = input.get(cursor).copied();
            }
            let Some(e) = start else { break };
            let Some(path) = self.net_best(&mut net, e, &mut pass) else { continue };
            let edges: Vec<u32> = (0..path.len())
                .map(|i| self.bm.edge_exists(path[i], path[(i + 1) % path.len()]))
                .collect();
            if edges.contains(&NIL) {
                net.tag.unset(e, MARK);
                continue;
            }
            let f = self.bm.face_create(&path, &edges);
            self.f.reset(f);
            for l in self.bm.loops_of_face(f) {
                if self.net_step_ok(&net, self.loop_edge(l)) {
                    queue.push(self.loop_edge(l));
                }
            }
            faces.push(f);
        }
        faces.sort_unstable();
        faces
    }

    /// `bmesh_face_attribute_fill`; returns the faces no existing face reaches.
    fn attribute_fill(&mut self, faces: &[u32]) -> Vec<u32> {
        let mut tag: HashSet<u32> = faces.iter().copied().collect();
        let mut previous = Vec::new();
        for &f in faces {
            for l in self.bm.loops_of_face(f) {
                let mut r = self.radial_next(l);
                loop {
                    if !tag.contains(&self.loop_face(r)) {
                        previous.push(l);
                        break;
                    }
                    r = self.radial_next(r);
                    if r == l {
                        break;
                    }
                }
            }
        }
        let mut next = Vec::new();
        while !previous.is_empty() {
            while let Some(l) = previous.pop() {
                let f = self.loop_face(l);
                if !tag.remove(&f) {
                    continue;
                }
                let mut at = self.next(l);
                while at != l {
                    let mut r = self.radial_next(at);
                    while r != at {
                        if tag.contains(&self.loop_face(r)) {
                            next.push(r);
                        }
                        r = self.radial_next(r);
                    }
                    at = self.next(at);
                }
                let mut other = self.radial_next(l);
                while tag.contains(&self.loop_face(other)) {
                    other = self.radial_next(other);
                }
                self.face_copy_data(f, self.loop_face(other));
                self.face_copy_shared(f, &tag);
                if self.loop_vert(l) == self.loop_vert(other) {
                    self.face_flip(f);
                }
            }
            std::mem::swap(&mut previous, &mut next);
        }
        faces.iter().copied().filter(|f| tag.contains(f)).collect()
    }

    /// `BM_face_copy_shared`, taking loop data from faces outside `skip`.
    fn face_copy_shared(&mut self, f: u32, skip: &HashSet<u32>) {
        let mut copied = HashSet::new();
        for l in self.bm.loops_of_face(f) {
            let other = self.radial_next(l);
            if other == l {
                continue;
            }
            let source = if self.loop_vert(other) == self.loop_vert(l) {
                [other, self.next(other)]
            } else {
                [self.next(other), other]
            };
            for (dst, src) in [l, self.next(l)].into_iter().zip(source) {
                if !copied.contains(&dst) && !skip.contains(&self.loop_face(src)) {
                    self.loop_copy_data(dst, src);
                    copied.insert(dst);
                }
            }
        }
    }

    fn is_manifold_edge(&self, e: u32) -> bool {
        self.loop_pair(e).is_some()
    }

    /// `bmo_recalc_face_normals` on `faces`, whole manifold groups at a time.
    pub(super) fn recalc_normals(&mut self, faces: &[u32]) {
        let wanted: HashSet<u32> = faces.iter().copied().collect();
        let neighbours = |ed: &Self, f: u32| {
            ed.bm.loops_of_face(f).into_iter()
                .filter(|&l| ed.is_manifold_edge(ed.loop_edge(l)))
                .map(|l| (l, ed.radial_next(l)))
                .collect::<Vec<_>>()
        };
        let mut done = HashSet::new();
        for &start in faces {
            if done.contains(&start) {
                continue;
            }
            // A group starts at its first face and is listed in stack order.
            let mut seed = start;
            let mut stack = vec![start];
            done.insert(start);
            while let Some(f) = stack.pop() {
                seed = seed.min(f);
                for (_, r) in neighbours(self, f) {
                    let other = self.loop_face(r);
                    if done.insert(other) {
                        stack.push(other);
                    }
                }
            }
            let mut seen = HashSet::from([seed]);
            let mut group = Vec::new();
            stack.push(seed);
            while let Some(f) = stack.pop() {
                group.push(f);
                for (_, r) in neighbours(self, f) {
                    let other = self.loop_face(r);
                    if seen.insert(other) {
                        stack.push(other);
                    }
                }
            }
            let (first, flip_first) = self.outer_face(&group);
            let mut flip = HashMap::from([(group[first], flip_first)]);
            stack.push(group[first]);
            while let Some(f) = stack.pop() {
                let state = flip[&f];
                for (l, r) in neighbours(self, f) {
                    let other = self.loop_face(r);
                    if let std::collections::hash_map::Entry::Vacant(entry) = flip.entry(other) {
                        entry.insert((self.loop_vert(r) == self.loop_vert(l)) != state);
                        stack.push(other);
                    }
                }
            }
            for f in group {
                if wanted.contains(&f) && flip.get(&f) == Some(&true) {
                    self.face_flip(f);
                }
            }
        }
    }

    fn outer_face(&self, faces: &[u32]) -> (usize, bool) {
        crate::bmesh::winding::outermost_face(
            faces,
            |f| self.bm.loops_of_face(f).into_iter().map(|l| {
                [self.prev(l), l, self.next(l)].map(|c| self.co(self.loop_vert(c)).into())
            }),
            |f| self.bm.faces.items[f as usize].no.into(),
        )
    }

    /// `bmo_edgeloop_fill` over isolated loops.
    fn edgeloop_fill(&mut self, input: &[u32], new: &Flags) -> Vec<u32> {
        let total = input.len();
        let mut used = HashSet::new();
        let mut verts = Vec::with_capacity(total);
        for &e in input {
            for i in 0..2 {
                let v = self.vert(e, i);
                if used.insert(v) {
                    if verts.len() == total {
                        return Vec::new();
                    }
                    verts.push(v);
                }
            }
        }
        if verts.len() != total
            || verts.iter().any(|&v| {
                self.bm.edges_of_vert(v).into_iter().filter(|&e| new.test(e, MARK)).count() != 2
            })
        {
            return Vec::new();
        }
        let mut faces = Vec::new();
        let (mut e_prev, mut e_next) = (NIL, NIL);
        let mut walked = 0;
        let mut cursor = 0;
        while walked < total {
            while cursor < verts.len() && !used.contains(&verts[cursor]) {
                cursor += 1;
            }
            let Some(&start) = verts.get(cursor) else { break };
            let mut v = start;
            let mut ring = Vec::new();
            loop {
                if let Some(e) = self.bm.edges_of_vert(v).into_iter().find(|&e| new.test(e, MARK) && e != e_prev) {
                    e_next = e;
                }
                ring.push(v);
                used.remove(&v);
                walked += 1;
                v = self.bm.edge_other_vert(e_next, v);
                e_prev = e_next;
                if v == start || ring.len() > total {
                    break;
                }
            }
            if self.face_exists(&ring, NIL).is_none()
                && let Some(f) = self.ngon_from_verts(&ring, false)
            {
                faces.push(f);
            }
        }
        faces.sort_unstable();
        faces
    }

    /// `BM_face_create_ngon_verts` with `calc_winding`.
    fn ngon_from_verts(&mut self, verts: &[u32], create_edges: bool) -> Option<u32> {
        let len = verts.len();
        let mut edges = Vec::with_capacity(len);
        let mut winding = [0u32; 2];
        for i in 0..len {
            let previous = verts[(i + len - 1) % len];
            let e = if create_edges {
                self.edge_between(previous, verts[i])
            } else {
                self.bm.edge_exists(previous, verts[i])
            };
            if e == NIL {
                return None;
            }
            edges.push(e);
            // Run against the winding of a face the edge already has.
            let l = self.first_loop(e);
            if l != NIL {
                winding[usize::from(previous == self.loop_vert(l))] += 1;
            }
        }
        let [first, second] = if winding[0] < winding[1] {
            [verts[0], verts[len - 1]]
        } else {
            [verts[len - 1], verts[0]]
        };
        let (sorted, edges) = self.sort_winding(first, second, &edges)?;
        if let Some(existing) = self.face_exists(&sorted, NIL) {
            return Some(existing);
        }
        let f = self.bm.face_create(&sorted, &edges);
        self.f.reset(f);
        Some(f)
    }

    /// `BM_verts_calc_normal_from_cloud_ex`: normal, center and tangent vert.
    fn cloud_normal(&self, verts: &[u32]) -> (V3, V3, usize) {
        let inverse = 1. / verts.len() as f32;
        let co: Vec<V3> = verts.iter().map(|&v| self.co(v)).collect();
        let mut center = [0f32; 3];
        for p in &co {
            for k in 0..3 {
                center[k] += p[k] * inverse;
            }
        }
        let mut a = 0;
        let mut max = -1.;
        for (i, &p) in co.iter().enumerate() {
            let d = length_squared(p, center);
            if !(d <= max) {
                a = i;
                max = d;
            }
        }
        let dir_a = unit(sub(co[a], center));
        let mut b = a;
        let mut dir_b = [0f32; 3];
        max = -1.;
        for (i, &p) in co.iter().enumerate() {
            if i == a {
                continue;
            }
            let test = project_plane(sub(p, center), dir_a);
            let d = dot(test, test);
            if !(d <= max) {
                b = i;
                max = d;
                dir_b = test;
            }
        }
        if co.len() <= 3 {
            return (normal_tri(center, co[a], co[b]), center, a);
        }
        let dir_b = unit(dir_b);
        let opposite = |dir: V3, skip: usize| {
            let mut found = skip;
            let mut min = f32::MAX;
            for (i, &p) in co.iter().enumerate() {
                if i != skip {
                    let d = dot(dir, p);
                    if d < min || found == skip {
                        min = d;
                        found = i;
                    }
                }
            }
            found
        };
        let (a2, b2) = (opposite(dir_a, a), opposite(dir_b, b));
        let mut normal = cross(sub(co[a], co[a2]), sub(co[b], co[b2]));
        let mut tangent = a;
        if normalize(&mut normal) != 0. {
            // Refine over every vert in radial order around the first estimate.
            let angles: Vec<f32> = co.iter()
                .map(|&p| {
                    let angle = angle_on_axis(dir_a, sub(p, center), normal);
                    if angle.is_finite() { angle } else { 0. }
                })
                .collect();
            let mut order: Vec<usize> = (0..co.len()).collect();
            order.sort_by(|&x, &y| angles[y].total_cmp(&angles[x]));
            let mut refined = [0f32; 3];
            let mut previous = co[order[co.len() - 1]];
            for &i in &order {
                add_newell(&mut refined, previous, co[i]);
                previous = co[i];
            }
            if normalize(&mut refined) != 0. {
                let mut max = -1.;
                for (i, &p) in co.iter().enumerate() {
                    let test = project_plane(sub(p, center), refined);
                    let d = dot(test, test);
                    if !(d <= max) {
                        tangent = i;
                        max = d;
                    }
                }
                normal = refined;
            }
        }
        (normal, center, tangent)
    }

    /// The vertex cloud fill, `BM_verts_sort_radial_plane` then an n-gon.
    fn cloud_fill(&mut self, verts: &[u32]) -> Option<u32> {
        let (normal, center, tangent) = self.cloud_normal(verts);
        let far = sub(self.co(verts[tangent]), center);
        let mut order: Vec<(f32, u32)> = verts.iter()
            .map(|&v| (angle_on_axis(far, sub(self.co(v), center), normal), v))
            .collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        let sorted: Vec<u32> = order.into_iter().map(|(_, v)| v).collect();
        self.ngon_from_verts(&sorted, true)
    }

    /// `bmo_contextual_create_exec` over the selected elements in slot order:
    /// `faces.out` and `edges.out`.
    fn contextual_create(
        &mut self, verts: &[u32], edges: &[u32], faces: &[u32], material: i32, smooth: bool,
    ) -> (Vec<u32>, Option<u32>) {
        let (totv, mut tote, totf) = (verts.len(), edges.len(), faces.len());
        if totv == 2 && tote == 0 && totf == 0 {
            let e = self.edge_between(verts[0], verts[1]);
            return (Vec::new(), Some(e));
        }
        let mut new = Flags::default();
        for &e in edges {
            new.set(e, MARK);
        }
        // An edge chain with one loose vert: join both ends to it.
        if totf == 0 && totv >= 4 && totv == tote + 2 {
            let (mut free, mut a, mut b) = (None, None, None);
            let mut ok = true;
            for &v in verts {
                match self.bm.edges_of_vert(v).into_iter().filter(|&e| new.test(e, MARK)).count() {
                    0 if free.is_none() => free = Some(v),
                    1 if a.is_none() => a = Some(v),
                    1 if b.is_none() => b = Some(v),
                    2 => {}
                    _ => ok = false,
                }
                if !ok {
                    break;
                }
            }
            if ok && let (Some(free), Some(a), Some(b)) = (free, a, b) {
                for end in [a, b] {
                    let e = self.edge_between(free, end);
                    new.set(e, MARK);
                }
                tote += 2;
            }
        }
        let marked = |ed: &Self, new: &Flags| alive(&ed.bm.edges).filter(|&e| new.test(e, MARK)).collect::<Vec<_>>();
        if tote != 0 {
            let input = marked(self, &new);
            self.edgenet_prepare(&input, &mut new);
            let input = marked(self, &new);
            let made = self.edgenet(&input);
            if !made.is_empty() {
                for &f in &made {
                    let face = &mut self.bm.faces.items[f as usize];
                    face.mat = material;
                    face.smooth = smooth;
                    self.set_face_normal(f);
                }
                let failed = self.attribute_fill(&made);
                if !failed.is_empty() {
                    self.recalc_normals(&failed);
                }
                return (made, None);
            }
        }
        if totf != 0 {
            self.dissolve_faces(faces, false);
            let region: Vec<u32> = alive(&self.bm.faces).filter(|&f| self.f.test(f, FACE_NEW)).collect();
            if !region.is_empty() {
                return (region, None);
            }
        }
        if tote > 2 {
            let input = marked(self, &new);
            let made = self.edgeloop_fill(&input, &new);
            if !made.is_empty() {
                for &f in &made {
                    let face = &mut self.bm.faces.items[f as usize];
                    face.mat = material;
                    face.smooth = smooth;
                    self.set_face_normal(f);
                }
                return (made, None);
            }
        }
        if totv > 2 && let Some(f) = self.cloud_fill(verts) {
            let face = &mut self.bm.faces.items[f as usize];
            face.mat = material;
            face.smooth = smooth;
            self.set_face_normal(f);
            self.face_copy_shared(f, &HashSet::new());
            return (vec![f], None);
        }
        (Vec::new(), None)
    }

    /// `edbm_add_edge_face_exec` for one mesh.
    pub(super) fn edge_face_add(&mut self, state: &EditSelection, mode: u8, material: i32) -> SlotSelection {
        let flags = |rows: &[i32]| rows.iter().map(|&v| v != 0).collect::<Vec<_>>();
        let mut sel = SlotSelection {
            select: std::array::from_fn(|d| flags(&state.flags[d])),
            hidden: std::array::from_fn(|d| flags(&state.hidden[d])),
            history: state.history.clone(),
            changed: false,
        };
        if !sel.select.iter().flatten().any(|&s| s) {
            return sel;
        }
        // New faces are smooth when most selected edges border smooth faces.
        let mut votes = [0usize; 2];
        for e in alive(&self.bm.edges) {
            let l = self.first_loop(e);
            if sel.selected(1, e) && l != NIL {
                votes[usize::from(self.bm.faces.items[self.loop_face(l) as usize].smooth)] += 1;
            }
        }
        let smooth = votes[0] < votes[1];
        let before = [alive(&self.bm.edges).count(), alive(&self.bm.faces).count()];
        let deselect = self.extend_selection(&mut sel);
        let [verts, edges, faces] = [
            alive(&self.bm.verts).filter(|&v| sel.selected(0, v)).collect::<Vec<_>>(),
            alive(&self.bm.edges).filter(|&e| sel.selected(1, e)).collect(),
            alive(&self.bm.faces).filter(|&f| sel.selected(2, f)).collect(),
        ];
        let (made, edge) = self.contextual_create(&verts, &edges, &faces, material, smooth);
        if [alive(&self.bm.edges).count(), alive(&self.bm.faces).count()] == before {
            return sel;
        }
        sel.changed = true;
        // Slots a new element took do not keep what the old one had.
        for e in alive(&self.bm.edges) {
            if self.bm.edges.items[e as usize].src == NIL {
                SlotSelection::put(&mut sel.select[1], e, false);
                SlotSelection::put(&mut sel.hidden[1], e, false);
                sel.history.retain(|&entry| entry != [1, e as usize]);
            }
        }
        for &f in &made {
            SlotSelection::put(&mut sel.select[2], f, false);
            SlotSelection::put(&mut sel.hidden[2], f, false);
            sel.history.retain(|&entry| entry != [2, f as usize]);
        }
        if let Some((domain, slot)) = deselect
            && let [f] = made[..]
        {
            sel.history.clear();
            self.unhide_face(&mut sel, f);
            self.deselect_face(&mut sel, f, mode);
            if domain == 0 {
                let l = self.bm.face_vert_share_loop(f, slot);
                if l != NIL {
                    sel.set(0, slot, false);
                    let e = self.loop_edge(self.next(l));
                    self.select_edge(&mut sel, e);
                    sel.history_store(1, e);
                }
            } else {
                let l = self.bm.face_edge_share_loop(f, slot);
                if l != NIL {
                    self.deselect_edge(&mut sel, slot, mode);
                    let l = self.next(self.next(l));
                    if self.face_len(f) == 4 {
                        let e = self.loop_edge(l);
                        sel.unhide(1, e);
                        self.select_edge(&mut sel, e);
                        sel.history_store(1, e);
                    } else {
                        let v = self.loop_vert(l);
                        sel.unhide(0, v);
                        sel.set(0, v, true);
                        sel.history_store(0, v);
                    }
                }
            }
        } else {
            for &f in &made {
                self.unhide_face(&mut sel, f);
                self.select_face(&mut sel, f);
            }
            if let Some(e) = edge {
                sel.unhide(1, e);
                self.select_edge(&mut sel, e);
            }
        }
        sel
    }

    /// The selection in the rows of the output mesh.
    pub(super) fn row_selection(&self, sel: &SlotSelection) -> EditSelection {
        let slots: [Vec<u32>; 3] =
            [alive(&self.bm.verts).collect(), alive(&self.bm.edges).collect(), alive(&self.bm.faces).collect()];
        let rows: [HashMap<usize, usize>; 3] =
            std::array::from_fn(|d| slots[d].iter().enumerate().map(|(row, &slot)| (slot as usize, row)).collect());
        let mut out = EditSelection {
            flags: std::array::from_fn(|d| slots[d].iter().map(|&s| i32::from(sel.selected(d, s))).collect()),
            hidden: std::array::from_fn(|d| slots[d].iter().map(|&s| i32::from(sel.hidden(d, s))).collect()),
            history: sel.history.iter().filter_map(|&[d, i]| Some([d, *rows[d].get(&i)?])).collect(),
            active_face: rows[2].get(&(self.active as usize)).copied(),
        };
        out.validate_history();
        out
    }
}
