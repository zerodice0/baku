//! Convex support cores plus margins, with one added witness per narrow-phase
//! query. Blender leaves Bullet's convex perturbation-pass count at zero.
use super::{Body, Collider, Contact, Pose};
use glam::{DQuat, DVec3, Quat};
use parry3d::{
    bounding_volume::{Aabb, BoundingVolume},
    math::Vector,
    query::details::contact_support_map_support_map,
    shape::{SupportMap, Triangle},
};
use std::collections::HashMap;

const BREAK_DISTANCE: f32 = 0.02;

struct Core<'a> {
    part: Option<&'a Collider>,
    support: &'a dyn SupportMap,
    triangle: Option<Triangle>,
    margin: f32,
}

impl<'a> Core<'a> {
    fn new(part: &'a Collider) -> Option<Self> {
        let margin = part
            .shape
            .as_ball()
            .map(|s| s.radius)
            .or_else(|| part.shape.as_capsule().map(|s| s.radius))
            .unwrap_or(part.margin + part.embedded_margin);
        Some(Self {
            part: Some(part),
            support: part.shape.as_support_map()?,
            triangle: None,
            margin,
        })
    }

    fn threshold(&self) -> f32 {
        let Some(part) = self.part else {
            return BREAK_DISTANCE;
        };
        let bounds = part.shape.compute_local_aabb();
        let extra = part.margin
            * if part.shape.as_cone().is_some() {
                2.
            } else {
                1.
            };
        ((bounds.half_extents() + Vector::splat(extra)).length() + bounds.center().length())
            * BREAK_DISTANCE
    }

    fn support64(&self, dir: DVec3) -> DVec3 {
        let margin = f64::from(self.margin);
        if let Some(triangle) = self.triangle {
            return best_support([triangle.a, triangle.b, triangle.c].into_iter(), dir);
        }
        if let Some(part) = self.part {
            let shape = &part.shape;
            if let Some(cone) = shape.as_cone() {
                let (r, h) = (f64::from(cone.radius), f64::from(cone.half_height));
                let radial = DVec3::new(dir.x, dir.y, 0.);
                let sin = r / (r * r + 4. * h * h).sqrt();
                if dir.z > dir.length() * sin {
                    return DVec3::Z * h;
                }
                let len = radial.length();
                return if len > f64::EPSILON {
                    radial * (r / len) - DVec3::Z * h
                } else {
                    DVec3::NEG_Z * h
                };
            }
            if let Some(shape) = shape.as_cuboid() {
                let h = DVec3::from_array(shape.half_extents.to_array().map(f64::from)) - margin;
                return DVec3::new(
                    if dir.x >= 0. { h.x } else { -h.x },
                    if dir.y >= 0. { h.y } else { -h.y },
                    if dir.z >= 0. { h.z } else { -h.z },
                );
            }
            if let Some(shape) = shape.as_cylinder() {
                let r = f64::from(shape.radius) - margin;
                let h = f64::from(shape.half_height) - margin;
                let radial = DVec3::new(dir.x, dir.y, 0.);
                let len = radial.length();
                return (if len > 0. {
                    radial * (r / len)
                } else {
                    DVec3::X * r
                }) + DVec3::Z * if dir.z < 0. { -h } else { h };
            }
            if let Some(shape) = shape.as_capsule() {
                let a = DVec3::from_array(shape.segment.a.to_array().map(f64::from));
                let b = DVec3::from_array(shape.segment.b.to_array().map(f64::from));
                return if dir.dot(b) > dir.dot(a) { b } else { a };
            }
            if shape.as_ball().is_some() {
                return DVec3::ZERO;
            }
            if let Some(poly) = shape.as_convex_polyhedron() {
                return best_support(poly.points().iter().copied(), dir);
            }
        }
        let support = self
            .support
            .local_support_point(Vector::from_array(dir.as_vec3().to_array()));
        DVec3::from_array(support.to_array().map(f64::from))
    }
}

fn best_support(points: impl Iterator<Item = Vector>, dir: DVec3) -> DVec3 {
    let mut best = DVec3::ZERO;
    let mut score = f64::NEG_INFINITY;
    for p in points {
        let p = DVec3::from_array(p.to_array().map(f64::from));
        let next = p.dot(dir);
        if next > score {
            best = p;
            score = next;
        }
    }
    best
}

impl SupportMap for Core<'_> {
    fn local_support_point(&self, dir: Vector) -> Vector {
        Vector::from_array(
            self.support64(DVec3::from_array(dir.to_array().map(f64::from)))
                .as_vec3()
                .to_array(),
        )
    }
}

#[derive(Clone, Copy, Default)]
struct Vertex {
    a: DVec3,
    b: DVec3,
}
impl Vertex {
    fn offset(self) -> DVec3 {
        self.a - self.b
    }
}

