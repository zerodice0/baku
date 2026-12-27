//! `iTaSC::Scene` with the objects the Blender plugin puts in it: one armature
//! on a moving base, a moving frame per target, one constraint set per target
//! and the damped least squares solvers.

use super::armature::{Armature, JointType, JointValues};
use super::cache::Channel;
use super::math::{self, EPSILON, Frame, Mat, Twist};
use glam::{DMat3, DVec3, Mat4};

/// Per-evaluation values of one target.
#[derive(Debug, Clone, Copy)]
pub(super) struct Goal {
    pub frame: Frame,
    pub weight: f32,
    pub orient_weight: f32,
    pub distance: f32,
    pub mode: i32,
}

/// What the plugin callbacks read during one evaluation.
pub(super) struct Inputs<'a> {
    pub goals: &'a [Goal],
    /// World matrix of the armature base, before the polar rotation.
    pub root: Mat4,
    /// The base relative to the armature object, scaled by the object.
    pub base: Frame,
    /// World matrix of the polar target and the pole angle.
    pub polar: Option<(Mat4, f32)>,
    pub joints: &'a [Option<JointValues>],
    pub simulation: bool,
    pub feedback: f32,
}

#[derive(Debug, Clone, Copy)]
struct Timestamp {
    time: u32,
    step: f64,
    substep: bool,
    reiterate: bool,
    cache: bool,
    interpolate: bool,
    update: bool,
}

fn cache_time(seconds: f64) -> u32 {
    if !(0.0..=4294967.295).contains(&seconds) { 0 } else { (seconds * 1000.0 + 0.5) as u32 }
}

/// `iTaSC::MovingFrame`.
#[derive(Debug)]
pub(super) struct MovingFrame {
    pub pose: Frame,
    next: Frame,
    velocity: Twist,
    xudot: [f64; 6],
    ju: Mat,
    updated: bool,
    cache: Option<Channel>,
    cache_time: u32,
}

impl MovingFrame {
    pub fn new(pose: Frame) -> Self {
        let mut frame = Self {
            pose,
            next: pose,
            velocity: Twist::default(),
            xudot: [0.0; 6],
            ju: Mat::identity(6),
            updated: false,
            cache: None,
            cache_time: 0,
        };
        frame.update_jacobian();
        frame
    }

    fn update_jacobian(&mut self) {
        let p = self.pose.p;
        self.ju[(1, 3)] = p.z;
        self.ju[(2, 3)] = -p.y;
        self.ju[(0, 4)] = -p.z;
        self.ju[(2, 4)] = p.x;
        self.ju[(0, 5)] = p.y;
        self.ju[(1, 5)] = -p.x;
        self.updated = true;
    }

    fn data(&self) -> [f64; 12] {
        let mut data = [0.0; 12];
        data[..3].copy_from_slice(&self.pose.p.to_array());
        data[3..].copy_from_slice(&self.pose.m.to_cols_array());
        data
    }

    fn pop(&mut self, time: u32) -> bool {
        let Some(cache) = &self.cache else { return true };
        let Some((at, data)) = cache.previous(time) else { return false };
        if self.cache_time != at {
            self.pose = Frame {
                p: DVec3::from_slice(&data[..3]),
                m: DMat3::from_cols_slice(&data[3..]),
            };
            self.cache_time = at;
            self.update_jacobian();
        }
        true
    }

    fn push(&mut self, time: u32) {
        let data = self.data();
        if let Some(cache) = &mut self.cache {
            cache.add_if_different(time, &data, EPSILON);
            self.cache_time = time;
        }
    }

    /// `updateCoordinates`; `next` is the callback's answer, asked for on the
    /// first pass over a time.
    fn update_coordinates(&mut self, ts: Timestamp, next: Option<Frame>) {
        if ts.substep {
            return;
        }
        let mut cached = true;
        if !ts.reiterate {
            cached = self.pop(ts.time);
            if let Some(next) = next {
                self.next = next;
            }
        }
        if cached && ts.interpolate {
            self.velocity = math::diff(self.pose, self.next, ts.step);
            self.xudot = self.velocity.to_array();
        } else if !ts.reiterate {
            self.pose = self.next;
            self.velocity = Twist::default();
            self.xudot = [0.0; 6];
            self.update_jacobian();
        }
    }

