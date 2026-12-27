//! Constrained Delaunay triangulation of polygon faces with hole removal,
//! following Blender's `BLI_delaunay_2d` (double precision) so vertex, face
//! and corner order match. Symmetric half edges are stored in pairs, so the
//! twin of half edge `s` is `s ^ 1`.

use std::collections::HashMap;

const NONE: u32 = u32::MAX;
const OUTER: u32 = 0;

#[derive(Clone, Copy)]
struct Sym {
    next: u32,
    rot: u32,
    vert: u32,
    face: u32,
}

struct Vert {
    co: [f64; 2],
    symedge: u32,
    /// Index of the input vertex this one duplicates.
    merge: u32,
    visit: u32,
}

struct Face {
    symedge: u32,
    visit: i32,
    deleted: bool,
    hole: bool,
}

struct Cdt {
    verts: Vec<Vert>,
    sym: Vec<Sym>,
    constrained: Vec<bool>,
    /// Edge provenance is needed only to reconstruct heights on a non-planar fill.
    ids: Option<Vec<Vec<u32>>>,
    faces: Vec<Face>,
    outer: u32,
    input_verts: usize,
    /// Signed winding per edge (non-zero rule) or boundary count (even-odd).
    winding: Vec<i32>,
    nonzero: bool,
    epsilon: f64,
    visit_count: u32,
    face_edge_offset: u32,
    used_interpolated_crossing: bool,
}

/// Output of [`triangulate`]: unmerged vertices and triangles in Blender order.
pub(super) struct Output {
    pub verts: Vec<[f64; 2]>,
    /// First input vertex of each output vertex; `None` for new intersections.
    pub vert_orig: Vec<Option<u32>>,
    pub faces: Vec<[u32; 3]>,
    /// Endpoints and input edge ids of every surviving constrained edge.
    pub edges: Vec<([u32; 2], Vec<u32>)>,
    pub face_edge_offset: u32,
    /// True when topology was computed only from the original coordinates.
    pub translation_invariant: bool,
}

fn orient(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> i32 {
    let coord = |p: [f64; 2]| robust::Coord { x: p[0], y: p[1] };
    let d = robust::orient2d(coord(a), coord(b), coord(c));
    i32::from(d > 0.0) - i32::from(d < 0.0)
}

fn incircle(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> i32 {
    let coord = |p: [f64; 2]| robust::Coord { x: p[0], y: p[1] };
    let d = robust::incircle(coord(a), coord(b), coord(c), coord(d));
    i32::from(d > 0.0) - i32::from(d < 0.0)
}

fn in_line(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let ac = [c[0] - a[0], c[1] - a[1]];
    if ab[0] * ac[0] + ab[1] * ac[1] < 0.0 {
        return false;
    }
    let bc = [c[0] - b[0], c[1] - b[1]];
    bc[0] * ac[0] + bc[1] * ac[1] >= 0.0
}

fn interpolate(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    [a[0] * (1.0 - t) + b[0] * t, a[1] * (1.0 - t) + b[1] * t]
}

fn distance_squared(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]) * (a[0] - b[0]) + (a[1] - b[1]) * (a[1] - b[1])
}

#[derive(Clone, Copy)]
struct Cross {
    lambda: f64,
    vert: u32,
    into: u32,
    out: u32,
}

impl Cross {
    const EMPTY: Self = Self { lambda: 0.0, vert: NONE, into: NONE, out: NONE };
}

impl Cdt {
    fn next(&self, s: u32) -> u32 {
        self.sym[s as usize].next
    }
    fn rot(&self, s: u32) -> u32 {
        self.sym[s as usize].rot
    }
    fn vert(&self, s: u32) -> u32 {
        self.sym[s as usize].vert
    }
    fn face(&self, s: u32) -> u32 {
        self.sym[s as usize].face
    }
    fn prev(&self, s: u32) -> u32 {
        self.rot(self.next(self.rot(s)))
    }
    fn co(&self, v: u32) -> [f64; 2] {
        self.verts[v as usize].co
    }
    fn sco(&self, s: u32) -> [f64; 2] {
        self.co(self.vert(s))
    }
    fn set_next(&mut self, s: u32, v: u32) {
        self.sym[s as usize].next = v;
    }
    fn set_rot(&mut self, s: u32, v: u32) {
        self.sym[s as usize].rot = v;
    }
    fn constrained(&self, s: u32) -> bool {
        self.constrained[s as usize / 2]
    }

    fn add_vert(&mut self, co: [f64; 2]) -> u32 {
        self.verts.push(Vert { co, symedge: NONE, merge: NONE, visit: 0 });
        self.verts.len() as u32 - 1
    }

