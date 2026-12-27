use glam::{Mat4, Quat, Vec3};
use std::ffi::{c_int, c_void};
use std::ptr::NonNull;

#[derive(Clone, Copy)]
pub(super) struct Pose {
    pub p: Vec3,
    pub q: Quat,
}

impl Pose {
    pub fn matrix(matrix: Mat4) -> Option<(Self, Vec3)> {
        if !matrix.is_finite() || matrix.determinant().abs() < 1e-15 {
            return None;
        }
        let (scale, q, p) = matrix.to_scale_rotation_translation();
        Some((Self { p, q: q.normalize() }, scale))
    }

    pub fn scaled(self, scale: Vec3) -> Mat4 {
        Mat4::from_scale_rotation_translation(scale, self.q, self.p)
    }

    fn quaternion(self) -> [f32; 4] {
        [self.q.w, self.q.x, self.q.y, self.q.z]
    }
}

pub(super) struct Shape(NonNull<c_void>);

impl Shape {
    pub fn new(
        kind: i64,
        half: Vec3,
        margin: f32,
        vertices: &[[f32; 3]],
        triangles: &[[u32; 3]],
        active: bool,
        custom: bool,
    ) -> Self {
        let count = c_int::try_from(vertices.len()).unwrap_or(0);
        let faces = c_int::try_from(triangles.len()).unwrap_or(0);
        Self(nonnull(unsafe {
            ba_bullet_shape(kind as c_int, &half.to_array(), margin, vertices.as_ptr(), count,
                            triangles.as_ptr(), faces, active, custom)
        }))
    }

    pub fn add(&mut self, child: Shape, local: Pose) {
        unsafe {
            RB_compound_add_child_shape(self.0.as_ptr(), child.0.as_ptr(), &local.p.to_array(),
                                        &local.quaternion());
        }
        std::mem::forget(child);
    }

    pub fn margin(&self) -> f32 {
        unsafe { RB_shape_get_margin(self.0.as_ptr()) }
    }

    pub fn update_mesh(&self, vertices: &[[f32; 3]], min: Vec3, max: Vec3) {
        if let Ok(count) = c_int::try_from(vertices.len()) {
            unsafe { RB_shape_trimesh_update(self.0.as_ptr(), vertices.as_ptr(), count, 12,
                                             &min.to_array(), &max.to_array()) };
        }
    }
}

impl Drop for Shape {
    fn drop(&mut self) {
        unsafe { RB_shape_delete(self.0.as_ptr()) }
    }
}

pub(super) struct Body {
    pub pose: Pose,
    pub mass: f32,
    pub active: bool,
    pub kinematic: bool,
    pub disabled: bool,
    pub damping: [f32; 2],
    pub friction: f32,
    pub restitution: f32,
    pub sleeping: bool,
    pub deactivation: bool,
    pub thresholds: [f32; 2],
    pub v: Vec3,
}

impl Body {
    pub fn driven(&self) -> bool {
        !self.active || self.kinematic || self.disabled
    }
}

#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
struct BodyProperties {
    mass: f32,
    friction: f32,
    restitution: f32,
    damping: [f32; 2],
    thresholds: [f32; 2],
    kinematic: c_int,
    deactivation: c_int,
}

