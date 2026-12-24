//! Narrow phase via Parry. Contact, friction and split-impulse rows share the
//! same inverse mass and inertia as rigid-body joint rows.
use super::{Body, Collider, ERP, Joint, Pose, Row};
use glam::Vec3;
use parry3d::{
    bounding_volume::{Aabb, BoundingVolume},
    query::{ContactManifold, DefaultQueryDispatcher, PersistentQueryDispatcher},
};
use std::collections::HashSet;

#[path = "rigid_contact_patch.rs"]
mod patch;

const CONTACT_DISTANCE: f32 = 0.003;
const PERSISTENCE: f32 = 0.02;
const WARMSTART: f32 = 0.85;

#[allow(clippy::too_many_arguments)]
fn cylinder_caps(
    a: usize,
    b: usize,
    aa: &Body,
    bb: &Body,
    la: &Collider,
    lb: &Collider,
    pa: Pose,
    pb: Pose,
    found: &mut Vec<Contact>,
) -> bool {
    let (Some(ca), Some(cb)) = (la.shape.as_cylinder(), lb.shape.as_cylinder()) else {
        return false;
    };
    let axis_a = pa.q * Vec3::Y;
    let axis_b = pb.q * Vec3::Y;
    let direction = pb.p - pa.p;
    let a_axis = axis_a * direction.dot(axis_a).signum();
    let b_axis = axis_b * a_axis.dot(axis_b).signum();
    let alignment = a_axis.dot(b_axis);
    if alignment < 0.9995 {
        return false;
    }
    let p = pa.p + a_axis * ca.half_height;
    let q = pb.p - b_axis * cb.half_height;
    let delta = q - p;
    let lateral = delta - a_axis * delta.dot(a_axis);
    let span = lateral.length();
    let radius = ca.radius.min(cb.radius) - span * 0.5;
    if radius <= 0.1 * ca.radius.min(cb.radius) || delta.dot(a_axis).abs() > 4. * CONTACT_DISTANCE {
        return false;
    }
    let u = a_axis.any_orthonormal_vector() * (radius * 0.68);
    let v = a_axis.cross(u);
    for offset in [u + v, -u + v, -u - v, u - v] {
        let hit = p + lateral * 0.5 + offset;
        let distance = (q - hit).dot(b_axis) / alignment;
        if distance <= CONTACT_DISTANCE {
            found.push(Contact {
                a,
                b,
                normal: a_axis,
                ra: hit - aa.pose.p,
                rb: hit + a_axis * distance - bb.pose.p,
                distance,
                feature: 0,
            });
        }
    }
    true
}

struct Contact {
    a: usize,
    b: usize,
    normal: Vec3,
    ra: Vec3,
    rb: Vec3,
    distance: f32,
    feature: u64,
}
struct Rows {
    normal: Row,
    split: Option<Row>,
    tangent: Row,
    friction: f32,
    local: [Vec3; 2],
    feature: u64,
    used: bool,
}

