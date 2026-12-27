//! Blender's bundled IK solver (`intern/iksolver`) and the pose side of
//! `execute_posetree`: segments per degree of freedom, selectively damped least
//! squares with joint limits, locks and stiffness, IK stretch, pole vector,
//! target rotation and the goal and result blending of constraint influence.

use crate::constraints::rig_constraints::IkJoint;
use anyhow::{Result, ensure};
use glam::{DMat3, DQuat, DVec3, Mat3, Mat4, Quat, Vec3, Vec4};
use std::f64::consts::{FRAC_PI_4, PI};

const EPSILON: f64 = 1e-20;
const STRETCH_STIFF_EPS: f32 = 0.01;
const STRETCH_STIFF_MIN: f32 = 0.001;
const STRETCH_STIFF_MAX: f64 = 1e10;
const NO_DOF: [i64; 3] = [1 | (1 << 10), (1 << 1) | (1 << 11), (1 << 2) | (1 << 12)];
const LIMIT: [i64; 3] = [1 << 3, 1 << 4, 1 << 5];

/// One chain bone before solving, root first.
pub(crate) struct SavedBone {
    /// Forward-kinematics pose matrix in armature space.
    pub(crate) pose: Mat4,
    /// `Bone.length`.
    pub(crate) length: f32,
    /// `Bone.bone_mat`, the rest orientation in the parent's space.
    pub(crate) rest: Mat3,
    pub(crate) joint: IkJoint,
}

pub(crate) struct SavedTask {
    /// Pose matrix and `Bone.length` of the root bone's parent.
    pub(crate) parent: Option<(Mat4, f32)>,
    /// Target matrix in armature space.
    pub(crate) target: Mat4,
    /// Pole target position in armature space and the pole angle.
    pub(crate) pole: Option<(Vec3, f32)>,
    pub(crate) position_weight: f32,
    pub(crate) rotation_weight: f32,
    pub(crate) stretch: bool,
    pub(crate) influence: f32,
    pub(crate) iterations: usize,
}

/// One bone of a legacy IK pose tree; parents always precede children.
pub(crate) struct SavedTreeBone {
    pub(crate) pose: Mat4,
    pub(crate) length: f32,
    pub(crate) rest: Mat3,
    pub(crate) joint: IkJoint,
    pub(crate) parent: Option<usize>,
}

pub(crate) struct SavedGoal {
    /// Tip bone index in the tree.
    pub(crate) tip: usize,
    pub(crate) target: Mat4,
    pub(crate) pole: Option<(Vec3, f32)>,
    pub(crate) position_weight: f32,
    pub(crate) rotation_weight: f32,
    pub(crate) influence: f32,
}

pub(crate) struct SavedTreeTask {
    pub(crate) parent: Option<(Mat4, f32)>,
    pub(crate) goals: Vec<SavedGoal>,
    pub(crate) stretch: bool,
    pub(crate) iterations: usize,
}

enum SolverTaskKind {
    Position { tip: usize, goal: DVec3, clamp: f64 },
    Orientation { tip: usize, goal: DMat3 },
}

struct SolverTask {
    kind: SolverTaskKind,
    weight: f64,
}

/// New pose matrices of one linear IK chain.
pub(crate) fn solve(bones: &[SavedBone], task: &SavedTask) -> Result<Vec<Mat4>> {
    let tree_bones: Vec<_> = bones.iter().enumerate().map(|(a, b)| SavedTreeBone {
        pose: b.pose,
        length: b.length,
        rest: b.rest,
        joint: b.joint,
        parent: a.checked_sub(1),
    }).collect();
    solve_tree(&tree_bones, &SavedTreeTask {
        parent: task.parent,
        goals: vec![SavedGoal {
            tip: bones.len().saturating_sub(1),
            target: task.target,
            pole: task.pole,
            position_weight: task.position_weight,
            rotation_weight: task.rotation_weight,
            influence: task.influence,
        }],
        stretch: task.stretch,
        iterations: task.iterations,
    })
}