impl From<&Body> for BodyProperties {
    fn from(b: &Body) -> Self {
        Self {
            mass: if b.driven() { 0. } else { b.mass },
            friction: b.friction,
            restitution: b.restitution,
            damping: b.damping,
            thresholds: b.thresholds,
            kinematic: (b.kinematic || b.disabled).into(),
            deactivation: b.deactivation.into(),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
#[repr(C)]
pub(super) struct Axis {
    pub limits: [f32; 2],
    pub stiffness: f32,
    pub damping: f32,
    pub velocity: f32,
    pub max_force: f32,
    pub spring: c_int,
    pub motor: c_int,
}

impl Axis {
    pub const FREE: Self = Self {
        limits: [0., -1.],
        stiffness: 0.,
        damping: 0.,
        velocity: 0.,
        max_force: 0.,
        spring: 0,
        motor: 0,
    };
}

#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
pub(super) struct JointProperties {
    pub axes: [Axis; 6],
    pub threshold: f32,
    pub iterations: c_int,
    pub enabled: c_int,
    pub suppress_contact: c_int,
}

pub(super) struct Joint {
    pub a: usize,
    pub b: usize,
    pub pivot: Pose,
    pub kind: i64,
    pub legacy: bool,
    pub props: JointProperties,
}

struct BodyState {
    ptr: NonNull<c_void>,
    shape: Shape,
    props: BodyProperties,
    scale: Vec3,
    embedded_margin: f32,
}

struct JointState {
    ptr: NonNull<c_void>,
    props: JointProperties,
}

pub(super) struct Solver {
    world: NonNull<c_void>,
    bodies: Vec<BodyState>,
    joints: Vec<JointState>,
}

// Each solver owns a separate sequential Bullet world, its bodies, shapes,
// and constraints. Moving the owner between threads doesn't share the world.
unsafe impl Send for Solver {}

impl Solver {
    pub fn new(gravity: Vec3, iterations: i32, split: bool, bodies: usize) -> Self {
        let world = nonnull(unsafe { RB_dworld_new(&gravity.to_array()) });
        unsafe {
            RB_dworld_set_solver_iterations(world.as_ptr(), iterations);
            RB_dworld_set_split_impulse(world.as_ptr(), split.into());
        }
        Self { world, bodies: Vec::with_capacity(bodies), joints: Vec::new() }
    }

    pub fn add_body(&mut self, b: &Body, shape: Shape, locks: c_int, groups: c_int, embedded: bool) {
        let props = BodyProperties::from(b);
        let ptr = nonnull(unsafe {
            ba_bullet_add_body(self.world.as_ptr(), shape.0.as_ptr(), &b.pose.p.to_array(),
                               &b.pose.quaternion(), &props, locks, groups, b.sleeping || !b.active)
        });
        let embedded_margin = if embedded { shape.margin() } else { -1. };
        self.bodies.push(BodyState { ptr, shape, props, scale: Vec3::ONE, embedded_margin });
    }

    pub fn add_joint(&mut self, j: &Joint) {
        let ptr = nonnull(unsafe {
            ba_bullet_add_joint(self.world.as_ptr(), self.bodies[j.a].ptr.as_ptr(),
                                self.bodies[j.b].ptr.as_ptr(), &j.pivot.p.to_array(),
                                &j.pivot.quaternion(), j.kind as c_int, j.legacy, &j.props)
        });
        self.joints.push(JointState { ptr, props: j.props });
    }

    pub fn sync_body(&mut self, i: usize, b: &Body) {
        let state = &mut self.bodies[i];
        let props = BodyProperties::from(b);
        if props != state.props {
            let mode_changed = props.kinematic != state.props.kinematic;
            let dynamic_changed = (props.mass == 0.) != (state.props.mass == 0.);
            unsafe {
                ba_bullet_update_body(self.world.as_ptr(), state.ptr.as_ptr(), &props,
                                      props.mass != state.props.mass || mode_changed,
                                      props.deactivation != state.props.deactivation,
                                      mode_changed || dynamic_changed);
            }
            state.props = props;
        }
    }

    pub fn sync_joint(&mut self, i: usize, j: &Joint) {
        let state = &mut self.joints[i];
        if j.props != state.props {
            unsafe {
                ba_bullet_sync_joint(self.world.as_ptr(), state.ptr.as_ptr(), j.kind as c_int,
                                     j.legacy, &j.props, j.props.suppress_contact != state.props.suppress_contact,
                                     j.props.enabled != state.props.enabled);
            }
            state.props = j.props;
        }
    }

    pub fn shape(&self, i: usize) -> &Shape {
        &self.bodies[i].shape
    }

    pub fn scale(&self, i: usize) -> Vec3 {
        self.bodies[i].scale
    }

    pub fn set_scale(&mut self, i: usize, scale: Vec3) {
        let state = &mut self.bodies[i];
        if state.scale != scale {
            unsafe { ba_bullet_scale(state.ptr.as_ptr(), state.shape.0.as_ptr(), &scale.to_array(),
                                     state.embedded_margin) };
            state.scale = scale;
        }
    }

    pub fn drive(&self, i: usize, pose: Pose) {
        unsafe { ba_bullet_drive(self.bodies[i].ptr.as_ptr(), &pose.p.to_array(), &pose.quaternion()) };
    }

    pub fn step(&self, bodies: &mut [Body], forces: &[Vec3], dt: f32, update: bool, velocities: bool) {
        for (state, force) in self.bodies.iter().zip(forces) {
            if *force != Vec3::ZERO {
                unsafe { RB_body_apply_central_force(state.ptr.as_ptr(), &force.to_array()) };
            }
        }
        unsafe { RB_dworld_step_simulation(self.world.as_ptr(), dt, 0, dt) };
        if !update {
            return;
        }
        for (state, body) in self.bodies.iter().zip(bodies) {
            let (mut p, mut q, mut v) = ([0.; 3], [0.; 4], [0.; 3]);
            unsafe { ba_bullet_body_state(state.ptr.as_ptr(), &mut p, &mut q,
                                          if velocities { v.as_mut_ptr() } else { std::ptr::null_mut() }) };
            body.pose = Pose { p: Vec3::from_array(p), q: Quat::from_xyzw(q[1], q[2], q[3], q[0]) };
            if velocities {
                body.v = Vec3::from_array(v);
            }
        }
    }
}

impl Drop for Solver {
    fn drop(&mut self) {
        unsafe {
            for j in &self.joints {
                RB_dworld_remove_constraint(self.world.as_ptr(), j.ptr.as_ptr());
                RB_constraint_delete(j.ptr.as_ptr());
            }
            for b in &self.bodies {
                RB_dworld_remove_body(self.world.as_ptr(), b.ptr.as_ptr());
                RB_body_delete(b.ptr.as_ptr());
            }
            RB_dworld_delete(self.world.as_ptr());
        }
    }
}

fn nonnull(pointer: *mut c_void) -> NonNull<c_void> {
    NonNull::new(pointer).expect("Bullet constructor returned null")
}

unsafe extern "C" {
    fn RB_dworld_new(gravity: &[f32; 3]) -> *mut c_void;
    fn RB_dworld_delete(world: *mut c_void);
    fn RB_dworld_set_solver_iterations(world: *mut c_void, iterations: c_int);
    fn RB_dworld_set_split_impulse(world: *mut c_void, enabled: c_int);
    fn RB_dworld_step_simulation(world: *mut c_void, dt: f32, max_steps: c_int, step: f32);
    fn RB_dworld_remove_constraint(world: *mut c_void, joint: *mut c_void);
    fn RB_dworld_remove_body(world: *mut c_void, body: *mut c_void);
    fn RB_constraint_delete(joint: *mut c_void);
    fn RB_body_delete(body: *mut c_void);
    fn RB_body_apply_central_force(body: *mut c_void, force: &[f32; 3]);
    fn RB_shape_delete(shape: *mut c_void);
    fn RB_shape_get_margin(shape: *mut c_void) -> f32;
    fn RB_shape_trimesh_update(shape: *mut c_void, vertices: *const [f32; 3], count: c_int,
                               stride: c_int, min: &[f32; 3], max: &[f32; 3]);
    fn RB_compound_add_child_shape(shape: *mut c_void, child: *mut c_void, p: &[f32; 3], q: &[f32; 4]);
    fn ba_bullet_shape(kind: c_int, half: &[f32; 3], margin: f32, vertices: *const [f32; 3],
                      count: c_int, triangles: *const [u32; 3], faces: c_int, active: bool,
                      custom: bool) -> *mut c_void;
    fn ba_bullet_add_body(world: *mut c_void, shape: *mut c_void, p: &[f32; 3], q: &[f32; 4],
                          props: &BodyProperties, locks: c_int, groups: c_int,
                          start_asleep: bool) -> *mut c_void;
    fn ba_bullet_update_body(world: *mut c_void, body: *mut c_void, props: &BodyProperties,
                             mass: bool, activation: bool, reregister: bool);
    fn ba_bullet_scale(body: *mut c_void, shape: *mut c_void, scale: &[f32; 3], margin: f32);
    fn ba_bullet_drive(body: *mut c_void, p: &[f32; 3], q: &[f32; 4]);
    fn ba_bullet_body_state(body: *mut c_void, p: &mut [f32; 3], q: &mut [f32; 4], v: *mut f32);
    fn ba_bullet_add_joint(world: *mut c_void, a: *mut c_void, b: *mut c_void, p: &[f32; 3],
                           q: &[f32; 4], kind: c_int, legacy: bool, props: &JointProperties) -> *mut c_void;
    fn ba_bullet_sync_joint(world: *mut c_void, joint: *mut c_void, kind: c_int, legacy: bool,
                            props: &JointProperties, filter_changed: bool, enabled_changed: bool);
}
