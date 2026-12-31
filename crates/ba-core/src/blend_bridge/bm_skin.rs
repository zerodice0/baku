//! Blender 5.3 Skin modifier (`MOD_skin.cc`) on the BMesh pools: edge
//! subdivision by radius, frames, branch hulls (`bmo_hull.cc`), hole repair
//! through `weld_verts`, `extrude_discrete_faces` and `subdivide_edges`, in
//! Blender's element order.
use super::super::{BMesh, NIL, Mesh as PolygonMesh, V3, VertData, cross, face_normal, normalize, sub};
use super::{Editor, Flags, alive};
use crate::bmesh::hull_faces;
use ba_blend::mesh::{ATTR_FLOAT2, AttributeLayer, MeshDomain};
use glam::Vec3;

const TAG: u8 = 1;
const SELECT: u8 = 2;
const WELD_DEL: u8 = 4;
const WELD_COL: u8 = 8;
const IN_FACE: u8 = 16;
const EPS: f32 = f32::EPSILON;

/// `SkinModifierData`.
#[derive(Clone, Copy)]
pub(crate) struct SkinOptions {
    pub smooth_shade: bool,
    pub symmetry_axes: u8,
    pub branch_smoothing: f32,
}

// ---- Vector math as `BLI_math_vector`.

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn mul(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn neg(a: V3) -> V3 {
    [-a[0], -a[1], -a[2]]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn len_sq(a: V3, b: V3) -> f32 {
    let d = sub(a, b);
    dot(d, d)
}
fn dist(a: V3, b: V3) -> f32 {
    len_sq(a, b).sqrt()
}
fn unit(mut v: V3) -> V3 {
    normalize(&mut v);
    v
}
fn lerp(a: V3, b: V3, t: f32) -> V3 {
    let s = 1. - t;
    [s * a[0] + t * b[0], s * a[1] + t * b[1], s * a[2] + t * b[2]]
}
fn average4(p: [V3; 4]) -> V3 {
    [0, 1, 2].map(|i| (p[0][i] + p[1][i] + p[2][i] + p[3][i]) * 0.25)
}
fn normal_quad(p: [V3; 4]) -> V3 {
    unit(cross(sub(p[0], p[2]), sub(p[1], p[3])))
}
fn saasin(v: f32) -> f32 {
    v.clamp(-1., 1.).asin()
}
fn angle_normalized(a: V3, b: V3) -> f32 {
    if dot(a, b) >= 0. {
        2. * saasin(dist(a, b) / 2.)
    } else {
        std::f32::consts::PI - 2. * saasin(dist(a, neg(b)) / 2.)
    }
}
fn rotate(p: V3, axis: V3, angle: f32) -> V3 {
    let (c, s) = (angle.cos(), angle.sin());
    let k = 1. - c;
    let [x, y, z] = axis;
    [
        (c + k * x * x) * p[0] + (k * x * y - z * s) * p[1] + (k * x * z + y * s) * p[2],
        (k * x * y + z * s) * p[0] + (c + k * y * y) * p[1] + (k * y * z - x * s) * p[2],
        (k * x * z - y * s) * p[0] + (k * y * z + x * s) * p[1] + (c + k * z * z) * p[2],
    ]
}

// ---- Input subdivision.

struct Base {
    co: Vec<V3>,
    edges: Vec<[usize; 2]>,
    radius: Vec<[f32; 2]>,
    root: Vec<bool>,
    weights: Vec<Vec<(u32, f32)>>,
}

fn half(r: [f32; 2]) -> f32 {
    (r[0] + r[1]) * 0.5
}

fn subdivide_base(src: &PolygonMesh, radius: &[[f32; 2]], root: Vec<bool>, loose: &[bool]) -> Option<Base> {
    let n = src.positions.len();
    let mut degree = vec![0u32; n];
    for &[a, b] in &src.edges {
        *degree.get_mut(a as usize)? += 1;
        *degree.get_mut(b as usize)? += 1;
    }
    let mut out = Base {
        co: src.positions.to_vec(),
        edges: Vec::with_capacity(src.edges.len()),
        radius: radius.to_vec(),
        root,
        weights: src.weights.iter().map(<[_]>::to_vec).collect(),
    };
    let weighted = !src.weights.is_empty();
    for &[a, b] in &src.edges {
        let (a, b) = (a as usize, b as usize);
        let (branch_a, branch_b) = (degree[a] > 2, degree[b] > 2);
        let cuts = if (branch_a && loose[a]) || (branch_b && loose[b]) {
            if branch_a && branch_b { 2 } else { 0 }
        } else {
            let avg = half(radius[a]) + half(radius[b]);
            let mut cuts = if avg != 0. {
                let count = dist(src.positions[a], src.positions[b]) / avg;
                if count < 128. { count as usize } else { 128 }
            } else {
                0
            };
            if cuts < 2 && branch_a && branch_b {
                cuts = 2;
            }
            cuts
        };
        let ratio = half(radius[b]) / half(radius[a]);
        let ratio = if ratio.is_finite() { (ratio + 1.) / 2. } else { 1. };
        let mut from = a;
        for j in 0..cuts {
            let t = ((j + 1) as f32 / (cuts + 1) as f32).powf(ratio);
            let v = out.co.len();
            out.co.push(lerp(src.positions[a], src.positions[b], t));
            let s = 1. - t;
            out.radius.push([s * radius[a][0] + t * radius[b][0], s * radius[a][1] + t * radius[b][1]]);
            out.root.push(false);
            if weighted {
                // Only groups both ends use.
                out.weights.push(src.weights[a].iter().filter_map(|&(group, w1)| {
                    let w2 = src.weights[b].iter().find(|g| g.0 == group)?.1;
                    let weight = t * w2 + (1. - t) * w1;
                    (weight > 0.).then_some((group, weight))
                }).collect());
            }
            out.edges.push([from, v]);
            from = v;
        }
        out.edges.push([from, b]);
    }
    Some(out)
}

// ---- Edge matrices and node frames.

#[derive(Clone, Copy, Default)]
struct EdgeMat {
    mat: [V3; 3],
    origin: usize,
}

fn calc_edge_mat(a: V3, b: V3) -> [V3; 3] {
    let x = unit(sub(b, a));
    let up = [0., 0., 1.];
    let d = dot(x, up);
    if d > -1. + EPS && d < 1. - EPS {
        let y = unit(cross(up, x));
        [x, y, unit(cross(x, y))]
    } else {
        [x, [1., 0., 0.], [0., 1., 0.]]
    }
}

fn other_end(edge: [usize; 2], v: usize) -> usize {
    if edge[0] == v { edge[1] } else { edge[0] }
}

fn build_edge_mats(base: &Base, emap: &[Vec<usize>]) -> Vec<EdgeMat> {
    let mut emat = vec![EdgeMat::default(); base.edges.len()];
    let mut visited = vec![false; base.edges.len()];
    // (parent matrix, parent vertex, edge)
    let mut stack: Vec<([V3; 3], usize, usize)> = Vec::new();
    for v in 0..base.co.len() {
        if base.root[v] {
            if let Some(&first) = emap[v].first() {
                let mat = calc_edge_mat(base.co[v], base.co[other_end(base.edges[first], v)]);
                stack.extend(emap[v].iter().map(|&e| (mat, v, e)));
            } else if base.edges.is_empty() {
                break;
            }
        }
    }
    while let Some((parent, parent_v, e)) = stack.pop() {
        if std::mem::replace(&mut visited[e], true) {
            continue;
        }
        let v = other_end(base.edges[e], parent_v);
        let mat = if emap[parent_v].len() > 2 || base.root[parent_v] {
            calc_edge_mat(base.co[parent_v], base.co[v])
        } else {
            let x = unit(sub(base.co[v], base.co[parent_v]));
            let angle = angle_normalized(parent[0], x);
            let axis = unit(cross(parent[0], x));
            [x, rotate(parent[1], axis, angle), rotate(parent[2], axis, angle)]
        };
        emat[e] = EdgeMat { mat, origin: parent_v };
        stack.extend(emap[v].iter().map(|&next| (mat, v, next)));
    }
    emat
}

#[derive(Clone, Copy)]
struct Frame {
    verts: [u32; 4],
    co: [V3; 4],
    /// (frame, corner) this corner shares its vertex with.
    merge: [Option<(usize, usize)>; 4],
    is_target: [bool; 4],
    inside_hull: [bool; 4],
    detached: bool,
}

impl Default for Frame {
    fn default() -> Self {
        Self {
            verts: [NIL; 4],
            co: [[0.; 3]; 4],
            merge: [None; 4],
            is_target: [false; 4],
            inside_hull: [false; 4],
            detached: false,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Node {
    count: usize,
    cap_start: bool,
    cap_end: bool,
    seam: bool,
    flip: bool,
    seam_edges: [usize; 2],
}

fn create_frame(co: V3, radius: [f32; 2], mat: [V3; 3], offset: f32) -> Frame {
    let ry = mul(mat[1], radius[0]);
    let rz = mul(mat[2], radius[1]);
    let shift = mul(mat[0], offset);
    Frame {
        co: [
            add(sub(add(co, ry), rz), shift),
            add(sub(sub(co, ry), rz), shift),
            add(add(sub(co, ry), rz), shift),
            add(add(add(co, ry), rz), shift),
        ],
        ..Default::default()
    }
}

/// Frames of node `v` are `frames[2 * v]` and `frames[2 * v + 1]`.
fn build_frames(base: &Base, emap: &[Vec<usize>], emat: &[EdgeMat]) -> (Vec<Node>, Vec<Frame>) {
    let n = base.co.len();
    let mut nodes = vec![Node::default(); n];
    let mut frames = vec![Frame::default(); n * 2];
    // Edge matrix of `e` with X pointing out of `v`.
    let outward = |e: usize, v: usize| {
        let mut mat = emat[e].mat;
        if emat[e].origin != v {
            mat[0] = neg(mat[0]);
        }
        mat
    };
    for v in 0..n {
        let node = &mut nodes[v];
        let (co, radius) = (base.co[v], base.radius[v]);
        match emap[v].as_slice() {
            [] => {
                let mat = [[0., 0., 1.], [1., 0., 0.], [0., 1., 0.]];
                let avg = half(radius);
                node.count = 2;
                node.cap_start = true;
                node.cap_end = true;
                frames[2 * v] = create_frame(co, radius, mat, avg);
                frames[2 * v + 1] = create_frame(co, radius, mat, -avg);
            }
            &[e] => {
                let mat = outward(e, v);
                node.count = 1;
                node.cap_start = true;
                let frame = create_frame(co, radius, mat, 0.);
                node.flip = dot(mat[0], normal_quad(frame.co)) < 0.;
                frames[2 * v] = frame;
            }
            &[first, second] => {
                let (e1, e2) = (emat[first], emat[second]);
                let through = if e1.origin != v && e2.origin == v {
                    Some((e1.mat, e2.mat))
                } else if e1.origin == v && e2.origin != v {
                    Some((e2.mat, e1.mat))
                } else {
                    None
                };
                if let Some((incoming, outgoing)) = through {
                    let angle = angle_normalized(incoming[0], outgoing[0]) / 2.;
                    let axis = unit(cross(incoming[0], outgoing[0]));
                    let mat = [incoming[0], rotate(incoming[1], axis, angle), rotate(incoming[2], axis, angle)];
                    node.count = 1;
                    frames[2 * v] = create_frame(co, radius, mat, 0.);
                } else {
                    // Two frames avoid twisting; they are hulled to the neighbours.
                    let avg = half(radius);
                    node.count = 2;
                    node.seam = true;
                    node.seam_edges = [first, second];
                    frames[2 * v] = create_frame(co, radius, outward(first, v), avg);
                    frames[2 * v + 1] = create_frame(co, radius, outward(second, v), avg);
                }
            }
            _ => {}
        }
    }
    (nodes, frames)
}

/// The first frame of every framed neighbour of a branch node.
fn hull_frames(v: usize, base: &Base, emap: &[Vec<usize>], nodes: &[Node]) -> Vec<usize> {
    emap[v].iter().filter_map(|&e| {
        let other = other_end(base.edges[e], v);
        (nodes[other].count != 0).then_some(2 * other)
    }).collect()
}

fn frame_len(frame: &Frame) -> f32 {
    (dist(frame.co[0], frame.co[1]) + dist(frame.co[1], frame.co[2])) * 0.5
}

fn merge_frame_corners(ids: &[usize], frames: &mut [Frame]) {
    for (i, &a) in ids.iter().enumerate() {
        let side_a = frame_len(&frames[a]);
        for j in 0..4 {
            if frames[a].merge[j].is_some() {
                continue;
            }
            for &b in &ids[i + 1..] {
                let threshold = side_a.min(frame_len(&frames[b])) / 2.;
                for l in 0..4 {
                    if frames[b].merge[l].is_some() || frames[b].is_target[l] {
                        continue;
                    }
                    let (p, q) = (frames[a].co[j], frames[b].co[l]);
                    if dist(p, q) < threshold {
                        let mid = mul(add(p, q), 0.5);
                        frames[a].co[j] = mid;
                        frames[b].co[l] = mid;
                        frames[b].merge[l] = Some((a, j));
                        frames[a].is_target[j] = true;
                        break;
                    }
                }
            }
        }
    }
}

/// Minimal `BLI_heapsimple`: equal keys do not move on insertion.
#[derive(Default)]
struct HeapSimple(Vec<(f32, u32)>);
impl HeapSimple {
    fn insert(&mut self, value: f32, item: u32) {
        let mut i = self.0.len();
        self.0.push((value, item));
        while i > 0 {
            let p = (i - 1) / 2;
            if value >= self.0[p].0 {
                break;
            }
            self.0[i] = self.0[p];
            i = p;
        }
        self.0[i] = (value, item);
    }

    fn pop(&mut self) -> Option<u32> {
        let &(_, top) = self.0.first()?;
        let last = self.0.pop()?;
        let size = self.0.len();
        if size > 0 {
            let mut i = 0;
            loop {
                let l = 2 * i + 1;
                let r = l + 1;
                let mut smallest = i;
                let mut value = last.0;
                if l < size && self.0[l].0 < value {
                    smallest = l;
                    value = self.0[l].0;
                }
                if r < size && self.0[r].0 < value {
                    smallest = r;
                }
                if smallest == i {
                    break;
                }
                self.0[i] = self.0[smallest];
                i = smallest;
            }
            self.0[i] = last;
        }
        Some(top)
    }
}

fn isect_ray_tri(origin: V3, dir: V3, v0: V3, v1: V3, v2: V3) -> Option<f32> {
    let (e1, e2) = (sub(v1, v0), sub(v2, v0));
    let p = cross(dir, e2);
    let a = dot(e1, p);
    if a > -0.000_000_01 && a < 0.000_000_01 {
        return None;
    }
    let f = 1. / a;
    let s = sub(origin, v0);
    let u = f * dot(s, p);
    if !(0. ..=1.).contains(&u) {
        return None;
    }
    let q = cross(s, e1);
    let v = f * dot(dir, q);
    if v < 0. || u + v > 1. {
        return None;
    }
    let lambda = f * dot(e2, q);
    (lambda >= 0.).then_some(lambda)
}

fn is_quad_convex(quad: [V3; 4]) -> bool {
    let plane = cross(sub(quad[0], quad[2]), sub(quad[1], quad[3]));
    let plane_sq = dot(plane, plane);
    if plane_sq < 1e-8 * 1e-8 {
        return false;
    }
    let projected = quad.map(|p| sub(p, mul(plane, dot(p, plane) / plane_sq)));
    let dirs: [V3; 4] = std::array::from_fn(|i| sub(projected[i], projected[(i + 3) % 4]));
    (0..4).all(|i| dot(plane, cross(dirs[i], dirs[(i + 1) % 4])) > 0.)
}

/// Eight possible bridges between two quads; the shortest total edge length.
fn bridge_order(a: [V3; 4], b: [V3; 4]) -> [usize; 4] {
    let mut best = [0, 1, 2, 3];
    let mut shortest = f32::MAX;
    for i in 0..8 {
        let order: [usize; 4] = std::array::from_fn(|j| {
            if i < 4 { (j + i) % 4 } else { 3 - ((j + i - 4) % 4) }
        });
        let length: f32 = (0..4).map(|j| len_sq(a[j], b[order[j]])).sum();
        if length < shortest {
            shortest = length;
            best = order;
        }
    }
    best
}

fn set_bit(flags: &mut Flags, i: u32, mask: u8, on: bool) {
    if on { flags.set(i, mask) } else { flags.unset(i, mask) }
}

fn clear_all(flags: &mut Flags, mask: u8) {
    for byte in &mut flags.0 {
        *byte &= !mask;
    }
}

struct Skin {
    ed: Editor,
    options: SkinOptions,
    weighted: bool,
}

impl Skin {
    fn vert_new(&mut self, co: V3, example: u32) -> u32 {
        let v = self.ed.bm.vert_create(co, example);
        self.ed.v.reset(v);
        v
    }

    fn set_weights(&mut self, v: u32, weights: &[(u32, f32)]) {
        let data = &mut self.ed.bm.vert_data;
        if data.len() <= v as usize {
            data.resize_with(v as usize + 1, VertData::default);
        }
        data[v as usize].weights = weights.to_vec();
    }

    fn edge_ensure(&mut self, a: u32, b: u32) -> u32 {
        let mut e = self.ed.bm.edge_exists(a, b);
        if e == NIL {
            e = self.ed.bm.edge_create(a, b);
            self.ed.e.reset(e);
        }
        e
    }

    fn face_new(&mut self, verts: &[u32], edges: &[u32]) -> u32 {
        let f = self.ed.bm.face_create(verts, edges);
        self.ed.f.reset(f);
        f
    }

    /// `BM_face_exists`.
    fn face_find(&self, verts: &[u32]) -> Option<u32> {
        let ed = &self.ed;
        let v0 = verts[0];
        for e in ed.bm.edges_of_vert(v0) {
            for l in ed.bm.loops_of_edge(e) {
                let f = ed.loop_face(l);
                if ed.loop_vert(l) != v0 || ed.face_len(f) as usize != verts.len() {
                    continue;
                }
                let forward = if ed.loop_vert(ed.next(l)) == verts[1] {
                    true
                } else if ed.loop_vert(ed.prev(l)) == verts[1] {
                    false
                } else {
                    continue;
                };
                let step = |l| if forward { ed.next(l) } else { ed.prev(l) };
                let mut walk = step(step(l));
                if verts[2..].iter().all(|&v| {
                    let same = ed.loop_vert(walk) == v;
                    walk = step(walk);
                    same
                }) {
                    return Some(f);
                }
            }
        }
        None
    }

    /// `BM_edges_from_verts_ensure`.
    fn edges_ensure(&mut self, verts: &[u32]) -> Vec<u32> {
        let len = verts.len();
        let mut edges = vec![NIL; len];
        let mut prev = len - 1;
        for i in 0..len {
            edges[prev] = self.edge_ensure(verts[prev], verts[i]);
            prev = i;
        }
        edges
    }

    fn update_normal(&mut self, f: u32) {
        let co: Vec<V3> = self.ed.face_verts(f).iter().map(|&v| self.ed.co(v)).collect();
        self.ed.bm.faces.items[f as usize].no = face_normal(&co);
    }

    /// `add_poly`.
    fn add_poly(&mut self, verts: &[u32]) {
        // Repeated corners cannot make a BMesh face.
        if verts.iter().enumerate().any(|(i, v)| verts[..i].contains(v)) {
            return;
        }
        let edges = self.edges_ensure(verts);
        let f = self.face_find(verts).unwrap_or_else(|| self.face_new(verts, &edges));
        self.update_normal(f);
        if self.options.smooth_shade {
            self.ed.bm.faces.items[f as usize].smooth = true;
        }
        self.ed.bm.faces.items[f as usize].mat = 0;
    }

    fn connect_frames(&mut self, a: [u32; 4], b: [u32; 4]) {
        let q = [
            [b[0], b[1], a[1], a[0]],
            [b[1], b[2], a[2], a[1]],
            [b[2], b[3], a[3], a[2]],
            [b[3], b[0], a[0], a[3]],
        ];
        let co: [[V3; 4]; 4] = q.map(|quad| quad.map(|v| self.ed.co(v)));
        let sides = co.map(average4);
        let centre = average4(sides);
        let facing: f32 = (0..4).map(|i| dot(normal_quad(co[i]), sub(centre, sides[i]))).sum();
        for mut quad in q {
            if facing > 0. {
                quad.reverse();
            }
            self.add_poly(&quad);
        }
    }

    /// `BM_face_select_set(true)`.
    fn select_face(&mut self, f: u32) {
        self.ed.f.set(f, SELECT);
        for l in self.ed.bm.loops_of_face(f) {
            self.ed.v.set(self.ed.loop_vert(l), SELECT);
            self.ed.e.set(self.ed.loop_edge(l), SELECT);
        }
    }

    fn delete_tagged(&mut self) {
        let faces: Vec<u32> = alive(&self.ed.bm.faces).filter(|&f| self.ed.f.test(f, TAG)).collect();
        for f in faces {
            self.ed.bm.face_kill(f);
        }
        let edges: Vec<u32> = alive(&self.ed.bm.edges).filter(|&e| self.ed.e.test(e, TAG)).collect();
        for e in edges {
            self.ed.bm.edge_kill(e);
        }
    }

    /// `build_hull`: the convex hull of the frame vertices, opened where the
    /// frames are.
    fn build_hull(&mut self, ids: &[usize], frames: &mut [Frame]) {
        clear_all(&mut self.ed.v, TAG);
        for &id in ids {
            for v in frames[id].verts {
                self.ed.v.set(v, TAG);
            }
        }
        clear_all(&mut self.ed.v, SELECT);
        clear_all(&mut self.ed.e, SELECT);
        clear_all(&mut self.ed.f, SELECT);
        let input: Vec<u32> = alive(&self.ed.bm.verts).filter(|&v| self.ed.v.test(v, TAG)).collect();
        if input.len() < 3 {
            return;
        }
        let points: Vec<Vec3> = input.iter().map(|&v| Vec3::from_array(self.ed.co(v))).collect();
        let mut triangles = Vec::new();
        for face in hull_faces(&points) {
            for j in 2..face.len() {
                triangles.push([input[face[0]], input[face[j - 1]], input[face[j]]]);
            }
        }
        let mut out_faces = Vec::new();
        let mut out_edges = Vec::new();
        for tri in &triangles {
            let edges = [
                self.edge_ensure(tri[0], tri[1]),
                self.edge_ensure(tri[1], tri[2]),
                self.edge_ensure(tri[2], tri[0]),
            ];
            let f = self.face_find(tri).unwrap_or_else(|| self.face_new(tri, &edges));
            self.select_face(f);
            out_faces.push(f);
            out_edges.extend(edges);
        }
        for &f in &out_faces {
            self.update_normal(f);
            let face = &mut self.ed.bm.faces.items[f as usize];
            if self.options.smooth_shade {
                face.smooth = true;
            }
            face.mat = 0;
        }

        // Frame vertices the hull does not use, in vertex order.
        let used: std::collections::HashSet<u32> = triangles.iter().flatten().copied().collect();
        for &v in input.iter().filter(|v| !used.contains(v)) {
            for &id in ids {
                let frame = &mut frames[id];
                if !frame.detached && let Some(j) = frame.verts.iter().position(|&c| c == v) {
                    frame.inside_hull[j] = true;
                    frame.detached = true;
                }
            }
        }
        for &id in ids {
            let frame = &mut frames[id];
            if !frame.detached && (0..4).any(|j| self.ed.bm.edge_exists(frame.verts[j], frame.verts[(j + 1) % 4]) == NIL) {
                frame.detached = true;
            }
        }

        // Open the frames: remove the two triangles that fill each.
        clear_all(&mut self.ed.v, TAG);
        clear_all(&mut self.ed.e, TAG);
        clear_all(&mut self.ed.f, TAG);
        for &id in ids {
            let frame = &mut frames[id];
            if frame.detached {
                continue;
            }
            let [a, b, c, d] = frame.verts;
            let mut diagonal = self.ed.bm.edge_exists(a, c);
            if diagonal == NIL {
                diagonal = self.ed.bm.edge_exists(b, d);
            }
            match (diagonal != NIL).then(|| self.ed.face_pair(diagonal)).flatten() {
                Some(fill) => fill.into_iter().for_each(|f| self.ed.f.set(f, TAG)),
                None => frame.detached = true,
            }
        }
        for e in out_edges {
            let wire = self.ed.bm.loops_of_edge(e).iter().all(|&l| self.ed.f.test(self.ed.loop_face(l), TAG));
            if wire {
                self.ed.e.set(e, TAG);
            }
        }
        self.delete_tagged();
    }

    fn face_area(&self, f: u32) -> f32 {
        let verts = self.ed.face_verts(f);
        let mut n = [0.0f32; 3];
        for (i, &v) in verts.iter().enumerate() {
            let p = self.ed.co(v);
            let c = self.ed.co(verts[(i + 1) % verts.len()]);
            n[0] += (p[1] - c[1]) * (p[2] + c[2]);
            n[1] += (p[2] - c[2]) * (p[0] + c[0]);
            n[2] += (p[0] - c[0]) * (p[1] + c[1]);
        }
        dot(n, n).sqrt() * 0.5
    }

    fn quad_from_tris(&self, e: u32, adj: [u32; 2]) -> [u32; 4] {
        let tri = adj.map(|f| self.ed.face_verts(f));
        let opposite = tri[1].iter().copied().find(|v| !tri[0].contains(v)).unwrap_or(tri[1][0]);
        let ends = self.ed.bm.edges.items[e as usize].v;
        let mut quad = [NIL; 4];
        let mut j = 0;
        for i in 0..3 {
            quad[j] = tri[0][i];
            if ends.contains(&tri[0][i]) && ends.contains(&tri[0][(i + 1) % 3]) {
                j += 1;
                quad[j] = opposite;
            }
            j += 1;
        }
        quad
    }

    fn quad_crosses_symmetry(&self, quad: [V3; 4]) -> bool {
        (0..3).any(|axis| {
            self.options.symmetry_axes & (1 << axis) != 0
                && quad.iter().any(|p| p[axis] < 0.)
                && quad.iter().any(|p| p[axis] > 0.)
        })
    }

    fn quad_is_symmetric(&self, quad: [V3; 4]) -> bool {
        let threshold = 0.0001f32 * 0.0001;
        (0..3).any(|axis| {
            if self.options.symmetry_axes & (1 << axis) == 0 {
                return false;
            }
            let mirrored = |mut p: V3| {
                p[axis] = -p[axis];
                p
            };
            let a = mirrored(quad[0]);
            if len_sq(a, quad[1]) < threshold {
                len_sq(mirrored(quad[2]), quad[3]) < threshold
            } else if len_sq(a, quad[3]) < threshold {
                len_sq(mirrored(quad[2]), quad[1]) < threshold
            } else {
                false
            }
        })
    }

    /// `BM_face_share_face_check`.
    fn share_face(&self, a: u32, b: u32) -> bool {
        let ed = &self.ed;
        ed.bm.loops_of_face(a).into_iter().any(|l| {
            ed.bm.loops_of_edge(ed.loop_edge(l)).into_iter().any(|r| {
                let f = ed.loop_face(r);
                f != a && f != b && ed.bm.loops_of_face(f).into_iter().any(|x| {
                    ed.bm.loops_of_edge(ed.loop_edge(x)).iter().any(|&y| ed.loop_face(y) == b)
                })
            })
        })
    }

    fn merge_triangles(&mut self) {
        clear_all(&mut self.ed.e, TAG);
        clear_all(&mut self.ed.f, TAG);
        let mut heap = HeapSimple::default();
        for e in alive(&self.ed.bm.edges) {
            let Some(adj) = self.ed.face_pair(e) else { continue };
            if adj.iter().any(|&f| self.ed.face_len(f) != 3) {
                continue;
            }
            let quad = self.quad_from_tris(e, adj).map(|v| self.ed.co(v));
            let normals = adj.map(|f| self.ed.bm.faces.items[f as usize].no);
            let mut score = (self.face_area(adj[0]) + self.face_area(adj[1])) * dot(normals[0], normals[1]);
            if self.quad_crosses_symmetry(quad) {
                if self.quad_is_symmetric(quad) {
                    score *= 10.;
                } else {
                    continue;
                }
            }
            if is_quad_convex(quad) {
                heap.insert(-score, e);
            }
        }
        while let Some(e) = heap.pop() {
            let Some(adj) = self.ed.face_pair(e) else { continue };
            if !self.ed.f.test(adj[0], TAG) && !self.ed.f.test(adj[1], TAG) && !self.share_face(adj[0], adj[1]) {
                let quad = self.quad_from_tris(e, adj);
                self.add_poly(&quad);
                self.ed.f.set(adj[0], TAG);
                self.ed.f.set(adj[1], TAG);
                self.ed.e.set(e, TAG);
            }
        }
        self.delete_tagged();
    }

    fn vert_in_face(&self, v: u32, f: u32) -> bool {
        self.ed.bm.face_vert_share_loop(f, v) != NIL
    }

    fn merge_flags(&mut self, v: bool, a: u32, b: u32) {
        let flags = if v { &mut self.ed.v } else { &mut self.ed.e };
        let merged = flags.test(a, SELECT) || flags.test(b, SELECT);
        set_bit(flags, a, SELECT, merged);
        set_bit(flags, b, SELECT, merged);
        let merged = flags.test(a, TAG) || flags.test(b, TAG);
        set_bit(flags, a, TAG, merged);
        set_bit(flags, b, TAG, merged);
    }

    /// `remdoubles_splitface`: split faces whose own corners are welded.
    fn split_welded(&mut self, f: u32, map: &[(u32, u32)]) {
        let found = self.ed.bm.loops_of_face(f).into_iter().find_map(|l| {
            let v = self.ed.loop_vert(l);
            let target = map.iter().find(|m| m.0 == v)?.1;
            let other = self.ed.bm.face_vert_share_loop(f, target);
            (other != NIL && other != l && self.ed.next(l) != other && self.ed.prev(l) != other)
                .then_some((l, other))
        });
        let Some((a, b)) = found else { return };
        let (new, l) = self.ed.bm.face_split(f, a, b);
        self.ed.f.reset(new);
        self.ed.e.reset(self.ed.loop_edge(l));
        self.split_welded(f, map);
        self.split_welded(new, map);
    }

    /// `remdoubles_createface`: the welded face, and whether it is new.
    fn welded_face(&mut self, f: u32, map: &[(u32, u32)]) -> Option<(u32, bool)> {
        let loops = self.ed.bm.loops_of_face(f);
        let target = |v: u32, ed: &Editor| {
            if ed.v.test(v, WELD_DEL) {
                (map.iter().find(|m| m.0 == v).map_or(v, |m| m.1), true)
            } else {
                (v, false)
            }
        };
        let (mut verts, mut edges) = (Vec::new(), Vec::new());
        let (mut v_curr, mut del_curr) = target(self.ed.loop_vert(loops[0]), &self.ed);
        let mut ok = true;
        for (i, &l) in loops.iter().enumerate() {
            let (v_next, del_next) = target(self.ed.loop_vert(loops[(i + 1) % loops.len()]), &self.ed);
            let e = if !del_curr && !del_next {
                self.ed.loop_edge(l)
            } else if v_curr == v_next {
                NIL
            } else {
                self.ed.bm.edge_exists(v_curr, v_next)
            };
            if e != NIL {
                if self.ed.v.test(v_curr, IN_FACE) {
                    ok = false;
                    break;
                }
                self.ed.v.set(v_curr, IN_FACE);
                edges.push(e);
                verts.push(v_curr);
            }
            (v_curr, del_curr) = (v_next, del_next);
        }
        for &v in &verts {
            self.ed.v.unset(v, IN_FACE);
        }
        if !ok || edges.len() < 3 {
            return None;
        }
        if let Some(existing) = self.face_find(&verts) {
            return Some((existing, false));
        }
        let new = self.face_new(&verts, &edges);
        self.ed.face_copy_data(new, f);
        Some((new, true))
    }

    /// `bmo_weld_verts_exec` for a `(vertex, target)` map.
    fn weld(&mut self, map: &[(u32, u32)]) {
        let verts: Vec<u32> = alive(&self.ed.bm.verts).collect();
        for v in verts {
            if let Some(&(_, target)) = map.iter().find(|m| m.0 == v) {
                self.ed.v.set(v, WELD_DEL);
                self.merge_flags(true, v, target);
            }
        }
        let mut f = 0;
        while (f as usize) < self.ed.bm.faces.len() {
            if self.ed.bm.faces.alive[f as usize] {
                self.split_welded(f, map);
            }
            f += 1;
        }
        let mut e = 0;
        while (e as usize) < self.ed.bm.edges.len() {
            if self.ed.bm.edges.alive[e as usize] {
                let ends = self.ed.bm.edges.items[e as usize].v;
                let deleted = ends.map(|v| self.ed.v.test(v, WELD_DEL));
                if deleted[0] || deleted[1] {
                    let [a, b] = ends.map(|v| map.iter().find(|m| m.0 == v).map_or(v, |m| m.1));
                    if a == b {
                        self.ed.e.set(e, WELD_COL);
                    } else {
                        let new = self.edge_ensure(a, b);
                        self.merge_flags(false, new, e);
                        let smooth = self.ed.bm.edges.items[new as usize].smooth
                            || self.ed.bm.edges.items[e as usize].smooth;
                        self.ed.bm.edges.items[new as usize].smooth = smooth;
                    }
                    self.ed.e.set(e, WELD_DEL);
                }
            }
            e += 1;
        }
        let mut f = 0;
        while (f as usize) < self.ed.bm.faces.len() {
            if self.ed.bm.faces.alive[f as usize] {
                let loops = self.ed.bm.loops_of_face(f);
                let touched = loops.iter().any(|&l| self.ed.v.test(self.ed.loop_vert(l), WELD_DEL));
                let collapsed = loops.iter().filter(|&&l| self.ed.e.test(self.ed.loop_edge(l), WELD_COL)).count();
                if touched {
                    self.ed.f.set(f, WELD_DEL);
                    if loops.len() - collapsed >= 3 {
                        match self.welded_face(f, map) {
                            Some((new, true)) => {
                                // `bmesh_face_swap_data`: `f` keeps its slot.
                                for l in self.ed.bm.loops_of_face(f) {
                                    self.ed.bm.loops.items[l as usize].f = new;
                                }
                                for l in self.ed.bm.loops_of_face(new) {
                                    self.ed.bm.loops.items[l as usize].f = f;
                                }
                                self.ed.bm.faces.items.swap(f as usize, new as usize);
                                let (a, b) = (self.ed.f.byte(f), self.ed.f.byte(new));
                                self.ed.f.put(f, b & !WELD_DEL);
                                self.ed.f.put(new, a);
                                self.ed.bm.face_kill(new);
                            }
                            Some((existing, false)) => {
                                if self.ed.f.test(f, SELECT) || self.ed.f.test(existing, SELECT) {
                                    self.ed.f.set(f, SELECT);
                                    self.ed.f.set(existing, SELECT);
                                }
                                let smooth = self.ed.bm.faces.items[f as usize].smooth
                                    || self.ed.bm.faces.items[existing as usize].smooth;
                                self.ed.bm.faces.items[existing as usize].smooth = smooth;
                            }
                            None => {}
                        }
                    }
                }
            }
            f += 1;
        }
        let faces: Vec<u32> = alive(&self.ed.bm.faces).filter(|&f| self.ed.f.test(f, WELD_DEL)).collect();
        for f in faces {
            self.ed.bm.face_kill(f);
        }
        let edges: Vec<u32> = alive(&self.ed.bm.edges).filter(|&e| self.ed.e.test(e, WELD_DEL)).collect();
        for e in edges {
            self.ed.bm.edge_kill(e);
        }
        let verts: Vec<u32> = alive(&self.ed.bm.verts).filter(|&v| self.ed.v.test(v, WELD_DEL)).collect();
        for v in verts {
            self.ed.bm.vert_kill(v);
        }
        clear_all(&mut self.ed.v, WELD_DEL);
        clear_all(&mut self.ed.e, WELD_DEL | WELD_COL);
        clear_all(&mut self.ed.f, WELD_DEL);
    }

    /// The last loop with the shortest (or longest) edge, as
    /// `BM_face_find_shortest_loop` and `BM_face_find_longest_loop` pick it.
    fn extreme_edge(&self, f: u32, longest: bool) -> u32 {
        let loops = self.ed.bm.loops_of_face(f);
        let mut best = loops[0];
        let mut length = if longest { 0. } else { f32::MAX };
        for &l in &loops {
            let value = len_sq(self.ed.co(self.ed.loop_vert(l)), self.ed.co(self.ed.loop_vert(self.ed.next(l))));
            if if longest { value >= length } else { value <= length } {
                best = l;
                length = value;
            }
        }
        self.ed.loop_edge(best)
    }

    fn collapse_face_corners(&mut self, mut f: u32, corners: u32) -> u32 {
        let mut original: Vec<Option<u32>> = self.ed.face_verts(f).into_iter().map(Some).collect();
        while self.ed.face_len(f) > corners {
            let e = self.extreme_edge(f, false);
            let [safe, merge] = self.ed.bm.edges.items[e as usize].v;
            let mid = mul(add(self.ed.co(safe), self.ed.co(merge)), 0.5);
            self.ed.bm.verts.items[safe as usize].co = mid;
            self.weld(&[(merge, safe)]);
            let mut found = None;
            for l in self.ed.bm.loops_of_vert(safe) {
                let candidate = self.ed.loop_face(l);
                let mut wrong = false;
                for slot in &mut original {
                    if *slot == Some(merge) {
                        *slot = None;
                    } else if let Some(v) = *slot
                        && !self.vert_in_face(v, candidate)
                    {
                        wrong = true;
                        break;
                    }
                }
                if !wrong {
                    found = Some(candidate);
                    break;
                }
            }
            let Some(next) = found else { break };
            f = next;
        }
        f
    }

    /// The face a detached frame is merged into.
    fn hole_target(&self, frame: &Frame) -> Option<u32> {
        let co = frame.verts.map(|v| self.ed.co(v));
        let centre = mul(add(add(add(co[0], co[1]), co[2]), co[3]), 0.25);
        let normal = normal_quad([co[3], co[2], co[1], co[0]]);
        let (mut hit, mut hit_dist) = (None, f32::MAX);
        let (mut near, mut near_dist) = (None, f32::MAX);
        for f in alive(&self.ed.bm.faces) {
            let verts = self.ed.face_verts(f);
            let first = self.ed.co(verts[0]);
            let ray = (2..verts.len())
                .filter_map(|i| isect_ray_tri(centre, normal, first, self.ed.co(verts[i - 1]), self.ed.co(verts[i])))
                .fold(f32::MAX, f32::min);
            if ray < hit_dist {
                (hit, hit_dist) = (Some(f), ray);
            }
            let sum = verts.iter().fold([0.; 3], |sum, &v| add(sum, self.ed.co(v)));
            let distance = dist(centre, mul(sum, 1. / verts.len() as f32));
            if distance < near_dist {
                (near, near_dist) = (Some(f), distance);
            }
        }
        match hit {
            Some(f) if near_dist >= hit_dist / 2. => Some(f),
            _ => near,
        }
    }

    /// `extrude_discrete_faces` on one face.
    fn extrude_face(&mut self, f: u32) -> u32 {
        let loops = self.ed.bm.loops_of_face(f);
        let old_verts = self.ed.face_verts(f);
        let n = loops.len();
        let verts: Vec<u32> = old_verts.iter().map(|&v| self.vert_new(self.ed.co(v), v)).collect();
        let edges: Vec<u32> = (0..n).map(|i| {
            let old = self.ed.loop_edge(loops[i]);
            let e = self.ed.bm.edge_create(verts[(i + 1) % n], verts[i]);
            self.ed.e.reset(e);
            self.ed.bm.edges.items[e as usize].smooth = self.ed.bm.edges.items[old as usize].smooth;
            e
        }).collect();
        let new = self.face_new(&verts, &edges);
        self.ed.face_copy_data(new, f);
        for i in 0..n {
            let next = (i + 1) % n;
            let side = [old_verts[next], verts[next], verts[i], old_verts[i]];
            let edges = self.edges_ensure(&side);
            let face = self.face_new(&side, &edges);
            self.ed.face_copy_data(face, f);
        }
        self.ed.bm.face_kill(f);
        new
    }

    fn update_normals_around(&mut self, verts: [u32; 4]) {
        let faces: Vec<u32> = verts.iter()
            .flat_map(|&v| self.ed.bm.loops_of_vert(v))
            .map(|l| self.ed.loop_face(l))
            .collect();
        for f in faces {
            self.update_normal(f);
        }
    }

    /// `skin_fix_hole_no_good_verts`.
    fn fix_hole(&mut self, frame: [u32; 4], target: u32) {
        let mut face = self.extrude_face(target);
        let len = self.ed.face_len(face);
        if len == 3 {
            // Splitting the longest edge gives the four corners a bridge needs.
            let e = self.extreme_edge(face, true);
            let v = self.ed.vert(e, 0);
            let selected = self.ed.e.byte(e);
            let new_v = self.ed.split_edge(e, v, 0.5);
            for new_e in self.ed.bm.edges_of_vert(new_v) {
                if new_e != e {
                    self.ed.e.put(new_e, selected);
                }
            }
        } else if len > 4 {
            face = self.collapse_face_corners(face, 4);
        }
        if self.ed.face_len(face) != 4 {
            self.update_normals_around(frame);
            return;
        }
        let verts: [u32; 4] = std::array::from_fn(|i| self.ed.face_verts(face)[i]);
        let order = bridge_order(verts.map(|v| self.ed.co(v)), frame.map(|v| self.ed.co(v)));
        self.ed.bm.face_kill(face);
        let map: [(u32, u32); 4] = std::array::from_fn(|i| (verts[i], frame[order[i]]));
        self.weld(&map);
        self.update_normals_around(frame);
    }

    fn fix_hull_topology(&mut self, nodes: &[Node], frames: &mut [Frame]) {
        for (v, node) in nodes.iter().enumerate() {
            for k in 0..node.count {
                let id = 2 * v + k;
                if !frames[id].detached {
                    continue;
                }
                // Detach the attached corners as well.
                for j in 0..4 {
                    if !frames[id].inside_hull[j] {
                        let old = frames[id].verts[j];
                        frames[id].verts[j] = self.vert_new(self.ed.co(old), old);
                    }
                }
                if let Some(target) = self.hole_target(&frames[id]) {
                    self.fix_hole(frames[id].verts, target);
                }
            }
        }
    }

    fn smooth_hulls(&mut self, nodes: &[Node], frames: &[Frame]) {
        if self.options.branch_smoothing == 0. {
            return;
        }
        clear_all(&mut self.ed.v, TAG);
        for (v, node) in nodes.iter().enumerate() {
            for frame in &frames[2 * v..2 * v + node.count] {
                for c in frame.verts {
                    self.ed.v.set(c, TAG);
                }
            }
        }
        let original: Vec<V3> = self.ed.bm.verts.items.iter().map(|v| v.co).collect();
        let verts: Vec<u32> = alive(&self.ed.bm.verts).collect();
        for v in verts {
            let mut weight = self.options.branch_smoothing;
            if self.ed.v.test(v, TAG) {
                weight *= 0.5;
            }
            let disk = self.ed.bm.edges_of_vert(v);
            if disk.is_empty() {
                continue;
            }
            let co = self.ed.co(v);
            let sum = disk.iter().fold(co, |sum, &e| add(sum, original[self.ed.bm.edge_other_vert(e, v) as usize]));
            let avg = mul(sum, 1. / (disk.len() + 1) as f32);
            self.ed.bm.verts.items[v as usize].co = lerp(co, avg, weight);
        }
        let faces: Vec<u32> = alive(&self.ed.bm.faces).collect();
        for f in faces {
            self.update_normal(f);
        }
    }

    fn end_nodes(&mut self, nodes: &[Node], frames: &[Frame]) {
        for (v, node) in nodes.iter().enumerate() {
            let (first, second) = (frames[2 * v].verts, frames[2 * v + 1].verts);
            if node.seam {
                let order = bridge_order(first.map(|c| self.ed.co(c)), second.map(|c| self.ed.co(c)));
                self.connect_frames(first, order.map(|i| second[i]));
            } else if node.count == 2 {
                self.connect_frames(first, second);
            }
            if node.cap_start {
                let mut cap = first;
                if !node.flip {
                    cap.reverse();
                }
                self.add_poly(&cap);
            }
            if node.cap_end {
                self.add_poly(&second);
            }
        }
    }

    fn connections(&mut self, base: &Base, nodes: &[Node], frames: &[Frame]) {
        for (e, &[a, b]) in base.edges.iter().enumerate() {
            let (na, nb) = (&nodes[a], &nodes[b]);
            if na.count == 0 || nb.count == 0 {
                continue;
            }
            if na.seam || nb.seam {
                let pick = |v: usize, node: &Node| 2 * v + usize::from(node.seam && e != node.seam_edges[0]);
                let (fa, fb) = (frames[pick(a, na)].verts, frames[pick(b, nb)].verts);
                let order = bridge_order(fa.map(|c| self.ed.co(c)), fb.map(|c| self.ed.co(c)));
                self.connect_frames(fa, order.map(|i| fb[i]));
            } else {
                self.connect_frames(frames[2 * a].verts, frames[2 * b].verts);
            }
        }
    }

    fn finish(self, src: &PolygonMesh) -> PolygonMesh {
        let mut out = self.ed.bm.to_mesh(src, &[]);
        out.vertex_groups.clone_from(&src.vertex_groups);
        if self.weighted {
            out.weights = alive(&self.ed.bm.verts)
                .map(|v| self.ed.bm.vert_data.get(v as usize).map(|d| d.weights.clone()).unwrap_or_default())
                .collect();
        }
        if out.sharp_face.iter().all(|&sharp| !sharp) {
            out.sharp_face.clear();
        }
        let selected = [
            (".select_vert", MeshDomain::Point, alive(&self.ed.bm.verts).map(|v| self.ed.v.test(v, SELECT)).collect::<Vec<_>>()),
            (".select_edge", MeshDomain::Edge, alive(&self.ed.bm.edges).map(|e| self.ed.e.test(e, SELECT)).collect()),
            (".select_poly", MeshDomain::Face, alive(&self.ed.bm.faces).map(|f| self.ed.f.test(f, SELECT)).collect()),
        ];
        for (name, domain, values) in selected {
            if values.contains(&true) {
                out.set_layer(AttributeLayer::from_bools(name, domain, &values));
            }
        }
        out
    }
}

/// The Skin modifier. A mesh without `skin_modifier_radius` passes unchanged.
pub(crate) fn skin_mesh(src: &PolygonMesh, options: SkinOptions) -> Option<PolygonMesh> {
    let layer = |name: &str| src.layers.iter().find(|l| l.domain == MeshDomain::Point && l.name == name);
    let n = src.positions.len();
    let Some(radius) = layer("skin_modifier_radius").filter(|l| l.data_type == ATTR_FLOAT2 && l.len() == n) else {
        return Some(src.clone());
    };
    let radius: Vec<[f32; 2]> = radius.float_components()?.as_chunks::<2>().0.to_vec();
    let flags = |name: &str| {
        let mut values = layer(name).map(AttributeLayer::bools).unwrap_or_default();
        values.resize(n, false);
        values
    };
    let base = subdivide_base(src, &radius, flags("skin_modifier_root"), &flags("skin_modifier_loose"))?;
    let mut emap = vec![Vec::new(); base.co.len()];
    for (e, ends) in base.edges.iter().enumerate() {
        for &v in ends {
            emap[v].push(e);
        }
    }
    let emat = build_edge_mats(&base, &emap);
    let (nodes, mut frames) = build_frames(&base, &emap, &emat);
    drop(emat);

    let mut skin = Skin {
        ed: Editor {
            bm: BMesh::from_mesh(&PolygonMesh::default(), &[], &[])?,
            v: Flags::default(),
            e: Flags::default(),
            f: Flags::default(),
            active: NIL,
            merged: Default::default(),
            face_flags: Default::default(),
        },
        options,
        weighted: !base.weights.is_empty(),
    };
    let branches: Vec<usize> = (0..nodes.len()).filter(|&v| nodes[v].count == 0).collect();
    for &v in &branches {
        merge_frame_corners(&hull_frames(v, &base, &emap, &nodes), &mut frames);
    }
    for (v, node) in nodes.iter().enumerate() {
        for frame in &mut frames[2 * v..2 * v + node.count] {
            for j in 0..4 {
                if frame.merge[j].is_none() {
                    frame.verts[j] = skin.vert_new(frame.co[j], NIL);
                    if skin.weighted {
                        skin.set_weights(frame.verts[j], &base.weights[v]);
                    }
                }
            }
        }
    }
    for id in 0..frames.len() {
        for j in 0..4 {
            if let Some((other, corner)) = frames[id].merge[j] {
                frames[id].verts[j] = frames[other].verts[corner];
            }
        }
    }
    for &v in &branches {
        skin.build_hull(&hull_frames(v, &base, &emap, &nodes), &mut frames);
    }
    skin.merge_triangles();
    skin.fix_hull_topology(&nodes, &mut frames);
    skin.smooth_hulls(&nodes, &frames);
    skin.end_nodes(&nodes, &frames);
    skin.connections(&base, &nodes, &frames);
    skin.merge_triangles();
    Some(skin.finish(src))
}

/// Subsurf on a mesh of loose edges: cubic B-spline positions with
/// extrapolated ends and junctions, linear attributes.
pub(crate) fn subdivide_wire(src: &PolygonMesh, levels: u32, simple: bool) -> Option<PolygonMesh> {
    if levels == 0 || src.edges.is_empty() {
        return Some(src.clone());
    }
    let n = src.positions.len();
    let div = 1usize.checked_shl(levels)?;
    div.checked_mul(src.edges.len())?.checked_add(n).filter(|&count| count <= i32::MAX as usize)?;
    let mut links = vec![Vec::new(); n];
    for &[a, b] in &src.edges {
        links.get_mut(a as usize)?.push(b as usize);
        links.get_mut(b as usize)?.push(a as usize);
    }
    let coarse: Vec<Vec3> = src.positions.iter().copied().map(Vec3::from).collect();
    let adjacent = |a: usize, b: usize| match links[a].as_slice() {
        &[x, y] => coarse[if x == b { y } else { x }],
        _ => 2. * coarse[a] - coarse[b],
    };
    let mut out = src.clone();
    let mut edges = Vec::with_capacity(div * src.edges.len());
    // (end a, end b, factor) of every new point.
    let mut rows = Vec::new();
    for &[a, b] in &src.edges {
        let (a, b) = (a as usize, b as usize);
        let at = |t: f32| {
            if simple {
                return coarse[a].lerp(coarse[b], t);
            }
            let s = 1. - t;
            (adjacent(a, b) * s.powi(3)
                + coarse[a] * (4. - 6. * t * t + 3. * t.powi(3))
                + coarse[b] * (4. - 6. * s * s + 3. * s.powi(3))
                + adjacent(b, a) * t.powi(3))
                / 6.
        };
        out.positions[a] = at(0.).to_array();
        out.positions[b] = at(1.).to_array();
        let mut from = a;
        for j in 1..div {
            let t = j as f32 / div as f32;
            let v = out.positions.len();
            out.positions.push(at(t).to_array());
            rows.push((a, b, t));
            edges.push([from as i32, v as i32]);
            from = v;
        }
        edges.push([from as i32, b as i32]);
    }
    out.edges = edges.into();
    out.sharp_edge.clear();
    out.crease_edges.clear();
    out.normals.clear();
    if !out.crease_vertices.is_empty() {
        out.crease_vertices.resize(out.positions.len(), 0.);
    }
    if !out.weights.is_empty() {
        for &(a, b, t) in &rows {
            let mut groups: Vec<(u32, f32)> = src.weights[a].iter().map(|&(g, w)| (g, w * (1. - t))).collect();
            for &(group, w) in &src.weights[b] {
                match groups.iter_mut().find(|x| x.0 == group) {
                    Some(x) => x.1 += w * t,
                    None => groups.push((group, w * t)),
                }
            }
            out.weights.push_row(groups);
        }
    }
    let count = out.positions.len();
    out.layers.retain(|layer| layer.domain == MeshDomain::Point);
    for layer in &mut out.layers {
        let mut data = layer.data.to_vec();
        for &(a, b, t) in &rows {
            layer.mix_into(&mut data, &[(a as u32, 1. - t), (b as u32, t)], ba_blend::mesh::AttributeMix::Indices);
        }
        // Interpolated points are not roots.
        if layer.name == "skin_modifier_root" {
            data[n..count].fill(0);
        }
        layer.data = data.into();
    }
    Some(out)
}
