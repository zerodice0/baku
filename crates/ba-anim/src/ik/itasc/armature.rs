//! `iTaSC::Armature`: a tree of segments with its joint coordinates, limits,
//! joint constraints and end effectors.

use super::cache::Channel;
use super::math::{self, EPSILON, Frame, Mat, Twist};
use glam::DVec3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JointType {
    Fixed,
    RotX,
    RotY,
    RotZ,
    TransY,
    /// Two coordinates: a rotation vector in the XZ plane.
    Swing,
    /// Three coordinates: a rotation vector.
    Sphere,
}

impl JointType {
    pub fn ndof(self) -> usize {
        match self {
            Self::Fixed => 0,
            Self::Swing => 2,
            Self::Sphere => 3,
            _ => 1,
        }
    }

    /// `Joint::pose`; `q` holds `ndof` coordinates.
    pub fn pose(self, q: &[f64]) -> Frame {
        let rotation = |m| Frame { m, p: DVec3::ZERO };
        match self {
            Self::Fixed => Frame::IDENTITY,
            Self::RotX => rotation(math::rot_x(q[0])),
            Self::RotY => rotation(math::rot_y(q[0])),
            Self::RotZ => rotation(math::rot_z(q[0])),
            Self::TransY => Frame { p: DVec3::new(0.0, q[0], 0.0), ..Frame::IDENTITY },
            Self::Swing => rotation(math::rot_vec(DVec3::new(q[0], 0.0, q[1]))),
            Self::Sphere => rotation(math::rot_vec(DVec3::new(q[0], q[1], q[2]))),
        }
    }

    /// `Joint::twist` of a unit velocity of one coordinate.
    pub(super) fn twist(self, dof: usize) -> Twist {
        let rot = |rot| Twist { vel: DVec3::ZERO, rot };
        match (self, dof) {
            (Self::RotX, _) | (Self::Swing | Self::Sphere, 0) => rot(DVec3::X),
            (Self::RotY, _) | (Self::Sphere, 1) => rot(DVec3::Y),
            (Self::RotZ, _) | (Self::Swing, 1) | (Self::Sphere, 2) => rot(DVec3::Z),
            (Self::TransY, _) => Twist { vel: DVec3::Y, rot: DVec3::ZERO },
            _ => Twist::default(),
        }
    }
}

/// The twist column of coordinate `dof` of a segment, as
/// `TreeJntToJacSolver` builds it: `local` is the segment's parent-to-tip
/// frame and `total` the frame from the segment's parent to the end.
pub(super) fn jacobian_column(joint: JointType, dof: usize, joint_pose: Frame, local: Frame, total: Frame) -> Twist {
    let t = joint.twist(dof);
    let rotated = Twist { vel: joint_pose.m * t.vel, rot: joint_pose.m * t.rot };
    let t = rotated.ref_point(local.p).ref_point(total.p - local.p);
    let inverse = total.m.transpose();
    Twist { vel: inverse * t.vel, rot: inverse * t.rot }
}

#[derive(Debug)]
struct Segment {
    parent: Option<usize>,
    joint: JointType,
    tip: Frame,
    q: usize,
}

#[derive(Debug, Clone, Copy)]
struct Joint {
    kind: JointType,
    use_limit: bool,
    locked: bool,
    rest: f64,
    min: f64,
    max: f64,
}

/// A rotation target on the coordinates of one segment (`ROTCTL`).
#[derive(Debug)]
struct Control {
    segment: usize,
    /// Index of the bone channel providing the values.
    channel: usize,
    /// First row of the constraint output.
    y: usize,
    alpha: [f64; 3],
    feedback: [f64; 3],
    target: [f64; 3],
}

/// The local rotation of a bone split into its joint coordinates, and the
/// bone's `ikrotweight`.
#[derive(Debug, Clone, Copy)]
pub(super) struct JointValues {
    pub values: [f64; 3],
    pub weight: f64,
    /// The bone's degrees of freedom, `IK_XDOF | IK_YDOF | ...`.
    pub kind: u32,
}