    fn add_edge(&mut self, v1: u32, v2: u32, left: u32, right: u32) -> u32 {
        let s = self.sym.len() as u32;
        self.sym.push(Sym { next: NONE, rot: NONE, vert: v1, face: left });
        self.sym.push(Sym { next: NONE, rot: NONE, vert: v2, face: right });
        self.constrained.push(false);
        if let Some(ids) = &mut self.ids {
            ids.push(Vec::new());
        }
        self.winding.push(0);
        if self.verts[v1 as usize].symedge == NONE {
            self.verts[v1 as usize].symedge = s;
        }
        if self.verts[v2 as usize].symedge == NONE {
            self.verts[v2 as usize].symedge = s + 1;
        }
        s
    }

    fn add_face(&mut self) -> u32 {
        self.faces.push(Face { symedge: NONE, visit: 0, deleted: false, hole: false });
        self.faces.len() as u32 - 1
    }

    fn add_id(&mut self, edge: u32, id: u32) {
        let index = edge as usize / 2;
        self.constrained[index] = true;
        if let Some(ids) = &mut self.ids {
            let ids = &mut ids[index];
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }

    fn add_diagonal(&mut self, s1: u32, s2: u32) -> u32 {
        let fold = self.face(s1);
        let fnew = self.add_face();
        let s1prev = self.prev(s1);
        let s1prevsym = s1prev ^ 1;
        let s2prev = self.prev(s2);
        let s2prevsym = s2prev ^ 1;
        let diag = self.add_edge(self.vert(s1), self.vert(s2), fnew, fold);
        let dsym = diag ^ 1;
        self.set_next(diag, s2);
        self.set_next(dsym, s1);
        self.set_next(s2prev, dsym);
        self.set_next(s1prev, diag);
        self.set_rot(s1, diag);
        self.set_rot(diag, s1prevsym);
        self.set_rot(s2, dsym);
        self.set_rot(dsym, s2prevsym);
        let mut se = s2;
        while se != diag {
            self.sym[se as usize].face = fnew;
            se = self.next(se);
        }
        diag
    }

    fn add_vert_to_symedge_edge(&mut self, v: u32, se: u32) -> u32 {
        let se_rot = self.rot(se);
        let se_rotsym = se_rot ^ 1;
        let e = self.add_edge(v, self.vert(se), self.face(se), self.face(se));
        let esym = e ^ 1;
        self.set_next(e, se);
        self.set_next(esym, e);
        self.set_rot(e, e);
        self.set_rot(esym, se_rot);
        self.set_rot(se, esym);
        self.set_next(se_rotsym, esym);
        e
    }

    fn connect_separate_parts(&mut self, se1: u32, se2: u32) -> u32 {
        let se1_rot = self.rot(se1);
        let se1_rotsym = se1_rot ^ 1;
        let se2_rot = self.rot(se2);
        let se2_rotsym = se2_rot ^ 1;
        let e = self.add_edge(self.vert(se1), self.vert(se2), self.outer, self.outer);
        let esym = e ^ 1;
        self.set_next(e, se2);
        self.set_next(esym, se1);
        self.set_rot(e, se1_rot);
        self.set_rot(esym, se2_rot);
        self.set_rot(se1, e);
        self.set_rot(se2, esym);
        self.set_next(se1_rotsym, e);
        self.set_next(se2_rotsym, esym);
        e
    }

    fn split_edge(&mut self, se: u32, lambda: f64) -> u32 {
        let a = self.sco(se);
        let b = self.sco(self.next(se));
        let sesym = se ^ 1;
        let sesymprev = self.prev(sesym);
        let sesymprevsym = sesymprev ^ 1;
        let senext = self.next(se);
        let v = self.add_vert(interpolate(a, b, lambda));
        let e = self.add_edge(v, self.vert(senext), self.face(se), self.face(sesym));
        let esym = e ^ 1;
        self.sym[sesym as usize].vert = v;
        self.set_next(se, e);
        self.set_next(esym, sesym);
        self.set_next(e, senext);
        self.set_rot(e, sesym);
        self.set_rot(sesym, e);
        self.set_rot(senext, esym);
        self.set_rot(esym, sesymprevsym);
        self.set_next(sesymprev, esym);
        let tip = self.vert(esym);
        if self.verts[tip as usize].symedge == sesym {
            self.verts[tip as usize].symedge = esym;
        }
        let old = se as usize / 2;
        let new = e as usize / 2;
        self.constrained[new] = self.constrained[old];
        if let Some(ids) = &mut self.ids {
            ids[new] = ids[old].clone();
        }
        let mut w = self.winding[old];
        if self.nonzero && se & 1 == 1 {
            w = -w;
        }
        self.winding[e as usize / 2] = w;
        e
    }

    fn delete_edge(&mut self, se: u32) {
        let sesym = se ^ 1;
        let v1 = self.vert(se);
        let v2 = self.vert(sesym);
        let aface = self.face(se);
        let bface = self.face(sesym);
        let f = self.next(se);
        let h = self.prev(se);
        let i = self.next(sesym);
        let j = self.prev(sesym);
        let jsym = j ^ 1;
        let hsym = h ^ 1;
        let v1_isolated = i == se;
        let v2_isolated = f == sesym;
        if !v1_isolated {
            self.set_next(h, i);
            self.set_rot(i, hsym);
        }
        if !v2_isolated {
            self.set_next(j, f);
            self.set_rot(f, jsym);
        }
        if !v1_isolated && !v2_isolated && aface != bface {
            let mut k = i;
            while k != f {
                self.sym[k as usize].face = aface;
                k = self.next(k);
            }
        }
        if v1_isolated {
            self.verts[v1 as usize].symedge = NONE;
        } else if self.verts[v1 as usize].symedge == se {
            self.verts[v1 as usize].symedge = i;
        }
        if v2_isolated {
            self.verts[v2 as usize].symedge = NONE;
        } else if self.verts[v2 as usize].symedge == sesym {
            self.verts[v2 as usize].symedge = f;
        }
        for s in [se, sesym] {
            self.sym[s as usize].next = NONE;
            self.sym[s as usize].rot = NONE;
        }
        if !v1_isolated && !v2_isolated && aface != bface {
            self.faces[bface as usize].deleted = true;
            if self.outer == bface {
                self.outer = aface;
            }
        } else if v1_isolated && v2_isolated {
            if aface == self.outer {
                let os = self.faces[aface as usize].symedge;
                if os == se || os == sesym {
                    self.faces[aface as usize].symedge = NONE;
                }
            } else {
                self.faces[aface as usize].deleted = true;
            }
        }
    }

    fn left_of(&self, v: u32, se: u32) -> bool {
        orient(self.co(v), self.sco(se), self.sco(self.next(se))) > 0
    }

    fn right_of(&self, v: u32, se: u32) -> bool {
        orient(self.co(v), self.sco(self.next(se)), self.sco(se)) > 0
    }

    fn dc_valid(&self, se: u32, basel: u32, basel_sym: u32) -> bool {
        orient(self.sco(self.next(se)), self.sco(basel_sym), self.sco(basel)) > 0
    }

    /// Guibas-Stolfi divide and conquer over lexicographically sorted sites.
    fn dc_tri(&mut self, sites: &[u32]) -> (u32, u32) {
        let n = sites.len();
        if n <= 1 {
            return (NONE, NONE);
        }
        if n <= 3 {
            let (v1, v2) = (sites[0], sites[1]);
            let ea = self.add_edge(v1, v2, self.outer, self.outer);
            self.set_next(ea, ea ^ 1);
            self.set_next(ea ^ 1, ea);
            self.set_rot(ea, ea);
            self.set_rot(ea ^ 1, ea ^ 1);
            if n == 2 {
                return (ea, ea ^ 1);
            }
            let v3 = sites[2];
            let eb = self.add_vert_to_symedge_edge(v3, ea ^ 1);
            let o = orient(self.co(v1), self.co(v2), self.co(v3));
            return if o > 0 {
                self.add_diagonal(eb, ea);
                (ea, eb)
            } else if o < 0 {
                self.add_diagonal(ea, eb);
                (self.rot(ea), self.rot(eb))
            } else {
                (ea, eb)
            };
        }
        let n2 = n / 2;
        let (mut ldo, mut ldi) = self.dc_tri(&sites[..n2]);
        let (mut rdi, mut rdo) = self.dc_tri(&sites[n2..]);
        loop {
            if self.left_of(self.vert(rdi), ldi) {
                ldi = self.next(ldi);
            } else if self.right_of(self.vert(ldi), rdi) {
                rdi = self.rot(rdi ^ 1);
            } else {
                break;
            }
        }
        let ebasel = self.connect_separate_parts(self.next(rdi ^ 1), ldi);
        let mut basel = ebasel;
        let mut basel_sym = ebasel ^ 1;
        if self.vert(ldi) == self.vert(ldo) {
            ldo = basel_sym;
        }
        if self.vert(rdi) == self.vert(rdo) {
            rdo = basel;
        }
        loop {
            let mut lcand = self.rot(basel_sym);
            let mut rcand = self.next(basel_sym);
            if self.dc_valid(lcand, basel, basel_sym) {
                while incircle(
                    self.sco(basel_sym),
                    self.sco(basel),
                    self.sco(self.next(lcand)),
                    self.sco(self.next(self.rot(lcand))),
                ) > 0
                {
                    let t = self.rot(lcand);
                    self.delete_edge(lcand ^ 1);
                    lcand = t;
                }
            }
            if self.dc_valid(rcand, basel, basel_sym) {
                while incircle(
                    self.sco(basel_sym),
                    self.sco(basel),
                    self.sco(self.next(rcand)),
                    self.sco(self.next(self.next(rcand ^ 1))),
                ) > 0
                {
                    let t = self.next(rcand ^ 1);
                    self.delete_edge(rcand);
                    rcand = t;
                }
            }
            let valid_l = self.dc_valid(lcand, basel, basel_sym);
            let valid_r = self.dc_valid(rcand, basel, basel_sym);
            if !valid_l && !valid_r {
                break;
            }
            let e = if !valid_l
                || (valid_r
                    && incircle(
                        self.sco(self.next(lcand)),
                        self.sco(lcand),
                        self.sco(rcand),
                        self.sco(self.next(rcand)),
                    ) > 0)
            {
                self.add_diagonal(self.next(rcand), basel_sym)
            } else {
                self.add_diagonal(self.next(basel_sym), lcand ^ 1)
            };
            basel = e;
            basel_sym = e ^ 1;
        }
        (ldo, rdo)
    }

    fn initial_triangulation(&mut self) {
        let n = self.verts.len();
        if n <= 1 {
            return;
        }
        let mut sites: Vec<u32> = (0..n as u32).collect();
        sites.sort_unstable_by(|&a, &b| {
            let (p, q) = (self.co(a), self.co(b));
            p[0].partial_cmp(&q[0])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| p[1].partial_cmp(&q[1]).unwrap_or(std::cmp::Ordering::Equal))
                .then(a.cmp(&b))
        });
        let mut i = 0;
        while i + 1 < n {
            let mut j = i + 1;
            while j < n && self.co(sites[j]) == self.co(sites[i]) {
                self.verts[sites[j] as usize].merge = sites[i];
                j += 1;
            }
            i = j;
        }
        sites.retain(|&v| self.verts[v as usize].merge == NONE);
        self.dc_tri(&sites);
    }