#[derive(Default)]
pub(super) struct Contacts {
    found: Vec<Contact>,
    rows: Vec<Rows>,
    previous: Vec<Rows>,
    broad: Vec<(Option<Aabb>, Vec<(Pose, Aabb)>)>,
    split_v: Vec<(Vec3, Vec3)>,
    manifolds: Vec<ContactManifold<(), ()>>,
    convex_patches: patch::ConvexPatches,
    suppressed: HashSet<(usize, usize)>,
}
impl Contacts {
    pub fn collect(
        &mut self,
        bodies: &mut [Body],
        joints: &[Joint],
        unsupported: &mut Vec<(usize, usize)>,
    ) {
        self.found.clear();
        self.convex_patches.begin();
        self.broad.resize_with(bodies.len(), Default::default);
        self.suppressed.clear();
        self.suppressed.extend(
            joints
                .iter()
                .filter(|j| j.suppress_contact && j.enabled && !j.broken)
                .map(|j| if j.a < j.b { (j.a, j.b) } else { (j.b, j.a) }),
        );
        for (body, (bounds, parts)) in bodies.iter().zip(&mut self.broad) {
            *bounds = None;
            parts.clear();
            for collider in &body.colliders {
                let world = body.pose.world(collider.collision_local());
                let aabb = collider
                    .shape
                    .compute_aabb(&world.collision())
                    .loosened(collider.margin + CONTACT_DISTANCE);
                *bounds = Some(bounds.map_or(aabb, |b| b.merged(&aabb)));
                parts.push((world, aabb));
            }
        }
        for a in 0..bodies.len() {
            let Some(bounds_a) = self.broad[a].0 else {
                continue;
            };
            let aa = &bodies[a];
            let mask = aa.groups;
            for b in a + 1..bodies.len() {
                let bb = &bodies[b];
                if (!aa.dynamic() && !bb.dynamic())
                    || (aa.sleeping && bb.sleeping)
                    || mask & bb.groups == 0
                    || self.suppressed.contains(&(a, b))
                    || !self.broad[b]
                        .0
                        .is_some_and(|bounds| bounds_a.intersects(&bounds))
                {
                    continue;
                }
                for (ia, (la, (pa, ba))) in aa.colliders.iter().zip(&self.broad[a].1).enumerate() {
                    for (ib, (lb, (pb, bbounds))) in
                        bb.colliders.iter().zip(&self.broad[b].1).enumerate()
                    {
                        if !ba.intersects(bbounds) {
                            continue;
                        }
                        if cylinder_caps(a, b, aa, bb, la, lb, *pa, *pb, &mut self.found) {
                            continue;
                        }
                        if patch::ConvexPatches::handles(la, lb)
                            && self.convex_patches.collect(
                                [a, ia, b, ib],
                                patch::Part::new(la, *pa, aa),
                                patch::Part::new(lb, *pb, bb),
                                &mut self.found,
                            )
                        {
                            continue;
                        }
                        // The sphere-triangle narrow phase uses the sphere's radius, not the
                        // margin of the individual triangle.
                        let sphere_triangle = (la.shape.as_ball().is_some()
                            && lb.shape.as_trimesh().is_some())
                            || (lb.shape.as_ball().is_some() && la.shape.as_trimesh().is_some());
                        let margin = if sphere_triangle {
                            0.
                        } else {
                            la.margin + lb.margin
                        };
                        let first = self.found.len();
                        self.manifolds.clear();
                        let relative = pa.local(*pb).collision();
                        if DefaultQueryDispatcher
                            .contact_manifolds(
                                &relative,
                                &*la.shape,
                                &*lb.shape,
                                margin + CONTACT_DISTANCE,
                                &mut self.manifolds,
                                &mut None,
                            )
                            .is_err()
                        {
                            if !unsupported.contains(&(a, b)) {
                                unsupported.push((a, b));
                            }
                            continue;
                        }
                        for manifold in &self.manifolds {
                            let n = pa.q * Vec3::from_array(manifold.local_n1.to_array());
                            for point in manifold.contacts() {
                                let distance = point.dist - margin;
                                if distance > CONTACT_DISTANCE {
                                    continue;
                                }
                                let p1 = pa.p + pa.q * Vec3::from_array(point.local_p1.to_array());
                                let p2 = pb.p + pb.q * Vec3::from_array(point.local_p2.to_array());
                                let ra = p1 - aa.pose.p;
                                let rb = p2 - bb.pose.p;
                                if self.found[first..].iter().any(|other| {
                                    (other.ra - ra).length_squared() < 1e-8
                                        && (other.rb - rb).length_squared() < 1e-8
                                        && other.normal.dot(n) > 0.999
                                }) {
                                    continue;
                                }
                                self.found.push(Contact {
                                    a,
                                    b,
                                    normal: n,
                                    ra,
                                    rb,
                                    distance,
                                    feature: 0,
                                });
                            }
                        }
                    }
                }
            }
        }
        self.convex_patches.end();
        for c in &self.found {
            let moving = |body: &Body| {
                !body.sleeping
                    && (body.dynamic() || body.v.length_squared() + body.w.length_squared() > 1e-9)
            };
            let (wa, wb) = (moving(&bodies[c.b]), moving(&bodies[c.a]));
            if wa {
                bodies[c.a].wake();
            }
            if wb {
                bodies[c.b].wake();
            }
        }
    }

