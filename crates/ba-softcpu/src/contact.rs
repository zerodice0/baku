use glam::{DVec3, Vec3};
use crate::cloth::ClothVertex;

#[derive(Clone, Copy, Default)]
pub struct Settings {
    pub object_distance: Option<f32>,
    pub self_distance: Option<f32>,
    pub self_friction: f32,
    pub object_clamp: f32,
    pub self_clamp: f32,
    pub loops: u32,
}

#[derive(Clone, Copy)]
struct Bounds { min: Vec3, max: Vec3 }
impl Bounds {
    const EMPTY: Self = Self { min: Vec3::splat(f32::INFINITY), max: Vec3::splat(f32::NEG_INFINITY) };
    fn union(self, b: Self) -> Self { Self { min: self.min.min(b.min), max: self.max.max(b.max) } }
    fn triangle(a: [Vec3; 3]) -> Self { Self { min: a[0].min(a[1]).min(a[2]), max: a[0].max(a[1]).max(a[2]) } }
    fn grow(self, r: f32) -> Self { Self { min: self.min - Vec3::splat(r), max: self.max + Vec3::splat(r) } }
    fn intersects(self, b: Self) -> bool { self.min.cmple(b.max).all() && self.max.cmpge(b.min).all() }
    fn distance_squared(self, p: Vec3) -> f32 { (self.min - p).max(p - self.max).max(Vec3::ZERO).length_squared() }
}

struct Node { bounds: Bounds, right: usize, face: usize }

/// Fixed topology, refitted from the previous and current snapshots.
pub struct Tree { nodes: Vec<Node> }
impl Tree {
    pub fn new(x: &[Vec3], faces: &[[u32; 3]]) -> Self {
        Self::from_triangles(faces.len(), |i| faces[i].map(|v| x[v as usize]))
    }

    pub fn from_triangles(count: usize, points: impl Fn(usize) -> [Vec3; 3]) -> Self {
        let mut nodes = Vec::with_capacity(count.saturating_mul(2));
        let mut leaves: Vec<_> = (0..count).map(|i| (i, Bounds::triangle(points(i)))).collect();
        fn build(nodes: &mut Vec<Node>, leaves: &mut [(usize, Bounds)]) {
            let Some(&(face, _)) = leaves.first() else { return; };
            let bounds = leaves.iter().fold(Bounds::EMPTY, |b, l| b.union(l.1));
            let index = nodes.len();
            nodes.push(Node { bounds, right: 0, face });
            if leaves.len() > 1 {
                let d = bounds.max - bounds.min;
                let axis = if d.x >= d.y.max(d.z) { 0 } else if d.y >= d.z { 1 } else { 2 };
                let mid = leaves.len() / 2;
                leaves.select_nth_unstable_by(mid, |a,b| (a.1.min[axis] + a.1.max[axis]).total_cmp(&(b.1.min[axis] + b.1.max[axis])));
                let (a,b) = leaves.split_at_mut(mid);
                build(nodes,a);
                nodes[index].right = nodes.len();
                build(nodes,b);
            }
        }
        build(&mut nodes, &mut leaves);
        Self { nodes }
    }
    pub fn refit(&mut self, old: &[Vec3], x: &[Vec3], faces: &[[u32; 3]]) {
        self.refit_triangles(|i| {
            let f = faces[i];
            (f.map(|i| old[i as usize]), f.map(|i| x[i as usize]))
        });
    }

    pub fn refit_triangles(&mut self, points: impl Fn(usize) -> ([Vec3; 3], [Vec3; 3])) {
        for i in (0..self.nodes.len()).rev() {
            let n = &self.nodes[i];
            self.nodes[i].bounds = if n.right == 0 {
                let (a, b) = points(n.face);
                Bounds::triangle(a).union(Bounds::triangle(b))
            } else { self.nodes[i+1].bounds.union(self.nodes[n.right].bounds) };
        }
    }
    pub(crate) fn intersects_box(&self, min: Vec3, max: Vec3, margin: f32) -> bool {
        self.nodes.first().is_some_and(|root| root.bounds.grow(margin).intersects(Bounds { min, max }))
    }

    pub fn overlap_box(&self, min: Vec3, max: Vec3, mut visit: impl FnMut(usize)) {
        self.overlap(0, Bounds { min, max }, &mut visit);
    }