    fn update_kinematics(&mut self, ts: Timestamp) {
        if ts.interpolate {
            if ts.substep {
                let inverse = self.pose.m.transpose();
                let local = Twist { vel: inverse * self.velocity.vel, rot: inverse * self.velocity.rot };
                let frequency = 1.0 / ts.step;
                let angle = math::norm(local.rot) / frequency;
                if angle < EPSILON {
                    self.pose.p += self.pose.m * (local.vel / frequency);
                } else {
                    self.pose = self.pose
                        * Frame { m: math::rot_axis(local.rot, angle), p: local.vel / frequency };
                }
            } else {
                self.pose = self.next;
            }
            self.update_jacobian();
        }
        if !ts.substep && ts.cache {
            self.push(ts.time);
        }
    }
}

/// `iTaSC::CopyPose`. Its desired error is always zero.
#[derive(Debug)]
pub(super) struct CopyPose {
    /// Controlled axes: 0..3 position, 3..6 rotation.
    axes: Vec<usize>,
    /// Feedback gain.
    gain: f64,
    max_error: f64,
    wy: Vec<f64>,
    ydot: Vec<f64>,
    pose: Frame,
}

impl CopyPose {
    pub fn new(control: u32, length: f64, weight: f32, orient_weight: f32) -> Self {
        let axes: Vec<usize> = (0..6).filter(|&i| control & (1 << i) != 0).collect();
        let mut set = Self {
            wy: vec![1.0; axes.len()],
            ydot: vec![0.0; axes.len()],
            axes,
            gain: 20.0,
            max_error: length / 2.0,
            pose: Frame::IDENTITY,
        };
        set.weigh(weight, orient_weight);
        set
    }

    fn weigh(&mut self, weight: f32, orient_weight: f32) {
        for (row, &axis) in self.axes.iter().enumerate() {
            let alpha = f64::from(if axis < 3 { weight } else { orient_weight });
            if alpha >= 0.0 {
                self.wy[row] = alpha;
            }
        }
    }

    fn update_control_output(&mut self, ts: Timestamp, goal: &Goal, gain: f64) {
        if !ts.reiterate && !ts.substep {
            self.weigh(goal.weight, goal.orient_weight);
            if gain > EPSILON {
                self.gain = gain;
            }
        }
        let y = math::diff(Frame::IDENTITY, self.pose, 1.0);
        // The position error is bounded by half the average bone length.
        let length = self.axes.iter().filter(|&&a| a < 3)
            .map(|&a| (0.0 - y.vel[a]).powi(2)).sum::<f64>().sqrt();
        let scale = if length > self.max_error { self.max_error / length } else { 1.0 };
        for (row, &axis) in self.axes.iter().enumerate() {
            let scale = if axis < 3 { scale } else { 1.0 };
            self.ydot[row] = self.gain * scale * (0.0 - y.get(axis));
        }
    }
}

/// The joints of the `Distance` constraint's virtual chain.
const DISTANCE_CHAIN: [JointType; 6] = [
    JointType::RotZ,
    JointType::RotX,
    JointType::TransY,
    JointType::RotZ,
    JointType::RotY,
    JointType::RotX,
];

/// `iTaSC::Distance`.
#[derive(Debug)]
pub(super) struct Distance {
    chi: [f64; 6],
    jf: [[f64; 6]; 6],
    internal: Frame,
    external: Frame,
    chidot: [f64; 6],
    wy: [f64; 1],
    ydot: [f64; 1],
    yd: f64,
    next_yd: f64,
    yddot: f64,
    next_yddot: f64,
    alpha: f64,
    tolerance: f64,
    gain: f64,
    max_error: f64,
    cache: Option<Channel>,
    cache_time: u32,
}

impl Distance {
    pub fn new(length: f64, distance: f32) -> Self {
        let distance = f64::from(distance).max(EPSILON);
        Self {
            chi: [0.0; 6],
            jf: std::array::from_fn(|i| std::array::from_fn(|j| f64::from(u8::from(i == j)))),
            internal: Frame::IDENTITY,
            external: Frame::IDENTITY,
            chidot: [0.0; 6],
            wy: [1.0],
            ydot: [0.0],
            yd: distance,
            next_yd: distance,
            yddot: 0.0,
            next_yddot: 0.0,
            alpha: 1.0,
            tolerance: 0.05,
            gain: 20.0,
            max_error: length / 2.0,
            cache: None,
            cache_time: 0,
        }
    }

    fn compute_chi(&mut self, pose: Frame) {
        let distance = math::norm(pose.p);
        let mut basis = DMat3::IDENTITY;
        if distance < EPSILON {
            self.chi[0] = 0.0;
            self.chi[1] = 0.0;
        } else {
            // The angles that bring Y to point at the pose.
            let axis = pose.p / distance;
            let (alpha, gamma) = if axis.z.abs() > 1.0 - EPSILON {
                (0.0, if axis.z < 0.0 { -1.0 } else { 1.0 } * std::f64::consts::PI / 2.0)
            } else {
                (-axis.x.atan2(axis.y), axis.z.atan2((axis.x.powi(2) + axis.y.powi(2)).sqrt()))
            };
            basis = math::rpy(gamma, 0.0, alpha);
            self.chi[0] = alpha;
            self.chi[1] = gamma;
        }
        self.chi[2] = distance;
        let (gamma, beta, alpha) = math::get_rpy(basis.transpose() * pose.m);
        self.chi[3] = alpha;
        self.chi[4] = beta;
        self.chi[5] = gamma;
    }