    fn resolve(&self, v: u32) -> u32 {
        match self.verts[v as usize].merge {
            NONE => v,
            m => m,
        }
    }

    fn find_between(&self, v1: u32, v2: u32) -> Option<u32> {
        let start = self.verts[v1 as usize].symedge;
        if start == NONE {
            return None;
        }
        let mut t = start;
        loop {
            if self.vert(self.next(t)) == v2 {
                return Some(t);
            }
            t = self.rot(t);
            if t == start {
                return None;
            }
        }
    }

    fn find_with_face(&self, v: u32, f: u32) -> Option<u32> {
        let start = self.verts[v as usize].symedge;
        if start == NONE {
            return None;
        }
        let mut t = start;
        loop {
            if self.face(t) == f {
                return Some(t);
            }
            t = self.rot(t);
            if t == start {
                return None;
            }
        }
    }

    /// Restore the constrained Delaunay property in the pseudo-polygon left of `se`.
    fn re_delaunay(&mut self, se: u32) {
        let mut stack = vec![se];
        while let Some(se) = stack.pop() {
            if self.face(se) == self.outer || self.face(se ^ 1) == self.outer {
                continue;
            }
            let mut count = 1;
            let mut ss = self.next(se);
            while ss != se {
                count += 1;
                ss = self.next(ss);
            }
            if count <= 3 {
                continue;
            }
            let first = self.next(self.next(se));
            let a = self.vert(se);
            let b = self.vert(self.next(se));
            let mut c = self.vert(first);
            let mut cse = first;
            let mut ss = self.next(first);
            while ss != se {
                let v = self.vert(ss);
                if incircle(self.co(a), self.co(b), self.co(c), self.co(v)) > 0 {
                    c = v;
                    cse = ss;
                }
                ss = self.next(ss);
            }
            let ebc = self
                .find_between(b, c)
                .is_none()
                .then(|| self.add_diagonal(self.next(se), cse));
            let eca = self.find_between(c, a).is_none().then(|| self.add_diagonal(cse, se));
            // Recursion order of the reference: the `bc` side first, then `ca`.
            if let Some(e) = eca {
                stack.push(e ^ 1);
            }
            if let Some(e) = ebc {
                stack.push(e ^ 1);
            }
        }
    }