    fn overlap(&self, i: usize, q: Bounds, visit: &mut impl FnMut(usize)) {
        let Some(node) = self.nodes.get(i) else { return; };
        if !node.bounds.intersects(q) { return; }
        if node.right == 0 { visit(node.face); } else {
            self.overlap(i+1,q,visit);
            self.overlap(node.right,q,visit);
        }
    }
    pub fn nearest(&self, x: &[Vec3], faces: &[[u32; 3]], point: Vec3, limit: f32) -> Option<(usize, Vec3, f32)> {
        fn visit(tree: &Tree, index: usize, x: &[Vec3], faces: &[[u32; 3]], p: Vec3, best: &mut (usize, Vec3, f32)) {
            let Some(n) = tree.nodes.get(index) else { return; };
            if n.bounds.distance_squared(p) > best.2 { return; }
            if n.right == 0 {
                let q = closest_triangle(p, faces[n.face].map(|i| x[i as usize]));
                let d = p.distance_squared(q);
                if d < best.2 { *best = (n.face, q, d); }
            } else {
                visit(tree,index+1,x,faces,p,best);
                visit(tree,n.right,x,faces,p,best);
            }
        }
        let mut hit = (usize::MAX, Vec3::ZERO, limit * limit);
        visit(self,0,x,faces,point,&mut hit);
        (hit.0 != usize::MAX).then(|| (hit.0, hit.1, hit.2.sqrt()))
    }
    pub fn ray(&self, x: &[Vec3], faces: &[[u32; 3]], p: Vec3, dir: Vec3, limit: f32) -> Option<(usize, f32)> {
        fn go(tree: &Tree, i: usize, x: &[Vec3], faces: &[[u32; 3]], p: Vec3, dir: Vec3, hit: &mut (usize,f32)) {
            let Some(n) = tree.nodes.get(i) else { return; };
            let (mut a, mut b) = (0., hit.1);
            for axis in 0..3 {
                if dir[axis] == 0. {
                    if p[axis] < n.bounds.min[axis] || p[axis] > n.bounds.max[axis] { return; }
                } else {
                    let s = (n.bounds.min[axis]-p[axis])/dir[axis];
                    let t = (n.bounds.max[axis]-p[axis])/dir[axis];
                    a = f32::max(a,s.min(t));
                    b = b.min(s.max(t));
                }
            }
            if a > b { return; }
            if n.right == 0 {
                if let Some(d) = ray_triangle(p, dir, faces[n.face].map(|j| x[j as usize])) && d < hit.1 { *hit = (n.face,d); }
            } else {
                go(tree,i+1,x,faces,p,dir,hit);
                go(tree,n.right,x,faces,p,dir,hit);
            }
        }
        let mut hit = (usize::MAX,limit);
        go(self,0,x,faces,p,dir,&mut hit);
        (hit.0 != usize::MAX).then_some(hit)
    }
}

pub struct Collider<'a> {
    pub previous: &'a [Vec3],
    pub current: &'a [Vec3],
    pub faces: &'a [[u32; 3]],
    pub tree: &'a Tree,
    pub margin: f32,
    pub inner_margin: f32,
    pub damping: f32,
    pub friction: f32,
    pub culling: bool,
    pub normal: bool,
}

struct Pair {
    a: [usize; 3],
    b: [usize; 3],
    wa: [f32; 3],
    wb: [f32; 3],
    normal: Vec3,
    distance: f32,
}

struct ObjectPair {
    hit: Pair,
    velocity: Vec3,
    margin: f32,
    friction: f32,
}

