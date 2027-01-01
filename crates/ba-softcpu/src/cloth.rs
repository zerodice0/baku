use glam::{Mat3, Vec3};
use std::{collections::HashMap, ops::Range};

pub type Point = [f32; 3];
const I: Mat3 = Mat3::IDENTITY;
const ZERO: Mat3 = Mat3::ZERO;
const ALMOST_ZERO: f32 = 1.0e-6;

#[derive(Clone, Copy)]
pub struct ClothSettings {
    pub mass: f32,
    pub gravity: Vec3,
    pub time_scale: f32,
    pub frame_length: f32,
    pub substeps: u32,
    pub air_damping: f32,
    /// Base stiffness and stiffness at full group weight.
    pub tension: [f32; 2],
    pub compression: [f32; 2],
    pub internal_tension: [f32; 2],
    pub internal_compression: [f32; 2],
    pub shear: [f32; 2],
    pub bending: [f32; 2],
    pub damping: [f32; 4],
    pub goal_spring: f32,
    pub goal_friction: f32,
    pub angular: bool,
    pub resist_compression: bool,
    pub sewing: bool,
    pub sewing_force: f32,
    pub shrink: [f32; 2],
    pub dynamic_mesh: bool,
    pub pressure: Option<Pressure>,
    pub contact: super::contact::Settings,
}

#[derive(Clone, Copy)]
pub struct Pressure {
    pub uniform: f32,
    pub factor: f32,
    pub volume: Option<f32>,
    pub density: f32,
}

#[derive(Clone, Copy, Default)]
pub struct ClothVertex {
    pub goal: f32,
    pub pinned: bool,
    pub shrink: f32,
    pub structural: f32,
    pub internal: f32,
    pub shear: f32,
    pub bending: f32,
    pub pressure: f32,
    pub no_object_contact: bool,
    pub no_self_contact: bool,
}

#[derive(Clone, Copy)]
enum Kind { Structural, Internal, Shear, Sewing, Bend }

struct Bend {
    faces: [Range<usize>; 2],
    angle: f32,
    stiffness: f32,
}

struct Spring {
    ij: [usize; 2],
    kind: Kind,
    len: f32,
    factor: f32,
    bend: Option<Bend>,
}

#[derive(Clone, Copy, Default)]
struct Block {
    x: Mat3,
    v: Mat3,
}

// Spring Jacobians are symmetric; the CG loop only needs six coefficients
// and the two row indices, not the bending and spring construction data.
#[derive(Clone, Copy, Default)]
struct Symmetric {
    diagonal: Vec3,
    cross: Vec3,
}

impl Symmetric {
    fn from_matrix(m: Mat3) -> Self {
        Self {
            diagonal: Vec3::new(m.x_axis.x, m.y_axis.y, m.z_axis.z),
            cross: Vec3::new(m.x_axis.y, m.x_axis.z, m.y_axis.z),
        }
    }

    fn mul_vec(self, v: Vec3) -> Vec3 {
        let [x, y, z] = self.diagonal.to_array();
        let [xy, xz, yz] = self.cross.to_array();
        (glam::Vec3A::new(x, xy, xz) * v.x
            + glam::Vec3A::new(xy, y, yz) * v.y
            + glam::Vec3A::new(xz, yz, z) * v.z).into()
    }

    fn implicit(self, v: Self, dt: f32, dt2: f32) -> Self {
        Self {
            diagonal: -(v.diagonal * dt + self.diagonal * dt2),
            cross: -(v.cross * dt + self.cross * dt2),
        }
    }
}

struct OffDiagonal {
    endpoints: [usize; 2],
    x: Symmetric,
}