    /// Next crossing of the segment to `v2` after a crossing through a vertex.
    fn crossing_from_vert(&self, cd: &mut Cross, next: &mut Cross, v2: u32) -> bool {
        let start = self.verts[cd.vert as usize].symedge;
        let vcur = cd.vert;
        let mut t = start;
        loop {
            let va = self.vert(self.next(t));
            let vb = self.vert(self.next(self.next(t)));
            let o1 = orient(self.sco(t), self.co(va), self.co(v2));
            if o1 == 0 && in_line(self.co(vcur), self.co(va), self.co(v2)) {
                self.through_vert(va, t, cd, next);
                return true;
            }
            if self.face(t) != self.outer {
                let o2 = orient(self.co(vcur), self.co(vb), self.co(v2));
                if o1 > 0 && o2 < 0 {
                    self.intersect(self.co(vcur), v2, self.next(t), cd, next);
                    return true;
                }
            }
            t = self.rot(t);
            if t == start {
                return false;
            }
        }
    }

    fn through_vert(&self, v: u32, out: u32, cd: &mut Cross, next: &mut Cross) {
        *next = Cross { lambda: 0.0, vert: v, into: NONE, out: NONE };
        if cd.lambda == 0.0 {
            cd.out = out;
        } else {
            let mut se = cd.into ^ 1;
            if self.vert(se) != v {
                se = self.next(se);
                if self.vert(se) != v {
                    se = self.next(se);
                }
            }
            next.into = se;
        }
    }