    fn update_jacobian(&mut self) {
        let mut prefix = Frame::IDENTITY;
        for (i, joint) in DISTANCE_CHAIN.into_iter().enumerate() {
            // The axis is expressed in its parent's frame and referred to the chain origin.
            self.jf[i] = prefix.apply(joint.twist(0)).to_array();
            prefix = prefix * joint.pose(&self.chi[i..i + 1]);
        }
        self.internal = prefix;
    }

    fn initialise(&mut self, pose: Frame) {
        self.external = pose;
        self.compute_chi(pose);
        self.update_jacobian();
    }

    fn model_update(&mut self, pose: Frame, ts: Timestamp) {
        for (chi, rate) in self.chi.iter_mut().zip(self.chidot) {
            *chi += rate * ts.step;
        }
        self.external = pose;
        self.update_jacobian();
        if !(self.internal.inverse() * self.external).equals(Frame::IDENTITY, 1e-6) {
            self.compute_chi(self.external);
            self.update_jacobian();
        }
    }

    fn push(&mut self, time: u32) {
        let Some(cache) = &mut self.cache else { return };
        let mut data = [0.0; 11];
        data[..5].copy_from_slice(&[self.gain, self.tolerance, self.yd, self.yddot, self.alpha]);
        data[5..].copy_from_slice(&self.chi);
        cache.add(time, &data);
        self.cache_time = time;
    }

    fn pop(&mut self, time: u32) -> bool {
        let Some(cache) = &self.cache else { return true };
        let Some((at, data)) = cache.previous(time) else { return false };
        if at != self.cache_time {
            [self.gain, self.tolerance, self.yd, self.yddot, self.alpha] =
                [data[0], data[1], data[2], data[3], data[4]];
            self.chi.copy_from_slice(&data[5..]);
            self.cache_time = at;
            self.wy = [self.alpha];
            self.update_jacobian();
        }
        true
    }

    fn update_control_output(&mut self, ts: Timestamp, goal: &Goal) {
        let mut cached = true;
        if !ts.substep && !ts.reiterate {
            cached = self.pop(ts.time);
        }
        // `distance_callback`, asked on every substep. The feedback it sets is
        // not flagged, so the gain stays at its default.
        let (limit, actual) = (f64::from(goal.distance), self.chi[2]);
        let weight = f64::from(goal.weight);
        // `LIMITDIST_INSIDE` 0, `LIMITDIST_OUTSIDE` 1.
        let alpha = match goal.mode {
            0 => if actual > limit { weight } else { 0.0 },
            1 => if actual < limit { weight } else { 0.0 },
            _ => weight,
        };
        if alpha >= 0.0 {
            self.alpha = alpha;
        }
        if !ts.substep {
            let factor = match goal.mode { 0 => f64::from(0.95f32), 1 => f64::from(1.05f32), _ => 1.0 };
            let target = (limit * factor).max(EPSILON);
            self.next_yd = target;
            self.next_yddot = 0.0;
            if ts.step > 0.0 {
                self.yddot = (target - self.yd) / ts.step;
            } else {
                self.yddot = 0.0;
                self.yd = target;
            }
        }
        self.wy = [self.alpha];
        if !cached || !ts.interpolate {
            self.yd = self.next_yd;
            self.yddot = self.next_yddot;
        }
        let mut error = self.yd - self.chi[2];
        if error.abs() > self.max_error {
            error = if error < 0.0 { -self.max_error } else { self.max_error };
        }
        self.ydot = [self.yddot + self.gain * error];
    }

    fn update_kinematics(&mut self, ts: Timestamp) {
        if ts.interpolate {
            if ts.substep {
                self.yd = (self.yd + self.yddot * ts.step).max(EPSILON);
            } else {
                self.yd = self.next_yd;
                self.yddot = self.next_yddot;
            }
        }
        if !ts.substep && ts.cache {
            self.push(ts.time);
        }
    }
}

#[derive(Debug)]
pub(super) enum Task {
    CopyPose(CopyPose),
    Distance(Box<Distance>),
}

impl Task {
    fn rows(&self) -> usize {
        match self {
            Self::CopyPose(set) => set.axes.len(),
            Self::Distance(_) => 1,
        }
    }