impl JointValues {
    /// First value of `values` that drives a segment of `joint` type.
    fn offset(self, joint: JointType) -> Option<usize> {
        use super::{REVOLUTE, SWING, XDOF, YDOF, ZDOF};
        let kind = self.kind;
        if kind == XDOF || kind == YDOF || kind == ZDOF || kind == SWING || kind == REVOLUTE {
            Some(0)
        } else if kind == XDOF | YDOF {
            Some(usize::from(joint != JointType::RotX))
        } else if kind == YDOF | ZDOF {
            Some(usize::from(joint != JointType::RotZ))
        } else if kind == SWING | YDOF {
            Some(if joint == JointType::RotY { 2 } else { 0 })
        } else {
            None
        }
    }
}

#[derive(Debug)]
struct Effector {
    segment: usize,
    pose: Frame,
    old: Frame,
}

/// `JointLockCallback`: rows of `Wq` to clear and, when the joint moved, the
/// velocity it is left with.
pub(super) type Lock<'a> = dyn FnMut(usize, usize, Option<&[f64]>) + 'a;

#[derive(Debug, Default)]
pub(super) struct Armature {
    segments: Vec<Segment>,
    joints: Vec<Joint>,
    controls: Vec<Control>,
    effectors: Vec<Effector>,
    q: Vec<f64>,
    old_q: Vec<f64>,
    new_q: Vec<f64>,
    /// Velocity of the last integration, in `q` units.
    qdot_used: Vec<f64>,
    /// Velocity the solver returned.
    pub qdot: Vec<f64>,
    /// Jacobian of every effector about the base origin.
    pub jq: Vec<Mat>,
    /// Diagonal of the joint weights.
    pub wq: Vec<f64>,
    /// Constraint rows of the joint controls.
    pub wy: Vec<f64>,
    pub ydot: Vec<f64>,
    cache: Option<Channel>,
    cache_time: u32,
    pub length: f64,
    pub updated: bool,
}

impl Armature {
    /// Append a segment. `rest` has one value per coordinate.
    pub fn add_segment(&mut self, parent: Option<usize>, joint: JointType, rest: &[f64], tip: Frame) -> usize {
        let q = self.joints.len();
        for &rest in &rest[..joint.ndof()] {
            self.joints.push(Joint { kind: joint, use_limit: false, locked: false, rest, min: 0.0, max: 0.0 });
        }
        self.segments.push(Segment { parent, joint, tip, q });
        self.segments.len() - 1
    }

    pub fn nq(&self) -> usize {
        self.joints.len()
    }

    pub fn nc(&self) -> usize {
        self.wy.len()
    }

    /// `addLimitConstraint` on a one-coordinate or swing segment.
    pub fn add_limit(&mut self, segment: usize, dof: usize, min: f32, max: f32) {
        let joint = &mut self.joints[self.segments[segment].q + dof];
        joint.min = min.into();
        joint.max = max.into();
        joint.use_limit = true;
    }

    /// `addConstraint` of the rotation target of bone `channel`.
    pub fn add_control(&mut self, segment: usize, channel: usize) {
        if let Some(control) = self.controls.iter_mut().find(|c| c.segment == segment) {
            control.channel = channel;
            return;
        }
        let y = self.wy.len();
        let rows = self.segments[segment].joint.ndof();
        self.wy.resize(y + rows, 0.0);
        self.ydot.resize(y + rows, 0.0);
        self.controls.push(Control {
            segment,
            channel,
            y,
            alpha: [0.0; 3],
            feedback: [20.0; 3],
            target: [0.0; 3],
        });
    }

    pub fn add_effector(&mut self, segment: usize) -> usize {
        if let Some(i) = self.effectors.iter().position(|e| e.segment == segment) {
            return i;
        }
        self.effectors.push(Effector { segment, pose: Frame::IDENTITY, old: Frame::IDENTITY });
        self.effectors.len() - 1
    }

    /// The constraint matrix of the joint controls.
    pub fn cq(&self, out: &mut Mat, row: usize, column: usize) {
        for control in &self.controls {
            let segment = &self.segments[control.segment];
            for i in 0..segment.joint.ndof() {
                out[(row + control.y + i, column + segment.q + i)] = 1.0;
            }
        }
    }