    fn intersect(&self, cur: [f64; 2], v2: u32, t: u32, cd: &mut Cross, next: &mut Cross) {
        let va = self.vert(t);
        let vb = self.vert(self.next(t));
        let se_vcvb = self.next(t) ^ 1;
        let se_vcva = self.next(self.next(t));
        let (v1a, v2a, v3, v4) = (self.co(va), self.co(vb), cur, self.co(v2));
        let div = (v2a[0] - v1a[0]) * (v4[1] - v3[1]) - (v2a[1] - v1a[1]) * (v4[0] - v3[0]);
        let edge = Cross { lambda: 0.0, vert: NONE, into: t, out: NONE };
        if div == 0.0 {
            // Collinear: go through the endpoint nearest the target.
            if distance_squared(v1a, v4) <= distance_squared(v2a, v4) {
                self.through_vert(va, se_vcva, cd, next);
            } else {
                self.through_vert(vb, se_vcvb, cd, next);
            }
            return;
        }
        let lambda = ((v1a[1] - v3[1]) * (v4[0] - v3[0]) - (v1a[0] - v3[0]) * (v4[1] - v3[1])) / div;
        let mu = ((v1a[1] - v3[1]) * (v2a[0] - v1a[0]) - (v1a[0] - v3[0]) * (v2a[1] - v1a[1])) / div;
        if (0.0..=1.0).contains(&lambda) && (0.0..=1.0).contains(&mu) {
            if lambda == 0.0 || lambda == 1.0 || mu == 0.0 || mu == 1.0 {
                if lambda == 0.0 {
                    self.through_vert(va, se_vcva, cd, next);
                } else if lambda == 1.0 {
                    self.through_vert(vb, se_vcvb, cd, next);
                } else {
                    *next = Cross { lambda, ..edge };
                    if cd.lambda == 0.0 {
                        cd.out = se_vcva;
                    }
                }
            } else {
                let len = distance_squared(v1a, v2a).sqrt();
                if lambda * len <= self.epsilon {
                    self.through_vert(va, se_vcva, cd, next);
                } else if (1.0 - lambda) * len <= self.epsilon {
                    self.through_vert(vb, se_vcvb, cd, next);
                } else {
                    *next = Cross { lambda, ..edge };
                    if cd.lambda == 0.0 {
                        cd.out = se_vcva;
                    }
                }
            }
        } else if lambda <= 0.5 {
            self.through_vert(va, se_vcva, cd, next);
        } else {
            self.through_vert(vb, se_vcvb, cd, next);
        }
    }

    fn crossing_from_edge(&self, cd: &mut Cross, next: &mut Cross, v2: u32) {
        let va = self.vert(cd.into);
        let vb = self.vert(self.next(cd.into));
        let cur = interpolate(self.co(va), self.co(vb), cd.lambda);
        let se_ac = self.next(cd.into ^ 1);
        let vc = self.vert(self.next(se_ac));
        let o = orient(cur, self.co(v2), self.co(vc));
        if o < 0 {
            self.intersect(cur, v2, self.next(se_ac), cd, next);
        } else if o > 0 {
            self.intersect(cur, v2, se_ac, cd, next);
        } else {
            *next = Cross { lambda: 0.0, vert: vc, into: self.next(se_ac), out: NONE };
        }
    }

