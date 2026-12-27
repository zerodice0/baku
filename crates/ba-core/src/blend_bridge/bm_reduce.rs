//! `mesh.unsubdivide`: `BM_mesh_decimate_unsubdivide_ex` with `BM_vert_dissolve`
//! and `BM_disk_dissolve`.

use super::{Editor, NIL, alive};
use std::collections::HashSet;

/// Verts with more edges or faces than this are never removed.
const DISSOLVE_MAX: usize = 4;

#[derive(Clone, Copy)]
enum Method {
    /// Three or four manifold edges, or two boundary and one manifold edge: the
    /// face ears are cut off, then the vert is dissolved.
    Fan,
    /// Two wire or two manifold edges: the vert is collapsed away.
    Chain,
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Init,
    Collapse,
    Ignore,
}

impl Editor {
    /// Is there a face with exactly this vertex cycle, in either direction?
    fn face_with_cycle(&self, cycle: &[u32], skip: u32) -> bool {
        let n = cycle.len();
        self.bm.loops_of_vert(cycle[0]).into_iter().any(|l| {
            let f = self.loop_face(l);
            if f == skip || self.face_len(f) as usize != n {
                return false;
            }
            let (mut ahead, mut behind) = (l, l);
            let (mut forward, mut backward) = (true, true);
            for &v in &cycle[1..] {
                ahead = self.next(ahead);
                behind = self.prev(behind);
                forward &= self.loop_vert(ahead) == v;
                backward &= self.loop_vert(behind) == v;
            }
            forward || backward
        })
    }

    /// `BM_face_split_check_double_face` for cutting the ear at `l` off its face.
    fn ear_doubles_face(&self, l: u32) -> bool {
        let f = self.loop_face(l);
        let ear = [self.loop_vert(self.prev(l)), self.loop_vert(l), self.loop_vert(self.next(l))];
        let mut rest = vec![ear[2]];
        let mut at = self.next(self.next(l));
        while at != self.prev(l) {
            rest.push(self.loop_vert(at));
            at = self.next(at);
        }
        rest.push(ear[0]);
        self.face_with_cycle(&ear, f) || self.face_with_cycle(&rest, f)
    }

    /// `BM_face_exists_multi_edge`: do faces already cover the ring of `edges`?
    fn ring_is_covered(&self, edges: &[u32]) -> bool {
        let mut verts = Vec::with_capacity(edges.len());
        for &e in edges {
            for i in 0..2 {
                let v = self.vert(e, i);
                if !verts.contains(&v) {
                    verts.push(v);
                }
            }
        }
        if verts.len() != edges.len() {
            return false;
        }
        let mut tagged = HashSet::new();
        for &e in edges {
            for l in self.bm.loops_of_edge(e) {
                let f = self.loop_face(l);
                if self.face_verts(f).iter().all(|v| verts.contains(v)) {
                    tagged.insert(f);
                }
            }
        }
        !tagged.is_empty()
            && verts.iter().all(|&v| {
                self.bm.edges_of_vert(v).into_iter().all(|e| {
                    edges.contains(&e)
                        || !(0..2).all(|i| verts.contains(&self.vert(e, i)))
                        || self.bm.loops_of_edge(e).into_iter().filter(|&l| tagged.contains(&self.loop_face(l))).count() == 2
                })
            })
    }

    fn fan_makes_double(&self, loops: &[u32], check_whole: bool) -> bool {
        if check_whole {
            let mut ears = Vec::with_capacity(loops.len());
            let complete = loops.iter().all(|&l| {
                let e = if self.face_len(self.loop_face(l)) > 3 {
                    self.bm.edge_exists(self.loop_vert(self.prev(l)), self.loop_vert(self.next(l)))
                } else {
                    self.loop_edge(self.next(l))
                };
                ears.push(e);
                e != NIL
            });
            if complete && ears.len() >= 3 && self.ring_is_covered(&ears) {
                return true;
            }
        }
        let big: Vec<u32> = loops.iter().copied().filter(|&l| self.face_len(self.loop_face(l)) > 3).collect();
        if big.iter().any(|&l| self.ear_doubles_face(l)) {
            return true;
        }
        // Two faces left with the same verts once the center is gone.
        let collapsed: Vec<Vec<u32>> = big
            .iter()
            .map(|&l| {
                let mut verts = Vec::new();
                let mut at = self.next(l);
                while at != l {
                    verts.push(self.loop_vert(at));
                    at = self.next(at);
                }
                let n = verts.len();
                let first = (0..n).min_by_key(|&i| verts[i]).unwrap_or(0);
                let step = if verts[(first + 1) % n] < verts[(first + n - 1) % n] { 1 } else { n - 1 };
                (0..n).map(|i| verts[(first + i * step) % n]).collect()
            })
            .collect();
        collapsed.iter().enumerate().any(|(i, a)| collapsed[i + 1..].contains(a))
    }