    fn output(&self) -> &[f64] {
        match self {
            Self::CopyPose(set) => &set.ydot,
            Self::Distance(set) => &set.ydot,
        }
    }

    fn weights(&self) -> &[f64] {
        match self {
            Self::CopyPose(set) => &set.wy,
            Self::Distance(set) => &set.wy,
        }
    }

    fn jf(&self, out: &mut Mat) {
        match self {
            Self::CopyPose(_) => {
                out.fill_zero();
                for i in 0..6 {
                    out[(i, i)] = 1.0;
                }
            }
            Self::Distance(set) => {
                for j in 0..6 {
                    out.col_mut(j).copy_from_slice(&set.jf[j]);
                }
            }
        }
    }

    fn initialise(&mut self, pose: Frame) {
        match self {
            Self::CopyPose(set) => set.pose = pose,
            Self::Distance(set) => set.initialise(pose),
        }
    }
}

#[derive(Debug)]
struct Set {
    name: String,
    task: Task,
    target: usize,
    /// End effector of the armature.
    effector: usize,
    /// The target is the first object (`CONSTRAINT_IK_TARGETAXIS`).
    reversed: bool,
    row: usize,
    chidot: [f64; 6],
}

#[derive(Debug, Clone, Copy)]
enum Object {
    Armature,
    Base,
    Target(usize),
}

/// `WSDLSSolver` (selectively damped) or `WDLSSolver`.
#[derive(Debug)]
pub(super) struct Solver {
    pub selective: bool,
    pub max_velocity: f64,
    pub lambda: f64,
    pub epsilon: f64,
}

impl Solver {
    pub fn new(selective: bool) -> Self {
        Self { selective, max_velocity: 50.0, lambda: 0.5, epsilon: 0.1 }
    }

    /// Returns the nonlinearity coefficient that scales the time step.
    fn solve(&self, a: &Mat, wy: &[f64], ydot: &[f64], wq: &Mat, groups: &[bool], qdot: &mut [f64]) -> Option<f64> {
        let (nc, nq) = (a.rows, a.cols);
        let mut weighted = Mat::zeros(nc, nq);
        weighted.set_product(a, wq);
        for j in 0..nq {
            for (value, weight) in weighted.col_mut(j).iter_mut().zip(wy) {
                *value *= weight;
            }
        }
        let ns = nc.min(nq);
        let mut s = vec![0.0; nc.max(nq)];
        let (mut u, mut v) = (Mat::zeros(nc, ns), Mat::zeros(nq, ns));
        let mut tmp = vec![0.0; ns];
        let converged = if nq > nc {
            let mut transposed = Mat::zeros(nq, nc);
            transposed.set_transpose(&weighted);
            math::svd(&transposed, &mut v, &mut s, &mut u, &mut tmp)
        } else {
            math::svd(&weighted, &mut u, &mut s, &mut v, &mut tmp)
        };
        if !converged {
            return None;
        }
        let mut wqv = Mat::zeros(nq, ns);
        wqv.set_product(wq, &v);
        qdot.fill(0.0);
        let (mut widest, mut previous, mut largest) = (0.0f64, 0.0f64, 1.0f64);
        for i in 0..ns {
            let value = s[i];
            if if self.selective { value < EPSILON } else { value <= EPSILON } {
                break;
            }
            if i > 0 && previous - value > widest {
                widest = previous - value;
                largest = previous;
            }
            let projected: f64 = (0..nc).map(|l| u[(l, i)] * (wy[l] * ydot[l])).sum();
            let fastest = wqv.col(i).iter().fold(0.0f64, |max, v| max.max(v.abs()));
            let damped = if self.selective {
                let inverse = 1.0 / value;
                // Norms of the output groups of each task.
                let grouped = |of: &dyn Fn(usize) -> f64| {
                    let (mut total, mut sum, mut group) = (0.0, 0.0, groups[0]);
                    for l in 0..nc {
                        let square = of(l) * of(l);
                        if group == groups[l] {
                            sum += square;
                        } else {
                            total += f64::sqrt(sum);
                            sum = square;
                        }
                        group = groups[l];
                    }
                    total + f64::sqrt(sum)
                };
                let n = grouped(&|l| u[(l, i)]);
                let mut m = 0.0;
                for j in 0..nq {
                    m += v[(j, i)].abs() * grouped(&|l| weighted[(l, j)]);
                }
                m *= inverse;
                let limit = if n < m { self.max_velocity * n / m } else { self.max_velocity };
                let norm = (inverse * projected * fastest).abs();
                if norm > limit { inverse * projected * limit / norm } else { inverse * projected }
            } else {
                let lambda = if value < self.epsilon {
                    (1.0 - (value / self.epsilon).powi(2)) * self.lambda * self.lambda
                } else {
                    0.0
                };
                let alpha = projected * value / (value * value + lambda);
                let norm = (alpha * fastest).abs();
                if norm > self.max_velocity { alpha * self.max_velocity / norm } else { alpha }
            };
            for (out, column) in qdot.iter_mut().zip(wqv.col(i)) {
                *out += column * damped;
            }
            previous = value;
        }
        Some(if widest == 0.0 { EPSILON } else { (largest - widest) / largest })
    }
}