/// Solve a legacy IK pose tree, matching `execute_posetree` in Blender's IK plugin.
pub(crate) fn solve_tree(bones: &[SavedTreeBone], task: &SavedTreeTask) -> Result<Vec<Mat4>> {
    ensure!(!bones.is_empty(), "IK chain must contain at least one bone");
    ensure!(
        bones.iter().all(|b| b.pose.is_finite() && b.length.is_finite())
            && task.goals.iter().all(|g| g.target.is_finite()),
        "IK chain must be finite"
    );
    let head = bones[0].pose.w_axis.truncate();
    let parent_pose = task.parent.map(|(pose, _)| pose);

    let mut segments = Vec::with_capacity(bones.len());
    let mut bone_segments = Vec::with_capacity(bones.len());
    let mut last_segment = Vec::with_capacity(bones.len());
    for (a, bone) in bones.iter().enumerate() {
        if let Some(parent) = bone.parent {
            ensure!(parent < a, "IK tree parent must precede its child");
        }
        let joint = bone.joint;
        let rotation: [bool; 3] = std::array::from_fn(|axis| joint.flags & NO_DOF[axis] == 0);
        let stretches = task.stretch && joint.stretch > 0.0;
        let parent = bone.parent.map(|p| (bones[p].pose, bones[p].length))
            .or_else(|| (a == 0).then_some(task.parent).flatten());
        let parent_rotation = parent.map_or(Mat3::IDENTITY, |(pose, _)| normalize_columns(Mat3::from_mat4(pose)));
        let mut start = match (parent, bone.parent) {
            (Some((pose, length)), Some(_)) => {
                bone.pose.w_axis.truncate() - (pose.w_axis.truncate() + pose.y_axis.truncate() * length)
            }
            _ => Vec3::ZERO,
        };
        let length = bone.length * bone.pose.y_axis.truncate().length();
        let inverse_parent = parent_rotation.inverse();
        let basis = bone.rest.transpose() * (inverse_parent * normalize_columns(Mat3::from_mat4(bone.pose)));
        start = inverse_parent * start;

        let rot = rotation_kind(rotation);
        let trans = stretches.then(|| Kind::Translate(Translate::new([false, true, false])));
        let first = segments.len();
        let segment_parent = bone.parent.map(|p| last_segment[p]);
        let (start, rest, basis) = (start.as_dvec3(), bone.rest.as_dmat3(), basis.as_dmat3());
        match (rot, trans) {
            (Some(rot), Some(trans)) => {
                segments.push(Segment::new(rot, segment_parent, start, rest, basis, 0.0));
                segments.push(Segment::new(trans, Some(first), DVec3::ZERO, DMat3::IDENTITY, DMat3::IDENTITY,
                    length.into()));
            }
            (rot, trans) => {
                segments.push(Segment::new(rot.or(trans).unwrap_or(Kind::Null), segment_parent, start, rest, basis,
                    length.into()));
            }
        }
        let last = segments.len() - 1;
        bone_segments.push((first, stretches.then_some(last)));
        last_segment.push(last);

        for axis in 0..3 {
            if joint.flags & LIMIT[axis] != 0 {
                segments[first].set_limit(axis, joint.limit_min[axis].into(), joint.limit_max[axis].into());
            }
        }
        for axis in 0..3 {
            segments[first].set_stiffness(axis, joint.stiffness[axis]);
        }
        if stretches {
            let square = joint.stretch * joint.stretch;
            segments[last].set_stiffness(1, 1.0 - square);
            segments[last].set_limit(1, STRETCH_STIFF_MIN.into(), STRETCH_STIFF_MAX);
        }
    }

    // `rootmat`: the parent's unscaled orientation at the root head.
    let root = parent_pose.map_or(Mat3::IDENTITY, |pose| normalize_columns(Mat3::from_mat4(pose)));
    let root = Mat4::from_cols(root.x_axis.extend(0.0), root.y_axis.extend(0.0), root.z_axis.extend(0.0),
        head.extend(1.0));
    let to_root = root.inverse();

    let mut result_blend = false;
    let mut result_influence = 0.0f32;
    let mut tasks = Vec::new();
    let mut pole_setting: Option<(usize, DVec3, DVec3, f64)> = None;
    let mut position_tasks = 0usize;
    for goal in &task.goals {
        let goal_matrix = to_root * goal.target;
        let mut goal_position = goal_matrix.w_axis.truncate();
        let mut goal_rotation = normalize_columns(Mat3::from_mat4(goal_matrix));
        let pole = goal.pole.map(|(point, angle)| (to_root.transform_point3(point), angle));
        if pole.is_some() {
            result_blend = true;
            result_influence = goal.influence;
        }
        if !result_blend && goal.influence != 1.0 {
            let tip = &bones[goal.tip];
            let mut end = tip.pose;
            end.w_axis = (tip.pose.w_axis.truncate() + tip.pose.y_axis.truncate() * tip.length).extend(1.0);
            let end = to_root * end;
            let fac = goal.influence;
            goal_position = fac * goal_position + (1.0 - fac) * end.w_axis.truncate();
            let from = Quat::from_mat3(&goal_rotation).normalize();
            let to = Quat::from_mat3(&normalize_columns(Mat3::from_mat4(end))).normalize();
            goal_rotation = Mat3::from_quat(from.slerp(to, 1.0 - fac));
        }
        let tip_segment = last_segment[goal.tip];
        if goal.position_weight != 0.0 {
            let mut sum = 0.0f64;
            let mut count = 0usize;
            let mut at = Some(tip_segment);
            while let Some(index) = at {
                sum += segments[index].max_extension;
                count += 1;
                at = segments[index].parent;
            }
            let clamp = if count == 0 { 0.0 } else { sum / (2.0 * count as f64) };
            tasks.push(SolverTask {
                kind: SolverTaskKind::Position { tip: tip_segment, goal: goal_position.as_dvec3(), clamp },
                weight: f64::from(goal.position_weight),
            });
            position_tasks += 1;
            if let Some((point, angle)) = pole {
                pole_setting = Some((tip_segment, goal_position.as_dvec3(), point.as_dvec3(), f64::from(angle)));
            }
        }
        if goal.rotation_weight != 0.0 {
            tasks.push(SolverTask {
                kind: SolverTaskKind::Orientation { tip: tip_segment, goal: goal_rotation.as_dmat3() },
                weight: f64::from(goal.rotation_weight),
            });
        }
    }
    if position_tasks >= 2 {
        pole_setting = None;
    }

    let mut solver = Solver { segments, root: DMat3::IDENTITY };
    solver.solve(&tasks, pole_setting, task.iterations);

    // Basis changes, with the stretch of each bone compensated for its parent's.
    let any_stretch = bone_segments.iter().any(|&(_, stretched)| stretched.is_some());
    let mut stretches = vec![1.0f32; bones.len()];
    let mut changes = Vec::with_capacity(bones.len());
    for (index, (bone, &(first, stretched))) in bones.iter().zip(&bone_segments).enumerate() {
        let segment = &solver.segments[first];
        let mut change = (segment.orig_basis.transpose() * segment.basis).as_mat3();
        let mut stretch = 1.0;
        if let Some(stretch_index) = stretched {
            let segment = &solver.segments[stretch_index];
            let translation = (segment.translation - segment.orig_translation).y as f32;
            let length = bone.length * bone.pose.y_axis.truncate().length();
            if length != 0.0 {
                stretch = (translation + length) / length;
            }
        }
        stretches[index] = stretch;
        if any_stretch {
            let parent_stretch = bone.parent.map_or(1.0, |p| stretches[p]);
            change *= if parent_stretch == 0.0 { 1.0 } else { stretch / parent_stretch };
        }
        if result_blend && result_influence != 1.0 {
            change = blend_from_identity(change, result_influence);
        }
        changes.push(change);
    }

    // `make_dmats` then `where_is_ik_bone`.
    let mut out = vec![Mat4::IDENTITY; bones.len()];
    for (a, (bone, change)) in bones.iter().zip(changes).enumerate() {
        let parent_fk = bone.parent.map(|p| bones[p].pose).or(parent_pose).unwrap_or(Mat4::IDENTITY);
        let parent_new = bone.parent.map(|p| out[p]).or(parent_pose).unwrap_or(Mat4::IDENTITY);
        ensure!(parent_fk.determinant().abs() > 0.0, "singular transform");
        let delta = parent_fk.inverse() * bone.pose;
        let mut pose = parent_new * delta;
        let size = [pose.x_axis, pose.y_axis, pose.z_axis].map(|c| c.truncate().length());
        set_length(&mut pose.x_axis, size[1]);
        set_length(&mut pose.z_axis, size[1]);
        pose *= Mat4::from_mat3(change);
        set_length(&mut pose.x_axis, size[0] * change.x_axis.length());
        set_length(&mut pose.z_axis, size[2] * change.z_axis.length());
        ensure!(pose.is_finite(), "invalid IK result");
        out[a] = pose;
    }
    Ok(out)
}

