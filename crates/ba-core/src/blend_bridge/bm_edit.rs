//! Blender's element-order-sensitive topology operators on the BMesh pools:
//! dissolve (`bmo_dissolve.cc`), edge rotation (`bmo_rotate_edges.cc`) and
//! edge loop offset (`bmo_offset_edgeloops.cc`), over the Euler operators of
//! `bmesh_core.cc` and `bmesh_mods.cc`.
use super::super::super::weighted_geometry;
use super::{BMesh, NIL, Mesh as PolygonMesh, V3, cross, normalize, sub};
use crate::bmesh::Heap;
use crate::bmesh::attrs::{AttrElem, MeshAttrs};
use glam::{Vec2, Vec3};
use std::collections::HashSet;

#[path = "bm_connect.rs"]
mod connect;
#[path = "bm_create.rs"]
mod create;
#[path = "bm_fill.rs"]
mod fill;
#[path = "bm_reduce.rs"]
mod reduce;
#[path = "bm_skin.rs"]
mod skin;
pub(crate) use connect::ConnectInput;
pub(crate) use skin::{SkinOptions, skin_mesh, subdivide_wire};

const VERT_MARK: u8 = 1;
const VERT_TAG: u8 = 2;
const VERT_ISGC: u8 = 4;
const VERT_TEAR: u8 = 8;
const VERT_PAIR: u8 = 16;
const EDGE_TAG: u8 = 1;
const EDGE_ISGC: u8 = 2;
const EDGE_CHAIN: u8 = 4;
const EDGE_OUT: u8 = 8;
const EDGE_INPUT: u8 = 16;
const FACE_MARK: u8 = 1;
const FACE_ORIG: u8 = 2;
const FACE_NEW: u8 = 4;
const FACE_TAG: u8 = 8;
const MAXIMUM_IMPROVEMENT: f32 = 0.99;

