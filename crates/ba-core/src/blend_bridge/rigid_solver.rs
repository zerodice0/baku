//! Rigid-body integration and projected sequential impulses. Jacobian rows use
//! the velocity of endpoint B relative to A, in world space.
use glam::{DQuat, DVec3, EulerRot, Mat4, Quat, Vec3};
use parry3d::{
    math::{Pose as CollisionPose, Vector},
    shape::SharedShape,
};

#[path = "rigid_contacts.rs"]
mod contacts;

#[derive(Clone, Copy)]
pub(super) struct Pose {
    pub p: Vec3,
    pub q: Quat,
}
impl Pose {
    pub const IDENTITY: Self = Self {
        p: Vec3::ZERO,
        q: Quat::IDENTITY,
    };
    pub fn matrix(matrix: Mat4) -> Option<(Self, Vec3)> {
        if !matrix.is_finite() || matrix.determinant().abs() < 1e-15 {
            return None;
        }
        let (scale, q, p) = matrix.to_scale_rotation_translation();
        Some((
            Self {
                p,
                q: q.normalize(),
            },
            scale,
        ))
    }
    pub fn scaled(self, scale: Vec3) -> Mat4 {
        Mat4::from_scale_rotation_translation(scale, self.q, self.p)
    }
    pub fn local(self, world: Self) -> Self {
        Self {
            p: self.q.conjugate() * (world.p - self.p),
            q: self.q.conjugate() * world.q,
        }
    }
    pub fn world(self, local: Self) -> Self {
        Self {
            p: self.p + self.q * local.p,
            q: self.q * local.q,
        }
    }
    pub(super) fn collision(self) -> CollisionPose {
        CollisionPose::from_parts(
            Vector::from_array(self.p.to_array()),
            parry3d::math::Rotation::from_array(self.q.to_array()),
        )
    }
}

pub(super) struct Collider {
    pub local: Pose,
    pub shape: SharedShape,
    pub margin: f32,
    pub embedded_margin: f32,
}

impl Collider {
    pub(super) fn collision_local(&self) -> Pose {
        let mut pose = self.local;
        // Blender's cones and cylinders are Z-up; Parry's are Y-up.
        if self.shape.as_cone().is_some() || self.shape.as_cylinder().is_some() {
            pose.q *= Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
        }
        pose
    }
}

pub(super) struct Body {
    pub pose: Pose,
    pub position: DVec3,
    pub rotation: DQuat,
    pub colliders: Vec<Collider>,
    pub compound: bool,
    pub inverse_inertia: Vec3,
    pub mass: f32,
    pub active: bool,
    pub kinematic: bool,
    pub disabled: bool,
    pub groups: u32,
    pub damping: [f32; 2],
    pub friction: f32,
    pub restitution: f32,
    pub sleeping: bool,
    pub deactivation: Option<[f32; 2]>,
    pub v: Vec3,
    pub w: Vec3,
    pub idle: f32,
}
impl Body {
    fn dynamic(&self) -> bool {
        self.active && !self.kinematic && !self.disabled
    }
    fn inv_mass(&self) -> f32 {
        if self.dynamic() {
            self.mass.recip()
        } else {
            0.
        }
    }
    fn apply_i(&self, v: Vec3) -> Vec3 {
        if self.dynamic() {
            self.pose.q * (self.inverse_inertia * (self.pose.q.conjugate() * v))
        } else {
            Vec3::ZERO
        }
    }
    pub fn driven(&self) -> bool {
        !self.dynamic()
    }
    pub fn drive(&mut self, pose: Pose, inv_dt: f32) {
        self.v = (pose.p - self.pose.p) * inv_dt;
        self.w = rotation_vector(pose.q * self.pose.q.conjugate()) * inv_dt;
        self.set_pose(pose);
    }
    pub fn set_pose(&mut self, pose: Pose) {
        self.position = pose.p.as_dvec3();
        self.rotation = DQuat::from_array(pose.q.to_array().map(f64::from)).normalize();
        self.pose = pose;
    }
    fn wake(&mut self) {
        if self.sleeping {
            self.sleeping = false;
            self.idle = 0.;
        }
    }
}