pub(crate) struct Contacts {
    positions: Vec<Vec3>,
    displacement: Vec<Vec3>,
    impulse: Vec<Vec3>,
    velocity_delta: Vec<Vec3>,
    faces: Vec<[u32; 3]>,
    tree: Option<Tree>,
    sewing_edges: Vec<[u32; 2]>,
    object_candidates: Vec<(usize, [usize; 3], [usize; 3])>,
    self_candidates: Vec<([usize; 3], [usize; 3])>,
    objects: Vec<ObjectPair>,
    reversed: Vec<Pair>,
}
impl Contacts {
    pub(crate) fn new(n: usize, faces: &[[u32; 3]], mut edges: Vec<[u32; 2]>) -> Self {
        for e in &mut edges { e.sort_unstable(); }
        edges.sort_unstable();
        Self { positions: vec![Vec3::ZERO; n], displacement: vec![Vec3::ZERO; n], impulse: vec![Vec3::ZERO; n], faces: faces.to_vec(),
            velocity_delta: Vec::new(), tree: None, sewing_edges: edges, object_candidates: Vec::new(),
            self_candidates: Vec::new(), objects: Vec::new(), reversed: Vec::new() }
    }
    pub(crate) fn apply(&mut self, x: &[Vec3], v: &mut [Vec3], vertices: &[ClothVertex], dt: f32, t0: f32, clamp_step: f32, colliders: &[Collider<'_>], s: Settings) {
        if self.faces.is_empty() || ((s.object_distance.is_none() || colliders.is_empty()) && s.self_distance.is_none()) { return; }
        for i in 0..x.len() {
            self.positions[i] = x[i] + v[i] * dt;
            self.displacement[i] = self.positions[i] - x[i];
        }
        self.velocity_delta.resize(x.len(), Vec3::ZERO);
        self.velocity_delta.fill(Vec3::ZERO);
        let Self { faces, positions, displacement, impulse, velocity_delta, tree, sewing_edges, object_candidates, self_candidates, objects, reversed } = self;
        let pinned = |i: usize| vertices[i].pinned;
        let t1 = t0 + clamp_step;

        // Blender computes overlaps once per substep and recomputes only the
        // narrow phase after each round changes the cloth positions.
        object_candidates.clear();
        let position = |body: &Collider<'_>, i: usize, t| {
            if std::ptr::eq(body.previous, body.current) { body.current[i] }
            else { body.previous[i] * (1. - t) + body.current[i] * t }
        };
        if let Some(e) = s.object_distance {
            for (index, body) in colliders.iter().enumerate() {
                let margin = e + body.margin;
                for a in faces.iter() {
                    let a = a.map(|i| i as usize);
                    if a.iter().all(|&i| vertices[i].no_object_contact) || a.iter().all(|&i| pinned(i)) { continue; }
                    let bounds = Bounds::triangle(a.map(|i| positions[i])).grow(margin);
                    body.tree.overlap(0, bounds, &mut |f| {
                        let b = body.faces[f].map(|i| i as usize);
                        if bounds.intersects(Bounds::triangle(b.map(|i| position(body, i, t1)))) {
                            object_candidates.push((index, a, b));
                        }
                    });
                }
            }
        }
        self_candidates.clear();
        if let Some(e) = s.self_distance {
            let tree = tree.get_or_insert_with(|| Tree::new(x, faces));
            tree.refit(positions, positions, faces);
            for (ai, a) in faces.iter().enumerate() {
                let a = a.map(|i| i as usize);
                if a.iter().all(|&i| vertices[i].no_self_contact) { continue; }
                tree.overlap(0, Bounds::triangle(a.map(|i| positions[i])).grow(2.*e), &mut |bi| {
                    if bi <= ai { return; }
                    let b = faces[bi].map(|i| i as usize);
                    if b.iter().all(|&i| vertices[i].no_self_contact) || a.iter().any(|&i| b.contains(&i)) { return; }
                    if a.iter().chain(&b).all(|&i| pinned(i)) { return; }
                    if !sewing_edges.is_empty() && a.iter().any(|&i| b.iter().any(|&j|
                        sewing_edges.binary_search(&[i.min(j) as u32, i.max(j) as u32]).is_ok())) { return; }
                    self_candidates.push((a, b));
                });
            }
        }

        for _ in 0..s.loops.max(1) {
            let mut changed = false;
            if let Some(e) = s.object_distance {
                objects.clear();
                for &(index, a, b) in object_candidates.iter() {
                    let body = &colliders[index];
                    let margin = e + body.margin;
                    let ta = a.map(|i| positions[i]);
                    let tb = b.map(|i| position(body, i, t1));
                    let Some((wa, wb, normal, distance)) = triangle_contact(ta, tb, body.culling, body.normal, margin) else { continue; };
                    let velocity = weighted(std::array::from_fn(|j| tb[j] - position(body, b[j], t0)), wb);
                    objects.push(ObjectPair { hit: Pair { a,b,wa,wb,normal,distance }, velocity, margin, friction: body.friction });
                }
                for _ in 0..2 {
                    for obj in &*objects {
                        let Pair { a,wa,normal,distance,.. } = obj.hit;
                        let va = weighted(a.map(|i| displacement[i]),wa);
                        let Some(response) = collision_impulse(obj.velocity-va, normal, obj.margin*(8./9.)-distance, dt, obj.friction, false) else { continue; };
                        for (i,w) in a.into_iter().zip(wa) { keep(&mut impulse[i],response(w),s.object_clamp*clamp_step); }
                    }
                    let applied = apply_impulses(displacement, velocity_delta, impulse);
                    changed |= applied;
                    if !applied { break; }
                }
            }
            if let Some(e) = s.self_distance {
                reversed.clear();
                for &(a, b) in self_candidates.iter() {
                    let ta = a.map(|i| positions[i]);
                    let tb = b.map(|i| positions[i]);
                    let Some((wa,wb,normal,distance)) = triangle_contact(ta,tb,false,false,2.*e) else { continue; };
                    reversed.push(Pair { a,b,wa,wb,normal,distance });
                }
                for _ in 0..2 {
                    for &Pair { a,b,wa,wb,normal,distance } in &*reversed {
                        let va = weighted(a.map(|i| displacement[i]),wa);
                        let vb = weighted(b.map(|i| displacement[i]),wb);
                        let Some(response) = collision_impulse(vb-va,normal,2.*e*(8./9.)-distance,dt,s.self_friction,true) else { continue; };
                        for (i,w) in a.into_iter().zip(wa) { keep(&mut impulse[i],response(w),s.self_clamp*clamp_step); }
                        for (i,w) in b.into_iter().zip(wb) { keep(&mut impulse[i],response(-w),s.self_clamp*clamp_step); }
                    }
                    let applied = apply_impulses(displacement, velocity_delta, impulse);
                    changed |= applied;
                    if !applied { break; }
                }
            }
            if !changed { break; }
            for i in 0..x.len() { if !pinned(i) { positions[i] = x[i] + displacement[i]; } }
        }
        let inverse = dt.recip();
        for i in 0..x.len() { if !pinned(i) { v[i] += velocity_delta[i] * inverse; } }
    }
}