fn set_length(column: &mut Vec4, length: f32) {
    let axis = column.truncate().normalize_or_zero() * length;
    *column = axis.extend(column.w);
}

fn normalize_columns(m: Mat3) -> Mat3 {
    Mat3::from_cols(m.x_axis.normalize_or_zero(), m.y_axis.normalize_or_zero(), m.z_axis.normalize_or_zero())
}

/// `blend_m3_m3m3(identity, change, weight)`.
fn blend_from_identity(change: Mat3, weight: f32) -> Mat3 {
    let mut size = Vec3::new(change.x_axis.length(), change.y_axis.length(), change.z_axis.length());
    let mut rotation = normalize_columns(change);
    if rotation.determinant() < 0.0 {
        rotation *= -1.0;
        size = -size;
    }
    let quat = Quat::IDENTITY.slerp(Quat::from_mat3(&rotation).normalize(), weight);
    Mat3::from_quat(quat) * Mat3::from_diagonal(Vec3::ONE.lerp(size, weight))
}

fn rotation_kind(dof: [bool; 3]) -> Option<Kind> {
    Some(match dof {
        [false, false, false] => return None,
        [true, true, true] => Kind::Spherical(Spherical::default()),
        [true, false, false] => Kind::Revolute(Revolute::new(0)),
        [false, true, false] => Kind::Revolute(Revolute::new(1)),
        [false, false, true] => Kind::Revolute(Revolute::new(2)),
        [true, false, true] => Kind::Swing(Swing::default()),
        [true, true, false] => Kind::Elbow(Elbow::new(0)),
        [false, true, true] => Kind::Elbow(Elbow::new(2)),
    })
}

#[derive(Default)]
struct Spherical {
    new_basis: DMat3,
    limit: [bool; 3],
    min: [f64; 2],
    max: [f64; 2],
    min_y: f64,
    max_y: f64,
    locked_angles: [f64; 3],
}

struct Revolute {
    axis: usize,
    angle: f64,
    new_angle: f64,
    limit: Option<(f64, f64)>,
}

impl Revolute {
    fn new(axis: usize) -> Self {
        Self { axis, angle: 0.0, new_angle: 0.0, limit: None }
    }
}

#[derive(Default)]
struct Swing {
    new_basis: DMat3,
    limit: [bool; 2],
    min: [f64; 2],
    max: [f64; 2],
}

struct Elbow {
    axis: usize,
    twist: f64,
    angle: f64,
    new_twist: f64,
    new_angle: f64,
    cos_twist: f64,
    sin_twist: f64,
    limit: Option<(f64, f64)>,
    limit_twist: Option<(f64, f64)>,
}

impl Elbow {
    fn new(axis: usize) -> Self {
        Self {
            axis, twist: 0.0, angle: 0.0, new_twist: 0.0, new_angle: 0.0, cos_twist: 1.0, sin_twist: 0.0,
            limit: None, limit_twist: None,
        }
    }
}

struct Translate {
    enabled: [bool; 3],
    limit: [bool; 3],
    min: [f64; 3],
    max: [f64; 3],
    new_translation: DVec3,
}

impl Translate {
    fn new(enabled: [bool; 3]) -> Self {
        Self { enabled, limit: [false; 3], min: [0.0; 3], max: [0.0; 3], new_translation: DVec3::ZERO }
    }
}

enum Kind {
    Null,
    Spherical(Spherical),
    Revolute(Revolute),
    Swing(Swing),
    Elbow(Elbow),
    Translate(Translate),
}

struct Segment {
    kind: Kind,
    parent: Option<usize>,
    dofs: usize,
    dof: usize,
    locked: [bool; 3],
    weight: [f64; 3],
    start: DVec3,
    rest: DMat3,
    basis: DMat3,
    orig_basis: DMat3,
    translation: DVec3,
    orig_translation: DVec3,
    max_extension: f64,
    global_start: DVec3,
    global_rotation: DMat3,
    global_end: DVec3,
}

impl Segment {
    fn new(mut kind: Kind, parent: Option<usize>, start: DVec3, rest: DMat3, basis: DMat3, length: f64) -> Self {
        let orig_basis = basis;
        let (basis, dofs) = match &mut kind {
            Kind::Null => (DMat3::IDENTITY, 0),
            Kind::Spherical(_) => (basis, 3),
            Kind::Translate(t) => (basis, t.enabled.iter().filter(|&&e| e).count()),
            Kind::Revolute(r) => {
                r.angle = if r.axis == 1 { twist(basis) } else { euler(basis, r.axis) };
                (rotation(r.angle, r.axis), 1)
            }
            Kind::Swing(_) => (remove_twist(basis), 2),
            Kind::Elbow(e) => {
                e.twist = twist(basis);
                e.angle = euler(basis, e.axis);
                (rotation(e.angle, e.axis) * rotation(e.twist, 1), 2)
            }
        };
        let translation = DVec3::new(0.0, length, 0.0);
        Self {
            kind, parent, dofs, dof: 0, locked: [false; 3], weight: [1.0; 3], start, rest, basis, orig_basis,
            translation, orig_translation: translation, max_extension: start.length() + length,
            global_start: DVec3::ZERO, global_rotation: DMat3::IDENTITY, global_end: DVec3::ZERO,
        }
    }

    fn translational(&self) -> bool {
        matches!(self.kind, Kind::Translate(_))
    }