fn line(a: DVec3, b: DVec3) -> f64 {
    let d = b - a;
    (-a.dot(d) / d.length_squared()).clamp(0., 1.)
}

// Barycentric projection onto the closest Voronoi region of a triangle.
fn triangle_weights(a: DVec3, b: DVec3, c: DVec3) -> [f64; 3] {
    let ab = b - a;
    let ac = c - a;
    let u = -ab.dot(a);
    let v = -ac.dot(a);
    if u <= 0. && v <= 0. {
        return [1., 0., 0.];
    }
    let x = -ab.dot(b);
    let y = -ac.dot(b);
    if x >= 0. && y <= x {
        return [0., 1., 0.];
    }
    let vc = u * y - x * v;
    if vc <= 0. && u >= 0. && x <= 0. {
        let t = u / (u - x);
        return [1. - t, t, 0.];
    }
    let z = -ab.dot(c);
    let w = -ac.dot(c);
    if w >= 0. && z <= w {
        return [0., 0., 1.];
    }
    let vb = z * v - u * w;
    if vb <= 0. && v >= 0. && w <= 0. {
        let t = v / (v - w);
        return [1. - t, 0., t];
    }
    let va = x * w - z * y;
    if va <= 0. && y >= x && z >= w {
        let t = (y - x) / ((y - x) + (z - w));
        return [0., 1. - t, t];
    }
    let reciprocal = (va + vb + vc).recip();
    let [t, s] = [vb * reciprocal, vc * reciprocal];
    [1. - t - s, t, s]
}

fn simplex(vertices: &[Vertex]) -> Option<[f64; 4]> {
    let a = vertices[0].offset();
    if vertices.len() == 1 {
        return Some([1., 0., 0., 0.]);
    }
    let b = vertices[1].offset();
    if vertices.len() == 2 {
        let t = line(a, b);
        return Some([1. - t, t, 0., 0.]);
    }
    let c = vertices[2].offset();
    if vertices.len() == 3 {
        let [a, b, c] = triangle_weights(a, b, c);
        return Some([a, b, c, 0.]);
    }
    let points = [a, b, c, vertices[3].offset()];
    let mut best = (f64::INFINITY, None);
    for [a, b, c, d] in [[0, 1, 2, 3], [0, 2, 3, 1], [0, 3, 1, 2], [1, 3, 2, 0]] {
        let [x, y, z] = [points[a], points[b], points[c]];
        let n = (y - x).cross(z - x);
        let side = (points[d] - x).dot(n);
        if side.abs() < 1e-16 {
            return None;
        }
        if (-x.dot(n)) * side >= 0. {
            continue;
        }
        let [u, v, w] = triangle_weights(x, y, z);
        let dist = (u * x + v * y + w * z).length_squared();
        if dist < best.0 {
            let mut weights = [0.; 4];
            weights[a] = u;
            weights[b] = v;
            weights[c] = w;
            best = (dist, Some(weights));
        }
    }
    best.1
}

#[derive(Clone, Copy, Default)]
struct Point {
    local: [DVec3; 2],
    n: DVec3,
    distance: f64,
    feature: u64,
}