    pub fn set_control_feedback(&mut self, value: f64) {
        for control in &mut self.controls {
            control.feedback = [value; 3];
        }
    }

    /// Returns false for an armature without joints.
    pub fn finalize(&mut self) -> bool {
        let n = self.joints.len();
        if n == 0 {
            return false;
        }
        self.q = self.joints.iter().map(|j| j.rest).collect();
        self.old_q = self.q.clone();
        self.new_q = self.q.clone();
        self.qdot_used = vec![0.0; n];
        self.qdot = vec![0.0; n];
        self.wq = vec![1.0; n];
        self.jq = vec![Mat::zeros(6, n); self.effectors.len()];
        self.update_jacobian();
        // The estimated size of the longest arm.
        let mut longest = 0.0f64;
        for effector in &self.effectors {
            let mut length = 0.0;
            let mut at = Some(effector.segment);
            while let Some(i) = at {
                length += math::norm(self.local(i).p);
                at = self.segments[i].parent;
            }
            longest = longest.max(length);
        }
        self.length = longest.max(EPSILON);
        true
    }

    pub fn init_cache(&mut self) {
        let mut cache = Channel::default();
        cache.add_if_different(0, &self.q, EPSILON);
        self.cache = Some(cache);
        self.cache_time = 0;
    }

    /// The parent-to-tip frame of a segment.
    fn local(&self, i: usize) -> Frame {
        let segment = &self.segments[i];
        segment.joint.pose(&self.q[segment.q..]) * segment.tip
    }

    /// Frame of the tip of `segment` in the tip of `base`, one of its
    /// ancestors, or in the armature root.
    pub fn relative_frame(&self, segment: usize, base: Option<usize>) -> Frame {
        let mut frame = Frame::IDENTITY;
        let mut at = Some(segment);
        while let Some(i) = at.filter(|&i| Some(i) != base) {
            frame = self.local(i) * frame;
            at = self.segments[i].parent;
        }
        frame
    }

    pub fn effector(&self, i: usize) -> Frame {
        self.effectors[i].pose
    }

    pub fn update_jacobian(&mut self) {
        for e in 0..self.effectors.len() {
            let segment = self.effectors[e].segment;
            let pose = self.relative_frame(segment, None);
            self.effectors[e].pose = pose;
            let mut jq = std::mem::take(&mut self.jq[e]);
            jq.fill_zero();
            let mut total = Frame::IDENTITY;
            let mut at = Some(segment);
            while let Some(i) = at {
                let s = &self.segments[i];
                let joint_pose = s.joint.pose(&self.q[s.q..]);
                let local = joint_pose * s.tip;
                total = local * total;
                for dof in 0..s.joint.ndof() {
                    let t = jacobian_column(s.joint, dof, joint_pose, local, total);
                    jq.col_mut(s.q + dof).copy_from_slice(&t.to_array());
                }
                at = s.parent;
            }
            // Into the root orientation, referred to the root origin.
            for j in 0..jq.cols {
                let t = Twist::from_column(jq.col(j));
                let t = Twist { vel: total.m * t.vel, rot: total.m * t.rot }.ref_point(-pose.p);
                jq.col_mut(j).copy_from_slice(&t.to_array());
            }
            self.jq[e] = jq;
        }
        self.updated = true;
    }

    pub fn set_joints(&mut self, q: &[f64]) {
        self.q.copy_from_slice(q);
        self.update_jacobian();
    }

    pub fn max_joint_change(&self) -> f64 {
        self.old_q.iter().zip(&self.q).fold(0.0, |max, (a, b)| max.max((a - b).abs()))
    }

    pub fn max_effector_change(&self) -> f64 {
        self.effectors.iter().fold(0.0, |max, e| {
            let t = math::diff(e.pose, e.old, 1.0);
            max.max(math::norm(t.rot)).max(math::norm(t.vel))
        })
    }