    fn set_limit(&mut self, axis: usize, min: f64, max: f64) {
        if min > max {
            return;
        }
        let angle = |v: f64| v.clamp(-PI, PI);
        let half_sine = |v: f64| (angle(v) * 0.5).sin();
        match &mut self.kind {
            Kind::Null => {}
            Kind::Spherical(s) => match axis {
                1 => {
                    (s.min_y, s.max_y) = (angle(min), angle(max));
                    s.limit[1] = true;
                }
                _ => {
                    let slot = axis / 2;
                    s.min[slot] = -half_sine(max);
                    s.max[slot] = -half_sine(min);
                    s.limit[axis] = true;
                }
            },
            Kind::Revolute(r) => {
                if r.axis == axis {
                    r.limit = Some((angle(min), angle(max)));
                }
            }
            Kind::Swing(s) => {
                if axis != 1 {
                    let slot = axis / 2;
                    s.min[slot] = -half_sine(max);
                    s.max[slot] = -half_sine(min);
                    s.limit[slot] = true;
                }
            }
            Kind::Elbow(e) => {
                if axis == 1 {
                    e.limit_twist = Some((angle(min), angle(max)));
                } else if axis == e.axis {
                    e.limit = Some((angle(min), angle(max)));
                }
            }
            Kind::Translate(t) => {
                t.min[axis] = min;
                t.max[axis] = max;
                t.limit[axis] = true;
            }
        }
    }

    fn set_stiffness(&mut self, axis: usize, stiffness: f32) {
        if stiffness < 0.0 {
            return;
        }
        let weight = 1.0 - f64::from(stiffness).min(1.0 - f64::from(STRETCH_STIFF_EPS));
        let slot = match &self.kind {
            Kind::Null => None,
            Kind::Spherical(_) => Some(axis),
            Kind::Revolute(r) => (axis == r.axis).then_some(0),
            Kind::Swing(_) => (axis != 1).then_some(axis / 2),
            Kind::Elbow(e) => if axis == e.axis { Some(0) } else { (axis == 1).then_some(1) },
            Kind::Translate(t) => t.enabled[axis].then(|| t.enabled[..axis].iter().filter(|&&e| e).count()),
        };
        if let Some(slot) = slot {
            self.weight[slot] = weight;
        }
    }

    fn scale(&mut self, scale: f64) {
        self.start *= scale;
        self.translation *= scale;
        self.orig_translation *= scale;
        self.global_start *= scale;
        self.global_end *= scale;
        self.max_extension *= scale;
        if let Kind::Translate(t) = &mut self.kind {
            // Blender scales only `min[0]` and `max[1]`, once per axis.
            for _ in 0..3 {
                t.min[0] *= scale;
                t.max[1] *= scale;
            }
            t.new_translation *= scale;
        }
    }

    fn axis(&self, dof: usize) -> DVec3 {
        match &self.kind {
            Kind::Null => DVec3::ZERO,
            Kind::Spherical(_) => self.global_rotation.col(dof),
            Kind::Revolute(r) => self.global_rotation.col(r.axis),
            Kind::Swing(_) => self.global_rotation.col(dof * 2),
            Kind::Elbow(e) => {
                if dof == 0 {
                    let local = if e.axis == 0 {
                        DVec3::new(e.cos_twist, 0.0, e.sin_twist)
                    } else {
                        DVec3::new(-e.sin_twist, 0.0, e.cos_twist)
                    };
                    self.global_rotation * local
                } else {
                    self.global_rotation.col(1)
                }
            }
            Kind::Translate(t) => {
                let axis = (0..3).filter(|&a| t.enabled[a]).nth(dof).unwrap_or(0);
                self.global_rotation.col(axis)
            }
        }
    }

    /// Computes the next value; `true` when a limit clamped it, with the
    /// allowed step in `delta`.
    fn update_angle(&mut self, jacobian: &Jacobian, delta: &mut [f64; 3], clamp: &mut [bool; 3]) -> bool {
        let dof = self.dof;
        let update = |i: usize| jacobian.d_theta[dof + i];
        let locked = self.locked;
        match &mut self.kind {
            Kind::Null => false,
            Kind::Spherical(s) => {
                if locked[0] && locked[1] && locked[2] {
                    return false;
                }
                let dq = DVec3::new(update(0), update(1), update(2));
                let theta = dq.length();
                s.new_basis = if theta.abs() < EPSILON {
                    self.basis
                } else {
                    self.basis * axis_angle(dq / theta, theta)
                };
                if s.limit == [false; 3] {
                    return false;
                }
                let mut a = spherical_range(s.new_basis);
                for i in 0..3 {
                    if locked[i] {
                        a[i] = s.locked_angles[i];
                    }
                }
                let [mut ax, mut ay, mut az] = a;
                *clamp = [false; 3];
                if s.limit[1] {
                    if a[1] > s.max_y {
                        ay = s.max_y;
                        clamp[1] = true;
                    } else if a[1] < s.min_y {
                        ay = s.min_y;
                        clamp[1] = true;
                    }
                }
                if s.limit[0] && s.limit[2] {
                    if ellipse_clamp(&mut ax, &mut az, s.min, s.max) {
                        clamp[0] = true;
                        clamp[2] = true;
                    }
                } else if s.limit[0] {
                    if ax < s.min[0] || ax > s.max[0] {
                        ax = ax.clamp(s.min[0], s.max[0]);
                        clamp[0] = true;
                    }
                } else if s.limit[2] && (az < s.min[1] || az > s.max[1]) {
                    az = az.clamp(s.min[1], s.max[1]);
                    clamp[2] = true;
                }
                if *clamp == [false; 3] {
                    if locked[0] || locked[1] || locked[2] {
                        s.new_basis = swing_matrix(ax, az) * rotation(ay, 1);
                    }
                    return false;
                }
                s.new_basis = swing_matrix(ax, az) * rotation(ay, 1);
                *delta = axis_angle_of(self.basis.transpose() * s.new_basis);
                if !(locked[0] || locked[2]) && (clamp[0] || clamp[2]) {
                    s.locked_angles[0] = ax;
                    s.locked_angles[2] = az;
                }
                if !locked[1] && clamp[1] {
                    s.locked_angles[1] = ay;
                }
                true
            }
            Kind::Revolute(r) => {
                if locked[0] {
                    return false;
                }
                r.new_angle = r.angle + update(0);
                clamp[0] = false;
                let Some((min, max)) = r.limit else { return false };
                if r.new_angle > max {
                    delta[0] = max - r.angle;
                } else if r.new_angle < min {
                    delta[0] = min - r.angle;
                } else {
                    return false;
                }
                clamp[0] = true;
                r.new_angle = r.angle + delta[0];
                true
            }
            Kind::Swing(s) => {
                if locked[0] && locked[1] {
                    return false;
                }
                let dq = DVec3::new(update(0), 0.0, update(1));
                let theta = dq.length();
                s.new_basis = if theta.abs() < EPSILON {
                    self.basis
                } else {
                    remove_twist(self.basis * axis_angle(dq / theta, theta))
                };
                if s.limit == [false; 2] {
                    return false;
                }
                let a = spherical_range(s.new_basis);
                let (mut ax, mut az) = (0.0, 0.0);
                clamp[0] = false;
                clamp[1] = false;
                if s.limit[0] && s.limit[1] {
                    (ax, az) = (a[0], a[2]);
                    if ellipse_clamp(&mut ax, &mut az, s.min, s.max) {
                        clamp[0] = true;
                        clamp[1] = true;
                    }
                } else if s.limit[0] {
                    if ax < s.min[0] || ax > s.max[0] {
                        ax = ax.clamp(s.min[0], s.max[0]);
                        clamp[0] = true;
                    }
                } else if az < s.min[1] || az > s.max[1] {
                    az = az.clamp(s.min[1], s.max[1]);
                    clamp[1] = true;
                }
                if !clamp[0] && !clamp[1] {
                    return false;
                }
                s.new_basis = swing_matrix(ax, az);
                *delta = axis_angle_of(self.basis.transpose() * s.new_basis);
                delta[1] = delta[2];
                delta[2] = 0.0;
                true
            }
            Kind::Elbow(e) => {
                if locked[0] && locked[1] {
                    return false;
                }
                clamp[0] = false;
                clamp[1] = false;
                if !locked[0] {
                    e.new_angle = e.angle + update(0);
                    if let Some((min, max)) = e.limit
                        && (e.new_angle > max || e.new_angle < min)
                    {
                        let bound = if e.new_angle > max { max } else { min };
                        delta[0] = bound - e.angle;
                        e.new_angle = bound;
                        clamp[0] = true;
                    }
                }
                if !locked[1] {
                    e.new_twist = e.twist + update(1);
                    if let Some((min, max)) = e.limit_twist
                        && (e.new_twist > max || e.new_twist < min)
                    {
                        let bound = if e.new_twist > max { max } else { min };
                        delta[1] = bound - e.twist;
                        e.new_twist = bound;
                        clamp[1] = true;
                    }
                }
                clamp[0] || clamp[1]
            }
            Kind::Translate(t) => {
                let mut clamped = false;
                let mut slot = 0;
                for i in 0..3 {
                    if !t.enabled[i] {
                        t.new_translation[i] = self.translation[i];
                        continue;
                    }
                    clamp[slot] = false;
                    if !locked[slot] {
                        t.new_translation[i] = self.translation[i] + update(slot);
                        if t.limit[i] && (t.new_translation[i] > t.max[i] || t.new_translation[i] < t.min[i]) {
                            let bound = if t.new_translation[i] > t.max[i] { t.max[i] } else { t.min[i] };
                            delta[slot] = bound - self.translation[i];
                            t.new_translation[i] = bound;
                            clamped = true;
                            clamp[slot] = true;
                        }
                    }
                    slot += 1;
                }
                clamped
            }
        }
    }