fn weighted(a: [Vec3;3], w: [f32;3]) -> Vec3 {
    a.into_iter().zip(w).fold(Vec3::ZERO, |sum, (v, w)| {
        (sum.as_dvec3() + v.as_dvec3() * f64::from(w)).as_vec3()
    })
}
fn keep(l: &mut Vec3, r: Vec3, clamp: f32) {
    if clamp > 0. && r.length_squared() > clamp * clamp { return; }
    for i in 0..3 { if r[i].abs() > l[i].abs() { l[i] = r[i]; } }
}
fn apply_impulses(v: &mut [Vec3], delta: &mut [Vec3], impulse: &mut [Vec3]) -> bool {
    let mut any = false;
    for ((v, d), i) in v.iter_mut().zip(delta).zip(impulse) {
        if *i != Vec3::ZERO {
            *v += *i;
            *d += *i;
            *i = Vec3::ZERO;
            any = true;
        }
    }
    any
}
pub fn collision_impulse(v: Vec3, n: Vec3, d: f32, dt: f32, friction: f32, self_collision: bool)
    -> Option<impl Fn(f32) -> Vec3>
{
    let vn = v.dot(n);
    if vn <= 0. && d <= f32::EPSILON { return None; }
    let factor = if self_collision { 3. } else { 1.5 };
    let time_multiplier = dt.recip();
    let (tangent, friction_impulse, stop, repel) = if vn > 0. {
        let tangent = v - n * vn;
        let magnitude = (friction * vn).min(tangent.length());
        let stop = vn / factor;
        let growth = 0.1 * d * time_multiplier;
        let repel = if vn < growth && d > f32::EPSILON {
            let mut repel = (d / time_multiplier).min(growth - vn);
            if stop > f32::EPSILON { repel = repel.min(5. * stop); }
            repel.max(stop) / 1.5
        } else { 0. };
        if magnitude > f32::EPSILON {
            (tangent.normalize_or_zero(), f64::from(magnitude) / 1.5, stop, repel)
        } else { (Vec3::ZERO, 0., stop, repel) }
    } else { (Vec3::ZERO, 0., 0., (d / time_multiplier) / (factor * 3.)) };
    Some(move |weight: f32| {
        if vn <= 0. { return n * (weight * repel); }
        let w = f64::from(weight);
        let n = n.as_dvec3();
        // The native solver applies each term to the vertex accumulator in
        // order, rounding to single precision between double products.
        let mut impulse = (tangent.as_dvec3() * (w * friction_impulse)).as_vec3();
        impulse = (impulse.as_dvec3() + n * (w * f64::from(stop))).as_vec3();
        if repel != 0. {
            let w = if self_collision { w } else { 1. };
            impulse = (impulse.as_dvec3() + n * (w * f64::from(repel))).as_vec3();
        }
        impulse
    })
}