    /// `bm_vert_dissolve_fan_or_chain_test`; with `check`, the corners of a fan too.
    fn dissolve_method(&self, v: u32, check: bool) -> Option<(Method, Vec<u32>)> {
        let edges = self.bm.edges_of_vert(v);
        let (mut boundary, mut manifold, mut wire) = (Vec::new(), 0, 0);
        for &e in &edges {
            if self.is_boundary(e) {
                boundary.push(e);
            } else if self.loop_pair(e).is_some() {
                manifold += 1;
            } else if self.first_loop(e) == NIL {
                wire += 1;
            } else {
                return None;
            }
        }
        if edges.len() > DISSOLVE_MAX {
            return None;
        }
        let interior = matches!(edges.len(), 3 | 4) && boundary.is_empty() && manifold == edges.len();
        let rim = edges.len() == 3 && boundary.len() == 2 && manifold == 1;
        if interior || rim {
            let mut loops = Vec::new();
            if check {
                if rim {
                    let [a, b] = [boundary[0], boundary[1]].map(|e| self.bm.edge_other_vert(e, v));
                    let span = self.bm.edge_exists(a, b);
                    // Joining across it could remove verts other than `v`.
                    if span != NIL && self.first_loop(span) != NIL {
                        return None;
                    }
                }
                for &e in &edges {
                    loops.extend(self.bm.loops_of_edge(e).into_iter().filter(|&l| self.loop_vert(l) == v));
                }
                if loops.len() > DISSOLVE_MAX || self.fan_makes_double(&loops, interior) {
                    return None;
                }
            }
            return Some((Method::Fan, loops));
        }
        (edges.len() == 2 && (wire == 2 || manifold == 2)).then(|| (Method::Chain, Vec::new()))
    }

    /// `BM_vert_is_manifold`.
    fn vert_manifold(&self, v: u32) -> bool {
        let edges = self.bm.edges_of_vert(v);
        let Some(&first) = edges.first() else { return false };
        let (mut loops, mut boundaries) = (0, 0);
        let mut start = self.first_loop(first);
        for &e in &edges {
            let l = self.first_loop(e);
            if l == NIL || self.radial_next(self.radial_next(l)) != l {
                return false;
            }
            if self.loop_vert(l) == v {
                loops += 1;
            }
            if !self.is_boundary(e) {
                if self.loop_vert(self.radial_next(l)) == v {
                    loops += 1;
                }
            } else {
                start = l;
                boundaries += 1;
                if boundaries == 3 {
                    return false;
                }
            }
        }
        // Count the fan reached from one corner.
        let mut edge = self.loop_edge(start);
        let start = if self.loop_vert(start) == v { start } else { self.next(start) };
        let mut l = start;
        let mut fan = 0;
        loop {
            fan += 1;
            let next = if self.loop_edge(l) == edge { self.loop_edge(self.prev(l)) } else { self.loop_edge(l) };
            if self.loop_pair(next).is_none() || fan > loops {
                break;
            }
            edge = next;
            let side = if self.loop_edge(l) == next { l } else { self.prev(l) };
            let mut other = self.radial_next(side);
            if self.loop_vert(other) != self.loop_vert(l) {
                other = self.next(other);
            }
            l = other;
            if l == start {
                break;
            }
        }
        loops == fan
    }

    fn share_face_edges(&self, a: u32, b: u32) -> bool {
        self.bm.loops_of_edge(a).into_iter().any(|l| {
            self.bm.loops_of_face(self.loop_face(l)).into_iter().any(|i| self.loop_edge(i) == b)
        })
    }

    /// `BM_vert_collapse_faces` with a factor of one: the far vert's data wins.
    fn collapse_faces(&mut self, e_kill: u32, v: u32, join: bool) -> Option<u32> {
        let far = self.bm.edge_other_vert(e_kill, v);
        for l in self.bm.loops_of_edge(e_kill) {
            let next = self.next(l);
            if self.loop_vert(l) == far && self.loop_vert(next) == v {
                self.loop_copy_data(next, l);
            }
        }
        if !join {
            return self.join_edge_kill_vert(e_kill, v, true, true, true);
        }
        let other = self.bm.edge_other_vert(self.bm.disk_next(e_kill, v), v);
        let mut faces: Vec<u32> = self.bm.loops_of_vert(v).into_iter().map(|l| self.loop_face(l)).collect();
        faces.dedup();
        if faces.len() < 2 {
            return None;
        }
        let (face, double) = self.faces_join(&faces, true, true)?;
        if let Some(double) = double {
            self.face_kill(double);
        }
        let [a, b] = [far, other].map(|v| self.bm.face_vert_share_loop(face, v));
        if a == NIL || b == NIL || a == b {
            return None;
        }
        let (new_face, l) = self.bm.face_split(face, a, b);
        self.f.reset(new_face);
        let e = self.loop_edge(l);
        self.e.reset(e);
        Some(e)
    }