fn edge(a: usize, b: usize) -> [usize; 2] { [a.min(b), a.max(b)] }
fn outer(v: Vec3) -> Mat3 { Mat3::from_cols(v * v.x, v * v.y, v * v.z) }
fn direction(v: Vec3) -> (Vec3, f32) {
    let len = v.length();
    (if len > 0. { v * len.recip() } else { Vec3::ZERO }, len)
}
fn stiffness(range: [f32; 2], factor: f32) -> f32 { range[0] + (range[1] - range[0]).abs() * factor }
fn average(v: &[Vec3], ids: &[usize]) -> Vec3 {
    let factor = (ids.len() as f32).recip();
    ids.iter().fold(Vec3::ZERO, |r, &i| r + v[i] * factor)
}
fn hinge(x: &[Vec3], [i,j]: [usize;2], a: &[usize], b: &[usize]) -> (f32, Vec3, Vec3) {
    let e = direction(x[i] - x[j]).0;
    let na = direction((x[i] - x[j]).cross(average(x, a) - x[j])).0;
    let nb = direction((x[j] - x[i]).cross(average(x, b) - x[i])).0;
    (na.cross(nb).dot(e).atan2(na.dot(nb)), na, nb)
}
fn spring_len(x: &[Vec3], [i,j]: [usize; 2], vertex: &[ClothVertex], s: ClothSettings) -> f32 {
    let shrink = |i: usize| 1. - s.shrink[0] + (s.shrink[0] - s.shrink[1]) * vertex[i].shrink;
    x[i].distance(x[j]) * (shrink(i) * shrink(j)).sqrt()
}
fn dot(a: &[Vec3], b: &[Vec3]) -> f32 {
    a.iter().zip(b).fold(0., |sum, (&a, &b)| sum + a.dot(b))
}
pub fn compression(len: f32, rest: f32, k: f32, c: f32) -> (f32, f32) {
    let x = len / rest;
    let xx = x * x;
    let xxx = xx * x;
    let a = k * (-11.541 * (xxx * x) + 34.193 * xxx - 39.083 * xx + 23.116 * x - 9.713);
    let b = c * (len - rest);
    if a < b { (b, -c) } else { (a, -k * (-46.164 * xxx + 102.579 * xx - 78.166 * x + 23.116)) }
}

pub struct Cloth {
    pub x: Vec<Vec3>,
    pub v: Vec<Vec3>,
    target_prev: Vec<Vec3>,
    rest: Vec<Vec3>,
    vertices: Vec<ClothVertex>,
    springs: Vec<Spring>,
    bend_ids: Vec<usize>,
    faces: Vec<[u32; 3]>,
    pub settings: ClothSettings,
    avg_len: f32,
    volume: f32,
    acceleration: Vec3,
    fluid: Vec<f32>,
    f: Vec<Vec3>,
    diag: Vec<Block>,
    off: Vec<OffDiagonal>,
    off_velocity: Vec<Symmetric>,
    b: Vec<Vec3>,
    r: Vec<Vec3>,
    c: Vec<Vec3>,
    q: Vec<Vec3>,
    dv: Vec<Vec3>,
    contacts: super::contact::Contacts,
}