// Blender builds Bullet with double-precision support and witness arithmetic.
fn contact(
    a: &Core<'_>,
    pa: PatchPose,
    b: &Core<'_>,
    pb: PatchPose,
    threshold: f64,
) -> Option<Point> {
    let qa = pa.q;
    let qb = pb.q;
    let offset = (pb.p - pa.p) * 0.5;
    let margin = f64::from(a.margin) + f64::from(b.margin);
    let limit = margin + threshold;
    let support = |axis: DVec3| Vertex {
        a: qa * a.support64(qa.conjugate() * -axis) - offset,
        b: qb * b.support64(qb.conjugate() * axis) + offset,
    };
    let fallback = || {
        let relative = Pose {
            p: (pa.q.conjugate() * (pb.p - pa.p)).as_vec3(),
            q: Quat::from_array((pa.q.conjugate() * pb.q).to_array().map(|x| x as f32)),
        }
        .collision();
        let sample = contact_support_map_support_map(&relative, a, b, limit as f32)?;
        let distance = f64::from(sample.dist) - margin;
        let normal = pa.q * DVec3::from_array(sample.normal1.to_array().map(f64::from));
        let local_b = DVec3::from_array(sample.point2.to_array().map(f64::from))
            - pb.q.conjugate() * normal * f64::from(b.margin);
        let diff = (pb.p - pa.p) + pb.q * local_b;
        let local_a = pa.q.conjugate() * (diff - normal * distance);
        (distance <= threshold).then_some(Point {
            local: [local_a, local_b],
            n: normal,
            distance,
            feature: 0,
        })
    };
    let mut axis = DVec3::Y;
    let mut squared = f64::MAX;
    let mut vertices = [Vertex::default(); 4];
    let mut len = 0;
    let mut witness_b = DVec3::ZERO;
    for _ in 0..96 {
        let vertex = support(axis);
        let w = vertex.offset();
        let progress = axis.dot(w);
        if progress > 0. && progress * progress > squared * limit * limit {
            return None;
        }
        if vertices[..len]
            .iter()
            .any(|v| (v.offset() - w).length_squared() <= 1e-12)
            || squared - progress <= squared * 1e-12
        {
            break;
        }
        vertices[len] = vertex;
        len += 1;
        let Some(weights) = simplex(&vertices[..len]) else {
            return fallback();
        };
        let witness = |f: fn(Vertex) -> DVec3| match len {
            1 => f(vertices[0]),
            2 => f(vertices[0]) + (f(vertices[1]) - f(vertices[0])) * weights[1],
            _ => (0..len).map(|i| f(vertices[i]) * weights[i]).sum(),
        };
        let witness_a = witness(|v| v.a);
        witness_b = witness(|v| v.b);
        let next = witness_a - witness_b;
        let norm = next.length_squared();
        if norm < 1e-12 {
            return fallback();
        }
        for i in (0..len).rev() {
            if weights[i] == 0. {
                len -= 1;
                vertices[i] = vertices[len];
            }
        }
        if len == 4 {
            return fallback();
        }
        let done = squared - norm <= f64::EPSILON * squared;
        squared = norm;
        if done {
            break;
        }
        axis = next;
    }
    let norm = axis.length();
    let dist = norm - margin;
    if dist > threshold || squared == f64::MAX {
        return None;
    }
    let n = -axis / norm;
    let point_b = witness_b - n * (f64::from(b.margin) * norm / squared.sqrt());
    let point_a = point_b - n * dist;
    Some(Point {
        local: [
            qa.conjugate() * (point_a + offset),
            qb.conjugate() * (point_b - offset),
        ],
        n,
        distance: dist,
        feature: 0,
    })
}

#[derive(Default)]
struct Patch {
    points: [Point; 4],
    len: usize,
    generation: u64,
}

impl Patch {
    fn add(&mut self, mut point: Point, threshold: f64, next_feature: &mut u64) {
        let points = &mut self.points[..self.len];
        if let Some((i, _)) = points
            .iter()
            .enumerate()
            .filter_map(|(i, old)| {
                let d = (old.local[0] - point.local[0]).length_squared();
                (d < threshold * threshold).then_some((i, d))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
        {
            point.feature = points[i].feature;
            points[i] = point;
            return;
        }
        *next_feature += 1;
        point.feature = *next_feature;
        if self.len < 4 {
            self.points[self.len] = point;
            self.len += 1;
        } else {
            let deepest = points
                .iter()
                .enumerate()
                .filter(|(_, old)| old.distance < point.distance)
                .min_by(|a, b| a.1.distance.total_cmp(&b.1.distance))
                .map(|(i, _)| i);
            let mut best = (0., None);
            for (i, [a, b, c]) in [[1, 3, 2], [0, 3, 2], [0, 3, 1], [0, 2, 1]]
                .into_iter()
                .enumerate()
            {
                if Some(i) == deepest {
                    continue;
                }
                let area = (point.local[0] - points[a].local[0])
                    .cross(points[b].local[0] - points[c].local[0])
                    .length_squared();
                if best.1.is_none() || area > best.0 {
                    best = (area, Some(i));
                }
            }
            points[best.1.unwrap()] = point;
        }
    }

    fn refresh(&mut self, a: PatchPose, b: PatchPose, threshold: f64) {
        for i in (0..self.len).rev() {
            let point = &mut self.points[i];
            let delta = (b.p - a.p) + b.q.mul_vec3(point.local[1]) - a.q.mul_vec3(point.local[0]);
            let distance = delta.dot(point.n);
            if distance > threshold
                || (delta - point.n * distance).length_squared() > threshold * threshold
            {
                self.len -= 1;
                self.points[i] = self.points[self.len];
            } else {
                point.distance = distance;
            }
        }
    }
}

#[derive(Default)]
pub(super) struct ConvexPatches {
    cache: HashMap<[usize; 4], Patch>,
    triangles: Vec<u32>,
    generation: u64,
    next_feature: u64,
}

#[derive(Clone, Copy)]
struct PatchPose {
    p: DVec3,
    q: DQuat,
}

#[derive(Clone, Copy)]
pub(super) struct Part<'a> {
    collider: &'a Collider,
    bounds_pose: Pose,
    pose: PatchPose,
    center: DVec3,
    active: bool,
    compound: bool,
}

impl<'a> Part<'a> {
    pub fn new(collider: &'a Collider, bounds_pose: Pose, body: &Body) -> Self {
        Self {
            collider,
            bounds_pose,
            pose: PatchPose {
                p: body.position + body.rotation * collider.local.p.as_dvec3(),
                q: (body.rotation * DQuat::from_array(collider.local.q.to_array().map(f64::from)))
                    .normalize(),
            },
            center: body.position,
            active: body.active,
            compound: body.compound,
        }
    }