    /// Insert a constrained edge, splitting crossed constraints; `edges` receives
    /// the half-edge pairs covering `v1`..`v2` in order.
    fn add_constraint(&mut self, v1: u32, v2: u32, id: u32, edges: &mut Vec<u32>) {
        edges.clear();
        if v1 == v2 {
            return;
        }
        if let Some(t) = self.find_between(v1, v2) {
            self.add_id(t, id);
            edges.push(t & !1);
            return;
        }
        self.visit_count += 1;
        let visit = self.visit_count;
        let mut crossings = vec![Cross { vert: v1, ..Cross::EMPTY }];
        while crossings[crossings.len() - 1].vert != v2 {
            crossings.push(Cross::EMPTY);
            let n = crossings.len() - 1;
            let mut cd = crossings[n - 1];
            let mut next = crossings[n];
            let ok = if cd.lambda == 0.0 {
                self.verts[cd.vert as usize].symedge != NONE
                    && self.crossing_from_vert(&mut cd, &mut next, v2)
            } else {
                self.used_interpolated_crossing = true;
                self.crossing_from_edge(&mut cd, &mut next, v2);
                true
            };
            crossings[n - 1] = cd;
            crossings[n] = next;
            if !ok || crossings.len() == 100_000 {
                return;
            }
            if next.lambda == 0.0 {
                if self.verts[next.vert as usize].visit == visit {
                    return;
                }
                self.verts[next.vert as usize].visit = visit;
            }
        }

        // Skip crossings of edges that end at a later crossed vertex.
        let count = crossings.len();
        for i in 2..count {
            if crossings[i].lambda != 0.0 {
                continue;
            }
            let v = crossings[i].vert;
            let mut j = i - 1;
            while j > 0 {
                let p = crossings[j];
                if (p.lambda == 0.0 && p.vert != v)
                    || (p.lambda != 0.0
                        && self.vert(p.into) != v
                        && self.vert(self.next(p.into)) != v)
                {
                    break;
                }
                crossings[j].lambda = -1.0;
                j -= 1;
            }
            if j < i - 1 {
                if crossings[j].lambda == 0.0 {
                    let Some(se) = self.find_between(crossings[j].vert, v) else {
                        return;
                    };
                    crossings[j].out = se;
                    crossings[i].into = NONE;
                } else {
                    let face = self.face(crossings[j].into ^ 1);
                    let Some(se) = self.find_with_face(v, face) else {
                        return;
                    };
                    crossings[i].into = se;
                }
            }
        }

        for cd in &mut crossings {
            if cd.lambda != 0.0 && cd.lambda != -1.0 && self.constrained(cd.into) {
                let e = self.split_edge(cd.into, cd.lambda);
                cd.vert = self.vert(e);
            }
        }
        for cd in &crossings {
            if cd.lambda != 0.0 && cd.lambda != -1.0 && !self.constrained(cd.into) {
                self.delete_edge(cd.into);
            }
        }

        let mut tstart = crossings[0].out;
        for i in 1..count {
            let cd = crossings[i];
            if cd.lambda == -1.0 {
                continue;
            }
            let mut t = NONE;
            let mut tnext = NONE;
            if cd.lambda != 0.0 {
                if self.constrained(cd.into) {
                    t = self.verts[cd.vert as usize].symedge;
                    tnext = self.next(t ^ 1);
                }
            } else {
                t = cd.into;
                tnext = cd.out;
                if t == NONE {
                    let mut j = i - 1;
                    while crossings[j].lambda == -1.0 && j > 0 {
                        j -= 1;
                    }
                    let e = crossings[j].out;
                    self.add_id(e, id);
                    edges.push(e & !1);
                }
            }
            if t != NONE {
                let edge = if self.vert(self.next(tstart)) == self.vert(t) {
                    tstart & !1
                } else {
                    self.add_diagonal(tstart, t)
                };
                self.add_id(edge, id);
                edges.push(edge);
                self.re_delaunay(edge);
                self.re_delaunay(edge ^ 1);
            }
            if i < count - 1 && tnext != NONE {
                tstart = tnext;
            }
        }
    }

    fn add_faces(&mut self, faces: &[Vec<u32>]) -> usize {
        let longest = faces.iter().map(Vec::len).max().unwrap_or(0) as u32;
        self.face_edge_offset = longest;
        let mut added = 0;
        let mut edges = Vec::new();
        for (f, face) in faces.iter().enumerate() {
            if face.len() <= 2 {
                continue;
            }
            let start = (f as u32 + 1).wrapping_mul(self.face_edge_offset);
            for i in 0..face.len() {
                added += 1;
                let v1 = self.resolve(face[i]);
                let v2 = self.resolve(face[(i + 1) % face.len()]);
                self.add_constraint(v1, v2, start + i as u32, &mut edges);
                let mut current = v1;
                for &e in &edges {
                    let (next, delta) = if self.vert(e) == current {
                        (self.vert(e ^ 1), 1)
                    } else {
                        (self.vert(e), -1)
                    };
                    self.winding[e as usize / 2] += if self.nonzero { delta } else { 1 };
                    current = next;
                }
            }
        }
        added
    }