impl Cloth {
    pub fn new(
        positions: &[Point], rest: Option<Vec<Vec3>>, edges: &[[u32; 2]], corner_verts: &[i32], face_offsets: &[i32],
        triangles: &[[u32; 3]], internal_edges: &[[usize; 2]],
        vertices: Vec<ClothVertex>, settings: ClothSettings,
    ) -> Self {
        let n = positions.len();
        let x: Vec<Vec3> = positions.iter().copied().map(Vec3::from).collect();
        let rest = rest.filter(|r| r.len() == n).unwrap_or_else(|| x.clone());
        let polys: Vec<&[i32]> = face_offsets.windows(2).map(|r| &corner_verts[r[0] as usize..r[1] as usize]).collect();
        let mut edge_idx = HashMap::with_capacity(edges.len());
        let mut adjacent = vec![[None; 2]; edges.len()];
        let mut counts = vec![0_u8; edges.len()];
        let mut bend_ids = Vec::with_capacity(corner_verts.len());
        let mut poly_ids = Vec::with_capacity(polys.len());
        for (index, &[a,b]) in edges.iter().enumerate() { edge_idx.insert(edge(a as usize,b as usize), index); }
        for (p, verts) in polys.iter().enumerate() {
            let start = bend_ids.len();
            bend_ids.extend(verts.iter().map(|&i| i as usize));
            poly_ids.push(start..bend_ids.len());
            for (&a, &b) in verts.iter().zip(verts.iter().cycle().skip(1)) {
                if let Some(&i) = edge_idx.get(&edge(a as usize,b as usize)) {
                    if counts[i] < 2 { adjacent[i][counts[i] as usize] = Some(p); }
                    counts[i] = counts[i].saturating_add(1);
                }
            }
        }
        let mut springs = Vec::with_capacity(edges.len() + internal_edges.len());
        for &ij in internal_edges {
            let [i,j] = ij;
            springs.push(Spring {
                ij, len: spring_len(&rest, ij, &vertices, settings), kind: Kind::Internal,
                factor: (vertices[i].internal + vertices[j].internal) * 0.5, bend: None,
            });
        }
        let mut sum = 0.;
        let mut count = 0;
        for (s, &[a,b]) in edges.iter().enumerate() {
            let ij = edge(a as usize, b as usize);
            let [i,j] = ij;
            let sewing = settings.sewing && counts[s] == 0;
            let len = if sewing { 0. } else { spring_len(&rest, ij, &vertices, settings) };
            if !sewing { sum += len; count += 1; }
            let bend = if settings.angular && counts[s] == 2 {
                let [Some(a), Some(b)] = adjacent[s] else { unreachable!() };
                let [a,b] = [poly_ids[a].clone(), poly_ids[b].clone()];
                let angle = hinge(&rest, ij, &bend_ids[a.clone()], &bend_ids[b.clone()]).0;
                Some(Bend { faces: [a,b], angle, stiffness: (vertices[i].bending + vertices[j].bending) * 0.5 })
            } else { None };
            springs.push(Spring {
                ij, len, bend,
                kind: if sewing { Kind::Sewing } else { Kind::Structural },
                factor: if sewing { 1. } else { (vertices[i].structural + vertices[j].structural) * 0.5 },
            });
        }
        let edge_count = springs.len();
        let mut shear = |poly: &[i32], a: usize, b: usize| {
            let ij = edge(poly[a] as usize, poly[b] as usize);
            let [i,j] = ij;
            let bend = if settings.angular {
                let start = bend_ids.len();
                bend_ids.extend(poly[a..=b].iter().map(|&i| i as usize));
                let end_a = bend_ids.len();
                bend_ids.extend(poly[..=a].iter().chain(&poly[b..]).map(|&i| i as usize));
                let end_b = bend_ids.len();
                let angle = hinge(&rest, ij, &bend_ids[start..end_a], &bend_ids[end_a..end_b]).0;
                Some(Bend { faces: [start..end_a,end_a..end_b], angle, stiffness: (vertices[i].bending + vertices[j].bending) * 0.5 })
            } else { None };
            springs.push(Spring { ij, kind: Kind::Shear, len: spring_len(&rest, ij, &vertices, settings),
                factor: (vertices[i].shear + vertices[j].shear) * 0.5, bend });
        };
        for poly in polys {
            for a in 1..poly.len().saturating_sub(1) {
                if a > 1 { shear(poly, 0, a); }
                for b in a + 2..poly.len() { shear(poly, a, b); }
            }
        }
        if !settings.angular {
            let mut by_vertex = vec![Vec::new(); n];
            for Spring { ij: [a,b], .. } in &springs[edge_count..] {
                by_vertex[*a].push(*b);
                by_vertex[*b].push(*a);
            }
            for si in (edge_count..springs.len()).rev() {
                let [i,j] = springs[si].ij;
                for &k in &by_vertex[j] {
                    let ij = edge(i,k);
                    if i != k && !edge_idx.contains_key(&ij) {
                        edge_idx.insert(ij, springs.len());
                        springs.push(Spring { ij, kind: Kind::Bend, len: spring_len(&rest, ij, &vertices, settings),
                            factor: (vertices[i].bending + vertices[k].bending) * 0.5, bend: None });
                    }
                }
            }
        }
        let sewing_edges = if settings.sewing {
            edges.iter().zip(counts).filter_map(|(&edge, count)| (count == 0).then_some(edge)).collect()
        } else { Vec::new() };
        springs.reverse();
        let volume = volume(&x, triangles, &vertices);
        let off = springs.iter().map(|s| OffDiagonal { endpoints: s.ij, x: Symmetric::default() }).collect();
        Self {
            target_prev: x.clone(), rest, x, v: vec![Vec3::ZERO; n], vertices,
            off, off_velocity: vec![Symmetric::default(); springs.len()], springs, bend_ids, faces: triangles.to_vec(), settings,
            avg_len: if count > 0 { sum / count as f32 } else { 0. }, volume, acceleration: Vec3::ZERO,
            fluid: vec![0.; n], f: vec![Vec3::ZERO; n], diag: vec![Block::default(); n],
            b: vec![Vec3::ZERO; n], r: vec![Vec3::ZERO; n], c: vec![Vec3::ZERO; n], q: vec![Vec3::ZERO; n],
            dv: vec![Vec3::ZERO; n], contacts: super::contact::Contacts::new(n, triangles, sewing_edges),
        }
    }