pub fn ray_triangle(p: Vec3, d: Vec3, [a,b,c]: [Vec3;3]) -> Option<f32> {
    let ab = b-a;
    let ac = c-a;
    let h = d.cross(ac);
    let det = ab.dot(h);
    if det == 0. { return None; }
    let r = det.recip();
    let s = p-a;
    let u = s.dot(h)*r;
    if !(0. ..=1.).contains(&u) { return None; }
    let q = s.cross(ab);
    let v = d.dot(q)*r;
    if v < 0. || u+v > 1. { return None; }
    let t = ac.dot(q)*r;
    (t >= 0.).then_some(t)
}

pub fn barycentric(p: Vec3, [a,b,c]: [Vec3;3]) -> [f32;3] {
    let s = b-a;
    let t = c-a;
    let p = p-a;
    let ab = s.dot(t);
    let aa = s.dot(s);
    let bb = t.dot(t);
    let d = aa*bb-ab*ab;
    if d == 0. { return [1.,0.,0.]; }
    let u = (bb*s.dot(p)-ab*t.dot(p))/d;
    let v = (aa*t.dot(p)-ab*s.dot(p))/d;
    [1.-u-v,u,v]
}

pub fn closest_triangle(p: Vec3, [a,b,c]: [Vec3;3]) -> Vec3 {
    let ab = b-a;
    let ac = c-a;
    let ap = p-a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0. && d2 <= 0. { return a; }
    let bp = p-b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0. && d4 <= d3 { return b; }
    let vc = d1*d4-d3*d2;
    if vc <= 0. && d1 >= 0. && d3 <= 0. { return a+ab*(d1/(d1-d3)); }
    let cp = p-c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0. && d5 <= d6 { return c; }
    let vb = d5*d2-d1*d6;
    if vb <= 0. && d2 >= 0. && d6 <= 0. { return a+ac*(d2/(d2-d6)); }
    let va = d3*d6-d5*d4;
    if va <= 0. && d4-d3 >= 0. && d5-d6 >= 0. { return b+(c-b)*((d4-d3)/(d4-d3+d5-d6)); }
    let den = (va+vb+vc).recip();
    a+ab*(vb*den)+ac*(vc*den)
}

fn closest_segments(a: Vec3, b: Vec3, c: Vec3, d: Vec3) -> (Vec3, Vec3) {
    let ab = b-a;
    let cd = d-c;
    let between = c-a;
    let cross = cd.cross(ab);
    let denom = cross.length_squared();
    let (s,t) = if denom == 0. {
        let project = |dir: Vec3, x: Vec3, y: Vec3| {
            let length = dir.length_squared();
            if length == 0. { 0. }
            else { (x.dot(dir).clamp(0., length) + y.dot(dir).clamp(0., length)) / (2. * length) }
        };
        (project(ab, between, d-a), project(cd, -between, b-c))
    } else {
        let p = cross - between;
        let scale = |edge| (p.cross(edge).dot(cross) / denom).clamp(0., 1.);
        (scale(cd), scale(ab))
    };
    (a+ab*s,c+cd*t)
}

fn collision_weights(p: Vec3, [a,b,c]: [Vec3; 3]) -> [f32; 3] {
    let (a,b,p) = (a.as_dvec3()-c.as_dvec3(), b.as_dvec3()-c.as_dvec3(), p.as_dvec3()-c.as_dvec3());
    let (aa,ab,bb,ap,bp) = (a.dot(a),a.dot(b),b.dot(b),a.dot(p),b.dot(p));
    let d = aa*bb-ab*ab;
    if d.abs() < f64::from(f32::EPSILON) { return [1./3.; 3]; }
    let u = (((ap*bb-ab*bp)/d) as f32).max(0.);
    let v = (((bp-ab*f64::from(u))/bb) as f32).max(0.);
    [u,v,1.-u-v]
}