/// Base change of the twist columns `columns` of a six row block at `row`.
fn change_base(m: &mut Mat, row: usize, columns: std::ops::Range<usize>, frame: Frame) {
    for j in columns {
        let column = &mut m.col_mut(j)[row..row + 6];
        column.copy_from_slice(&frame.apply(Twist::from_column(column)).to_array());
    }
}

#[derive(Debug)]
pub(super) struct Scene {
    pub armature: Armature,
    pub base: MovingFrame,
    targets: Vec<MovingFrame>,
    sets: Vec<Set>,
    objects: Vec<Object>,
    set_order: Vec<usize>,
    pub solver: Solver,
    pub min_step: f64,
    pub max_step: f64,
    cached: bool,
    /// The base relative to the armature object, with the polar rotation.
    pub base_frame: Frame,
    /// Tail segment of the root bone.
    root_segment: usize,
    /// Which constraint group each output row belongs to.
    groups: Vec<bool>,
    a: Mat,
    wq: Mat,
    jq: Mat,
    ju: Mat,
    jf: Mat,
    jf_inv: Mat,
    cf: Mat,
    cq: Mat,
    ydot: Vec<f64>,
    wy: Vec<f64>,
    xdot: Vec<f64>,
}

/// Names that order the objects and constraint sets, as the plugin builds them.
pub(super) struct SceneNames {
    pub object: String,
    pub targets: Vec<String>,
}

impl Scene {
    /// `base_frame` and the initial pose of the base come from the first
    /// base callback, without the polar rotation.
    pub fn new(armature: Armature, root: Mat4, base_frame: Frame, root_segment: usize, selective: bool, cached: bool) -> Self {
        Self {
            armature,
            base: MovingFrame::new(Frame::from_mat4(root)),
            targets: Vec::new(),
            sets: Vec::new(),
            objects: Vec::new(),
            set_order: Vec::new(),
            solver: Solver::new(selective),
            min_step: f64::from(0.01f32),
            max_step: f64::from(0.06f32),
            cached,
            base_frame,
            root_segment,
            groups: Vec::new(),
            a: Mat::default(),
            wq: Mat::default(),
            jq: Mat::default(),
            ju: Mat::default(),
            jf: Mat::default(),
            jf_inv: Mat::default(),
            cf: Mat::default(),
            cq: Mat::default(),
            ydot: Vec::new(),
            wy: Vec::new(),
            xdot: Vec::new(),
        }
    }

    /// Add the next target's moving frame and, unless it controls nothing, its
    /// constraint set on `effector`.
    pub fn add_target(&mut self, frame: Frame, set: Option<(String, Task, usize, bool)>) {
        let target = self.targets.len();
        self.targets.push(MovingFrame::new(frame));
        if let Some((name, task, effector, reversed)) = set {
            self.sets.push(Set { name, task, target, effector, reversed, row: 0, chidot: [0.0; 6] });
        }
    }

    /// `(T1, T2)`: the two end frames a constraint set relates.
    fn ends(&self, set: &Set) -> (Frame, Frame) {
        let robot = self.base.pose * self.armature.effector(set.effector);
        let target = self.targets[set.target].pose;
        if set.reversed { (target, robot) } else { (robot, target) }
    }