    /// Group faces into regions across unconstrained edges and mark the
    /// regions outside the fill rule as holes.
    fn detect_holes(&mut self) {
        const UNVISITED: i32 = -1;
        for f in &mut self.faces {
            f.visit = UNVISITED;
        }
        self.faces[self.outer as usize].visit = -2;
        let outer = self.outer;
        let mut boundary: Vec<(usize, i32)> = Vec::new();
        let mut stack = Vec::new();
        let mut regions = 0i32;
        for init in 0..self.faces.len() {
            let face = &self.faces[init];
            if face.deleted || face.symedge == NONE || face.visit != UNVISITED {
                continue;
            }
            let region = regions;
            regions += 1;
            self.faces[init].visit = region;
            stack.push(init as u32);
            let mut seed: Option<i32> = None;
            let mut constrained_outer = false;
            while let Some(f) = stack.pop() {
                let start = self.faces[f as usize].symedge;
                let mut se = start;
                loop {
                    let neighbor = self.face(se ^ 1);
                    let constrained = self.constrained(se);
                    let w = self.winding[se as usize / 2];
                    if self.nonzero {
                        if constrained {
                            if neighbor == outer && !constrained_outer {
                                constrained_outer = true;
                                seed = Some(if se & 1 == 0 { w } else { -w });
                            }
                        } else if neighbor == outer {
                            seed.get_or_insert(0);
                        } else if !self.faces[neighbor as usize].deleted
                            && self.faces[neighbor as usize].visit == UNVISITED
                        {
                            self.faces[neighbor as usize].visit = region;
                            stack.push(neighbor);
                        }
                    } else if neighbor == outer {
                        let flip = w & 1;
                        seed = Some(match seed {
                            None => flip,
                            Some(p) if p != flip => 1,
                            Some(p) => p,
                        });
                    } else if !constrained
                        && !self.faces[neighbor as usize].deleted
                        && self.faces[neighbor as usize].visit == UNVISITED
                    {
                        self.faces[neighbor as usize].visit = region;
                        stack.push(neighbor);
                    }
                    se = self.next(se);
                    if se == start {
                        break;
                    }
                }
            }
            if let Some(s) = seed {
                boundary.push((region as usize, s));
            }
        }
        if regions == 0 {
            return;
        }
        // First edge between a pair of regions decides the value across it.
        let mut order: Vec<(usize, usize, i32)> = Vec::new();
        let mut pairs: HashMap<(usize, usize), ()> = HashMap::new();
        for e in 0..self.constrained.len() {
            let s = 2 * e as u32;
            if self.sym[s as usize].next == NONE || !self.constrained[e] {
                continue;
            }
            let r0 = self.faces[self.face(s) as usize].visit;
            let r1 = self.faces[self.face(s + 1) as usize].visit;
            if r0 == r1 || r0 < 0 || r1 < 0 {
                continue;
            }
            let (r0, r1) = (r0 as usize, r1 as usize);
            let w = self.winding[e];
            let (d01, d10) = if self.nonzero { (-w, w) } else { (w & 1, w & 1) };
            for (a, b, d) in [(r0, r1, d01), (r1, r0, d10)] {
                if pairs.insert((a, b), ()).is_none() {
                    order.push((a, b, d));
                }
            }
        }
        let n = regions as usize;
        let mut offsets = vec![0usize; n + 1];
        for &(a, _, _) in &order {
            offsets[a + 1] += 1;
        }
        for i in 0..n {
            offsets[i + 1] += offsets[i];
        }
        let mut cursor = offsets.clone();
        let mut adjacency = vec![(0usize, 0i32); order.len()];
        for &(a, b, d) in &order {
            adjacency[cursor[a]] = (b, d);
            cursor[a] += 1;
        }
        let mut value: Vec<Option<i32>> = vec![None; n];
        for &(r, v) in &boundary {
            value[r].get_or_insert(v);
        }
        let mut pending: Vec<usize> = (0..n).filter(|&r| value[r].is_some()).collect();
        while let Some(r) = pending.pop() {
            let current = value[r].unwrap_or_default();
            for &(b, d) in &adjacency[offsets[r]..offsets[r + 1]] {
                if value[b].is_none() {
                    value[b] = Some(if self.nonzero { current + d } else { current ^ d });
                    pending.push(b);
                }
            }
        }
        for f in &mut self.faces {
            if f.visit >= 0 {
                let v = value[f.visit as usize];
                f.hole = if self.nonzero { matches!(v, None | Some(0)) } else { v != Some(1) };
            }
        }
    }

    fn dissolve(&mut self, mut se: u32) {
        let mut sym = se ^ 1;
        if self.face(sym) == self.outer {
            se = sym;
            sym = se ^ 1;
        }
        let outer = self.outer as usize;
        let os = self.faces[outer].symedge;
        if os == se || os == sym {
            self.faces[outer].symedge = if self.next(self.next(se)) == se {
                NONE
            } else {
                self.next(self.next(se))
            };
        } else {
            let v1_isolated = self.next(sym) == se;
            let v2_isolated = self.next(se) == sym;
            let f = self.face(se) as usize;
            if self.faces[f].symedge == se {
                self.faces[f].symedge = if v2_isolated { self.prev(se) } else { self.next(se) };
            }
            let g = self.face(sym) as usize;
            if self.faces[g].symedge == sym {
                self.faces[g].symedge = if v1_isolated { self.prev(sym) } else { self.next(sym) };
            }
        }
        self.delete_edge(se);
    }