/// Element indices are rows of the input mesh.
pub(crate) enum BmEditOp<'a> {
    DissolveEdges { edges: &'a [usize], use_verts: bool, face_split: bool, angle: f32, preserve_quads: bool },
    DissolveVerts { verts: &'a [usize], face_split: bool, boundary_tear: bool },
    DissolveFaces { faces: &'a [usize], use_verts: bool },
    RotateEdges { edges: &'a [usize], ccw: bool },
    SplitEdges { selection: &'a crate::bmesh::EditSelection, vertices: bool },
    OffsetEdgeLoops { edges: &'a [usize], cap_endpoint: bool },
    /// `candidates` are the edges between two input triangles that no delimit keeps apart.
    JoinTriangles {
        faces: &'a [usize], candidates: &'a [usize], topology_influence: f32, tris_only: bool,
        vacant_faces: &'a [usize],
    },
    ConnectPath(ConnectInput<'a>),
    TriangleFill { edges: &'a [usize], beauty: bool },
    /// `bmo_unsubdivide` on the tagged verts.
    Unsubdivide { verts: &'a [usize], iterations: usize },
    /// `bmo_recalc_face_normals`.
    RecalcNormals { faces: &'a [usize] },
    /// `mesh.edge_face_add` with the select mode and active material slot.
    EdgeFaceAdd { selection: &'a crate::bmesh::EditSelection, mode: u8, material: i32 },
}

pub(crate) struct BmEdited {
    pub mesh: crate::bmesh::Mesh,
    /// Joined faces (`region.out`).
    pub region: Vec<usize>,
    /// Rotated or offset edges (`edges.out`).
    pub edges: Vec<usize>,
    /// The input face whose data each output face carries.
    pub face_source: Vec<Option<usize>>,
    pub active: Option<usize>,
    /// Why Blender reports the operator as failed.
    pub failed: Option<&'static str>,
    /// `EdgeFaceAdd`: the selection of the output and whether geometry changed.
    pub selection: Option<(crate::bmesh::EditSelection, bool)>,
}

#[derive(Default)]
struct Flags(Vec<u8>);
impl Flags {
    fn test(&self, i: u32, mask: u8) -> bool {
        self.0.get(i as usize).is_some_and(|f| f & mask != 0)
    }
    fn set(&mut self, i: u32, mask: u8) {
        let i = i as usize;
        if self.0.len() <= i {
            self.0.resize(i + 1, 0);
        }
        self.0[i] |= mask;
    }
    fn unset(&mut self, i: u32, mask: u8) {
        if let Some(f) = self.0.get_mut(i as usize) {
            *f &= !mask;
        }
    }
    fn byte(&self, i: u32) -> u8 {
        self.0.get(i as usize).copied().unwrap_or_default()
    }
    fn put(&mut self, i: u32, byte: u8) {
        self.reset(i);
        self.set(i, byte);
    }
    /// A new element taking a freed slot starts without flags.
    fn reset(&mut self, i: u32) {
        if let Some(f) = self.0.get_mut(i as usize) {
            *f = 0;
        }
    }
}

struct Editor {
    bm: BMesh,
    v: Flags,
    e: Flags,
    f: Flags,
    active: u32,
    /// Input edge rows whose flags each collapsed edge carries, by edge slot.
    merged: std::collections::HashMap<u32, Vec<u32>>,
    /// Selection and visibility of faces the kernel rebuilt, by face slot: those
    /// of an input face row, or none. Other data follows the face's source.
    face_flags: std::collections::HashMap<u32, Option<u32>>,
}

fn alive<T>(pool: &super::Pool<T>) -> impl Iterator<Item = u32> + '_ {
    pool.alive.iter().enumerate().filter_map(|(i, &a)| a.then_some(i as u32))
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn length_squared(a: V3, b: V3) -> f32 {
    let d = sub(a, b);
    dot(d, d)
}

fn unit(mut v: V3) -> V3 {
    normalize(&mut v);
    v
}

/// `angle_normalized_v3v3`.
fn angle_unit(a: V3, b: V3) -> f32 {
    let half = |d: V3| (dot(d, d).sqrt() / 2.).clamp(-1., 1.).asin();
    if dot(a, b) >= 0. {
        2. * half(sub(a, b))
    } else {
        std::f32::consts::PI - 2. * half([a[0] + b[0], a[1] + b[1], a[2] + b[2]])
    }
}

impl Editor {
    fn vert(&self, e: u32, i: usize) -> u32 {
        self.bm.edges.items[e as usize].v[i]
    }
    fn edge_has(&self, e: u32, v: u32) -> bool {
        self.bm.edges.items[e as usize].v.contains(&v)
    }
    fn radial_next(&self, l: u32) -> u32 {
        self.bm.loops.items[l as usize].radial_next
    }
    fn next(&self, l: u32) -> u32 {
        self.bm.loops.items[l as usize].next
    }
    fn prev(&self, l: u32) -> u32 {
        self.bm.loops.items[l as usize].prev
    }
    fn loop_vert(&self, l: u32) -> u32 {
        self.bm.loops.items[l as usize].v
    }
    fn loop_edge(&self, l: u32) -> u32 {
        self.bm.loops.items[l as usize].e
    }
    fn loop_face(&self, l: u32) -> u32 {
        self.bm.loops.items[l as usize].f
    }
    fn first_loop(&self, e: u32) -> u32 {
        self.bm.edges.items[e as usize].l
    }
    fn face_len(&self, f: u32) -> u32 {
        self.bm.faces.items[f as usize].len
    }
    fn co(&self, v: u32) -> V3 {
        self.bm.verts.items[v as usize].co
    }
    fn face_verts(&self, f: u32) -> Vec<u32> {
        self.bm.loops_of_face(f).iter().map(|&l| self.loop_vert(l)).collect()
    }

    fn is_edge_pair(&self, v: u32) -> bool {
        let e = self.bm.verts.items[v as usize].e;
        if e == NIL {
            return false;
        }
        let n = self.bm.disk_next(e, v);
        n != e && self.bm.disk_next(n, v) == e
    }

    fn edge_pair(&self, v: u32) -> Option<[u32; 2]> {
        let e = self.bm.verts.items[v as usize].e;
        self.is_edge_pair(v).then(|| [e, self.bm.disk_next(e, v)])
    }

    /// The two loops of a manifold edge.
    fn loop_pair(&self, e: u32) -> Option<[u32; 2]> {
        let l = self.first_loop(e);
        if l == NIL {
            return None;
        }
        let r = self.radial_next(l);
        (r != l && self.radial_next(r) == l).then_some([l, r])
    }

    fn face_pair(&self, e: u32) -> Option<[u32; 2]> {
        self.loop_pair(e).map(|p| p.map(|l| self.loop_face(l)))
    }

    fn is_boundary(&self, e: u32) -> bool {
        let l = self.first_loop(e);
        l != NIL && self.radial_next(l) == l
    }

    fn face_calc_normal(&self, f: u32) -> V3 {
        let co: Vec<V3> = self.face_verts(f).iter().map(|&v| self.co(v)).collect();
        super::face_normal(&co)
    }

    /// `BM_face_exists` among the faces other than `skip`.
    fn face_exists(&self, verts: &[u32], skip: u32) -> Option<u32> {
        self.bm.loops_of_vert(verts[0]).into_iter().map(|l| self.loop_face(l)).find(|&f| {
            f != skip
                && self.face_len(f) as usize == verts.len()
                && self.face_verts(f).iter().all(|v| verts.contains(v))
        })
    }

    /// `BM_face_find_double`.
    fn find_double(&self, f: u32) -> Option<u32> {
        let first = self.bm.faces.items[f as usize].l_first;
        let verts = self.face_verts(f);
        let mut l = self.radial_next(first);
        while l != first {
            let other = self.loop_face(l);
            if other != f
                && self.face_len(other) == self.face_len(f)
                && self.face_verts(other).iter().all(|v| verts.contains(v))
            {
                return Some(other);
            }
            l = self.radial_next(l);
        }
        None
    }

    fn face_kill(&mut self, f: u32) {
        if self.active == f {
            self.active = NIL;
        }
        self.bm.face_kill(f);
    }

    fn edge_kill(&mut self, e: u32) {
        while self.first_loop(e) != NIL {
            let f = self.loop_face(self.first_loop(e));
            self.face_kill(f);
        }
        self.bm.edge_kill(e);
    }

    fn vert_kill(&mut self, v: u32) {
        while self.bm.verts.items[v as usize].e != NIL {
            self.edge_kill(self.bm.verts.items[v as usize].e);
        }
        self.bm.vert_kill(v);
    }

    fn radial_move(&mut self, l: u32, from: u32, to: u32) {
        self.bm.radial_remove(from, l);
        self.bm.radial_append(to, l);
        self.bm.loops.items[l as usize].e = to;
    }

    /// `BM_edge_splice`.
    fn edge_splice(&mut self, dst: u32, src: u32) {
        while self.first_loop(src) != NIL {
            let l = self.first_loop(src);
            self.radial_move(l, src, dst);
        }
        self.edge_kill(src);
    }

    /// `bmesh_kernel_loop_reverse`.
    fn loop_reverse(&mut self, f: u32) {
        let first = self.bm.faces.items[f as usize].l_first;
        let last = self.prev(first);
        let mut e_prev = self.loop_edge(last);
        let mut prev_next = self.radial_next(last);
        let mut prev_prev = self.bm.loops.items[last as usize].radial_prev;
        let mut prev_boundary = prev_next == self.radial_next(prev_next);
        let mut l = first;
        loop {
            let e = self.loop_edge(l);
            let next = self.radial_next(l);
            let prev = self.bm.loops.items[l as usize].radial_prev;
            let boundary = next == self.radial_next(next);
            if prev_boundary {
                let lp = &mut self.bm.loops.items[l as usize];
                lp.radial_next = l;
                lp.radial_prev = l;
            } else {
                let lp = &mut self.bm.loops.items[l as usize];
                lp.radial_next = prev_next;
                lp.radial_prev = prev_prev;
                self.bm.loops.items[prev_next as usize].radial_prev = l;
                self.bm.loops.items[prev_prev as usize].radial_next = l;
            }
            if self.first_loop(e) == l {
                let n = self.next(l);
                self.bm.edges.items[e as usize].l = n;
            }
            let lp = &mut self.bm.loops.items[l as usize];
            lp.e = e_prev;
            std::mem::swap(&mut lp.next, &mut lp.prev);
            e_prev = e;
            prev_next = next;
            prev_prev = prev;
            prev_boundary = boundary;
            l = self.prev(l);
            if l == first {
                break;
            }
        }
    }

    fn vert_is_manifold_flagged(&self, v: u32, faces: &HashSet<u32>) -> bool {
        let disk = self.bm.edges_of_vert(v);
        !disk.is_empty()
            && disk.iter().all(|&e| {
                self.first_loop(e) != NIL
                    && !self.is_boundary(e)
                    && self.bm.loops_of_edge(e).iter().all(|&l| faces.contains(&self.loop_face(l)))
            })
    }

    /// `bm_edges_sort_winding`: order an edge loop starting from v1 towards v2.
    fn sort_winding(&self, v1: u32, v2: u32, edges: &[u32]) -> Option<(Vec<u32>, Vec<u32>)> {
        let mut open: HashSet<u32> = edges.iter().copied().collect();
        let mut verts: HashSet<u32> =
            edges.iter().flat_map(|&e| self.bm.edges.items[e as usize].v).collect();
        let start = self
            .bm
            .edges_of_vert(v1)
            .into_iter()
            .find(|&e| open.contains(&e) && self.bm.edge_other_vert(e, v1) == v2)?;
        let len = edges.len();
        let (mut out_e, mut out_v) = (Vec::with_capacity(len), Vec::with_capacity(len));
        let (mut v, mut e, mut stop) = (v1, start, start);
        loop {
            if open.contains(&e) {
                if !verts.contains(&v) {
                    return None;
                }
                open.remove(&e);
                verts.remove(&v);
                out_e.push(e);
                out_v.push(v);
                v = self.bm.edge_other_vert(e, v);
                if out_e.len() == len {
                    if v != out_v[0] {
                        return None;
                    }
                    break;
                }
                stop = e;
            }
            e = self.bm.disk_next(e, v);
            if e == stop {
                break;
            }
        }
        (out_e.len() == len).then_some((out_v, out_e))
    }

    fn face_copy_data(&mut self, dst: u32, src: u32) {
        let example = self.bm.faces.items[src as usize].clone();
        let face = &mut self.bm.faces.items[dst as usize];
        face.mat = example.mat;
        face.smooth = example.smooth;
        face.no = example.no;
        face.src = example.src;
        face.index = example.index;
    }

    fn loop_copy_data(&mut self, dst: u32, src: u32) {
        for layer in 0..self.bm.uv.len() {
            let value = self.bm.uv[layer][src as usize];
            self.bm.set_uv(layer, dst, value);
        }
        for layer in &mut self.bm.corner_data {
            let value = layer.values[src as usize];
            layer.set(dst, value);
        }
        self.bm.loops.items[dst as usize].custom_no = self.bm.loops.items[src as usize].custom_no;
    }

    /// `BM_faces_join`: the new face and, when it doubles one, the other face.
    fn faces_join(&mut self, faces: &[u32], do_del: bool, want_double: bool) -> Option<(u32, Option<u32>)> {
        if faces.len() == 1 {
            return Some((faces[0], None));
        }
        let set: HashSet<u32> = faces.iter().copied().collect();
        let had_active = self.active != NIL;
        let (mut edges, mut del_edges, mut del_verts) = (Vec::new(), Vec::new(), Vec::new());
        let (mut seen_e, mut seen_v) = (HashSet::new(), HashSet::new());
        let mut ends = None;
        for &face in faces {
            for l in self.bm.loops_of_face(face) {
                let e = self.loop_edge(l);
                let count = self.bm.loops_of_edge(e).iter().filter(|&&r| set.contains(&self.loop_face(r))).count();
                if count > 2 {
                    return None;
                }
                if count == 1 {
                    edges.push(e);
                    ends.get_or_insert((self.loop_vert(l), self.bm.edge_other_vert(e, self.loop_vert(l))));
                } else if count == 2 {
                    let [a, b] = self.bm.edges.items[e as usize].v;
                    let d1 = self.vert_is_manifold_flagged(a, &set);
                    let d2 = self.vert_is_manifold_flagged(b, &set);
                    if !d1 && !d2 && !seen_e.contains(&e) {
                        if self.bm.edge_face_count(e) <= 2 {
                            if do_del {
                                del_edges.push(e);
                            }
                            seen_e.insert(e);
                        }
                    } else {
                        for (flagged, v) in [(d1, a), (d2, b)] {
                            if flagged && seen_v.insert(v) && do_del {
                                del_verts.push(v);
                            }
                        }
                    }
                }
            }
        }
        let (v1, v2) = ends?;
        let (verts, edges) = self.sort_winding(v1, v2, &edges)?;
        let mut new = self.bm.face_create(&verts, &edges);
        self.f.reset(new);
        self.face_copy_data(new, faces[0]);
        self.face_flags.insert(new, None);
        let existing = self.find_double(new);
        if let Some(existing) = existing
            && !want_double
        {
            self.bm.face_kill(new);
            new = existing;
        } else {
            for l in self.bm.loops_of_face(new) {
                let mut other = self.radial_next(l);
                while other != l && !set.contains(&self.loop_face(other)) {
                    other = self.radial_next(other);
                }
                if other != l {
                    if self.loop_vert(other) != self.loop_vert(l) {
                        other = self.next(other);
                    }
                    self.loop_copy_data(l, other);
                }
            }
        }
        if do_del {
            for e in del_edges {
                if self.bm.edges.alive[e as usize] {
                    self.edge_kill(e);
                }
            }
            for v in del_verts {
                if self.bm.verts.alive[v as usize] {
                    self.vert_kill(v);
                }
            }
        } else {
            for &face in faces {
                self.face_kill(face);
            }
        }
        if had_active && self.active == NIL {
            self.active = new;
        }
        Some((new, existing.filter(|_| want_double)))
    }

    /// `BM_faces_join_pair`. With `keep_double` the joined face is new even when
    /// an existing face has the same vertices.
    fn join_pair(&mut self, [a, b]: [u32; 2], do_del: bool, keep_double: bool) -> Option<u32> {
        let (fa, fb) = (self.loop_face(a), self.loop_face(b));
        if fa == fb {
            return None;
        }
        if self.loop_vert(a) == self.loop_vert(b) {
            self.loop_reverse(fb);
        }
        self.faces_join(&[fa, fb], do_del, keep_double).map(|(f, _)| f)
    }

    fn disk_vert_replace(&mut self, e: u32, to: u32, from: u32) {
        self.bm.disk_remove(e, from);
        let edge = &mut self.bm.edges.items[e as usize];
        let side = usize::from(edge.v[1] == from);
        edge.v[side] = to;
        self.bm.disk_append(e, to);
    }

    /// `bmesh_kernel_join_edge_kill_vert`.
    fn join_edge_kill_vert(&mut self, e_kill: u32, v_kill: u32, do_del: bool, kill_degenerate: bool, kill_double: bool) -> Option<u32> {
        if !self.is_edge_pair(v_kill) {
            return None;
        }
        let e_old = self.bm.disk_next(e_kill, v_kill);
        let target = self.bm.edge_other_vert(e_kill, v_kill);
        let v_old = self.bm.edge_other_vert(e_old, v_kill);
        if self.edge_has(e_old, target) {
            return None;
        }
        let splice = self.bm.edge_exists(target, v_old);
        self.disk_vert_replace(e_old, target, v_kill);
        self.bm.disk_remove(e_kill, target);
        let (mut degenerate, mut doubles) = (Vec::new(), Vec::new());
        for l in self.bm.loops_of_edge(e_kill) {
            let (next, prev, face) = (self.next(l), self.prev(l), self.loop_face(l));
            if self.loop_vert(next) == v_kill {
                self.bm.loops.items[next as usize].v = target;
            }
            self.bm.loops.items[next as usize].prev = prev;
            self.bm.loops.items[prev as usize].next = next;
            let f = &mut self.bm.faces.items[face as usize];
            if f.l_first == l {
                f.l_first = next;
            }
            f.len -= 1;
            if kill_degenerate && f.len < 3 {
                degenerate.push(face);
            } else if kill_double {
                doubles.push(face);
            }
            self.bm.loops.release(l);
        }
        self.bm.edges.release(e_kill);
        if do_del {
            self.bm.verts.release(v_kill);
        } else {
            self.bm.verts.items[v_kill as usize].e = NIL;
        }
        if splice != NIL {
            self.edge_splice(e_old, splice);
        }
        for f in degenerate.into_iter().rev() {
            if self.bm.faces.alive[f as usize] {
                self.face_kill(f);
            }
        }
        for f in doubles.into_iter().rev() {
            if self.bm.faces.alive[f as usize] && self.find_double(f).is_some() {
                self.face_kill(f);
            }
        }
        Some(e_old)
    }

    /// `bm_vert_collapse_edge_and_merge`: the corner at the far vert takes its
    /// data, and the surviving edge the flags of both.
    fn collapse_vert(&mut self, v: u32, do_del: bool) {
        let e_kill = self.bm.verts.items[v as usize].e;
        let target = self.bm.edge_other_vert(e_kill, v);
        for l in self.bm.loops_of_edge(e_kill) {
            let next = self.next(l);
            if self.loop_vert(l) == target && self.loop_vert(next) == v {
                self.loop_copy_data(next, l);
            }
        }
        let killed_src = self.bm.edges.items[e_kill as usize].src;
        if let Some(kept) = self.join_edge_kill_vert(e_kill, v, do_del, true, true) {
            let killed = self.merged.remove(&e_kill).unwrap_or_else(|| vec![killed_src]);
            let src = self.bm.edges.items[kept as usize].src;
            self.merged.entry(kept).or_insert_with(|| vec![src]).extend(killed);
        }
    }

    fn split_face_no_double(&mut self, f: u32, a: u32, b: u32) -> (u32, u32) {
        let existing = self.bm.edge_exists(self.loop_vert(a), self.loop_vert(b));
        let (face, l) = self.bm.face_split(f, a, b);
        self.f.reset(face);
        self.e.reset(self.loop_edge(l));
        self.face_flags.insert(face, None);
        if existing != NIL {
            let new = self.loop_edge(l);
            let other = self.radial_next(l);
            self.radial_move(other, new, existing);
            self.radial_move(l, new, existing);
            self.bm.edge_kill(new);
        }
        (face, l)
    }

    /// `bmesh_kernel_split_edge_make_vert`: `e` keeps the end away from `tv`.
    fn split_edge_make_vert(&mut self, tv: u32, e: u32) -> (u32, u32) {
        let new_v = self.bm.vert_create(self.co(tv), tv);
        self.v.reset(new_v);
        let new_e = self.bm.edge_create(tv, new_v);
        self.e.reset(new_e);
        let example = self.bm.edges.items[e as usize].clone();
        let edge = &mut self.bm.edges.items[new_e as usize];
        edge.smooth = example.smooth;
        edge.seam = example.seam;
        edge.weight = example.weight;
        edge.src = example.src;
        self.bm.disk_remove(new_e, tv);
        self.bm.disk_remove(new_e, new_v);
        self.disk_vert_replace(e, new_v, tv);
        self.bm.disk_append(new_e, new_v);
        self.bm.disk_append(new_e, tv);

        let radial = self.bm.loops_of_edge(e);
        self.bm.edges.items[e as usize].l = NIL;
        for l in radial {
            let face = self.loop_face(l);
            self.bm.faces.items[face as usize].len += 1;
            let next = self.next(l);
            let mut data = self.bm.loops.items[l as usize].clone();
            data.v = new_v;
            data.prev = l;
            data.next = next;
            let new_l = self.bm.loops.alloc(data);
            self.bm.loops.items[l as usize].next = new_l;
            self.bm.loops.items[next as usize].prev = new_l;
            self.loop_copy_data(new_l, l);
            let next_v = self.loop_vert(next);
            let (ahead, behind) = if self.edge_has(e, next_v) { (e, new_e) } else { (new_e, e) };
            self.bm.loops.items[new_l as usize].e = ahead;
            self.bm.loops.items[l as usize].e = behind;
            self.bm.radial_append(ahead, new_l);
            self.bm.radial_append(behind, l);
        }
        (new_v, new_e)
    }

    /// `BM_edge_split`: a vert at `fac` from `v` towards the other end.
    fn split_edge(&mut self, e: u32, v: u32, fac: f32) -> u32 {
        let other = self.bm.edge_other_vert(e, v);
        let (from, to) = (self.co(v), self.co(other));
        let (new_v, _) = self.split_edge_make_vert(v, e);
        let co = [0, 1, 2].map(|i| (to[i] - from[i]) * fac + from[i]);
        let src = self.bm.verts.items[if fac >= 0.5 { other } else { v } as usize].src;
        let vert = &mut self.bm.verts.items[new_v as usize];
        vert.co = co;
        vert.src = src;
        self.bm.interp_vert_data(new_v, &[v, other], &[1. - fac, fac]);
        for l in self.bm.loops_of_edge(e) {
            let (l_other, l_new, l_v) = if self.loop_vert(l) == other {
                let n = self.next(l);
                (l, n, self.next(n))
            } else if self.loop_vert(l) == new_v {
                (self.next(l), l, self.prev(l))
            } else {
                continue;
            };
            let pair = [l_other, l_v];
            for layer in 0..self.bm.uv.len() {
                let [a, b] = pair.map(|i| self.bm.uv[layer][i as usize]);
                self.bm.set_uv(layer, l_new, [a[0] * fac + b[0] * (1. - fac), a[1] * fac + b[1] * (1. - fac)]);
            }
            self.bm.interp_corner_data(l_new, &pair, &[fac, 1. - fac]);
        }
        new_v
    }

    // ---- Dissolve.

    fn find_end_of_chain(&mut self, mut e: u32, mut v: u32, flag: u8) -> Option<u32> {
        let init = v;
        while self.is_edge_pair(v) {
            e = self.bm.disk_next(e, v);
            v = self.bm.edge_other_vert(e, v);
            if self.e.test(e, flag) {
                return None;
            }
            self.e.set(e, flag);
            if v == init {
                return None;
            }
        }
        Some(v)
    }

    fn touches_unselected_face(&self, v: u32) -> bool {
        !self.v.test(v, VERT_MARK)
            && self.bm.loops_of_vert(v).into_iter().any(|l| {
                !self.e.test(self.loop_edge(l), EDGE_TAG)
                    && !self.e.test(self.loop_edge(self.prev(l)), EDGE_TAG)
            })
    }

    fn tagged_edges_at_most_two(&self, v: u32) -> usize {
        self.bm.edges_of_vert(v).into_iter().filter(|&e| self.e.test(e, EDGE_TAG)).take(2).count()
    }

    fn blended_edge_angle(&self, v: u32, normal: V3) -> f32 {
        let pair = self.edge_pair(v).unwrap_or([NIL; 2]);
        let [a, b] = pair.map(|e| self.co(self.bm.edge_other_vert(e, v)));
        let c = self.co(v);
        let pi = std::f32::consts::PI;
        let mut angle = pi - angle_unit(unit(sub(a, c)), unit(sub(b, c)));
        if let Some([fa, fb]) = self.face_pair(self.bm.verts.items[v as usize].e) {
            let (na, nb) = (self.face_calc_normal(fa), self.face_calc_normal(fb));
            let raw = (-dot(na, nb)).clamp(0., 1.);
            let axis = unit(normal);
            let flat = |p: V3| {
                let d = sub(p, c);
                let s = dot(d, axis);
                unit([d[0] - axis[0] * s, d[1] - axis[1] * s, d[2] - axis[2] * s])
            };
            let around = pi - angle_unit(flat(a), flat(b));
            angle = raw * angle + (1. - raw) * around;
        }
        angle
    }

    /// `bm_face_split`: cut off the corners of flagged verts, optionally
    /// removing what stays around them.
    fn corner_split(&mut self, mask: u8, delete: bool) {
        let mut stack = Vec::new();
        for v in alive(&self.bm.verts).collect::<Vec<_>>() {
            if !self.v.test(v, mask) || self.is_edge_pair(v) {
                continue;
            }
            for l in self.bm.loops_of_vert(v) {
                let face = self.loop_face(l);
                let (next, prev) = (self.next(l), self.prev(l));
                if self.face_len(face) > 3
                    && !self.v.test(self.loop_vert(next), mask)
                    && !self.v.test(self.loop_vert(prev), mask)
                {
                    self.split_face_no_double(face, next, prev);
                }
            }
            if delete {
                stack.push(v);
            }
        }
        while let Some(v) = stack.pop() {
            while self.bm.verts.items[v as usize].e != NIL {
                self.edge_kill(self.bm.verts.items[v as usize].e);
            }
        }
    }

    fn dissolve_edges(&mut self, edges: &[u32], use_verts: bool, face_split: bool, angle: f32, preserve_quads: bool, normals: &[V3]) {
        let epsilon = 0.0001f32.to_degrees();
        let use_verts = use_verts && angle > epsilon;
        let all = angle > std::f32::consts::PI - epsilon;
        if face_split || use_verts {
            for &e in edges {
                self.e.set(e, EDGE_TAG);
            }
        }
        for &e in edges {
            let [a, b] = self.bm.edges.items[e as usize].v;
            if self.is_edge_pair(a) || self.is_edge_pair(b) {
                self.e.set(e, EDGE_CHAIN);
            }
            if let Some(faces) = self.face_pair(e) {
                for f in faces {
                    for l in self.bm.loops_of_face(f) {
                        self.v.set(self.loop_vert(l), VERT_ISGC);
                        self.e.set(self.loop_edge(l), EDGE_ISGC);
                    }
                }
                if use_verts && self.e.test(e, EDGE_CHAIN) {
                    self.find_end_of_chain(e, a, EDGE_TAG);
                    self.find_end_of_chain(e, b, EDGE_TAG);
                }
            }
        }
        if use_verts {
            for &e in edges {
                let Some([fa, fb]) = self.face_pair(e) else { continue };
                for i in 0..2 {
                    let mut v = self.vert(e, i);
                    if preserve_quads
                        && self.face_len(fa) == 3
                        && self.face_len(fb) == 3
                        && self.tagged_edges_at_most_two(v) == 1
                    {
                        continue;
                    }
                    if self.is_edge_pair(v) {
                        let Some(end) = self.find_end_of_chain(e, v, EDGE_CHAIN) else { continue };
                        v = end;
                    }
                    if self.touches_unselected_face(v) && self.tagged_edges_at_most_two(v) != 1 {
                        continue;
                    }
                    self.v.set(v, VERT_MARK);
                }
            }
        }
        if face_split {
            for v in alive(&self.bm.verts).collect::<Vec<_>>() {
                let untagged = self.bm.edges_of_vert(v).into_iter().filter(|&e| !self.e.test(e, EDGE_TAG)).count();
                if untagged <= 2 {
                    self.v.set(v, VERT_TAG);
                }
            }
            self.corner_split(VERT_TAG, false);
        }
        for &e in edges {
            if self.bm.edges.alive[e as usize]
                && let Some(pair) = self.loop_pair(e)
            {
                self.join_pair(pair, false, false);
            }
        }
        for e in alive(&self.bm.edges).collect::<Vec<_>>() {
            if self.first_loop(e) == NIL && self.e.test(e, EDGE_ISGC) {
                self.edge_kill(e);
            }
        }
        for v in alive(&self.bm.verts).collect::<Vec<_>>() {
            if self.bm.verts.items[v as usize].e == NIL && self.v.test(v, VERT_ISGC) {
                self.vert_kill(v);
            }
        }
        if !use_verts {
            return;
        }
        for v in alive(&self.bm.verts).collect::<Vec<_>>() {
            if !self.v.test(v, VERT_MARK) {
                continue;
            }
            let Some(pair) = self.edge_pair(v) else {
                self.v.unset(v, VERT_MARK);
                continue;
            };
            if all || pair.iter().any(|&e| self.e.test(e, EDGE_CHAIN)) {
                continue;
            }
            if self.blended_edge_angle(v, normals[v as usize]) > angle - epsilon {
                self.v.unset(v, VERT_MARK);
            }
        }
        for v in alive(&self.bm.verts).collect::<Vec<_>>() {
            if self.bm.verts.alive[v as usize] && self.v.test(v, VERT_MARK) && self.is_edge_pair(v) {
                self.collapse_vert(v, true);
            }
        }
    }

    fn dissolve_verts(&mut self, verts: &[u32], face_split: bool, boundary_tear: bool) {
        for &v in verts {
            self.v.set(v, VERT_MARK | VERT_ISGC);
        }
        if face_split {
            self.corner_split(VERT_MARK, false);
        }
        if boundary_tear {
            for &v in verts {
                if !self.is_edge_pair(v) && self.bm.edges_of_vert(v).into_iter().any(|e| self.is_boundary(e)) {
                    self.v.set(v, VERT_TEAR);
                }
            }
            self.corner_split(VERT_TEAR, true);
        }
        for &v in verts {
            let mut first = NIL;
            for l in self.bm.loops_of_vert(v) {
                for i in self.bm.loops_of_face(self.loop_face(l)) {
                    self.v.set(self.loop_vert(i), VERT_ISGC);
                    self.e.set(self.loop_edge(i), EDGE_ISGC);
                }
                first = self.loop_edge(l);
            }
            if first != NIL {
                for e in self.disk_from(v, first) {
                    if self.first_loop(e) == NIL {
                        self.edge_kill(e);
                    }
                }
            }
        }
        for &v in verts {
            if self.is_edge_pair(v) {
                self.v.set(v, VERT_PAIR);
            }
        }
        for &v in verts {
            if self.v.test(v, VERT_PAIR) {
                continue;
            }
            for e in self.bm.edges_of_vert(v) {
                if self.bm.edges.alive[e as usize]
                    && let Some(pair) = self.loop_pair(e)
                {
                    self.join_pair(pair, false, false);
                }
            }
        }
        for e in alive(&self.bm.edges).collect::<Vec<_>>() {
            if self.first_loop(e) == NIL && self.e.test(e, EDGE_ISGC) {
                self.edge_kill(e);
            }
        }
        for &v in verts {
            if self.is_edge_pair(v) {
                self.collapse_vert(v, false);
            }
        }
        for v in alive(&self.bm.verts).collect::<Vec<_>>() {
            if self.bm.verts.items[v as usize].e == NIL && self.v.test(v, VERT_ISGC) {
                self.vert_kill(v);
            }
        }
    }

    fn disk_from(&self, v: u32, first: u32) -> Vec<u32> {
        let mut out = vec![first];
        let mut e = self.bm.disk_next(first, v);
        while e != first {
            out.push(e);
            e = self.bm.disk_next(e, v);
        }
        out
    }

    fn dissolve_faces(&mut self, faces: &[u32], use_verts: bool) {
        if use_verts {
            for v in alive(&self.bm.verts).collect::<Vec<_>>() {
                if !self.is_edge_pair(v) {
                    self.v.set(v, VERT_MARK);
                }
            }
        }
        for &f in faces {
            self.f.set(f, FACE_MARK | FACE_TAG);
        }
        // Regions in `BMW_ISLAND_MANIFOLD` (breadth first) order.
        let mut regions = Vec::new();
        let mut visited = HashSet::new();
        for &start in faces {
            if !self.f.test(start, FACE_TAG) {
                continue;
            }
            visited.clear();
            visited.insert(start);
            let mut region = vec![start];
            let mut at = 0;
            while at < region.len() {
                let current = region[at];
                at += 1;
                for l in self.bm.loops_of_face(current) {
                    let radial = self.bm.loops_of_edge(self.loop_edge(l));
                    let marked = radial.iter().filter(|&&r| r != l && self.f.test(self.loop_face(r), FACE_MARK)).count();
                    if radial.len() > 1 && marked != 1 {
                        continue;
                    }
                    let mut r = self.radial_next(l);
                    while r != l {
                        let f = self.loop_face(r);
                        if self.f.test(f, FACE_MARK) && f != current && visited.insert(f) {
                            region.push(f);
                            break;
                        }
                        r = self.radial_next(r);
                    }
                }
            }
            if region.len() > 1 {
                for &f in &region {
                    self.f.unset(f, FACE_TAG);
                    self.f.set(f, FACE_ORIG);
                }
                regions.push(region);
            }
        }
        let mut target = alive(&self.bm.faces).count();
        for region in regions {
            match self.faces_join(&region, true, true) {
                Some((mut new, double)) => {
                    target -= region.len() - 1;
                    if let Some(double) = double {
                        self.face_kill(new);
                        target -= 1;
                        new = double;
                    }
                    self.f.unset(new, FACE_ORIG);
                    self.f.set(new, FACE_NEW);
                }
                None => {
                    for f in region {
                        self.f.unset(f, FACE_ORIG);
                    }
                }
            }
        }
        if target != alive(&self.bm.faces).count() {
            // `DEL_FACES`: the faces and whatever only they used.
            let doomed: Vec<_> = alive(&self.bm.faces).filter(|&f| self.f.test(f, FACE_ORIG)).collect();
            let (mut verts, mut edges) = (HashSet::new(), HashSet::new());
            for &f in &doomed {
                for l in self.bm.loops_of_face(f) {
                    verts.insert(self.loop_vert(l));
                    edges.insert(self.loop_edge(l));
                }
                self.face_kill(f);
            }
            for e in alive(&self.bm.edges).collect::<Vec<_>>() {
                if edges.contains(&e) && self.first_loop(e) == NIL {
                    self.edge_kill(e);
                }
            }
            for v in alive(&self.bm.verts).collect::<Vec<_>>() {
                if verts.contains(&v) && self.bm.verts.items[v as usize].e == NIL {
                    self.vert_kill(v);
                }
            }
        }
        if use_verts {
            for v in alive(&self.bm.verts).collect::<Vec<_>>() {
                if self.bm.verts.alive[v as usize] && self.v.test(v, VERT_MARK) && self.is_edge_pair(v) {
                    self.collapse_vert(v, true);
                }
            }
        }
    }

    // ---- Triangle joining (`bmo_join_triangles.cc`).

    /// The quad across a manifold edge between two triangles.
    fn quad_across(&self, e: u32) -> [u32; 4] {
        let l = self.first_loop(e);
        let r = self.radial_next(l);
        [self.loop_vert(l), self.loop_vert(self.prev(r)), self.loop_vert(self.next(l)), self.loop_vert(self.prev(l))]
    }

    fn triangle_pair(&self, e: u32) -> bool {
        self.face_pair(e).is_some_and(|[a, b]| self.face_len(a) == 3 && self.face_len(b) == 3)
    }

    fn quad_error(&self, quad: [u32; 4]) -> f32 {
        let [v1, v2, v3, v4] = quad.map(|v| Vec3::from_array(self.co(v)));
        let normal = |a: Vec3, b: Vec3, c: Vec3| Vec3::from_array(unit(cross(sub(a.to_array(), b.to_array()), sub(b.to_array(), c.to_array()))));
        let bend = |a: Vec3, b: Vec3| {
            if (a - b).abs().max_element() <= f32::EPSILON { 0. } else { angle_unit(a.to_array(), b.to_array()) }
        };
        let mut error = (bend(normal(v1, v2, v3), normal(v1, v3, v4)) + bend(normal(v2, v3, v4), normal(v4, v1, v2)))
            / std::f32::consts::TAU;
        let edge = [v1 - v2, v2 - v3, v3 - v4, v4 - v1].map(|v| unit(v.to_array()));
        error += (0..4).map(|i| (angle_unit(edge[i], edge[(i + 1) % 4]) - std::f32::consts::FRAC_PI_2).abs()).sum::<f32>()
            / std::f32::consts::TAU;
        let area = |a: Vec3, b: Vec3, c: Vec3| (a - b).cross(b - c).length() * 0.5;
        let a = area(v1, v2, v3) + area(v1, v3, v4);
        let b = area(v2, v3, v4) + area(v4, v1, v2);
        let max = a.max(b);
        error + if max != 0. { 1. - a.min(b) / max } else { 1. }
    }

    /// How well a candidate quad lines up with its joined neighbour once unfolded
    /// around the shared side.
    fn quad_alignment(&self, sides: &[V3; 4], quad: [u32; 4], shared: u32, normal: Vec3) -> f32 {
        let (a, b) = (self.loop_vert(shared), self.loop_vert(self.next(shared)));
        let origin = Vec3::from_array(self.co(a));
        let axis = (origin - Vec3::from_array(self.co(b))).normalize_or_zero();
        let co = quad.map(|v| Vec3::from_array(self.co(v)));
        let quad_normal = (co[0] - co[2]).cross(co[1] - co[3]).normalize_or_zero();
        let flat = |v: Vec3| (v - axis * v.dot(axis)).normalize_or_zero();
        let (p, q) = (flat(normal), flat(quad_normal));
        let mut angle = angle_unit(p.to_array(), q.to_array());
        if q.cross(p).dot(axis) < 0. {
            angle = std::f32::consts::TAU - angle;
        }
        let (sin, cos) = angle.sin_cos();
        let turned: [Vec3; 4] = std::array::from_fn(|i| {
            if quad[i] == a || quad[i] == b {
                return co[i];
            }
            let p = co[i] - origin;
            origin + p * cos + axis.cross(p) * sin + axis * (axis.dot(p) * (1. - cos))
        });
        let other: [V3; 4] = std::array::from_fn(|i| unit((turned[i] - turned[(i + 1) % 4]).to_array()));
        let mut error = [0.; 4];
        for i in 0..4 {
            let same = angle_unit(sides[i], other[i]).abs();
            let next = angle_unit(sides[i], other[(i + 1) % 4]).abs();
            error[0] += same;
            error[1] += next;
            error[2] += std::f32::consts::PI - same;
            error[3] += std::f32::consts::PI - next;
        }
        let best = error.into_iter().fold(f32::INFINITY, f32::min) / 4.;
        (1. - best / std::f32::consts::FRAC_PI_4).max(0.)
    }

    /// Favour the joins that continue the topology of the quad `f`.
    fn favour_neighbors(&self, heap: &mut Heap, f: u32, error: f32, influence: f32) {
        let quad = self.bm.loops_of_face(f);
        // Blender's duplicate check never matches, so a shared edge is listed twice.
        let mut neighbors = Vec::with_capacity(8);
        for &side in &quad {
            let e = self.loop_edge(side);
            if self.loop_pair(e).is_none() {
                continue;
            }
            let across = self.radial_next(side);
            if self.face_len(self.loop_face(across)) != 3 {
                continue;
            }
            for l in [self.prev(across), self.next(across)] {
                let edge = self.loop_edge(l);
                if self.loop_pair(edge).is_some() && self.face_len(self.loop_face(self.radial_next(l))) == 3 {
                    neighbors.push((edge, across));
                }
            }
        }
        if neighbors.is_empty() {
            return;
        }
        let sides: [V3; 4] = std::array::from_fn(|i| {
            unit(sub(self.co(self.loop_vert(quad[i])), self.co(self.loop_vert(quad[(i + 1) % 4]))))
        });
        let normal = Vec3::from_array(self.face_calc_normal(f));
        for (edge, shared) in neighbors {
            let id = edge as usize;
            if !heap.contains(id) || error > heap.cost(id) || !self.triangle_pair(edge) {
                continue;
            }
            let current = heap.cost(id);
            let alignment = self.quad_alignment(&sides, self.quad_across(edge), shared, normal);
            let multiplier = (influence * alignment).min(MAXIMUM_IMPROVEMENT);
            heap.update(id, current + (error - current) * multiplier);
        }
    }

    fn join_triangles(&mut self, faces: &[u32], candidates: &[u32], influence: f32, tris_only: bool) {
        if tris_only {
            for &f in faces {
                if self.face_len(f) == 3 {
                    self.f.set(f, FACE_NEW);
                }
            }
        }
        let mut heap = Heap::new(self.bm.edges.len());
        for &e in candidates {
            if self.triangle_pair(e) {
                heap.insert(e as usize, self.quad_error(self.quad_across(e)));
            }
        }
        let empty = heap.top(f32::INFINITY).is_none();
        if influence != 0. && !empty {
            for &f in faces {
                if self.face_len(f) == 4 {
                    let verts = self.face_verts(f);
                    let error = self.quad_error(std::array::from_fn(|i| verts[i]))
                        * (2. - influence * MAXIMUM_IMPROVEMENT);
                    self.favour_neighbors(&mut heap, f, error, influence);
                }
            }
        }
        while let Some(id) = heap.top(f32::INFINITY) {
            let error = heap.cost(id);
            heap.pop();
            let e = id as u32;
            if !self.bm.edges.alive[id] || !self.triangle_pair(e) {
                continue;
            }
            if self.face_exists(&self.quad_across(e), NIL).is_some() {
                continue;
            }
            let l = self.first_loop(e);
            let Some(joined) = self.join_pair([l, self.radial_next(l)], true, false) else { continue };
            if tris_only {
                self.f.unset(joined, FACE_NEW);
            } else {
                self.f.set(joined, FACE_NEW);
            }
            if influence != 0. {
                self.favour_neighbors(&mut heap, joined, error, influence);
            }
        }
    }

    // ---- Edge rotation.

    fn other_vert_loop(&self, f: u32, prev: u32, v: u32) -> Option<u32> {
        let l = self.bm.face_vert_share_loop(f, v);
        if l == NIL {
            return None;
        }
        let back = self.prev(l);
        Some(if self.loop_vert(back) == prev { self.next(l) } else { back })
    }

    fn rotate_check(&self, e: u32) -> bool {
        let Some([fa, fb]) = self.face_pair(e) else { return false };
        let [a, b] = self.bm.edges.items[e as usize].v;
        let vert = |f, prev, v| self.other_vert_loop(f, prev, v).map(|l| self.loop_vert(l));
        vert(fa, b, a) != vert(fb, b, a) && vert(fa, a, b) != vert(fb, a, b)
    }

    fn ordered_verts(&self, e: u32) -> [u32; 2] {
        let [a, b] = self.bm.edges.items[e as usize].v;
        let l = self.first_loop(e);
        if l == NIL || self.loop_vert(l) == a { [a, b] } else { [b, a] }
    }

    fn rotate_degenerate(&self, e: u32, l1: u32, l2: u32) -> bool {
        let [o1, o2] = self.ordered_verts(e);
        let (v1, v2) = (self.loop_vert(l1), self.loop_vert(l2));
        let alt = |l, prev, v| self.other_vert_loop(self.loop_face(l), prev, v).map(|i| self.loop_vert(i));
        let (Some(a1), Some(a2)) = (alt(l1, o1, v1), alt(l2, o2, v2)) else { return false };
        let dir = |a: u32, b: u32| unit(sub(self.co(a), self.co(b)));
        let (old, new) = (dir(o1, o2), dir(v1, v2));
        let (c1, c2) = (dir(o1, v1), dir(o2, v2));
        let (n1, n2) = (dir(v1, a1), dir(v2, a2));
        if dot(cross(old, c1), cross(new, n1)) < 0. || dot(cross(old, c2), cross(new, n2)) < 0. {
            return false;
        }
        !(dot(new, n1) > 0.999 || dot([-new[0], -new[1], -new[2]], n2) > 0.999)
    }

    /// `BM_edge_rotate`.
    fn rotate_edge(&mut self, e: u32, ccw: bool, degenerate_check: bool) -> Option<u32> {
        if !self.rotate_check(e) {
            return None;
        }
        let [mut fa, mut fb] = self.face_pair(e)?;
        let [o1, o2] = self.ordered_verts(e);
        if !ccw {
            std::mem::swap(&mut fa, &mut fb);
        }
        let l1 = self.other_vert_loop(fb, o2, o1)?;
        let l2 = self.other_vert_loop(fa, o1, o2)?;
        let (v1, v2) = (self.loop_vert(l1), self.loop_vert(l2));
        if v1 == v2 || self.bm.edge_exists(v1, v2) != NIL || degenerate_check && !self.rotate_degenerate(e, l1, l2) {
            return None;
        }
        let new_e = self.bm.edge_create(v1, v2);
        self.e.reset(new_e);
        let example = self.bm.edges.items[e as usize].clone();
        let edge = &mut self.bm.edges.items[new_e as usize];
        edge.smooth = example.smooth;
        edge.seam = example.seam;
        edge.weight = example.weight;
        edge.src = example.src;
        let (f1, f2) = (self.loop_face(l1), self.loop_face(l2));
        let active = if self.active == f1 { 1 } else if self.active == f2 { 2 } else { 0 };
        let l = self.first_loop(e);
        let flipped = self.loop_vert(l) == self.loop_vert(self.radial_next(l));
        let smooth = [f1, f2].map(|f| self.bm.faces.items[f as usize].smooth);
        let flags = [f1, f2].map(|f| {
            let src = self.bm.faces.items[f as usize].src;
            self.face_flags.get(&f).copied().unwrap_or((src != NIL).then_some(src))
        });
        let pair = [self.bm.face_edge_share_loop(f1, e), self.bm.face_edge_share_loop(f2, e)];
        // The join is temporary, so it may double a face for the moment.
        let f = self.join_pair(pair, true, true)?;
        let (a, b) = (self.bm.face_vert_share_loop(f, v1), self.bm.face_vert_share_loop(f, v2));
        if a == NIL || b == NIL {
            return None;
        }
        self.split_face_no_double(f, a, b);
        if let Some([fa, fb]) = self.face_pair(new_e) {
            for ((face, smooth), flags) in [fa, fb].into_iter().zip(smooth).zip(flags) {
                self.bm.faces.items[face as usize].smooth = smooth;
                self.face_flags.insert(face, flags);
            }
            match active {
                1 => self.active = fa,
                2 => self.active = fb,
                _ => {}
            }
            if flipped {
                self.loop_reverse(fb);
                if ccw {
                    let l = self.first_loop(new_e);
                    let next = self.radial_next(l);
                    self.bm.edges.items[new_e as usize].l = next;
                }
            }
        }
        Some(new_e)
    }

    fn rotate_edges(&mut self, edges: &[u32], ccw: bool) {
        let single = edges.len() == 1;
        let mut shared = false;
        if !single {
            'edges: for &e in edges {
                if let Some(pair) = self.face_pair(e) {
                    for f in pair {
                        if self.f.test(f, FACE_MARK) {
                            shared = true;
                            break 'edges;
                        }
                        self.f.set(f, FACE_MARK);
                    }
                }
            }
        }
        if !shared {
            for &e in edges {
                if let Some(new) = self.rotate_edge(e, ccw, !single) {
                    self.e.set(new, EDGE_OUT);
                }
            }
            return;
        }
        self.rotate_shared(edges, ccw);
    }

    /// `bm_rotate_edges_shared`: longest boundary edge first, spreading over
    /// the neighbours of every rotated edge.
    fn rotate_shared(&mut self, edges: &[u32], ccw: bool) {
        let mut index = std::collections::HashMap::new();
        for (i, &e) in edges.iter().enumerate() {
            if self.loop_pair(e).is_some() {
                index.insert(e, i);
            }
        }
        // 0: idle, 1: queued, 2: rotated (freed).
        let mut state = vec![0u8; edges.len()];
        let cost = |ed: &Self, e: u32| {
            let [a, b] = ed.bm.edges.items[e as usize].v;
            -length_squared(ed.co(a), ed.co(b))
        };
        // `BLI_heap` decides which of the equally long edges goes first.
        let mut heap = Heap::new(edges.len());
        let (mut pass, mut rotated) = (0, 0);
        while pass < 2 && rotated != edges.len() {
            for (i, &e) in edges.iter().enumerate() {
                if state[i] == 2 || !index.contains_key(&e) || !self.rotate_check(e) {
                    continue;
                }
                if pass == 0 {
                    let mut count = 0;
                    let boundary = self.bm.loops_of_edge(e).into_iter().all(|radial| {
                        let mut l = self.next(radial);
                        while l != radial {
                            if index.contains_key(&self.loop_edge(l)) {
                                count += 1;
                                return count <= 1;
                            }
                            l = self.next(l);
                        }
                        true
                    });
                    if !boundary {
                        continue;
                    }
                }
                let mut c = cost(self, e);
                if pass == 0 {
                    c = if c != 0. { -1. / c } else { f32::MAX };
                }
                state[i] = 1;
                heap.insert(i, c);
            }
            if heap.top(f32::INFINITY).is_none() {
                pass += 1;
                continue;
            }
            let before = rotated;
            while let Some(i) = heap.top(f32::INFINITY) {
                heap.pop();
                let e = edges[i];
                state[i] = 0;
                if !self.rotate_check(e) {
                    continue;
                }
                let Some(new) = self.rotate_edge(e, ccw, true) else { continue };
                self.e.set(new, EDGE_OUT);
                index.remove(&e);
                index.remove(&new);
                state[i] = 2;
                rotated += 1;
                for radial in self.bm.loops_of_edge(new) {
                    let mut l = self.next(radial);
                    while l != radial {
                        let other = self.loop_edge(l);
                        if let Some(&j) = index.get(&other)
                            && state[j] == 0
                            && self.rotate_check(other)
                        {
                            state[j] = 1;
                            heap.insert(j, cost(self, other));
                        }
                        l = self.next(l);
                    }
                }
            }
            if rotated == before {
                pass += 1;
            }
        }
    }

    // ---- Offset edge loops.

    /// `BM_face_split_n` with the new verts copied from `copies`.
    fn face_split_n(&mut self, f: u32, a: u32, b: u32, copies: &[u32]) -> u32 {
        let end = self.loop_vert(b);
        let corners: std::collections::HashMap<u32, u32> =
            self.bm.loops_of_face(f).iter().map(|&l| (self.loop_vert(l), l)).collect();
        // Snapshot the source corners before the split moves loops around.
        let data: Vec<_> = copies
            .iter()
            .map(|&v| {
                let l = corners[&v];
                (
                    v,
                    self.bm.uv.iter().map(|layer| layer[l as usize]).collect::<Vec<_>>(),
                    self.bm.corner_data.iter().map(|layer| layer.values[l as usize]).collect::<Vec<_>>(),
                )
            })
            .collect();
        let (face, l_new) = self.bm.face_split(f, a, b);
        self.f.reset(face);
        let mut e = self.loop_edge(l_new);
        self.e.reset(e);
        for (v, uv, values) in data {
            let (new_v, new_e) = self.split_edge_make_vert(end, e);
            let source = self.bm.verts.items[v as usize].clone();
            let vert = &mut self.bm.verts.items[new_v as usize];
            vert.co = source.co;
            vert.src = source.src;
            self.bm.interp_vert_data(new_v, &[v], &[1.]);
            for edge in [e, new_e] {
                for l in self.bm.loops_of_edge(edge) {
                    if self.loop_vert(l) != new_v {
                        continue;
                    }
                    for (layer, &value) in uv.iter().enumerate() {
                        self.bm.set_uv(layer, l, value);
                    }
                    for (layer, &value) in self.bm.corner_data.iter_mut().zip(&values) {
                        layer.set(l, value);
                    }
                }
            }
            e = new_e;
        }
        l_new
    }

    fn split_check_double(&self, a: u32, b: u32) -> bool {
        let face = self.loop_face(a);
        [(a, b), (b, a)].into_iter().any(|(from, to)| {
            let mut verts = vec![self.loop_vert(from)];
            let mut l = from;
            while l != to {
                l = self.next(l);
                verts.push(self.loop_vert(l));
            }
            self.face_exists(&verts, face).is_some()
        })
    }

    fn offset_edge_loops(&mut self, edges: &[u32], cap_endpoint: bool) {
        let mut tagged_verts = HashSet::new();
        let mut verts = Vec::new();
        for &e in edges {
            self.e.set(e, EDGE_INPUT);
            for v in self.bm.edges.items[e as usize].v {
                if tagged_verts.insert(v) {
                    verts.push(v);
                }
            }
        }
        // Only verts where the selected path meets other edges; `STACK_REMOVE`
        // fills each gap with the last entry.
        let mut i = 0;
        while i < verts.len() {
            let mut mixed = 0;
            for e in self.bm.edges_of_vert(verts[i]) {
                mixed |= if self.e.test(e, EDGE_INPUT) { 1 } else { 2 };
            }
            if mixed == 3 {
                i += 1;
            } else {
                verts.swap_remove(i);
            }
        }
        if verts.is_empty() {
            return;
        }
        let original: HashSet<u32> = alive(&self.bm.verts).collect();
        let is_new = |v: u32, ed: &Editor| !original.contains(&v) || !ed.bm.verts.alive[v as usize];
        let mut max_edges = 0;
        for &v in &verts {
            let (mut count, mut tagged) = (0, 0);
            for e in self.bm.edges_of_vert(v) {
                if !self.e.test(e, EDGE_INPUT) {
                    for l in self.bm.loops_of_edge(e) {
                        self.f.set(self.loop_face(l), FACE_TAG);
                    }
                    let other = self.bm.edge_other_vert(e, v);
                    self.split_edge(e, other, 1.);
                } else {
                    tagged += 1;
                }
                count += 1;
            }
            if tagged == 1 {
                self.v.set(v, VERT_TAG);
            }
            max_edges = max_edges.max(count);
        }
        // New edges never carry the input tag.
        for &v in &verts {
            for l in self.bm.loops_of_vert(v) {
                let face = self.loop_face(l);
                if !self.bm.loops.alive[l as usize] || !self.f.test(face, FACE_TAG) || self.face_len(face) == 3 {
                    continue;
                }
                let (next, prev) = (self.next(l), self.prev(l));
                if is_new(self.loop_vert(next), self) && is_new(self.loop_vert(prev), self) {
                    if (cap_endpoint || !self.v.test(v, VERT_TAG)) && !self.split_check_double(prev, next) {
                        let (_, l_new) = self.split_face_no_double(face, prev, next);
                        self.e.set(self.loop_edge(l_new), EDGE_OUT);
                    }
                } else if self.face_len(face) > 4
                    && self.e.test(self.loop_edge(l), EDGE_INPUT) != self.e.test(self.loop_edge(prev), EDGE_INPUT)
                    && is_new(self.loop_vert(next), self)
                {
                    let prev_prev = self.prev(prev);
                    if is_new(self.loop_vert(prev_prev), self) {
                        if !self.split_check_double(prev_prev, next) {
                            let (_, l_new) = self.split_face_no_double(face, prev_prev, next);
                            self.e.set(self.loop_edge(l_new), EDGE_OUT);
                            self.f.unset(self.loop_face(l), FACE_TAG);
                        }
                    } else {
                        // Walk back over the run of original corners.
                        let mut dst = prev;
                        let mut copies = Vec::new();
                        while !is_new(self.loop_vert(self.prev(dst)), self) {
                            copies.push(self.loop_vert(dst));
                            dst = self.prev(dst);
                        }
                        copies.reverse();
                        let start = self.prev(dst);
                        let mut l_new = self.face_split_n(face, start, next, &copies);
                        loop {
                            self.e.set(self.loop_edge(l_new), EDGE_OUT);
                            l_new = self.next(l_new);
                            if !self.is_edge_pair(self.loop_vert(l_new)) {
                                break;
                            }
                        }
                        self.f.unset(self.loop_face(l), FACE_TAG);
                    }
                }
            }
        }
        if !cap_endpoint {
            for &v in &verts {
                let mut stack = Vec::with_capacity(max_edges);
                for e in self.bm.edges_of_vert(v) {
                    let other = self.bm.edge_other_vert(e, v);
                    if is_new(other, self) && self.is_edge_pair(other) {
                        self.bm.verts.items[other as usize].e = e;
                        stack.push(other);
                    }
                }
                while let Some(v) = stack.pop() {
                    let e = self.bm.verts.items[v as usize].e;
                    self.join_edge_kill_vert(e, v, true, false, true);
                }
            }
        }
    }
}

/// Run `op` on `mesh` with BMesh element order. `None` when the mesh cannot
/// form a BMesh (repeated edges or face verts).
pub(crate) fn bm_edit(mesh: &crate::bmesh::Mesh, op: BmEditOp<'_>, active: Option<usize>) -> Option<BmEdited> {
    let key = |a: usize, b: usize| [a.min(b), a.max(b)];
    let edge_rows: std::collections::HashMap<_, _> =
        mesh.edges.iter().enumerate().map(|(i, &[a, b])| (key(a, b), i as i32)).collect();
    let mut poly = PolygonMesh {
        positions: mesh.positions.iter().map(|p| p.to_array()).collect(),
        edges: mesh.edges.iter().map(|edge| edge.map(|v| v as i32)).collect(),
        face_offsets: vec![0].into(),
        ..Default::default()
    };
    let mut uvs = Vec::new();
    for face in &mesh.faces {
        for (p, q) in face.pairs() {
            poly.corner_verts.push(p.vertex as i32);
            poly.corner_edges.push(*edge_rows.get(&key(p.vertex, q.vertex))?);
            uvs.push(p.uv.to_array());
        }
        poly.face_offsets.push(poly.corner_verts.len() as i32);
        poly.material_indices.push(face.material as i32);
        poly.sharp_face.push(!face.smooth);
    }
    let normals = if poly.positions.is_empty() {
        Vec::new()
    } else {
        weighted_geometry::vertex_normals(&poly)?
    };
    let mut bm = BMesh::from_mesh(&poly, &normals, &[&uvs])?;
    bm.attach_edit_data(&mesh.attrs);
    let mut ed = Editor {
        bm,
        v: Flags::default(),
        e: Flags::default(),
        f: Flags::default(),
        active: active.map_or(NIL, |f| f as u32),
        merged: Default::default(),
        face_flags: Default::default(),
    };
    // Slots equal input rows right after `from_mesh`.
    let slots = |ids: &[usize]| ids.iter().map(|&i| i as u32).collect::<Vec<_>>();
    let mut failed = None;
    let mut connected = Vec::new();
    let mut created = None;
    let restores_flags = matches!(
        op,
        BmEditOp::DissolveEdges { .. } | BmEditOp::DissolveVerts { .. } | BmEditOp::RotateEdges { .. }
    );
    match op {
        BmEditOp::Unsubdivide { verts, iterations } => {
            // Cut edges inherit seams and sharpness from the corner they close.
            for (edge, &[a, b]) in ed.bm.edges.items.iter_mut().zip(&mesh.edges) {
                let marked = |name: &str| {
                    mesh.attrs.edge_attrs.iter().any(|l| l.name == name && l.values.get(&key(a, b)) == Some(&AttrElem::Bool(true)))
                };
                edge.seam = marked("uv_seam");
                edge.smooth = !marked("sharp_edge");
            }
            ed.unsubdivide(&slots(verts), iterations);
        }
        BmEditOp::RecalcNormals { faces } => ed.recalc_normals(&slots(faces)),
        BmEditOp::EdgeFaceAdd { selection, mode, material } => {
            created = Some(ed.edge_face_add(selection, mode, material));
        }
        BmEditOp::TriangleFill { edges, beauty } => connected = ed.fill_edges(&slots(edges), beauty),
        BmEditOp::ConnectPath(input) => match ed.connect_path(input) {
            Ok(edges) => connected = edges,
            Err(why) => failed = Some(why),
        },
        BmEditOp::DissolveEdges { edges, use_verts, face_split, angle, preserve_quads } => {
            ed.dissolve_edges(&slots(edges), use_verts, face_split, angle, preserve_quads, &normals);
        }
        BmEditOp::DissolveVerts { verts, face_split, boundary_tear } => {
            ed.dissolve_verts(&slots(verts), face_split, boundary_tear);
        }
        BmEditOp::DissolveFaces { faces, use_verts } => ed.dissolve_faces(&slots(faces), use_verts),
        BmEditOp::RotateEdges { edges, ccw } => ed.rotate_edges(&slots(edges), ccw),
        BmEditOp::SplitEdges { selection, vertices } => ed.bm.split_selected_fans(selection, vertices),
        BmEditOp::OffsetEdgeLoops { edges, cap_endpoint } => ed.offset_edge_loops(&slots(edges), cap_endpoint),
        BmEditOp::JoinTriangles { faces, candidates, topology_influence, tris_only, vacant_faces } => {
            let faces = if vacant_faces.is_empty() {
                slots(faces)
            } else {
                let map = ed.bm.restore_face_vacancies(vacant_faces);
                if ed.active != NIL { ed.active = map[ed.active as usize]; }
                faces.iter().map(|&f| map[f]).collect()
            };
            ed.join_triangles(&faces, &slots(candidates), topology_influence, tris_only);
        }
    }
    for e in connected {
        ed.e.set(e, EDGE_OUT);
    }
    let out = ed.bm.to_mesh(&poly, &[]);
    let mut attrs: MeshAttrs = ed.bm.custom_data(&out, &poly, &mesh.attrs);
    if !ed.merged.is_empty() {
        for (&edge, e) in out.edges.iter().zip(alive(&ed.bm.edges)) {
            let Some(sources) = ed.merged.get(&e) else { continue };
            let pair = key(edge[0] as usize, edge[1] as usize);
            for attr in &mut attrs.edge_attrs {
                // Hidden only when every part was; sharp only when every part was,
                // as smoothness is the stored flag.
                let all = match attr.name.as_str() {
                    ".hide_edge" | "sharp_edge" => true,
                    ".select_edge" | "uv_seam" => false,
                    _ => continue,
                };
                let input = mesh.attrs.edge_attrs.iter().find(|input| input.name == attr.name);
                // A kernel edge may carry a ROW_TRACE sentinel, but only an
                // original edge has flags to contribute to the collapse.
                let set = |&src: &u32| {
                    let Some((input, &[a, b])) = input.zip(mesh.edges.get(src as usize)) else {
                        return false;
                    };
                    *input.values.get(&key(a, b)).unwrap_or(&input.default) == AttrElem::Bool(true)
                };
                let value = if all { sources.iter().all(set) } else { sources.iter().any(set) };
                attr.values.insert(pair, AttrElem::Bool(value));
            }
        }
    }
    if restores_flags {
        for (row, f) in alive(&ed.bm.faces).enumerate() {
            let Some(&from) = ed.face_flags.get(&f) else { continue };
            for attr in &mut attrs.face_attrs {
                if !matches!(attr.name.as_str(), ".select_poly" | ".hide_poly") {
                    continue;
                }
                // A new face is unselected, and visible as the face it came from.
                if attr.name == ".select_poly" || from.is_some() {
                    attr.values[row] = from
                        .and_then(|src| {
                            let input = mesh.attrs.face_attrs.iter().find(|a| a.name == attr.name)?;
                            input.values.get(src as usize).copied()
                        })
                        .unwrap_or(AttrElem::Bool(false));
                }
            }
        }
    }
    let mut region = Vec::new();
    let mut face_source = Vec::new();
    let mut new_active = None;
    for (row, f) in alive(&ed.bm.faces).enumerate() {
        if ed.f.test(f, FACE_NEW) {
            region.push(row);
        }
        let src = ed.bm.faces.items[f as usize].src;
        face_source.push((src != NIL).then_some(src as usize));
        if f == ed.active {
            new_active = Some(row);
        }
    }
    let edges = alive(&ed.bm.edges).enumerate().filter_map(|(row, e)| ed.e.test(e, EDGE_OUT).then_some(row)).collect();
    let selection = created.map(|sel| (ed.row_selection(&sel), sel.changed));
    let faces = out
        .face_offsets
        .windows(2)
        .enumerate()
        .map(|(i, offsets)| crate::bmesh::Face {
            corners: (offsets[0] as usize..offsets[1] as usize)
                .map(|j| crate::bmesh::Corner {
                    vertex: out.corner_verts[j] as usize,
                    uv: Vec2::from_array(out.uvs.get(j).copied().unwrap_or_default()),
                })
                .collect(),
            material: out.material_indices.get(i).copied().unwrap_or_default() as u32,
            smooth: !out.sharp_face.get(i).copied().unwrap_or_default(),
        })
        .collect();
    Some(BmEdited {
        mesh: crate::bmesh::Mesh {
            positions: out.positions.iter().map(|&p| Vec3::from_array(p)).collect(),
            edges: out.edges.iter().map(|e| e.map(|v| v as usize)).collect(),
            faces,
            attrs,
        },
        region,
        edges,
        face_source,
        active: new_active,
        failed,
        selection,
    })
}