    pub fn prepare(&mut self, bodies: &[Body], dt: f32, split: bool) {
        std::mem::swap(&mut self.rows, &mut self.previous);
        self.rows.clear();
        for row in &mut self.previous {
            row.used = false;
        }
        self.split_v.clear();
        if split {
            self.split_v.resize(bodies.len(), (Vec3::ZERO, Vec3::ZERO));
        }
        for &Contact {
            a,
            b,
            normal: n,
            ra,
            rb,
            distance,
            feature,
        } in &self.found
        {
            let (aa, bb) = (&bodies[a], &bodies[b]);
            if aa.sleeping || bb.sleeping {
                continue;
            }
            let mut row = Row::linear(bodies, a, b, n, ra, rb);
            if row.inv_diag == 0. {
                continue;
            }
            let rel = row.velocity(bodies);
            let restitution = if rel < -0.2 {
                -rel * (aa.restitution * bb.restitution)
            } else {
                0.
            };
            row.limits = [0., f32::INFINITY];
            let correction = -distance.min(0.) * ERP / dt;
            // Bullet switches to the push-velocity channel on deep contacts only.
            let push = (split && distance < -0.04).then(|| Row {
                target: correction,
                ..row
            });
            row.target =
                restitution + if push.is_none() { correction } else { 0. } - distance.max(0.) / dt;
            // Blender's default solver uses one velocity-dependent friction
            // direction. At rest, use the first Bullet plane-space tangent.
            let velocity = bb.v + bb.w.cross(rb) - aa.v - aa.w.cross(ra);
            let lateral = velocity - n * rel;
            let direction = if lateral.length_squared() > f32::EPSILON {
                lateral.normalize()
            } else if n.z.abs() > std::f32::consts::FRAC_1_SQRT_2 {
                Vec3::new(0., -n.z, n.y).normalize()
            } else {
                Vec3::new(-n.y, n.x, 0.).normalize()
            };
            let local = [aa.pose.q.conjugate() * ra, bb.pose.q.conjugate() * rb];
            let friction = (aa.friction * bb.friction).min(10.);
            let tangent = Row::linear(bodies, a, b, direction, ra, rb);
            if feature != 0 || restitution == 0. && distance <= 0.001 {
                let first = self
                    .previous
                    .partition_point(|old| (old.normal.a, old.normal.b) < (a, b));
                if let Some(previous) = self.previous[first..]
                    .iter_mut()
                    .take_while(|old| (old.normal.a, old.normal.b) == (a, b))
                    .filter(|old| !old.used)
                    .filter_map(|old| {
                        if feature != 0 || old.feature != 0 {
                            return (old.feature == feature).then_some((0., old));
                        }
                        if old.normal.n.dot(n) <= 0.98 {
                            return None;
                        }
                        let error = (old.local[0] - local[0])
                            .length_squared()
                            .max((old.local[1] - local[1]).length_squared());
                        (error < PERSISTENCE * PERSISTENCE).then_some((error, old))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, old)| old)
                {
                    previous.used = true;
                    row.lambda = previous.normal.lambda * WARMSTART;
                }
            }
            self.rows.push(Rows {
                normal: row,
                split: push,
                tangent,
                friction,
                local,
                feature,
                used: false,
            });
        }
    }
    pub fn warmstart(&self, bodies: &mut [Body]) {
        for row in &self.rows {
            if row.normal.lambda != 0. {
                row.normal.apply(bodies, row.normal.lambda);
            }
        }
    }

    pub fn solve(&mut self, bodies: &mut [Body]) {
        for row in &mut self.rows {
            row.normal.solve(bodies);
        }
        for row in &mut self.rows {
            let max = row.normal.lambda * row.friction;
            row.tangent.limits = [-max, max];
            row.tangent.solve(bodies);
        }
    }
    pub fn split(&mut self, bodies: &[Body], iterations: usize) {
        if self.split_v.is_empty() {
            return;
        }
        for _ in 0..iterations {
            for group in &mut self.rows {
                let Some(r) = &mut group.split else {
                    continue;
                };
                let (v_a, w_a) = self.split_v[r.a];
                let (v_b, w_b) = self.split_v[r.b];
                let rel = r.n.dot(v_b - v_a) + r.ja.dot(w_a) + r.jb.dot(w_b);
                let next = (r.lambda + (r.target - rel) * r.inv_diag).max(0.);
                let impulse = next - r.lambda;
                r.lambda = next;
                self.split_v[r.a].0 -= r.n * (impulse * r.inv_a);
                self.split_v[r.a].1 += r.inv_j_a * impulse;
                self.split_v[r.b].0 += r.n * (impulse * r.inv_b);
                self.split_v[r.b].1 += r.inv_j_b * impulse;
            }
        }
        debug_assert_eq!(self.split_v.len(), bodies.len());
    }
    pub fn push(&self, i: usize) -> (Vec3, Vec3) {
        self.split_v.get(i).copied().unwrap_or_default()
    }
}