    fn remove_outer_edges(&mut self) {
        let outer = self.outer;
        let start = self.faces[outer as usize].symedge;
        if start == NONE {
            return;
        }
        self.visit_count += 1;
        // Faces reuse `visit`; hole regions were already folded into `hole`.
        const VISITED: i32 = i32::MAX;
        self.faces[outer as usize].visit = VISITED;
        let mut stack = Vec::new();
        let mut se = start;
        loop {
            if !self.constrained(se) {
                let f = self.face(se ^ 1);
                if self.faces[f as usize].visit != VISITED {
                    stack.push(f);
                }
            }
            se = self.next(se);
            if se == start {
                break;
            }
        }
        let mut dissolve = Vec::new();
        while let Some(f) = stack.pop() {
            if self.faces[f as usize].visit == VISITED {
                continue;
            }
            self.faces[f as usize].visit = VISITED;
            let start = self.faces[f as usize].symedge;
            let mut se = start;
            loop {
                if !self.constrained(se) {
                    let other = self.face(se ^ 1);
                    if self.faces[other as usize].visit != VISITED {
                        stack.push(other);
                    } else {
                        dissolve.push(se);
                    }
                }
                se = self.next(se);
                if se == start {
                    break;
                }
            }
            while let Some(se) = dissolve.pop() {
                if self.sym[se as usize].next != NONE {
                    self.dissolve(se);
                }
            }
        }
    }

    fn remove_holes(&mut self) {
        for i in 0..self.faces.len() {
            if self.faces[i].deleted || !self.faces[i].hole {
                continue;
            }
            self.faces[i].deleted = true;
            let start = self.faces[i].symedge;
            if start == NONE {
                continue;
            }
            let mut se = start;
            loop {
                let next = self.next(se);
                if !self.constrained(se) {
                    self.sym[se as usize].next = NONE;
                }
                se = next;
                if se == start || se == NONE {
                    break;
                }
            }
        }
    }

    fn output(&mut self) -> Output {
        let mut out = Output {
            verts: Vec::new(),
            vert_orig: Vec::new(),
            faces: Vec::new(),
            edges: Vec::new(),
            face_edge_offset: self.face_edge_offset,
            translation_invariant: !self.used_interpolated_crossing,
        };
        let n = self.verts.len();
        let mut map = vec![0u32; n];
        let mut merged: Vec<Option<u32>> = vec![None; n];
        let mut count = 0u32;
        for i in 0..n {
            if self.verts[i].merge == NONE {
                map[i] = count;
                count += 1;
            }
        }
        for i in 0..n {
            let m = self.verts[i].merge;
            if m != NONE {
                if i < self.input_verts {
                    merged[m as usize].get_or_insert(i as u32);
                }
                map[i] = map[m as usize];
            }
        }
        out.verts.reserve(count as usize);
        out.vert_orig.reserve(count as usize);
        for (i, v) in self.verts.iter().enumerate() {
            if v.merge == NONE {
                out.verts.push(v.co);
                out.vert_orig.push(if i < self.input_verts { Some(i as u32) } else { merged[i] });
            }
        }
        if let Some(ids) = self.ids.take() {
            for (e, ids) in ids.into_iter().enumerate() {
                let s = 2 * e as u32;
                if self.sym[s as usize].next == NONE || ids.is_empty() {
                    continue;
                }
                out.edges.push((
                    [map[self.vert(s) as usize], map[self.vert(s + 1) as usize]],
                    ids,
                ));
            }
        }
        for (i, f) in self.faces.iter().enumerate() {
            if f.deleted || i as u32 == self.outer || f.symedge == NONE {
                continue;
            }
            let mut tri = [0u32; 3];
            let mut se = f.symedge;
            let mut k = 0;
            loop {
                if k < 3 {
                    tri[k] = map[self.vert(se) as usize];
                }
                k += 1;
                se = self.next(se);
                if se == f.symedge || se == NONE {
                    break;
                }
            }
            if k == 3 {
                out.faces.push(tri);
            }
        }
        out
    }
}

/// Triangulate the polygons `faces` (indices into `verts`) keeping only the
/// regions the fill rule marks as inside.
pub(super) fn triangulate(verts: &[[f64; 2]], faces: &[Vec<u32>], nonzero: bool, edge_origins: bool) -> Output {
    let n = verts.len();
    let mut cdt = Cdt {
        verts: Vec::with_capacity(2 * n),
        sym: Vec::with_capacity(8 * n),
        constrained: Vec::with_capacity(4 * n),
        ids: edge_origins.then(|| Vec::with_capacity(4 * n)),
        faces: Vec::with_capacity(4 * n),
        outer: OUTER,
        input_verts: n,
        winding: Vec::with_capacity(4 * n),
        nonzero,
        epsilon: 1e-8,
        visit_count: 0,
        face_edge_offset: 0,
        used_interpolated_crossing: false,
    };
    cdt.add_face();
    for &v in verts {
        cdt.add_vert(v);
    }
    cdt.initial_triangulation();
    let added = cdt.add_faces(faces);
    if !cdt.sym.is_empty() {
        for s in 0..cdt.sym.len() {
            if cdt.sym[s].next != NONE {
                let f = cdt.sym[s].face as usize;
                if cdt.faces[f].symedge == NONE {
                    cdt.faces[f].symedge = s as u32;
                }
            }
        }
        if added > 0 {
            cdt.detect_holes();
        }
        cdt.remove_outer_edges();
        if added > 0 {
            cdt.remove_holes();
        }
    }
    cdt.output()
}