    /// `Scene::initialize`. False when there is nothing to solve.
    pub fn initialize(&mut self, names: &SceneNames) -> bool {
        let nq = self.armature.nq();
        let mut nc = self.armature.nc();
        for set in &mut self.sets {
            set.row = nc;
            nc += set.task.rows();
        }
        let nsets = self.sets.len();
        if nc == 0 || nq == 0 || nsets == 0 {
            return false;
        }
        let mut objects: Vec<(String, Object)> = vec![
            (format!("{}:AR", names.object), Object::Armature),
            (format!("{}:B", names.object), Object::Base),
        ];
        objects.extend(names.targets.iter().cloned().zip((0..self.targets.len()).map(Object::Target)));
        objects.sort_by(|a, b| a.0.cmp(&b.0));
        self.objects = objects.into_iter().map(|o| o.1).collect();
        self.set_order = (0..nsets).collect();
        self.set_order.sort_by(|&a, &b| self.sets[a].name.cmp(&self.sets[b].name));
        let nu = 6 * (1 + self.targets.len());
        let features = 6 * nsets;
        self.a = Mat::zeros(nc, nq);
        self.wq = Mat::zeros(nq, nq);
        self.jq = Mat::zeros(features, nq);
        self.ju = Mat::zeros(features, nu);
        self.jf = Mat::zeros(features, features);
        self.jf_inv = Mat::zeros(features, features);
        self.cf = Mat::zeros(nc, features);
        self.cq = Mat::zeros(nc, nq);
        self.ydot = vec![0.0; nc];
        self.wy = vec![0.0; nc];
        self.xdot = vec![0.0; nu];
        self.armature.cq(&mut self.cq, 0, 0);
        if self.cached {
            self.armature.init_cache();
            self.base.cache = Some(Channel::default());
            for target in &mut self.targets {
                target.cache = Some(Channel::default());
            }
        }
        self.groups = vec![false; nc];
        let (mut toggle, mut count) = (true, 0);
        for index in 0..nsets {
            let i = self.set_order[index];
            let (first, second) = self.ends(&self.sets[i]);
            let cached = self.cached;
            let set = &mut self.sets[i];
            set.task.initialise(first.inverse() * second);
            if cached && let Task::Distance(distance) = &mut set.task {
                distance.cache = Some(Channel::default());
                distance.push(0);
            }
            let rows = set.task.rows();
            // Groups are numbered in name order over consecutive rows.
            self.groups[count..count + rows].fill(toggle);
            count += rows;
            toggle = !toggle;
            match &set.task {
                Task::CopyPose(copy) => {
                    for (row, &axis) in copy.axes.iter().enumerate() {
                        self.cf[(set.row + row, 6 * i + axis)] = 1.0;
                    }
                }
                Task::Distance(_) => self.cf[(set.row, 6 * i + 2)] = 1.0,
            }
        }
        true
    }

    /// `base_callback`: the next base pose, turned towards the polar target.
    fn base_pose(&mut self, inputs: &Inputs<'_>, update: bool) -> Frame {
        let mut next = Frame::from_mat4(inputs.root);
        self.base_frame = inputs.base;
        let Some((pole, angle)) = inputs.polar.filter(|_| update) else { return next };
        let inverse_root = inputs.root.inverse();
        let pole = (inverse_root * pole).w_axis.truncate().as_dvec3();
        let goal = (inverse_root * self.targets[0].pose.to_mat4()).w_axis.truncate().as_dvec3();
        let effector = self.sets.first().map_or(0, |set| set.effector);
        let end = self.armature.effector(effector).p;
        let root = self.armature.relative_frame(self.root_segment, None);
        let (joint, q, _, tip) = self.armature.segment_values(self.root_segment);
        let length = if joint == JointType::TransY { q } else { tip };
        let head = root.p - length * root.m.y_axis;
        let unit = |v| math::normalize(v, EPSILON).0;
        let angle = f64::from(angle);
        let direction = unit(end - head);
        let pole_direction = unit(goal - head);
        let pole_up = unit(pole - head);
        let up = root.m.x_axis * angle.cos() + root.m.z_axis * angle.sin();
        let basis = |direction: DVec3, up: DVec3| {
            let x = unit(direction.cross(up));
            DMat3::from_cols(x, unit(x.cross(direction)), -direction)
        };
        let turn = basis(pole_direction, pole_up) * basis(direction, up).transpose();
        next.m = next.m * turn;
        self.base_frame.m = self.base_frame.m * turn;
        next
    }