fn rotation_vector(q: Quat) -> Vec3 {
    (if q.w < 0. { -q } else { q }).normalize().to_scaled_axis()
}

#[derive(Clone, Copy)]
pub(super) struct Spring {
    pub stiffness: f32,
    pub damping: f32,
    pub legacy: bool,
}
#[derive(Clone, Copy)]
pub(super) struct Motor {
    pub velocity: f32,
    pub max_force: f32,
}
#[derive(Clone, Copy)]
pub(super) struct Axis {
    pub limits: [f32; 2],
    pub spring: Option<Spring>,
    pub motor: Option<Motor>,
}
impl Axis {
    pub const FREE: Self = Self {
        limits: [1., -1.],
        spring: None,
        motor: None,
    };
    pub const LOCK: Self = Self {
        limits: [0., 0.],
        ..Self::FREE
    };
}

pub(super) struct Joint {
    pub a: usize,
    pub b: usize,
    pub frames: [Pose; 2],
    pub axes: [Axis; 6],
    pub kind: i64,
    pub enabled: bool,
    pub broken: bool,
    pub suppress_contact: bool,
    pub breaking_impulse: f32,
    pub iterations: Option<usize>,
}

#[derive(Clone, Copy)]
struct Row {
    a: usize,
    b: usize,
    n: Vec3,
    ja: Vec3,
    jb: Vec3,
    inv_j_a: Vec3,
    inv_j_b: Vec3,
    inv_a: f32,
    inv_b: f32,
    inv_diag: f32,
    target: f32,
    limits: [f32; 2],
    lambda: f32,
}
impl Row {
    fn linear(bodies: &[Body], a: usize, b: usize, n: Vec3, ra: Vec3, rb: Vec3) -> Self {
        Self::new(bodies, a, b, n, -ra.cross(n), rb.cross(n))
    }
    fn angular(bodies: &[Body], a: usize, b: usize, n: Vec3) -> Self {
        Self::new(bodies, a, b, Vec3::ZERO, -n, n)
    }
    fn new(bodies: &[Body], a: usize, b: usize, n: Vec3, ja: Vec3, jb: Vec3) -> Self {
        let (aa, bb) = (&bodies[a], &bodies[b]);
        let (inv_a, inv_b) = (aa.inv_mass(), bb.inv_mass());
        let (inv_j_a, inv_j_b) = (aa.apply_i(ja), bb.apply_i(jb));
        let diag = (inv_a + inv_b) * n.length_squared() + ja.dot(inv_j_a) + jb.dot(inv_j_b);
        Self {
            a,
            b,
            n,
            ja,
            jb,
            inv_j_a,
            inv_j_b,
            inv_a,
            inv_b,
            inv_diag: if diag > 1e-9 { diag.recip() } else { 0. },
            target: 0.,
            limits: [f32::NEG_INFINITY, f32::INFINITY],
            lambda: 0.,
        }
    }
    fn velocity(self, bodies: &[Body]) -> f32 {
        let (a, b) = (&bodies[self.a], &bodies[self.b]);
        self.n.dot(b.v - a.v) + self.ja.dot(a.w) + self.jb.dot(b.w)
    }
    fn apply(self, bodies: &mut [Body], delta: f32) {
        bodies[self.a].v -= self.n * (delta * self.inv_a);
        bodies[self.a].w += self.inv_j_a * delta;
        bodies[self.b].v += self.n * (delta * self.inv_b);
        bodies[self.b].w += self.inv_j_b * delta;
    }
    fn solve(&mut self, bodies: &mut [Body]) {
        let next = (self.lambda + (self.target - self.velocity(bodies)) * self.inv_diag)
            .clamp(self.limits[0], self.limits[1]);
        let delta = next - self.lambda;
        self.lambda = next;
        self.apply(bodies, delta);
    }
}