fn triangle_intersection(a: [Vec3; 3], b: [Vec3; 3]) -> Option<(Vec3, Vec3, usize)> {
    let plane = |[a,b,c]: [Vec3; 3]| {
        let b = b.as_dvec3();
        let n = (a.as_dvec3()-b).cross(c.as_dvec3()-b);
        (n,-n.dot(b))
    };
    let (an,ad) = plane(a);
    let (bn,bd) = plane(b);
    let sa = a.map(|v| (bn.dot(v.as_dvec3())+bd) as f32);
    let sb = b.map(|v| (an.dot(v.as_dvec3())+ad) as f32);
    let same_side = |s: [f32; 3]| s.iter().all(|&x| x > 0.) || s.iter().all(|&x| x < 0.);
    if same_side(sa) || same_side(sb) || sb == [0.; 3] { return None; }
    let axis: DVec3 = an.cross(bn);
    let span = |p: [Vec3; 3], s: [f32; 3]| {
        let same = |a: f32, b: f32| a != 0. && b != 0. && (a < 0.) == (b < 0.);
        let [i,j,k] = if same(s[0],s[1]) { [1,2,0] } else if same(s[1],s[2]) { [2,0,1] } else { [0,1,2] };
        let mid = axis.dot(p[j].as_dvec3());
        if s[j] == 0. { return [(mid as f32,p[j]); 2]; }
        let endpoint = |i: usize| {
            let t = s[j]/(s[j]-s[i]);
            let offset = f64::from(t)*(axis.dot(p[i].as_dvec3())-mid);
            (offset, p[j].lerp(p[i],t))
        };
        let mut ends = [endpoint(i), endpoint(k)];
        if ends[0].0 > ends[1].0 { ends.swap(0,1); }
        ends.map(|(offset,p)| ((mid+offset) as f32,p))
    };
    let [al,ah] = span(a, sa);
    let [bl,bh] = span(b, sb);
    if ah.0 <= bl.0 || al.0 >= bh.0 { return None; }
    Some(if al.0 >= bl.0 {
        if ah.0 <= bh.0 { (al.1,ah.1,2) } else { (al.1,bh.1,1) }
    } else if ah.0 <= bh.0 { (ah.1,bl.1,1) }
    else { (bl.1,bh.1,0) })
}

/// Hair uses a segment against a triangle, not a point swept for the substep.
pub fn segment_triangle_contact(a: [Vec3; 2], b: [Vec3; 3], b_end: [Vec3; 3], cull: bool, use_normal: bool, margin: f32)
    -> Option<(f32, [f32; 3], Vec3, f32)>
{
    let edge = a[1]-a[0];
    let n = (b[1]-b[0]).cross(b[2]-b[0]).normalize_or_zero();
    let len2 = edge.length_squared();
    let contact = |p: Vec3,q,v: Vec3,d| {
        (d <= margin+f32::EPSILON && v.length_squared() > f32::EPSILON).then(|| {
            let t = if len2 > 0. { (p-a[0]).dot(edge)/len2 } else { 0. };
            (t,collision_weights(q,b_end),v.normalize(),d)
        })
    };
    if let Some(t) = ray_triangle(a[0],edge,b) && t <= 1. {
        let p = a[0]+edge*t;
        return contact(p,p,n,0.);
    }
    if cull && a.iter().any(|&p| (p-b[0]).dot(n) < 0.) {
        let mut deepest = (0.,Vec3::ZERO,Vec3::ZERO);
        for p in a {
            if let Some(d) = ray_triangle(p,n,b) && d > deepest.0 { deepest = (d,p,p+n*d); }
        }
        for i in 0..3 {
            let base = b[i];
            let eb = b[(i+1)%3]-base;
            let plane = eb.cross(n);
            let den = edge.dot(plane);
            if den.abs() <= f32::EPSILON { continue; }
            let t = (base-a[0]).dot(plane)/den;
            if !(0. ..=1.).contains(&t) { continue; }
            let p = a[0]+edge*t;
            let u = (p-base).dot(eb)/eb.length_squared();
            if !(0. ..=1.).contains(&u) { continue; }
            let q = base+eb*u;
            let d = p.distance(q);
            if d > deepest.0 && (p-q).dot(n) < 0. { deepest = (d,p,q); }
        }
        if deepest.0 > 0. {
            let (_,p,q) = deepest;
            return contact(p,q,if use_normal { n } else { q-p },0.);
        }
    }
    let mut nearest = (f32::INFINITY,Vec3::ZERO,Vec3::ZERO);
    let mut consider = |p: Vec3,q: Vec3| {
        let d = p.distance_squared(q);
        if d < nearest.0 { nearest = (d,p,q); }
    };
    for p in a { consider(p,closest_triangle(p,b)); }
    for i in 0..3 {
        let (p,q) = closest_segments(a[0],a[1],b[i],b[(i+1)%3]);
        consider(p,q);
    }
    let (d,p,q) = nearest;
    let v = p-q;
    let side = n.dot(v);
    if cull && !use_normal && side < 0. { return None; }
    let v = if use_normal { if cull || side >= 0. { n } else { -n } } else { v };
    contact(p,q,v,d.sqrt())
}