    /// `Scene::update`. False when the time is invalid or the solver failed.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        inputs: &Inputs<'_>,
        time: f64,
        step: f64,
        substeps: u32,
        reiterate: bool,
        cache: bool,
        interpolate: bool,
    ) -> bool {
        if time < EPSILON || step < 0.0 {
            return false;
        }
        let mut ts = Timestamp {
            time: cache_time(time),
            step,
            substep: false,
            reiterate,
            cache,
            interpolate,
            update: true,
        };
        let automatic = substeps == 0;
        let mut substeps = substeps.max(1);
        let mut substep = step / f64::from(substeps);
        let mut left = step;
        if left == 0.0 {
            // A request to store the current state.
            if !ts.substep && ts.cache {
                self.armature.push(ts.time);
                self.base.push(ts.time);
                for target in &mut self.targets {
                    target.push(ts.time);
                }
                for set in &mut self.sets {
                    if let Task::Distance(distance) = &mut set.task {
                        distance.push(ts.time);
                    }
                }
            }
            return true;
        }
        let nq = self.armature.nq();
        let armature_rows = self.armature.nc();
        let mut qdot = vec![0.0; nq];
        let mut atemp = Mat::zeros(self.cf.rows, self.cf.cols);
        let mut coupled = Mat::zeros(self.cf.rows, nq);
        let mut block = Mat::zeros(6, 6);
        while substeps > 0 {
            for index in 0..self.objects.len() {
                match self.objects[index] {
                    Object::Armature => {
                        self.armature.update_control_output(
                            ts.substep, ts.reiterate, ts.interpolate, ts.time,
                            inputs.joints, f64::from(inputs.feedback),
                        );
                        self.ydot[..armature_rows].copy_from_slice(&self.armature.ydot);
                        self.wy[..armature_rows].copy_from_slice(&self.armature.wy);
                        self.wq.fill_zero();
                        for (i, &weight) in self.armature.wq.iter().enumerate() {
                            self.wq[(i, i)] = weight;
                        }
                    }
                    Object::Base => {
                        let next = (!ts.substep && !ts.reiterate).then(|| self.base_pose(inputs, ts.update));
                        self.base.update_coordinates(ts, next);
                        if !ts.substep {
                            self.xdot[..6].copy_from_slice(&self.base.xudot);
                        }
                    }
                    Object::Target(i) => {
                        let next = inputs.goals[i].frame;
                        self.targets[i].update_coordinates(ts, Some(next));
                        if !ts.substep {
                            self.xdot[6 + 6 * i..12 + 6 * i].copy_from_slice(&self.targets[i].xudot);
                        }
                    }
                }
            }
            for index in 0..self.set_order.len() {
                let i = self.set_order[index];
                let target = self.sets[i].target;
                if self.base.updated || self.armature.updated || self.targets[target].updated {
                    let (first, second) = self.ends(&self.sets[i]);
                    self.sets[i].task.initialise(first.inverse() * second);
                }
                let gain = if inputs.simulation { f64::from(inputs.feedback) } else { f64::from(0.8f32) };
                let set = &mut self.sets[i];
                match &mut set.task {
                    Task::CopyPose(copy) => copy.update_control_output(ts, &inputs.goals[target], gain),
                    Task::Distance(distance) => distance.update_control_output(ts, &inputs.goals[target]),
                }
                let (row, rows) = (set.row, set.task.rows());
                self.ydot[row..row + rows].copy_from_slice(set.task.output());
                // Only the distance constraint changes weights in substeps.
                if !ts.substep || matches!(set.task, Task::Distance(_)) {
                    self.wy[row..row + rows].copy_from_slice(set.task.weights());
                }
                set.task.jf(&mut block);
                let feature = 6 * i;
                let (first, _) = self.ends(&self.sets[i]);
                change_base(&mut block, 0, 0..6, first);
                let (mut u, mut v) = (Mat::zeros(6, 6), Mat::zeros(6, 6));
                let (mut s, mut tmp) = ([0.0; 6], [0.0; 6]);
                math::svd(&block, &mut u, &mut s, &mut v, &mut tmp);
                for (k, &value) in s.iter().enumerate() {
                    let scale = if value < EPSILON { 0.0 } else { 1.0 / value };
                    u.col_mut(k).iter_mut().for_each(|x| *x *= scale);
                }
                for r in 0..6 {
                    for c in 0..6 {
                        self.jf[(feature + r, feature + c)] = block[(r, c)];
                        self.jf_inv[(feature + r, feature + c)] = (0..6).map(|k| v[(r, k)] * u[(c, k)]).sum();
                    }
                }
                // The robot Jacobian and the target velocities in the world,
                // negated for the second object of the closed loop.
                let set = &self.sets[i];
                let robot = &self.armature.jq[set.effector];
                let (robot_sign, target_sign) = if set.reversed { (-1.0, 1.0) } else { (1.0, -1.0) };
                for j in 0..nq {
                    for r in 0..6 {
                        self.jq[(feature + r, j)] = robot_sign * robot[(r, j)];
                    }
                }
                change_base(&mut self.jq, feature, 0..nq, self.base.pose);
                let moving = 6 + 6 * target;
                for c in 0..6 {
                    for r in 0..6 {
                        self.ju[(feature + r, c)] = robot_sign * self.base.ju[(r, c)];
                        self.ju[(feature + r, moving + c)] = target_sign * self.targets[target].ju[(r, c)];
                    }
                }
            }
            // A = Cq - Cf Jf^-1 Jq, and the target motion feeds the output.
            atemp.set_product(&self.cf, &self.jf_inv);
            coupled.set_product(&atemp, &self.jq);
            for j in 0..nq {
                for r in 0..self.a.rows {
                    self.a[(r, j)] = self.cq[(r, j)] - coupled[(r, j)];
                }
            }
            let mut forward = Mat::zeros(self.cf.rows, self.ju.cols);
            forward.set_product(&atemp, &self.ju);
            for (j, &velocity) in self.xdot.iter().enumerate() {
                for (y, value) in self.ydot.iter_mut().zip(forward.col(j)) {
                    *y += value * velocity;
                }
            }
            let Some(nonlinear) = self.solver.solve(&self.a, &self.wy, &self.ydot, &self.wq, &self.groups, &mut qdot)
            else {
                return false;
            };
            self.armature.qdot.copy_from_slice(&qdot);
            for i in 0..self.sets.len() {
                let set = &self.sets[i];
                let feature = 6 * i;
                let moving = 6 + 6 * set.target;
                let external: [f64; 6] = std::array::from_fn(|r| {
                    let joints: f64 = (0..nq).map(|j| self.jq[(feature + r, j)] * qdot[j]).sum();
                    let ends: f64 = (0..6)
                        .map(|c| {
                            self.ju[(feature + r, c)] * self.xdot[c]
                                + self.ju[(feature + r, moving + c)] * self.xdot[moving + c]
                        })
                        .sum();
                    joints + ends
                });
                let chidot: [f64; 6] = std::array::from_fn(|r| {
                    (0..6).map(|c| self.jf_inv[(feature + r, feature + c)] * -external[c]).sum()
                });
                let set = &mut self.sets[i];
                set.chidot = chidot;
                if let Task::Distance(distance) = &mut set.task {
                    distance.chidot = chidot;
                }
            }
            if automatic {
                substep = left;
                let mut largest = nonlinear * self.max_step;
                if largest < self.min_step {
                    largest = self.min_step;
                }
                if substep > largest {
                    substep = largest;
                }
                self.armature.max_timestep(&mut substep);
                for set in &self.sets {
                    // The pose constraint limits rotation rates only.
                    let rates = match set.task {
                        Task::CopyPose(_) => &set.chidot[3..],
                        Task::Distance(_) => &set.chidot[..],
                    };
                    let fastest = rates.iter().fold(0.0f64, |max, v| max.max(v.abs()));
                    if substep * fastest > 0.52 {
                        substep = 0.52 / fastest;
                    }
                }
                // Even dividers of the step.
                let halves = 2.0 * (step / 2.0 / substep - 0.66666).floor();
                substep = if halves < 0.0 { step } else { step / (2.0 + halves) };
                if substep >= left - self.min_step / 2.0 {
                    substep = left;
                    substeps = 1;
                    left = 0.0;
                } else {
                    substeps = 2;
                    left -= substep;
                }
            }
            ts.substep = substeps > 1;
            ts.step = substep;
            loop {
                let (a, wq, ydot) = (&self.a, &mut self.wq, &mut self.ydot);
                let locked = self.armature.update_joints(ts.step, &mut |at, ndof, velocity| {
                    for q in at..at + ndof {
                        for c in 0..nq {
                            wq[(q, c)] = 0.0;
                        }
                    }
                    if let Some(velocity) = velocity {
                        for (q, &rate) in (at..).zip(velocity) {
                            for (y, value) in ydot.iter_mut().zip(a.col(q)) {
                                *y -= value * rate;
                            }
                        }
                    }
                });
                if !locked {
                    break;
                }
                if self.solver.solve(&self.a, &self.wy, &self.ydot, &self.wq, &self.groups, &mut qdot).is_none() {
                    return false;
                }
                self.armature.qdot.copy_from_slice(&qdot);
            }
            for index in 0..self.objects.len() {
                match self.objects[index] {
                    Object::Armature => {
                        self.armature.update_kinematics();
                        if !ts.substep && ts.cache {
                            self.armature.push(ts.time);
                        }
                        self.armature.update_jacobian();
                        self.armature.updated = false;
                    }
                    Object::Base => {
                        self.base.update_kinematics(ts);
                        self.base.updated = false;
                    }
                    Object::Target(i) => {
                        self.targets[i].update_kinematics(ts);
                        self.targets[i].updated = false;
                    }
                }
            }
            for index in 0..self.set_order.len() {
                let i = self.set_order[index];
                let (first, second) = self.ends(&self.sets[i]);
                let pose = first.inverse() * second;
                match &mut self.sets[i].task {
                    Task::CopyPose(copy) => copy.pose = pose,
                    Task::Distance(distance) => {
                        distance.model_update(pose, ts);
                        distance.update_kinematics(ts);
                    }
                }
            }
            substeps -= 1;
        }
        true
    }
}