    /// Q, `updateControlOutput`: unlock the joints and compute the output of
    /// the rotation targets. `values` is given on the first substep.
    pub fn update_control_output(
        &mut self,
        substep: bool,
        reiterate: bool,
        interpolate: bool,
        time: u32,
        values: &[Option<JointValues>],
        feedback: f64,
    ) {
        if !substep && !reiterate && interpolate {
            self.pop(time);
        }
        if !substep {
            self.old_q.copy_from_slice(&self.q);
            for effector in &mut self.effectors {
                effector.old = effector.pose;
            }
        }
        for joint in &mut self.joints {
            joint.locked = false;
        }
        for control in &mut self.controls {
            let segment = &self.segments[control.segment];
            let rows = segment.joint.ndof();
            if !reiterate && !substep
                && let Some(Some(joint)) = values.get(control.channel)
                && let Some(offset) = joint.offset(segment.joint)
            {
                for i in 0..rows {
                    control.target[i] = joint.values.get(offset + i).copied().unwrap_or(0.0);
                    control.alpha[i] = joint.weight;
                    control.feedback[i] = feedback;
                }
            }
            for i in 0..rows {
                self.wy[control.y + i] = control.alpha[i];
                self.ydot[control.y + i] = control.feedback[i] * (control.target[i] - self.q[segment.q + i]);
            }
        }
    }

    /// Time of the last cached joints before `time`.
    pub fn cached_time(&self, time: u32) -> Option<u32> {
        self.cache.as_ref()?.previous(time).map(|(at, _)| at)
    }

    fn pop(&mut self, time: u32) {
        let Some(cache) = &self.cache else { return };
        if let Some((at, q)) = cache.previous(time)
            && self.cache_time != at
        {
            self.q.copy_from_slice(q);
            self.cache_time = at;
            self.update_jacobian();
        }
    }

    pub fn push(&mut self, time: u32) {
        if let Some(cache) = &mut self.cache {
            cache.add_if_different(time, &self.q, EPSILON);
            self.cache_time = time;
        }
    }

    /// `updateJoint`: integrate the velocity and clamp to the joint limits.
    /// Returns true when the solver has to run again for the other joints.
    pub fn update_joints(&mut self, dt: f64, lock: &mut Lock<'_>) -> bool {
        self.qdot_used.copy_from_slice(&self.qdot);
        let n = self.joints.len();
        let (mut locked, mut unlocked) = (false, 0);
        let mut at = 0;
        while at < n {
            let kind = self.joints[at].kind;
            let ndof = kind.ndof();
            if self.joints[at].locked {
                at += ndof;
                continue;
            }
            let q = &self.q[at..at + ndof];
            let qdot = &self.qdot_used[at..at + ndof];
            match kind {
                JointType::Swing => {
                    let base = math::rot_vec(DVec3::new(q[0], 0.0, q[1]));
                    let step = math::rot_vec(DVec3::new(qdot[0], 0.0, qdot[1]) * dt);
                    let mut new = math::get_xz_rot(base * step);
                    let (x, z) = (self.joints[at], self.joints[at + 1]);
                    let mut lock_now = false;
                    match (x.use_limit, z.use_limit) {
                        (true, true) => lock_now = ellipse_limit(&mut new, x, z),
                        (true, false) => {
                            if new[0] > x.max || new[0] < x.min {
                                new[0] = new[0].clamp_to(x.min, x.max);
                                lock_now = true;
                            }
                        }
                        (false, true) => {
                            if new[1] > z.max || new[1] < z.min {
                                new[1] = new[1].clamp_to(z.min, z.max);
                                lock_now = true;
                            }
                        }
                        (false, false) => {}
                    }
                    self.new_q[at..at + 2].copy_from_slice(&new);
                    if lock_now {
                        self.joints[at].locked = true;
                        locked = true;
                        let moved = (new[0] - self.q[at]).powi(2) + (new[1] - self.q[at + 1]).powi(2);
                        if moved < EPSILON * EPSILON {
                            lock(at, 2, None);
                        } else {
                            let target = math::rot_vec(DVec3::new(new[0], 0.0, new[1]));
                            let delta = math::get_xz_rot(base.transpose() * target);
                            lock(at, 2, Some(&[delta[0] / dt, delta[1] / dt]));
                            break;
                        }
                    } else {
                        unlocked += 1;
                    }
                }
                JointType::Sphere => {
                    let base = math::rot_vec(DVec3::new(q[0], q[1], q[2]));
                    let step = math::rot_vec(DVec3::new(qdot[0], qdot[1], qdot[2]) * dt);
                    self.new_q[at..at + 3].copy_from_slice(&math::get_rot(base * step).to_array());
                    unlocked += 1;
                }
                _ => {
                    let joint = self.joints[at];
                    let mut new = q[0] + qdot[0] * dt;
                    let mut lock_now = false;
                    if joint.use_limit {
                        if new > joint.max {
                            new = joint.max;
                            lock_now = true;
                        } else if new < joint.min {
                            new = joint.min;
                            lock_now = true;
                        }
                    }
                    self.new_q[at] = new;
                    if lock_now {
                        self.joints[at].locked = true;
                        locked = true;
                        let delta = new - self.q[at];
                        if delta * delta < EPSILON * EPSILON {
                            lock(at, 1, None);
                        } else {
                            lock(at, 1, Some(&[delta / dt]));
                            break;
                        }
                    } else {
                        unlocked += 1;
                    }
                }
            }
            at += ndof;
        }
        while at < n {
            if !self.joints[at].locked {
                unlocked += 1;
            }
            at += self.joints[at].kind.ndof();
        }
        unlocked > 0 && locked
    }