    /// `BM_disk_dissolve`.
    fn disk_dissolve(&mut self, v: u32) -> bool {
        if !self.vert_manifold(v) {
            return false;
        }
        let base = self.bm.verts.items[v as usize].e;
        let (mut keep, mut shared) = (NIL, 0);
        let mut e = base;
        loop {
            e = self.bm.disk_next(e, v);
            if !self.share_face_edges(e, base) {
                keep = e;
                break;
            }
            shared += 1;
            if e == base {
                break;
            }
        }
        if keep == NIL && shared == 3 {
            let Some(pair) = self.loop_pair(e) else { return false };
            if self.join_pair(pair, true, false).is_none() {
                return false;
            }
            let e = self.bm.verts.items[v as usize].e;
            return self.collapse_faces(e, v, false).is_some();
        }
        if keep == NIL && shared == 2 {
            let e = self.bm.verts.items[v as usize].e;
            let Some(new) = self.collapse_faces(e, v, true) else { return false };
            return match self.loop_pair(new) {
                Some(pair) => self.join_pair(pair, true, false).is_some(),
                None => true,
            };
        }
        if keep == NIL {
            return true;
        }
        loop {
            let first = self.bm.verts.items[v as usize].e;
            let mut e = first;
            let mut joined = false;
            loop {
                if e != base && e != keep && let Some(pair) = self.loop_pair(e) {
                    if self.join_pair(pair, true, false).is_none() {
                        return false;
                    }
                    joined = true;
                    break;
                }
                e = self.bm.disk_next(e, v);
                if e == first {
                    break;
                }
            }
            if !joined {
                break;
            }
        }
        let join = !self.is_boundary(base);
        let Some(new) = self.collapse_faces(base, v, join) else { return false };
        match self.loop_pair(new) {
            Some(pair) => self.join_pair(pair, true, false).is_some(),
            None => true,
        }
    }

    /// `BM_vert_dissolve`.
    fn vert_dissolve(&mut self, v: u32) {
        let edges = self.bm.edges_of_vert(v);
        if edges.len() == 1 {
            self.vert_kill(v);
        } else if !self.vert_manifold(v) {
            match edges.first() {
                None => self.vert_kill(v),
                Some(&e) if self.first_loop(e) == NIL && edges.len() == 2 => self.collapse_vert(v, true),
                Some(_) => {}
            }
        } else if edges.len() == 2 && self.bm.loops_of_vert(v).len() == 1 {
            self.collapse_vert(v, true);
        } else {
            self.disk_dissolve(v);
        }
    }

    /// The data a cut ear edge takes from the two edges of its corner.
    fn merge_edge_flags(&mut self, new: u32, a: u32, b: u32) {
        let [a, b] = [a, b].map(|e| {
            let edge = &self.bm.edges.items[e as usize];
            (edge.smooth, edge.seam)
        });
        let edge = &mut self.bm.edges.items[new as usize];
        edge.smooth = a.0 || b.0;
        edge.seam = a.1 || b.1;
    }

    fn dissolve_fan_or_chain(&mut self, v: u32) {
        let Some((method, loops)) = self.dissolve_method(v, true) else { return };
        match method {
            Method::Chain => self.collapse_vert(v, true),
            Method::Fan => {
                for l in loops {
                    let f = self.loop_face(l);
                    if self.face_len(f) <= 3 {
                        continue;
                    }
                    let (corner, before) = (self.loop_edge(l), self.loop_edge(self.prev(l)));
                    let (a, b) = (self.prev(l), self.next(l));
                    let (_, l_new) = self.split_face_no_double(f, a, b);
                    let new = self.loop_edge(l_new);
                    self.merge_edge_flags(new, corner, before);
                }
                self.vert_dissolve(v);
            }
        }
    }

    /// `tagged` are the selected verts; the selection thins them in a checker pattern.
    pub(super) fn unsubdivide(&mut self, tagged: &[u32], iterations: usize) {
        let tagged: HashSet<u32> = tagged.iter().copied().collect();
        for _ in 0..iterations.max(1) {
            let slots = self.bm.verts.len();
            let mut mark = vec![Mark::Ignore; slots];
            for v in alive(&self.bm.verts) {
                if tagged.contains(&v) && self.dissolve_method(v, false).is_some() {
                    mark[v as usize] = Mark::Init;
                }
            }
            let mut any = false;
            let order: Vec<u32> = alive(&self.bm.verts).collect();
            for &start in &order {
                if mark[start as usize] != Mark::Init {
                    continue;
                }
                mark[start as usize] = Mark::Ignore;
                let mut front = vec![start];
                let mut next_mark = Mark::Collapse;
                // Alternate rings until neither has an untouched neighbor.
                while !front.is_empty() {
                    let mut ring = Vec::new();
                    for &v in &front {
                        for e in self.bm.edges_of_vert(v) {
                            let other = self.bm.edge_other_vert(e, v);
                            if mark[other as usize] == Mark::Init {
                                mark[other as usize] = next_mark;
                                ring.push(other);
                            }
                        }
                    }
                    any |= next_mark == Mark::Collapse && !ring.is_empty();
                    next_mark = if next_mark == Mark::Collapse { Mark::Ignore } else { Mark::Collapse };
                    front = ring;
                }
            }
            if !any {
                break;
            }
            for v in order {
                if mark[v as usize] == Mark::Collapse && self.bm.verts.alive[v as usize] {
                    self.dissolve_fan_or_chain(v);
                }
            }
        }
    }
}