    fn apply_update(&mut self) {
        match &mut self.kind {
            Kind::Null => {}
            Kind::Spherical(s) => self.basis = s.new_basis,
            Kind::Swing(s) => self.basis = s.new_basis,
            Kind::Revolute(r) => {
                r.angle = r.new_angle;
                self.basis = rotation(r.angle, r.axis);
            }
            Kind::Elbow(e) => {
                e.angle = e.new_angle;
                e.twist = e.new_twist;
                (e.sin_twist, e.cos_twist) = e.twist.sin_cos();
                self.basis = rotation(e.angle, e.axis) * rotation_from_sine_cosine(e.sin_twist, e.cos_twist, 1);
            }
            Kind::Translate(t) => self.translation = t.new_translation,
        }
    }

    fn lock(&mut self, dof: usize, jacobian: &mut Jacobian, delta: [f64; 3]) {
        let base = self.dof;
        match &self.kind {
            Kind::Null => {}
            Kind::Spherical(_) => {
                if dof == 1 {
                    self.locked[1] = true;
                    jacobian.lock(base + 1, delta[1]);
                } else {
                    self.locked[0] = true;
                    self.locked[2] = true;
                    jacobian.lock(base, delta[0]);
                    jacobian.lock(base + 2, delta[2]);
                }
            }
            Kind::Revolute(_) => {
                self.locked[0] = true;
                jacobian.lock(base, delta[0]);
            }
            Kind::Swing(_) => {
                self.locked[0] = true;
                self.locked[1] = true;
                jacobian.lock(base, delta[0]);
                jacobian.lock(base + 1, delta[1]);
            }
            Kind::Elbow(_) | Kind::Translate(_) => {
                self.locked[dof] = true;
                jacobian.lock(base + dof, delta[dof]);
            }
        }
    }
}

struct Jacobian {
    dofs: usize,
    rows: usize,
    /// Column major: `rows` entries per degree of freedom.
    matrix: Vec<f64>,
    beta: Vec<f64>,
    weight: Vec<f64>,
    weight_sqrt: Vec<f64>,
    norm: Vec<f64>,
    d_theta: Vec<f64>,
    d_theta_tmp: Vec<f64>,
    d_norm_weight: Vec<f64>,
}

impl Jacobian {
    fn new(dofs: usize, rows: usize) -> Self {
        Self {
            dofs, rows, matrix: vec![0.0; dofs * rows], beta: vec![0.0; rows], weight: vec![1.0; dofs],
            weight_sqrt: vec![1.0; dofs], norm: vec![0.0; dofs], d_theta: vec![0.0; dofs],
            d_theta_tmp: vec![0.0; dofs], d_norm_weight: vec![0.0; dofs],
        }
    }

    fn set_betas(&mut self, row: usize, value: DVec3) {
        self.beta[row..row + 3].copy_from_slice(&value.to_array());
    }

    fn set_derivative(&mut self, row: usize, dof: usize, value: DVec3, norm_weight: f64) {
        let column = &mut self.matrix[dof * self.rows + row..dof * self.rows + row + 3];
        for (slot, v) in column.iter_mut().zip(value.to_array()) {
            *slot = v * self.weight_sqrt[dof];
        }
        self.d_norm_weight[dof] = norm_weight;
    }

    fn lock(&mut self, dof: usize, delta: f64) {
        for row in 0..self.rows {
            self.beta[row] -= self.matrix[dof * self.rows + row] * delta;
            self.matrix[dof * self.rows + row] = 0.0;
        }
        self.norm[dof] = 0.0;
        self.d_theta[dof] = 0.0;
    }