    pub fn positions(&self) -> impl Iterator<Item = Point> + '_ { self.x.iter().map(|v| v.to_array()) }

    pub fn step(&mut self, targets: &[Point], has_fields: bool, fields: &mut impl FnMut(usize, Vec3, Vec3) -> (Vec3, Vec3), colliders: &[super::contact::Collider<'_>]) {
        let s = self.settings;
        let time = s.time_scale * s.frame_length;
        let dt = (1. / s.substeps.max(1) as f32) * time;
        if dt <= 0. { return; }
        if s.dynamic_mesh {
            for (a, &b) in self.rest.iter_mut().zip(targets) { *a = Vec3::from(b); }
            let mut sum = 0.;
            let mut count = 0;
            for spring in &mut self.springs {
                if !matches!(spring.kind, Kind::Sewing) {
                    spring.len = spring_len(&self.rest, spring.ij, &self.vertices, s);
                    if let Some(bend) = &mut spring.bend {
                        let [a,b] = &bend.faces;
                        bend.angle = hinge(&self.rest, spring.ij, &self.bend_ids[a.clone()], &self.bend_ids[b.clone()]).0;
                    }
                    if matches!(spring.kind, Kind::Structural) { sum += spring.len; count += 1; }
                }
            }
            self.avg_len = if count == 0 { 0. } else { sum / count as f32 };
        }
        for (i, &target) in targets.iter().enumerate() {
            if self.pinned(i) { self.v[i] = (Vec3::from(target) - self.target_prev[i]) * s.time_scale.recip(); }
        }
        let mut t = 0.;
        while t < time {
            self.forces(targets, t / s.time_scale, has_fields, fields);
            self.velocities(dt);
            self.contacts.apply(&self.x, &mut self.v, &self.vertices, dt, t / time, dt / time, colliders, s.contact);
            if s.pressure.is_some_and(|p| p.density > 0.) {
                let dv = self.dv.iter().copied().sum::<Vec3>() * (dt * self.x.len() as f32).recip();
                self.acceleration = dv.lerp(self.acceleration, 0.25_f32.powf(dt));
            }
            for (i, &target) in targets.iter().enumerate() {
                self.x[i] = if self.pinned(i) { self.target_prev[i].lerp(target.into(), (t + dt) / s.time_scale) } else { self.x[i] + self.v[i] * dt };
            }
            t += dt;
        }
        for (a, &b) in self.target_prev.iter_mut().zip(targets) { *a = Vec3::from(b); }
    }

    fn pinned(&self, i: usize) -> bool { self.vertices[i].pinned }

    fn forces(&mut self, targets: &[Point], t: f32, has_fields: bool, fields: &mut impl FnMut(usize, Vec3, Vec3) -> (Vec3, Vec3)) {
        let s = self.settings;
        let spring_length = self.avg_len + f32::EPSILON;
        let gravity = (s.gravity * 0.001) * s.mass;
        let drag = I * -s.air_damping;
        for i in 0..self.x.len() {
            self.f[i] = gravity;
            self.diag[i] = Block { x: ZERO, v: drag };
            let goal = self.vertices[i].goal;
            if goal > f32::EPSILON && !self.pinned(i) {
                let target = Vec3::from(targets[i]);
                let (dir, len) = direction(self.target_prev[i] * (1. - t) + target * t - self.x[i]);
                if len > f32::EPSILON {
                    let k = goal * s.goal_spring / spring_length;
                    let rv = target - self.target_prev[i] - self.v[i];
                    self.f[i] += dir * (k * len) + dir * (s.goal_friction * rv.dot(dir));
                    self.diag[i].x -= I * k;
                    self.diag[i].v -= outer(dir) * s.goal_friction;
                }
            }
            self.f[i] += self.v[i] * -s.air_damping;
        }
        if let Some(p) = s.pressure { self.pressure(p); }
        if has_fields {
            for i in 0..self.x.len() {
                let (force, wind) = fields(i, self.x[i], self.v[i]);
                self.q[i] = wind;
                self.dv[i] = force;
            }
            for face in &self.faces {
                let [i,j,k] = face.map(|i| i as usize);
                let cross = (self.x[j] - self.x[i]).cross(self.x[k] - self.x[i]);
                let area = cross.length() * 0.5;
                let normal = cross.normalize_or_zero();
                let f = |i: usize| (self.dv[i] + normal * self.q[i].dot(normal)) * (0.02 * area / 12.);
                let forces = [f(i), f(j), f(k)];
                let base = forces[0] + forces[1] + forces[2];
                for (i, force) in [i,j,k].into_iter().zip(forces) { self.f[i] += base + force; }
            }
        }
        for (index, spring) in self.springs.iter().enumerate() {
            let [i,j] = spring.ij;
            if let Some(bend) = &spring.bend {
                let [a,b] = &bend.faces;
                let (a,b) = (&self.bend_ids[a.clone()], &self.bend_ids[b.clone()]);
                let (angle, na, nb) = hinge(&self.x, spring.ij, a, b);
                let edge_v = (self.v[i] + self.v[j]) * 0.5;
                let force = stiffness(s.bending, bend.stiffness) * spring.len * 0.1 * (angle - bend.angle)
                    - s.damping[3] * ((average(&self.v, a) - edge_v).dot(na) + (average(&self.v, b) - edge_v).dot(nb));
                for &k in a { self.f[k] += na * (force / a.len() as f32); }
                for &k in b { self.f[k] += nb * (force / b.len() as f32); }
                let f = na * (force * 0.5) + nb * (force * 0.5);
                self.f[i] -= f;
                self.f[j] -= f;
            }
            let (dir, len) = direction(self.x[j] - self.x[i]);
            let rest = spring.len;
            let tensor = outer(dir);
            let (force, dx, damping) = if matches!(spring.kind, Kind::Bend) {
                if len < rest {
                    let k = stiffness(s.bending, spring.factor) / (spring_length * 20.);
                    let (force, jac) = compression(len, rest, k, k * s.damping[3]);
                    (force, tensor * jac, 0.)
                } else { (0., ZERO, 0.) }
            } else if (len >= rest && len > 0.) || (s.resist_compression && !s.angular && !matches!(spring.kind, Kind::Sewing) && len > 0.) {
                let (range, damp) = match spring.kind {
                    Kind::Shear => (s.shear, s.damping[2]),
                    Kind::Internal => (s.internal_tension, s.damping[0]),
                    _ => (s.tension, s.damping[0]),
                };
                let k = stiffness(range, spring.factor) / spring_length;
                let mut force = k * (len - rest);
                if matches!(spring.kind, Kind::Sewing) && s.sewing_force > 0. { force = force.min(s.sewing_force); }
                let damp = if k == 0. && matches!(spring.kind, Kind::Internal) { 0. } else { damp };
                (force, ((I - tensor) * (rest / len) - I) * k, damp)
            } else if s.angular && matches!(spring.kind, Kind::Structural | Kind::Internal) && rest > 0. {
                let internal = matches!(spring.kind, Kind::Internal);
                let k = stiffness(if internal { s.internal_compression } else { s.compression }, spring.factor) / spring_length;
                let (force, jac) = compression(len, rest, k, k);
                (force, tensor * jac, if internal && k == 0. { 0. } else { s.damping[1] })
            } else { (0., ZERO, 0.) };
            let f = dir * force + dir * (damping * (self.v[j] - self.v[i]).dot(dir));
            let dv = tensor * -damping;
            self.f[i] += f;
            self.f[j] -= f;
            self.diag[i].x += dx;
            self.diag[j].x += dx;
            self.diag[i].v += dv;
            self.diag[j].v += dv;
            self.off[index].x = Symmetric::from_matrix(-dx);
            self.off_velocity[index] = Symmetric::from_matrix(-dv);
        }
    }

    fn pressure(&mut self, p: Pressure) {
        let initial = p.volume.unwrap_or(self.volume);
        let (delta, ratio) = if initial > ALMOST_ZERO {
            let ratio = initial / volume(&self.x, &self.faces, &self.vertices);
            ((ratio - 1.).min(p.uniform.abs() + 200.), ratio)
        } else { (0., 1.) };
        let common = (delta + p.uniform) * p.factor;
        let density = p.density * 1000.;
        let mut avg = 0.;
        let mut area_sum = 0.;
        if density != 0. {
            let g = self.settings.gravity * 0.001;
            let acceleration = if density > 0. { (g - self.acceleration) * (density * ratio) } else { g * density };
            for (p, x) in self.fluid.iter_mut().zip(&self.x) { *p = x.dot(acceleration); }
            for face in &self.faces {
                let [i,j,k] = face.map(|i| i as usize);
                if [i,j,k].iter().any(|&i| self.vertices[i].pressure == 0.) { continue; }
                let area = (self.x[j] - self.x[i]).cross(self.x[k] - self.x[i]).length();
                area_sum += area;
                avg += area * (self.fluid[i] + self.fluid[j] + self.fluid[k]);
            }
            if area_sum > 0. { avg /= 3. * area_sum; }
        } else { self.fluid.fill(0.); }
        for face in &self.faces {
            let [i,j,k] = face.map(|i| i as usize);
            if [i,j,k].iter().any(|&i| self.vertices[i].pressure == 0.) { continue; }
            let cross = (self.x[j] - self.x[i]).cross(self.x[k] - self.x[i]);
            let f = cross * (1. / 6.);
            let shared = common - avg + (self.fluid[i] + self.fluid[j] + self.fluid[k]) * 0.25;
            for i in [i,j,k] { self.f[i] += f * ((shared + self.fluid[i] * 0.25) * self.vertices[i].pressure); }
        }
    }

    fn velocities(&mut self, dt: f32) {
        let dt2 = dt * dt;
        let n = self.x.len();
        self.q.fill(Vec3::ZERO);
        for i in 0..n { self.b[i] = self.diag[i].x * self.v[i]; }
        for block in &self.off {
            let [i,j] = block.endpoints;
            self.b[i] += block.x.mul_vec(self.v[j]);
            self.q[j] += block.x.mul_vec(self.v[i]);
        }
        for i in 0..n {
            self.b[i] = self.f[i] * dt + (self.q[i] + self.b[i]) * dt2;
            self.r[i] = if self.pinned(i) { Vec3::ZERO } else { self.b[i] };
            self.c[i] = self.r[i];
            self.dv[i] = Vec3::ZERO;
        }
        let mut delta = dot(&self.r, &self.r);
        let target = 0.01 * 0.01 * delta;
        if delta <= target { return; }
        // The position Jacobians have already produced the RHS. Reuse their
        // storage for the implicit matrix, which is constant throughout CG.
        let mass = I * self.settings.mass;
        for block in &mut self.diag {
            block.x = mass - (block.v * dt + block.x * dt2);
        }
        for (block, &v) in self.off.iter_mut().zip(&self.off_velocity) {
            block.x = block.x.implicit(v, dt, dt2);
        }
        for _ in 0..100 {
            if delta <= target { break; }
            for i in 0..n {
                self.b[i] = Vec3::ZERO;
                self.q[i] = self.diag[i].x * self.c[i];
            }
            for block in &self.off {
                let [i,j] = block.endpoints;
                self.q[i] += block.x.mul_vec(self.c[j]);
                self.b[j] += block.x.mul_vec(self.c[i]);
            }
            for i in 0..n {
                self.q[i] = if self.pinned(i) { Vec3::ZERO } else { self.b[i] + self.q[i] };
            }
            let alpha = delta / dot(&self.c, &self.q);
            let old = delta;
            delta = 0.;
            for i in 0..n {
                self.dv[i] += self.c[i] * alpha;
                self.r[i] -= self.q[i] * alpha;
                delta += self.r[i].dot(self.r[i]);
            }
            let beta = delta / old;
            for i in 0..n { self.c[i] = self.r[i] + self.c[i] * beta; }
        }
        for i in 0..n { self.v[i] += self.dv[i]; }
    }
}

fn volume(positions: &[Vec3], faces: &[[u32; 3]], vertices: &[ClothVertex]) -> f32 {
    let mut v = 0.;
    for face in faces {
        let [a,b,c] = face.map(|i| i as usize);
        if vertices[a].pressure * vertices[b].pressure * vertices[c].pressure > 0. {
            v += positions[a].dot(positions[b].cross(positions[c]));
        }
    }
    v / 6.
}