const ERP: f32 = 0.2;
fn joint_rows(joint: &Joint, bodies: &[Body], dt: f32, iterations: usize, rows: &mut Vec<Row>) {
    let (a, b) = (joint.a, joint.b);
    let (aa, bb) = (&bodies[a], &bodies[b]);
    if !aa.dynamic() && !bb.dynamic() {
        return;
    }
    let [fa, fb] = [
        aa.pose.world(joint.frames[0]),
        bb.pose.world(joint.frames[1]),
    ];
    let (ra, rb) = (fa.p - aa.pose.p, fb.p - bb.pose.p);
    let delta = fb.p - fa.p;
    let relative = (fa.q.conjugate() * fb.q).normalize();
    let (x, y, z) = relative.to_euler(EulerRot::XYZEx);
    let angle = match joint.kind {
        // Hinge uses the twist of B about its Z axis. Alignment rows use the swing.
        1 => {
            let twist = 2. * relative.z.atan2(relative.w);
            let twist = (twist + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            let swing = rotation_vector(relative * Quat::from_rotation_z(-twist));
            Vec3::new(swing.x, swing.y, twist)
        }
        5 | 6 | 11 => Vec3::new(x, y, z),
        _ => rotation_vector(relative),
    };
    let lin = [fa.q * Vec3::X, fa.q * Vec3::Y, fa.q * Vec3::Z];
    // Euler XYZ angular rows are built from B's X and A's Z axes (Bullet's 6DoF basis).
    let ay = lin[2]
        .cross(fb.q * Vec3::X)
        .try_normalize()
        .unwrap_or(lin[1]);
    let angular = if matches!(joint.kind, 5 | 6 | 11) {
        [
            ay.cross(lin[2]).normalize_or_zero(),
            ay,
            (fb.q * Vec3::X).cross(ay).normalize_or_zero(),
        ]
    } else {
        lin
    };
    for (i, axis) in joint.axes.into_iter().enumerate() {
        if axis.limits[0] > axis.limits[1] && axis.spring.is_none() && axis.motor.is_none() {
            continue;
        }
        let idx = i % 3;
        let (base, error) = if i < 3 {
            let n = if joint.kind == 0 {
                [Vec3::X, Vec3::Y, Vec3::Z][idx]
            } else {
                lin[idx]
            };
            (Row::linear(bodies, a, b, n, ra, rb), delta.dot(n))
        } else {
            (Row::angular(bodies, a, b, angular[idx]), angle[idx])
        };
        if base.inv_diag == 0. {
            continue;
        }
        let cap = joint.breaking_impulse;
        let [low, high] = axis.limits;
        if low == high || (low < high && (error < low || error > high)) {
            let mut row = base;
            let target = error.clamp(low, high);
            let erp = if joint.kind == 1 && i == 5 { 0.18 } else { ERP };
            row.target = (target - error) * erp / dt;
            row.limits = if low == high {
                [-cap, cap]
            } else if error < low {
                [0., cap]
            } else {
                [-cap, 0.]
            };
            rows.push(row);
        }
        if let Some(motor) = axis.motor {
            let mut row = base;
            row.target = motor.velocity;
            let limit = cap.min(motor.max_force * dt);
            row.limits = [-limit, limit];
            rows.push(row);
        }
        if let Some(spring) = axis.spring {
            let mut row = base;
            if spring.legacy {
                // Spring1 uses a capped motor, not a velocity-proportional damper.
                let force = -spring.stiffness * error;
                row.target = force * spring.damping / (dt * iterations as f32);
                let limit = cap.min(force.abs() * dt);
                row.limits = [-limit, limit];
            } else {
                let mass = row.inv_diag.recip();
                let stiffness = spring.stiffness.min(mass / (16. * dt * dt));
                let damping = spring.damping.min(mass / dt);
                let drag = -damping * row.velocity(bodies) * dt;
                let impulse = -stiffness * error * dt + drag;
                row.target = impulse.signum() * 1e20;
                row.limits = [
                    impulse.min(drag).max(-cap).min(0.),
                    impulse.max(drag).min(cap).max(0.),
                ];
            }
            rows.push(row);
        }
    }
}

#[derive(Default)]
pub(super) struct Solver {
    rows: Vec<Row>,
    joints: Vec<(usize, std::ops::Range<usize>, usize)>,
    contacts: contacts::Contacts,
}
impl Solver {
    pub fn step(
        &mut self,
        bodies: &mut [Body],
        joints: &mut [Joint],
        gravity: Vec3,
        forces: &[Vec3],
        dt: f32,
        iterations: usize,
        split: bool,
        unsupported: &mut Vec<(usize, usize)>,
    ) {
        self.contacts.collect(bodies, joints, unsupported);
        for joint in joints.iter().filter(|j| j.enabled && !j.broken) {
            let a = &bodies[joint.a];
            let b = &bodies[joint.b];
            let wake = |o: &Body| {
                !o.sleeping && (o.dynamic() || o.v.length_squared() + o.w.length_squared() > 1e-9)
            };
            let (wake_a, wake_b) = (wake(b), wake(a));
            if wake_a {
                bodies[joint.a].wake();
            }
            if wake_b {
                bodies[joint.b].wake();
            }
        }
        // Bullet damps the velocity from the preceding step, then adds this step's forces.
        for (body, force) in bodies.iter_mut().zip(forces) {
            if !body.dynamic() {
                continue;
            }
            if *force != Vec3::ZERO {
                body.wake();
            }
            if body.sleeping {
                continue;
            }
            body.v *= (1. - body.damping[0]).powf(dt);
            body.w *= (1. - body.damping[1]).powf(dt);
        }
        self.rows.clear();
        self.joints.clear();
        let mut count = iterations;
        for (index, joint) in joints.iter().enumerate() {
            if !joint.enabled
                || joint.broken
                || bodies[joint.a].sleeping && bodies[joint.b].sleeping
            {
                continue;
            }
            let start = self.rows.len();
            let n = joint.iterations.unwrap_or(iterations);
            count = count.max(n);
            joint_rows(joint, bodies, dt, iterations, &mut self.rows);
            self.joints.push((index, start..self.rows.len(), n));
        }
        self.contacts.prepare(bodies, dt, split);
        for (body, force) in bodies.iter_mut().zip(forces) {
            if body.dynamic() && !body.sleeping {
                body.v += (gravity + *force * body.inv_mass()) * dt;
            }
        }
        self.contacts.warmstart(bodies);
        for iteration in 0..count {
            for (_, range, n) in &self.joints {
                if iteration < *n {
                    for row in &mut self.rows[range.clone()] {
                        row.solve(bodies);
                    }
                }
            }
            if iteration < iterations {
                self.contacts.solve(bodies);
            }
        }
        for (index, range, _) in &self.joints {
            let j = &mut joints[*index];
            j.broken |= self.rows[range.clone()]
                .iter()
                .any(|r| r.lambda.abs() >= j.breaking_impulse);
        }
        self.contacts.split(bodies, iterations);
        for (i, body) in bodies.iter_mut().enumerate() {
            if !body.dynamic() || body.sleeping {
                continue;
            }
            let (push, turn) = self.contacts.push(i);
            body.position += (body.v.as_dvec3() + push.as_dvec3()) * f64::from(dt);
            body.pose.p = body.position.as_vec3();
            // Bullet suppresses angular displacement from the split channel.
            let turn = (body.w.as_dvec3() + turn.as_dvec3() * 0.1) * f64::from(dt);
            let factor = (std::f64::consts::FRAC_PI_4 / turn.length()).min(1.);
            body.rotation = (DQuat::from_scaled_axis(turn * factor) * body.rotation).normalize();
            body.pose.q = Quat::from_array(body.rotation.to_array().map(|x| x as f32));
            if let Some([linear, angular]) = body.deactivation {
                if body.v.length_squared() < linear * linear
                    && body.w.length_squared() < angular * angular
                {
                    body.idle += dt;
                    if body.idle > 2. {
                        body.sleeping = true;
                        body.v = Vec3::ZERO;
                        body.w = Vec3::ZERO;
                    }
                } else {
                    body.idle = 0.;
                }
            }
        }
    }
}