    pub fn update_kinematics(&mut self) {
        self.q.copy_from_slice(&self.new_q);
    }

    pub fn max_timestep(&self, step: &mut f64) {
        let fastest = self.qdot.iter().fold(0.0f64, |max, v| max.max(v.abs()));
        if *step * fastest > 0.52 {
            *step = 0.52 / fastest;
        }
    }

    /// Current and rest value of the first coordinate of a segment, and the Y
    /// offset of its tip.
    pub fn segment_values(&self, segment: usize) -> (JointType, f64, f64, f64) {
        let s = &self.segments[segment];
        let (q, rest) = match s.joint {
            JointType::Fixed => (0.0, 0.0),
            _ => (self.q[s.q], self.joints[s.q].rest),
        };
        (s.joint, q, rest, s.tip.p.y)
    }
}

trait ClampTo {
    /// Clamp without requiring `min <= max`, taking the upper bound first.
    fn clamp_to(self, min: f64, max: f64) -> f64;
}

impl ClampTo for f64 {
    fn clamp_to(self, min: f64, max: f64) -> f64 {
        if self > max { max } else if self < min { min } else { self }
    }
}

/// The elliptical limit of a swing joint limited about both axes. The fourth
/// quadrant takes its Z radius from the X minimum, as Blender does.
fn ellipse_limit(new: &mut [f64; 2], x: Joint, z: Joint) -> bool {
    let [mut qx, mut qz] = *new;
    let (mut sx, mut sz) = (1.0, 1.0);
    let (cx, cz);
    if qx > 0.0 && qz > 0.0 {
        (cx, cz) = (x.max, z.max);
    } else if qx <= 0.0 && qz > 0.0 {
        (cx, cz) = (-x.min, z.max);
        qx = -qx;
        sx = -1.0;
    } else if qx <= 0.0 && qz <= 0.0 {
        (cx, cz) = (-x.min, -z.min);
        (qx, qz) = (-qx, -qz);
        (sx, sz) = (-1.0, -1.0);
    } else {
        (cx, cz) = (x.max, -x.min);
        qz = -qz;
        sz = -1.0;
    }
    let mut locked = false;
    if cx < EPSILON || cz < EPSILON {
        if qx > cx {
            new[0] = cx * sx;
            locked = true;
        }
        if qz > cz {
            new[1] = cz * sz;
            locked = true;
        }
    } else {
        qx /= cx;
        qz /= cz;
        let length = (qx * qx + qz * qz).sqrt();
        if length > 1.0 {
            let scale = 1.0 / length;
            *new = [qx * scale * cx * sx, qz * scale * cz * sz];
            locked = true;
        }
    }
    locked
}