    fn bounds(self) -> Aabb {
        let margin = self.collider.margin
            * if self.collider.shape.as_cone().is_some() {
                2.
            } else {
                1.
            };
        self.collider
            .shape
            .compute_aabb(&self.bounds_pose.collision())
            .loosened(margin)
    }
}

impl ConvexPatches {
    pub fn handles(a: &Collider, b: &Collider) -> bool {
        a.shape.as_cone().is_some()
            || b.shape.as_cone().is_some()
            || a.shape.as_cylinder().is_some() && b.shape.as_cuboid().is_some()
            || b.shape.as_cylinder().is_some() && a.shape.as_cuboid().is_some()
    }

    pub fn begin(&mut self) {
        self.generation += 1;
    }
    pub fn end(&mut self) {
        self.cache
            .retain(|_, patch| patch.generation == self.generation && patch.len > 0);
    }

    pub fn collect<'a>(
        &mut self,
        key: [usize; 4],
        mut a: Part<'a>,
        mut b: Part<'a>,
        found: &mut Vec<Contact>,
    ) -> bool {
        // The stock dispatcher passes the child first for compound-vs-convex queries.
        let flipped = a.collider.shape.as_trimesh().is_some()
            || b.compound && !a.compound && b.collider.shape.as_trimesh().is_none();
        if flipped {
            std::mem::swap(&mut a, &mut b);
        }
        let Some(core_a) = Core::new(a.collider) else {
            return false;
        };
        let pa = a.pose;
        let threshold;
        let patch;
        if let Some(core_b) = Core::new(b.collider) {
            // A compound child algorithm is retained only while its shape AABB overlaps.
            if (a.compound || b.compound) && !a.bounds().intersects(&b.bounds()) {
                self.cache.remove(&key);
                return true;
            }
            let pb = b.pose;
            threshold = f64::from(core_a.threshold().min(core_b.threshold()));
            let result = contact(&core_a, pa, &core_b, pb, threshold);
            if result.is_none() && !self.cache.contains_key(&key) {
                return true;
            }
            patch = self.cache.entry(key).or_default();
            if let Some(point) = result {
                patch.add(point, threshold, &mut self.next_feature);
            }
            patch.refresh(pa, pb, threshold);
            Self::emit(key, patch, pa, pb, a.center, b.center, flipped, found);
        } else if let Some(mesh) = b.collider.shape.as_trimesh().filter(|_| !b.active) {
            threshold = f64::from(core_a.threshold());
            let bounds = a
                .collider
                .shape
                .compute_aabb(&b.bounds_pose.local(a.bounds_pose).collision())
                .loosened(a.collider.margin * 2. + b.collider.margin);
            self.triangles.clear();
            self.triangles.extend(
                mesh.bvh()
                    .intersect_aabb(&bounds)
                    .filter(|&i| (i as usize) < mesh.num_triangles()),
            );
            // Stable insertion order matters when a contact lies on a shared triangle edge.
            self.triangles.sort_unstable();
            patch = self.cache.entry(key).or_default();
            for &i in &self.triangles {
                let triangle = mesh.triangle(i);
                let core_b = Core {
                    part: None,
                    support: &triangle,
                    triangle: Some(triangle),
                    margin: b.collider.margin,
                };
                if let Some(point) = contact(&core_a, pa, &core_b, b.pose, threshold) {
                    patch.add(point, threshold, &mut self.next_feature);
                }
            }
            patch.refresh(pa, b.pose, threshold);
            Self::emit(key, patch, pa, b.pose, a.center, b.center, flipped, found);
        } else {
            return false;
        }
        patch.generation = self.generation;
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        key: [usize; 4],
        patch: &Patch,
        a: PatchPose,
        b: PatchPose,
        ca: DVec3,
        cb: DVec3,
        flipped: bool,
        found: &mut Vec<Contact>,
    ) {
        for p in &patch.points[..patch.len] {
            let ra = (a.p - ca) + a.q.mul_vec3(p.local[0]);
            let rb = (b.p - cb) + b.q.mul_vec3(p.local[1]);
            let (ra, rb, normal) = if flipped {
                (rb, ra, -p.n)
            } else {
                (ra, rb, p.n)
            };
            found.push(Contact {
                a: key[0],
                b: key[2],
                normal: normal.as_vec3(),
                ra: ra.as_vec3(),
                rb: rb.as_vec3(),
                distance: p.distance as f32,
                feature: p.feature,
            });
        }
    }
}