fn triangle_contact(a: [Vec3;3], b: [Vec3;3], cull: bool, use_normal: bool, margin: f32) -> Option<([f32;3],[f32;3],Vec3,f32)> {
    let n = (b[1]-b[0]).cross(b[2]-b[0]).normalize_or_zero();
    let contact = |p,q,v: Vec3,d| {
        (d <= margin+f32::EPSILON && v.length_squared() > f32::EPSILON)
            .then(|| (collision_weights(p,a),collision_weights(q,b),v.normalize(),d))
    };
    let crossing = triangle_intersection(a,b);
    if let Some((p,q,1)) = crossing {
        return contact(p,q,if use_normal { n } else { q-p },0.);
    }
    let center = (b[0]+b[1]+b[2])/3.;
    if cull && (crossing.is_some() || a.iter().any(|&p| (p-center).dot(n) < 0.)) {
        let mut deepest = (0.,Vec3::ZERO,Vec3::ZERO);
        for p in a {
            if let Some(d) = ray_triangle(p,n,b) && d > deepest.0 { deepest = (d,p,p+n*d); }
        }
        for q in b {
            if let Some(d) = ray_triangle(q,-n,a) && d > deepest.0 { deepest = (d,q-n*d,q); }
        }
        for i in 0..3 {
            let base = b[i];
            let eb = b[(i+1)%3]-base;
            let plane = eb.cross(n);
            let norm = eb.length_squared();
            if norm == 0. { continue; }
            for j in 0..3 {
                let ea = a[(j+1)%3]-a[j];
                let den = ea.dot(plane);
                if den.abs() <= f32::EPSILON { continue; }
                let t = (base-a[j]).dot(plane)/den;
                if !(0. ..=1.).contains(&t) { continue; }
                let p = a[j]+ea*t;
                let u = (p-base).dot(eb)/norm;
                if !(0. ..=1.).contains(&u) { continue; }
                let q = base+eb*u;
                let d = p.distance(q);
                if d > deepest.0 && (p-q).dot(n) < 0. { deepest = (d,p,q); }
            }
        }
        if deepest.0 > 0. {
            let (_,p,q) = deepest;
            return contact(p,q,if use_normal { n } else { q-p },0.);
        }
    }
    let mut nearest = (f32::INFINITY,Vec3::ZERO,Vec3::ZERO);
    let mut consider = |p: Vec3, q: Vec3| {
        let d = p.distance_squared(q);
        if d < nearest.0 { nearest = (d,p,q); }
    };
    for p in a { consider(p,closest_triangle(p,b)); }
    for q in b { consider(closest_triangle(q,a),q); }
    if crossing.is_none() {
        for i in 0..3 { for j in 0..3 {
            let (p,q) = closest_segments(a[i],a[(i+1)%3],b[j],b[(j+1)%3]);
            consider(p,q);
        }}
    }
    let (d,p,q) = nearest;
    let v = if crossing.is_some() { q-p } else { p-q };
    let side = n.dot(v);
    if cull && !use_normal && side < 0. { return None; }
    let v = if use_normal { if cull || side >= 0. { n } else { -n } } else { v };
    contact(p,q,v,if crossing.is_some() { 0. } else { d.sqrt() })
}