    /// Thin SVD and `InvertSDLS`.
    fn invert(&mut self) {
        let (rows, dofs) = (self.rows, self.dofs);
        // Decompose the taller of J and its transpose.
        let transpose = rows < dofs;
        let (m, n) = if transpose { (dofs, rows) } else { (rows, dofs) };
        let mut a = vec![0.0; m * n];
        for row in 0..rows {
            for dof in 0..dofs {
                let value = self.matrix[dof * rows + row];
                if transpose {
                    a[row * m + dof] = value;
                } else {
                    a[dof * m + row] = value;
                }
            }
        }
        let (singular, v) = one_sided_jacobi(&mut a, m, n);

        self.d_theta.fill(0.0);
        for dof in 0..dofs {
            self.norm[dof] = self.matrix[dof * rows..(dof + 1) * rows]
                .chunks_exact(3)
                .map(|c| (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt())
                .sum();
        }
        for (i, &sigma) in singular.iter().enumerate() {
            if sigma <= 1e-10 {
                continue;
            }
            // `a` now holds the left vectors of the decomposed matrix.
            let (u, w): (&[f64], &[f64]) = if transpose {
                (&v[i * n..(i + 1) * n], &a[i * m..(i + 1) * m])
            } else {
                (&a[i * m..(i + 1) * m], &v[i * n..(i + 1) * n])
            };
            let inverse = 1.0 / sigma;
            let mut alpha = 0.0;
            let mut n_value = 0.0;
            for (u, beta) in u.chunks_exact(3).zip(self.beta.chunks_exact(3)) {
                alpha += u[0] * beta[0] + u[1] * beta[1] + u[2] * beta[2];
                n_value += (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt();
            }
            alpha *= inverse;
            let mut m_value = 0.0;
            let mut max_step = 0.0f64;
            for (dof, &value) in w.iter().enumerate().take(dofs) {
                m_value += value.abs() * self.norm[dof];
                self.d_theta_tmp[dof] = value * alpha;
                max_step = max_step.max(self.d_theta_tmp[dof].abs() * self.weight_sqrt[dof]);
            }
            m_value *= inverse;
            let mut gamma = FRAC_PI_4;
            if n_value < m_value {
                gamma *= n_value / m_value;
            }
            let damp = if gamma < max_step { gamma / max_step } else { 1.0 };
            for dof in 0..dofs {
                let dof_damp = (damp / self.weight[dof]).min(1.0);
                self.d_theta[dof] += 0.80 * dof_damp * self.d_theta_tmp[dof];
            }
        }
        let mut max_angle = 0.0f64;
        for dof in 0..dofs {
            self.d_theta[dof] *= self.weight[dof];
            max_angle = max_angle.max(self.d_theta[dof].abs());
        }
        if max_angle > FRAC_PI_4 {
            let damp = FRAC_PI_4 / (FRAC_PI_4 + max_angle);
            for value in &mut self.d_theta {
                *value *= damp;
            }
        }
    }

    fn update_norm(&self) -> f64 {
        self.d_theta.iter().zip(&self.d_norm_weight).fold(0.0, |best, (&d, &w)| best.max((d * w).abs()))
    }
}

/// Orthogonalizes the `n` columns of the `m`×`n` matrix `a` (`m >= n`) in place,
/// leaving unit left singular vectors; returns the singular values and `V`.
fn one_sided_jacobi(a: &mut [f64], m: usize, n: usize) -> (Vec<f64>, Vec<f64>) {
    let mut v = vec![0.0; n * n];
    for i in 0..n {
        v[i * n + i] = 1.0;
    }
    let rotate = |data: &mut [f64], len: usize, p: usize, q: usize, c: f64, s: f64| {
        for k in 0..len {
            let (x, y) = (data[p * len + k], data[q * len + k]);
            data[p * len + k] = c * x - s * y;
            data[q * len + k] = s * x + c * y;
        }
    };
    for _ in 0..60 {
        let mut rotated = false;
        for p in 0..n {
            for q in p + 1..n {
                let (mut alpha, mut beta, mut gamma) = (0.0, 0.0, 0.0);
                for k in 0..m {
                    let (x, y) = (a[p * m + k], a[q * m + k]);
                    alpha += x * x;
                    beta += y * y;
                    gamma += x * y;
                }
                if gamma.abs() <= 1e-15 * (alpha * beta).sqrt() || gamma == 0.0 {
                    continue;
                }
                rotated = true;
                let zeta = (beta - alpha) / (2.0 * gamma);
                let t = zeta.signum() / (zeta.abs() + (1.0 + zeta * zeta).sqrt());
                let c = 1.0 / (1.0 + t * t).sqrt();
                rotate(a, m, p, q, c, c * t);
                rotate(&mut v, n, p, q, c, c * t);
            }
        }
        if !rotated {
            break;
        }
    }
    let singular = (0..n)
        .map(|j| {
            let column = &mut a[j * m..(j + 1) * m];
            let sigma = column.iter().map(|x| x * x).sum::<f64>().sqrt();
            if sigma > 0.0 {
                column.iter_mut().for_each(|x| *x /= sigma);
            }
            sigma
        })
        .collect();
    (singular, v)
}

struct Solver {
    /// A chain, root first; each segment's parent is the previous one.
    segments: Vec<Segment>,
    root: DMat3,
}

impl Solver {
    fn update_transforms(&mut self) {
        for index in 0..self.segments.len() {
            let (rotation, end) = match self.segments[index].parent {
                Some(parent) => (self.segments[parent].global_rotation, self.segments[parent].global_end),
                None => (self.root, DVec3::ZERO),
            };
            let segment = &mut self.segments[index];
            segment.global_start = end + rotation * segment.start;
            segment.global_rotation = rotation * segment.rest * segment.basis;
            segment.global_end = segment.global_start + segment.global_rotation * segment.translation;
        }
    }

    fn solve(
        &mut self, tasks: &[SolverTask], pole: Option<(usize, DVec3, DVec3, f64)>, iterations: usize,
    ) {
        let mut dofs = 0;
        for segment in &mut self.segments {
            segment.dof = dofs;
            dofs += segment.dofs;
        }
        let total: f64 = tasks.iter().map(|task| task.weight).sum();
        if dofs == 0 || tasks.is_empty() || total.abs() < EPSILON {
            return;
        }
        let extension: f64 = self.segments.iter().map(|s| s.max_extension).sum();
        // Blender keeps the chain's scale factor in single precision.
        let scale = if extension == 0.0 { 1.0 } else { (1.0 / extension) as f32 };
        let down = f64::from(scale);
        for segment in &mut self.segments {
            segment.scale(down);
        }
        let reduced: Vec<_> = tasks.iter().map(|task| {
            let weight = (task.weight / total).sqrt();
            let kind = match &task.kind {
                SolverTaskKind::Position { tip, goal, clamp } => SolverTaskKind::Position {
                    tip: *tip, goal: *goal * down, clamp: *clamp * down,
                },
                SolverTaskKind::Orientation { tip, goal } => SolverTaskKind::Orientation {
                    tip: *tip, goal: *goal,
                },
            };
            (kind, weight)
        }).collect();
        let mut jacobian = Jacobian::new(dofs, 3 * reduced.len());
        for segment in &self.segments {
            for i in 0..segment.dofs {
                jacobian.weight[segment.dof + i] = segment.weight[i];
                jacobian.weight_sqrt[segment.dof + i] = segment.weight[i].sqrt();
            }
        }
        let position_tasks = reduced.iter().filter(|(kind, _)| matches!(kind, SolverTaskKind::Position { .. })).count();
        let pole = if position_tasks >= 2 { None } else { pole };
        if let Some((tip, goal, pole_goal, angle)) = pole {
            self.constrain_pole(tip, goal * down, pole_goal * down, angle);
        }
        self.update_transforms();

        for iteration in 0..iterations {
            self.update_transforms();
            let mut row = 0;
            for (kind, weight) in &reduced {
                match kind {
                    SolverTaskKind::Position { tip, goal, clamp } => {
                        let pos = self.segments[*tip].global_end;
                        let mut d = *goal - pos;
                        let length = d.length();
                        if length > *clamp {
                            d *= *clamp / length;
                        }
                        jacobian.set_betas(row, weight * d);
                        let mut at = Some(*tip);
                        while let Some(index) = at {
                            let segment = &self.segments[index];
                            let offset = segment.global_start - pos;
                            for i in 0..segment.dofs {
                                let axis = segment.axis(i) * weight;
                                if segment.translational() {
                                    jacobian.set_derivative(row, segment.dof + i, axis, 1e2);
                                } else {
                                    jacobian.set_derivative(row, segment.dof + i, offset.cross(axis), 1e0);
                                }
                            }
                            at = segment.parent;
                        }
                    }
                    SolverTaskKind::Orientation { tip, goal } => {
                        let rotation = self.segments[*tip].global_rotation;
                        let d = (*goal * rotation.transpose()).transpose();
                        let at = |r: usize, c: usize| d.col(c)[r];
                        let d_rot = -0.5 * DVec3::new(at(2, 1) - at(1, 2), at(0, 2) - at(2, 0), at(1, 0) - at(0, 1));
                        jacobian.set_betas(row, weight * d_rot);
                        let mut at = Some(*tip);
                        while let Some(index) = at {
                            let segment = &self.segments[index];
                            for i in 0..segment.dofs {
                                if segment.translational() {
                                    jacobian.set_derivative(row, segment.dof + i, DVec3::ZERO, 1e2);
                                } else {
                                    jacobian.set_derivative(row, segment.dof + i, segment.axis(i) * weight, 1e0);
                                }
                            }
                            at = segment.parent;
                        }
                    }
                }
                row += 3;
            }
            let mut norm = 0.0f64;
            loop {
                jacobian.invert();
                if !self.update_angles(&mut jacobian, &mut norm) {
                    break;
                }
            }
            for segment in &mut self.segments {
                segment.locked = [false; 3];
            }
            norm = norm.max(jacobian.update_norm());
            if norm < 1e-3 && iteration > 10 {
                break;
            }
        }
        if pole.is_some() {
            let root = &mut self.segments[0];
            root.basis = root.rest.inverse() * self.root * root.rest * root.basis;
        }
        let up = f64::from(1.0 / scale);
        for segment in &mut self.segments {
            segment.scale(up);
        }
    }

    fn update_angles(&mut self, jacobian: &mut Jacobian, norm: &mut f64) -> bool {
        let mut delta = [0.0; 3];
        let mut clamp = [false; 3];
        let mut locked = false;
        let mut smallest = 1e10;
        let mut chosen: Option<(usize, usize, [f64; 3])> = None;
        for index in 0..self.segments.len() {
            let segment = &mut self.segments[index];
            if !segment.update_angle(jacobian, &mut delta, &mut clamp) {
                continue;
            }
            for i in 0..segment.dofs {
                if clamp[i] && !segment.locked[i] {
                    let size = delta[i].abs();
                    if size < EPSILON {
                        segment.lock(i, jacobian, delta);
                        locked = true;
                    } else if size < smallest {
                        smallest = size;
                        chosen = Some((index, i, delta));
                    }
                }
            }
        }
        if let Some((index, dof, delta)) = chosen {
            self.segments[index].lock(dof, jacobian, delta);
            locked = true;
            *norm = norm.max(smallest);
        }
        if !locked {
            for segment in &mut self.segments {
                segment.locked = [false; 3];
                segment.apply_update();
            }
        }
        locked
    }

    fn constrain_pole(&mut self, tip: usize, goal: DVec3, pole_goal: DVec3, angle: f64) {
        self.update_transforms();
        let root_position = self.segments[0].global_start;
        let end = self.segments[tip].global_end;
        let basis = self.segments[0].global_rotation;
        let normal = |v: DVec3| if v.length() < EPSILON { DVec3::ZERO } else { v / v.length() };
        let direction = normal(end - root_position);
        let up = basis.col(0) * angle.cos() + basis.col(2) * angle.sin();
        let pole_direction = normal(goal - root_position);
        let pole_up = normal(pole_goal - root_position);
        let rows = |direction: DVec3, up: DVec3| {
            let r0 = normal(direction.cross(up));
            DMat3::from_cols(r0, r0.cross(direction), -direction).transpose()
        };
        let mat = rows(direction, up);
        let pole_mat = rows(pole_direction, pole_up);
        self.root = pole_mat.transpose() * mat * self.root;
    }
}

/// Matrix from its rows, as `CreateMatrix`.
fn rows(r0: [f64; 3], r1: [f64; 3], r2: [f64; 3]) -> DMat3 {
    DMat3::from_cols_array_2d(&[r0, r1, r2]).transpose()
}

fn rotation_from_sine_cosine(sine: f64, cosine: f64, axis: usize) -> DMat3 {
    match axis {
        0 => rows([1.0, 0.0, 0.0], [0.0, cosine, -sine], [0.0, sine, cosine]),
        1 => rows([cosine, 0.0, sine], [0.0, 1.0, 0.0], [-sine, 0.0, cosine]),
        _ => rows([cosine, -sine, 0.0], [sine, cosine, 0.0], [0.0, 0.0, 1.0]),
    }
}

fn rotation(angle: f64, axis: usize) -> DMat3 {
    rotation_from_sine_cosine(angle.sin(), angle.cos(), axis)
}

fn axis_angle(w: DVec3, theta: f64) -> DMat3 {
    let (s, c) = theta.sin_cos();
    let k = 1.0 - c;
    rows(
        [c + w.x * w.x * k, -w.z * s + w.x * w.y * k, w.y * s + w.x * w.z * k],
        [w.z * s + w.x * w.y * k, c + w.y * w.y * k, -w.x * s + w.y * w.z * k],
        [-w.y * s + w.x * w.z * k, w.x * s + w.y * w.z * k, c + w.z * w.z * k],
    )
}

/// `R(row, column)`.
fn element(m: DMat3, row: usize, column: usize) -> f64 {
    m.col(column)[row]
}

fn euler(m: DMat3, axis: usize) -> f64 {
    let r = |i, j| element(m, i, j);
    let t = (r(0, 0) * r(0, 0) + r(0, 1) * r(0, 1)).sqrt();
    if t > 16.0 * EPSILON {
        match axis {
            0 => -r(1, 2).atan2(r(2, 2)),
            1 => (-r(0, 2)).atan2(t),
            _ => -r(0, 1).atan2(r(0, 0)),
        }
    } else {
        match axis {
            0 => -(-r(2, 1)).atan2(r(1, 1)),
            1 => (-r(0, 2)).atan2(t),
            _ => 0.0,
        }
    }
}

fn twist(m: DMat3) -> f64 {
    let qy = element(m, 0, 2) - element(m, 2, 0);
    let qw = element(m, 0, 0) + element(m, 1, 1) + element(m, 2, 2) + 1.0;
    2.0 * qy.atan2(qw)
}

fn remove_twist(m: DMat3) -> DMat3 {
    m * rotation(twist(m), 1).transpose()
}

fn spherical_range(m: DMat3) -> [f64; 3] {
    let tau = twist(m);
    let num = 2.0 * (1.0 + element(m, 1, 1));
    if num.abs() < EPSILON {
        return [0.0, tau, 1.0];
    }
    let num = 1.0 / num.sqrt();
    [-element(m, 2, 1) * num, tau, element(m, 0, 1) * num]
}

fn swing_matrix(ax: f64, az: f64) -> DMat3 {
    let sine2 = ax * ax + az * az;
    let cosine2 = if sine2 >= 1.0 { 0.0 } else { (1.0 - sine2).sqrt() };
    DMat3::from_quat(DQuat::from_xyzw(ax, 0.0, az, -cosine2).normalize())
}

fn axis_angle_of(m: DMat3) -> [f64; 3] {
    let r = |i, j| element(m, i, j);
    let mut delta = DVec3::new(r(2, 1) - r(1, 2), r(0, 2) - r(2, 0), r(1, 0) - r(0, 1));
    let c = ((r(0, 0) + r(1, 1) + r(2, 2) - 1.0) / 2.0).clamp(-1.0, 1.0).acos();
    let length = delta.length();
    if length.abs() >= EPSILON {
        delta *= c / length;
    }
    delta.to_array()
}

fn ellipse_clamp(ax: &mut f64, az: &mut f64, min: [f64; 2], max: [f64; 2]) -> bool {
    let (mut x, x_limit) = if *ax < 0.0 { (-*ax, -min[0]) } else { (*ax, max[0]) };
    let (mut z, z_limit) = if *az < 0.0 { (-*az, -min[1]) } else { (*az, max[1]) };
    if x_limit.abs() < EPSILON || z_limit.abs() < EPSILON {
        if x <= x_limit && z <= z_limit {
            return false;
        }
        x = x.min(x_limit);
        z = z.min(z_limit);
    } else {
        let inverse_x = 1.0 / (x_limit * x_limit);
        let inverse_z = 1.0 / (z_limit * z_limit);
        if x * x * inverse_x + z * z * inverse_z <= 1.0 {
            return false;
        }
        if x.abs() < EPSILON {
            x = 0.0;
            z = z_limit;
        } else {
            let ratio = z / x;
            x = (1.0 / (inverse_x + inverse_z * ratio * ratio)).sqrt();
            z = ratio * x;
        }
    }
    *ax = if *ax < 0.0 { -x } else { x };
    *az = if *az < 0.0 { -z } else { z };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    // Blender 5.3.1: three connected unit Y bones, no pole or stretch.
    // An endpoint-only check misses the redundancy in this chain.
    #[test]
    fn three_link_position_task_matches_saved_constraint() {
        let bones: Vec<_> = [0., 1., 2.]
            .map(|y| SavedBone {
                pose: Mat4::from_translation(Vec3::Y * y),
                length: 1.,
                rest: Mat3::IDENTITY,
                joint: IkJoint::default(),
            })
            .into();
        let chain = solve(&bones, &SavedTask {
            parent: None,
            target: Mat4::from_translation(Vec3::new(1.6, 1.7, 0.7)),
            pole: None,
            position_weight: 1.,
            rotation_weight: 0.,
            stretch: false,
            influence: 1.,
            iterations: 32,
        })
        .unwrap();
        for (bone, tail) in chain.into_iter().zip([
            [0.01353049, 0.9998909, 0.00591959],
            [0.6841261, 1.6812326, 0.2993051],
            [1.6001204, 1.700094, 0.7000526],
        ]) {
            let actual = bone.transform_point3(Vec3::Y);
            assert!(actual.abs_diff_eq(tail.into(), 1e-5), "{actual:?}");
        }
    }
}
