//! Blender's iTaSC IK solver: `itasc_plugin.cc` over `intern/itasc`.
//!
//! A scene is built once from the pose of the first evaluation and then kept,
//! as Blender keeps `bPose.runtime.ikdata`: joint values, moving frames and in
//! simulation mode their cache carry over to later evaluations.

mod armature;
mod cache;
mod math;
mod scene;

use crate::armature::{Transform, axis_angle_to_mat3, euler_to_mat3, quat_to_mat3};
use crate::constraints::rig_constraints::IkJoint;
use anyhow::{Result, ensure};
use armature::{Armature, JointType, JointValues};
use ba_blend::rig::Armature as Bones;
use glam::{DVec3, Mat3, Mat4, Quat, Vec3, Vec4};
use math::{EPSILON, Frame, element};
use scene::{CopyPose, Distance, Goal, Inputs, Scene, SceneNames, Task};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

const XDOF: u32 = 1;
const YDOF: u32 = 2;
const ZDOF: u32 = 4;
const SWING: u32 = 8;
const REVOLUTE: u32 = 16;
const TRANSY: u32 = 32;

/// `ikflag` bits.
const NO_DOF: [i64; 3] = [1 | (1 << 10), (1 << 1) | (1 << 11), (1 << 2) | (1 << 12)];
const LIMIT: [i64; 3] = [1 << 3, 1 << 4, 1 << 5];
const ROTCTL: i64 = 1 << 6;

/// `eItasc_Flags`.
const AUTO_STEP: i64 = 1;
const INITIAL_REITERATION: i64 = 2;
const REITERATION: i64 = 4;
const SIMULATION: i64 = 8;
const TRANSLATE_ROOT_BONES: i64 = 16;

/// `bKinematicConstraint.flag`.
const IK_TIP: i32 = 1;
const IK_ROT: i32 = 2;
const IK_STRETCH: i32 = 16;
const IK_POS: i32 = 32;
const IK_TARGETAXIS: i32 = 1 << 14;
const BONE_CONNECTED: i32 = 1 << 4;

/// `bItasc`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Params {
    pub precision: f32,
    pub iterations: i64,
    pub steps: i64,
    pub min_step: f32,
    pub max_step: f32,
    /// 0 SDLS, 1 DLS.
    pub solver: i64,
    pub flags: i64,
    pub feedback: f32,
    pub max_velocity: f32,
    pub damping_max: f32,
    pub damping_epsilon: f32,
    /// The pose has its own parameter block.
    pub stored: bool,
}

impl Default for Params {
    /// `BKE_pose_itasc_init`.
    fn default() -> Self {
        Self {
            precision: 0.005,
            iterations: 100,
            steps: 4,
            min_step: 0.01,
            max_step: 0.06,
            solver: 0,
            flags: AUTO_STEP | INITIAL_REITERATION,
            feedback: 20.0,
            max_velocity: 50.0,
            damping_max: 0.5,
            damping_epsilon: 0.15,
            stored: false,
        }
    }
}

impl Params {
    /// The parameters of a `bPose`.
    pub(crate) fn read(pose: ba_blend::Value<'_>) -> Self {
        let Some(data) = pose.follow("ikparam").filter(|data| data.ty() == "bItasc") else {
            return Self::default();
        };
        Self {
            precision: data.float("precision"),
            iterations: data.int("numiter"),
            steps: data.int("numstep"),
            min_step: data.float("minstep"),
            max_step: data.float("maxstep"),
            solver: data.int("solver"),
            flags: data.int("flag"),
            feedback: data.float("feedback"),
            max_velocity: data.float("maxvel"),
            damping_max: data.float("dampmax"),
            damping_epsilon: data.float("dampeps"),
            stored: true,
        }
    }
}

/// An IK constraint in the order of the pose channels and their constraints.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Request {
    /// The constrained bone.
    pub bone: usize,
    pub flags: i32,
    /// `rootbone`: the chain length, 0 up to the root.
    pub length: usize,
}

/// One `PoseTree`: the bones of overlapping chains and their targets.
#[derive(Debug, Clone)]
pub(crate) struct Tree {
    /// Bones, parents before children.
    pub bones: Vec<usize>,
    pub parents: Vec<Option<usize>>,
    /// `(tip index into bones, request index)`.
    pub targets: Vec<(usize, usize)>,
    pub stretch: bool,
}

/// `initialize_chain` over every request.
pub(crate) fn trees(requests: &[Request], parent: impl Fn(usize) -> Option<usize>) -> Vec<Tree> {
    let mut trees: Vec<Tree> = Vec::new();
    // `POSE_CHAIN` and the tree each root bone owns.
    let mut chained = std::collections::HashSet::new();
    let mut rooted: HashMap<usize, usize> = HashMap::new();
    for (index, request) in requests.iter().enumerate() {
        let tip = if request.flags & IK_TIP != 0 { Some(request.bone) } else { parent(request.bone) };
        let mut length = request.length;
        let mut chain = Vec::new();
        let mut current = tip;
        while let Some(bone) = current {
            chain.push(bone);
            if chain.len() > 255 {
                break;
            }
            if chain.len() == length {
                // Overlapping another chain: go up to its root.
                if chained.contains(&bone) && !rooted.contains_key(&bone) {
                    length += 1;
                    current = parent(bone);
                    continue;
                }
                break;
            }
            if rooted.contains_key(&bone) {
                break;
            }
            current = parent(bone);
        }
        let Some(&root) = chain.last() else { continue };
        if chained.contains(&root) && !rooted.contains_key(&root) {
            continue;
        }
        chained.extend(chain.iter().copied());
        chain.reverse();
        let count = chain.len();
        let Some(&at) = rooted.get(&root) else {
            rooted.insert(root, trees.len());
            trees.push(Tree {
                parents: (0..count).map(|a| a.checked_sub(1)).collect(),
                bones: chain,
                targets: vec![(count - 1, index)],
                stretch: request.flags & IK_STRETCH != 0,
            });
            continue;
        };
        let tree = &mut trees[at];
        tree.stretch = tree.stretch && request.flags & IK_STRETCH == 0;
        // Skip the bones the tree already has and append the rest.
        let size = count.min(tree.bones.len());
        let (mut a, mut t) = (0, 0);
        while a < size && t < tree.bones.len() {
            while t < tree.bones.len() && tree.bones[t] != chain[a] {
                t += 1;
            }
            while a < size && t < tree.bones.len() && tree.bones[t] == chain[a] {
                a += 1;
                t += 1;
            }
        }
        let added = count - a;
        let tip = tree.bones.len() + added - 1;
        if added > 0 {
            // The parent of the first new bone.
            let wanted = parent(chain[a]);
            let start = a.saturating_sub(1);
            let found = (start..tree.bones.len()).find(|&i| Some(tree.bones[i]) == wanted).unwrap_or(start);
            let base = tree.bones.len();
            for k in 0..added {
                tree.parents.push(Some(if k == 0 { found } else { base + k - 1 }));
                tree.bones.push(chain[a + k]);
            }
        }
        tree.targets.push((tip, index));
    }
    trees
}

/// A target of a tree.
#[derive(Debug, Clone)]
pub(crate) struct TargetSpec {
    /// Index into the tree's bones.
    pub tip: usize,
    /// Constraint name.
    pub name: String,
    pub flags: i32,
    /// `bKinematicConstraint.type`: 0 Copy Pose, 1 Distance.
    pub kind: i32,
    /// Pole angle, when the constraint has a pole target.
    pub pole: Option<f32>,
}

/// The fixed description of a tree.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Chain<'a> {
    pub armature: &'a Bones,
    pub tree: &'a Tree,
    pub targets: &'a [TargetSpec],
    /// Joint settings per armature bone.
    pub joints: &'a [IkJoint],
    /// Armature object name.
    pub object: &'a str,
}

/// The values of one target at one evaluation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TargetSample {
    /// World matrix of the target.
    pub world: Mat4,
    pub influence: f32,
    pub weight: f32,
    pub orient_weight: f32,
    pub distance: f32,
    /// `LIMITDIST_*`.
    pub mode: i32,
}

/// The inputs of one evaluation.
pub(crate) struct Sample<'a> {
    pub frame: f32,
    /// Seconds per frame.
    pub frame_time: f32,
    /// Armature object world matrix.
    pub world: Mat4,
    /// Armature space pose of every bone, the chain as forward kinematics.
    pub pose: &'a [Mat4],
    pub local: &'a [Transform],
    pub targets: &'a [TargetSample],
    /// World matrix of the pole target.
    pub pole: Option<Mat4>,
}

/// A converted tree (`IK_Scene`).
#[derive(Debug)]
pub(crate) struct Built {
    scene: Scene,
    /// Object scale and its inverse.
    scale: f32,
    inverse_scale: f32,
    /// Tail segment of each bone.
    tails: Vec<usize>,
    /// `IK_XDOF | ...` of each bone.
    kinds: Vec<u32>,
    /// Rest end effector of each target relative to the base, and whether
    /// influence blends towards it.
    rest: Vec<(Mat4, bool)>,
    /// Scenes with no constraint left to solve stay unsolved.
    empty: bool,
}

/// The kept state of a tree.
pub(crate) type State = Mutex<Option<Built>>;

/// Object name and root bone of a tree.
type Slot = (String, usize);
/// Armature data revision and a fingerprint of the tree and solver settings.
type Version = (u64, u64);

/// Scenes survive the plans that use them: Blender keeps them on the pose
/// until the armature or the solver settings change.
static STATES: LazyLock<Mutex<HashMap<Slot, (Version, Arc<State>)>>> = LazyLock::new(Mutex::default);

/// The kept state of a tree, reset when its version changes.
pub(crate) fn state(object: &str, root: usize, version: Version) -> Arc<State> {
    let mut states = STATES.lock().unwrap_or_else(|e| e.into_inner());
    let kept = states.entry((object.to_owned(), root)).or_insert_with(|| (version, Arc::default()));
    if kept.0 != version {
        *kept = (version, Arc::default());
    }
    kept.1.clone()
}

fn length3(v: Vec4) -> f32 {
    v.truncate().length()
}

/// Head and tail of a posed bone.
fn head(m: Mat4) -> Vec3 {
    m.w_axis.truncate()
}

fn tail(m: Mat4, length: f32) -> Vec3 {
    m.w_axis.truncate() + m.y_axis.truncate() * length
}

fn normalize_columns(m: Mat3) -> Mat3 {
    Mat3::from_cols(m.x_axis.normalize_or_zero(), m.y_axis.normalize_or_zero(), m.z_axis.normalize_or_zero())
}

/// The pose matrix of a parent bone moved to its tail.
fn at_tail(pose: Mat4, length: f32) -> Mat4 {
    let mut m = pose;
    m.w_axis = tail(pose, length).extend(1.0);
    m
}

/// `blend_m4_m4m4`.
fn blend(dst: Mat4, src: Mat4, weight: f32) -> Mat4 {
    let split = |m: Mat4| {
        let size = Vec3::new(length3(m.x_axis), length3(m.y_axis), length3(m.z_axis));
        let mut rotation = normalize_columns(Mat3::from_mat4(m));
        let mut size = size;
        if rotation.determinant() < 0.0 {
            rotation = -rotation;
            size = -size;
        }
        (head(m), Quat::from_mat3(&rotation).normalize(), size)
    };
    let (dl, dr, ds) = split(dst);
    let (sl, sr, ss) = split(src);
    Mat4::from_scale_rotation_translation(ds.lerp(ss, weight), dr.slerp(sr, weight), dl.lerp(sl, weight))
}

/// `GetJointRotation`.
fn joint_rotation(mut m: glam::DMat3, kind: u32) -> [f64; 3] {
    let euler = |m: glam::DMat3, axis: usize| {
        let t = (element(m, 0, 0).powi(2) + element(m, 0, 1).powi(2)).sqrt();
        let (a, b) = if t > 16.0 * EPSILON {
            match axis {
                0 => (element(m, 1, 2), element(m, 2, 2)),
                _ => (element(m, 0, 1), element(m, 0, 0)),
            }
        } else if axis == 0 {
            (-element(m, 2, 1), element(m, 1, 1))
        } else {
            return 0.0;
        };
        -a.atan2(b)
    };
    let twist = |m: glam::DMat3| {
        let qy = element(m, 0, 2) - element(m, 2, 0);
        let qw = element(m, 0, 0) + element(m, 1, 1) + element(m, 2, 2) + 1.0;
        2.0 * qy.atan2(qw)
    };
    let mut out = [0.0; 3];
    match kind & !TRANSY {
        XDOF => out[0] = euler(m, 0),
        YDOF => out[0] = twist(m),
        ZDOF => out[0] = euler(m, 2),
        k if k == XDOF | YDOF => {
            out[1] = twist(m);
            m = m * math::rot_y(-out[1]);
            out[0] = euler(m, 0);
        }
        SWING => [out[0], out[1]] = math::get_xz_rot(m),
        k if k == YDOF | ZDOF => {
            out[1] = twist(m);
            m = m * math::rot_y(-out[1]);
            out[0] = euler(m, 2);
        }
        k if k == SWING | YDOF => {
            out[2] = twist(m);
            m = m * math::rot_y(-out[2]);
            [out[0], out[1]] = math::get_xz_rot(m);
        }
        REVOLUTE => out = math::get_rot(m).to_array(),
        _ => {}
    }
    out
}

/// The rotation of a pose channel's local values.
fn local_rotation(local: &Transform) -> Result<Mat3> {
    Ok(match local.rotation_mode {
        mode @ 1..=6 => euler_to_mat3(local.rotation_euler, mode)?,
        -1 => {
            // Blender reads the quaternion values here: (angle, axis).
            let q = local.rotation_quaternion;
            axis_angle_to_mat3(Vec3::new(q.x, q.y, q.z), q.w)
        }
        _ => quat_to_mat3(local.rotation_quaternion),
    })
}

/// The `IK_XDOF | ...` joint type and coordinate count of a bone.
fn joint_kind(joint: IkJoint, stretch: bool) -> (u32, usize) {
    let free = |axis: usize| {
        joint.flags & NO_DOF[axis] == 0
            && (joint.flags & LIMIT[axis] == 0 || joint.limit_min[axis] < 0.0 || joint.limit_max[axis] > 0.0)
    };
    let mut flags = 0;
    for (axis, bit) in [XDOF, YDOF, ZDOF].into_iter().enumerate() {
        if free(axis) {
            flags |= bit;
        }
    }
    let (mut kind, mut ndof) = match flags {
        0 => (0, 0),
        XDOF | YDOF | ZDOF => (flags, 1),
        f if f == XDOF | YDOF => (f, 2),
        f if f == XDOF | ZDOF => (SWING, 2),
        f if f == YDOF | ZDOF => (f, 2),
        _ if joint.flags & (LIMIT[0] | LIMIT[1] | LIMIT[2]) != 0 => (SWING | YDOF, 3),
        _ => (REVOLUTE, 3),
    };
    if stretch && joint.stretch > 0.0 {
        kind |= TRANSY;
        ndof += 1;
    }
    (kind, ndof)
}

impl Chain<'_> {
    fn joint(&self, bone: usize) -> IkJoint {
        self.joints.get(bone).copied().unwrap_or_default()
    }

    /// The target frame of `target_callback`: influence below one blends
    /// towards the rest end effector carried by the root's parent.
    fn goal(&self, built_rest: (Mat4, bool), sample: &Sample<'_>, target: &TargetSample) -> Frame {
        let (rest, blends) = built_rest;
        let mut world = target.world;
        if target.influence != 1.0 && blends {
            let root = self.tree.bones[0];
            let rest = match self.armature.bones[root].parent {
                Some(p) => sample.world * at_tail(sample.pose[p], self.armature.bones[p].length) * rest,
                None => sample.world * rest,
            };
            world = blend(rest, world, target.influence);
        }
        Frame::from_mat4(world)
    }

    /// `base_callback` without the polar rotation: the world matrix of the
    /// base and its frame relative to the object.
    fn base(&self, sample: &Sample<'_>, scale: f32) -> (Mat4, Frame) {
        match self.armature.bones[self.tree.bones[0]].parent {
            Some(p) => {
                let m = at_tail(sample.pose[p], self.armature.bones[p].length);
                let mut frame = Frame::from_mat4(m);
                frame.p *= f64::from(scale);
                (sample.world * m, frame)
            }
            None => (sample.world, Frame::IDENTITY),
        }
    }

    /// `convert_tree`. `None` when Blender would drop the tree.
    fn build(&self, params: &Params, sample: &Sample<'_>) -> Option<Built> {
        if !(0..=1).contains(&params.solver) || self.tree.bones.is_empty() {
            return None;
        }
        let bones = &self.armature.bones;
        let scale = length3(sample.world.y_axis);
        let inverse_scale = if f64::from(scale) < EPSILON { 0.0 } else { 1.0 / scale };
        let mut arm = Armature::default();
        let mut weights = Vec::new();
        let mut tails: Vec<usize> = Vec::with_capacity(self.tree.bones.len());
        let mut kinds = Vec::with_capacity(self.tree.bones.len());
        for (a, &index) in self.tree.bones.iter().enumerate() {
            let bone = &bones[index];
            let joint = self.joint(index);
            let (kind, ndof) = joint_kind(joint, self.tree.stretch);
            kinds.push(kind);
            let mut rest = [0.0f64; 4];
            if kind & TRANSY != 0 {
                rest[ndof - 1] = f64::from(bone.length * scale);
            }
            // The head relative to the parent tail, in the parent's space.
            let pose = sample.pose[index];
            let (start, parent_rotation) = match bone.parent {
                Some(p) => (head(pose) - tail(sample.pose[p], bones[p].length), Mat3::from_mat4(sample.pose[p])),
                None if params.flags & TRANSLATE_ROOT_BONES != 0 => (Vec3::ZERO, Mat3::IDENTITY),
                None => (head(pose), Mat3::IDENTITY),
            };
            let start = normalize_columns(parent_rotation.inverse()) * start;
            let offset = Frame {
                m: Mat3::from_cols_array_2d(&bone.bone_mat).as_dmat3(),
                p: start.as_dvec3() * f64::from(scale),
            };
            let length = bone.length * scale;
            let mut parent = self.tree.parents[a].map(|p| tails[p]);
            if bone.flag & BONE_CONNECTED == 0 || math::norm(math::get_rot(offset.m)) > EPSILON {
                parent = Some(arm.add_segment(parent, JointType::Fixed, &[], offset));
            }
            let mut tip = Frame::IDENTITY;
            if kind & TRANSY == 0 {
                tip.p = DVec3::new(0.0, length.into(), 0.0);
            }
            let weight: [f64; 3] = std::array::from_fn(|i| f64::from(1.0 - joint.stiffness[i]));
            // Segments carrying the X, Y, Z, swing and spherical joints.
            let mut parts: [Option<usize>; 5] = [None; 5];
            let none = Frame::IDENTITY;
            let mut last = match kind & !TRANSY {
                XDOF => {
                    let s = arm.add_segment(parent, JointType::RotX, &rest, tip);
                    weights.push(weight[0]);
                    parts[0] = Some(s);
                    s
                }
                YDOF => {
                    let s = arm.add_segment(parent, JointType::RotY, &rest, tip);
                    weights.push(weight[1]);
                    parts[1] = Some(s);
                    s
                }
                ZDOF => {
                    let s = arm.add_segment(parent, JointType::RotZ, &rest, tip);
                    weights.push(weight[2]);
                    parts[2] = Some(s);
                    s
                }
                k if k == XDOF | YDOF => {
                    let x = arm.add_segment(parent, JointType::RotX, &rest, none);
                    let y = arm.add_segment(Some(x), JointType::RotY, &rest[1..], tip);
                    weights.extend([weight[0], weight[1]]);
                    parts[0] = Some(x);
                    parts[1] = Some(y);
                    y
                }
                SWING => {
                    let s = arm.add_segment(parent, JointType::Swing, &rest, tip);
                    weights.extend([weight[0], weight[2]]);
                    parts[3] = Some(s);
                    s
                }
                k if k == YDOF | ZDOF => {
                    let z = arm.add_segment(parent, JointType::RotZ, &rest, none);
                    let y = arm.add_segment(Some(z), JointType::RotY, &rest[1..], tip);
                    weights.extend([weight[2], weight[1]]);
                    parts[2] = Some(z);
                    parts[1] = Some(y);
                    y
                }
                k if k == SWING | YDOF => {
                    let swing = arm.add_segment(parent, JointType::Swing, &rest, none);
                    let y = arm.add_segment(Some(swing), JointType::RotY, &rest[2..], tip);
                    weights.extend([weight[0], weight[2], weight[1]]);
                    parts[3] = Some(swing);
                    parts[1] = Some(y);
                    y
                }
                REVOLUTE => {
                    let s = arm.add_segment(parent, JointType::Sphere, &rest, tip);
                    weights.extend(weight);
                    parts[4] = Some(s);
                    s
                }
                _ => arm.add_segment(parent, JointType::Fixed, &[], tip),
            };
            if kind & TRANSY != 0 {
                last = arm.add_segment(Some(last), JointType::TransY, &rest[ndof - 1..], none);
                let square = f64::from(joint.stretch * joint.stretch);
                weights.push(1.0 - f64::from(((1.0 - square) as f32).min(1.0f32 - 0.001)));
            }
            tails.push(last);
            let control = joint.flags & ROTCTL != 0;
            for axis in 0..3 {
                if let Some(s) = parts[axis] {
                    if joint.flags & LIMIT[axis] != 0 {
                        arm.add_limit(s, 0, joint.limit_min[axis], joint.limit_max[axis]);
                    }
                    if control {
                        arm.add_control(s, a);
                    }
                }
            }
            if let Some(s) = parts[3] {
                for (dof, axis) in [0, 2].into_iter().enumerate() {
                    if joint.flags & LIMIT[axis] != 0 {
                        arm.add_limit(s, dof, joint.limit_min[axis], joint.limit_max[axis]);
                    }
                }
                if control {
                    arm.add_control(s, a);
                }
            }
            if let Some(s) = parts[4]
                && control
            {
                arm.add_control(s, a);
            }
        }
        let effectors: Vec<usize> = self.targets.iter().map(|t| arm.add_effector(tails[t.tip])).collect();
        if !arm.finalize() || arm.wq.len() != weights.len() {
            return None;
        }
        arm.wq = weights;
        let (root, base) = self.base(sample, scale);
        let polar = self.targets.len() == 1 && self.targets[0].pole.is_some();
        let inverse_base = match bones[self.tree.bones[0]].parent {
            Some(p) => {
                let mut m = Mat4::from_cols_array_2d(&bones[p].rest);
                m.w_axis = Vec3::from_array(bones[p].arm_tail).extend(1.0);
                m.inverse()
            }
            None => Mat4::IDENTITY,
        };
        let mut scene = Scene::new(arm, root, base, tails[0], params.solver == 0, params.flags & SIMULATION != 0);
        let mut rest = Vec::with_capacity(self.targets.len());
        let mut names = SceneNames { object: format!("OB{}", self.object), targets: Vec::new() };
        for ((target, &effector), values) in self.targets.iter().zip(&effectors).zip(sample.targets) {
            // The average bone length of the chain bounds the error.
            let (mut count, mut total) = (0u32, 0.0f64);
            let mut at = Some(target.tip);
            while let Some(a) = at {
                total += f64::from(scale * bones[self.tree.bones[a]].length);
                count += 1;
                at = self.tree.parents[a];
            }
            let average = total / f64::from(count);
            let bone = &bones[self.tree.bones[target.tip]];
            let mut end = Mat4::from_cols_array_2d(&bone.rest);
            end.w_axis = Vec3::from_array(bone.arm_tail).extend(1.0);
            let end = (inverse_base * end, !polar && target.kind == 0);
            rest.push(end);
            let frame = self.goal(end, sample, values);
            names.targets.push(format!("{}:T:{}", bone.name, target.name));
            let name = format!("{}:C:{}", bone.name, target.name);
            let set = match target.kind {
                0 => {
                    let mut control = 0u32;
                    let flags = target.flags;
                    for (bit, enabled, lock) in [
                        (0, flags & IK_POS != 0, 1 << 8),
                        (1, flags & IK_POS != 0, 1 << 9),
                        (2, flags & IK_POS != 0, 1 << 10),
                        (3, flags & IK_ROT != 0, 1 << 11),
                        (4, flags & IK_ROT != 0, 1 << 12),
                        (5, flags & IK_ROT != 0, 1 << 13),
                    ] {
                        if enabled && flags & lock == 0 {
                            control |= 1 << bit;
                        }
                    }
                    (control != 0).then(|| {
                        let set = CopyPose::new(control, average, values.weight, values.orient_weight);
                        (name, Task::CopyPose(set), effector, flags & IK_TARGETAXIS != 0)
                    })
                }
                1 => Some((name, Task::Distance(Box::new(Distance::new(average, values.distance))), effector, false)),
                _ => None,
            };
            scene.add_target(frame, set);
        }
        let empty = !scene.initialize(&names);
        if !empty && params.stored {
            let length = scene.armature.length;
            scene.solver.lambda = f64::from(params.damping_max) * length;
            scene.solver.epsilon = f64::from(params.damping_epsilon) * length;
            if params.flags & SIMULATION != 0 {
                scene.min_step = f64::from(params.min_step);
                scene.max_step = f64::from(params.max_step);
                scene.solver.max_velocity = f64::from(params.max_velocity);
                scene.armature.set_control_feedback(f64::from(params.feedback));
            } else {
                scene.min_step = 1.0;
                scene.max_step = 1.0;
                scene.solver.max_velocity = 0.52;
                scene.armature.set_control_feedback(0.8);
            }
        }
        Some(Built { scene, scale, inverse_scale, tails, kinds, rest, empty })
    }

    /// `convert_pose`: the joint coordinates of the current pose.
    fn joint_array(&self, built: &Built, sample: &Sample<'_>) -> Vec<f64> {
        let bones = &self.armature.bones;
        let scale = length3(sample.world.y_axis);
        let mut q = Vec::with_capacity(built.scene.armature.nq());
        for (a, &index) in self.tree.bones.iter().enumerate() {
            let bone = &bones[index];
            let pose = sample.pose[index];
            let expected = match bone.parent {
                Some(p) => sample.pose[p] * Mat4::from_mat3(Mat3::from_cols_array_2d(&bone.bone_mat)),
                None => Mat4::from_cols_array_2d(&bone.rest),
            };
            let relative = Frame::from_mat4(expected.inverse() * pose);
            let kind = built.kinds[a];
            let values = joint_rotation(relative.m, kind);
            let rotations = match kind & !TRANSY {
                0 => 0,
                XDOF | YDOF | ZDOF => 1,
                REVOLUTE => 3,
                k if k == SWING | YDOF => 3,
                _ => 2,
            };
            q.extend_from_slice(&values[..rotations]);
            if kind & TRANSY != 0 {
                q.push(f64::from((tail(pose, bone.length) - head(pose)).length() * scale));
            }
        }
        q
    }

    /// Solve the tree as `itasc_initialize_tree` and `execute_scene` do,
    /// returning the armature space matrix of each bone, or `None` when the
    /// pose stays as it is.
    pub(crate) fn solve(&self, state: &State, params: &Params, sample: &Sample<'_>) -> Result<Option<Vec<Mat4>>> {
        ensure!(sample.targets.len() == self.targets.len(), "iTaSC target count");
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        let scale = length3(sample.world.y_axis);
        if state.as_ref().is_some_and(|built| f64::from((built.scale - scale).abs()) > EPSILON) {
            *state = None;
        }
        if state.is_none() {
            *state = self.build(params, sample);
        }
        let Some(built) = state.as_mut().filter(|built| !built.empty) else { return Ok(None) };

        let mut joints = Vec::with_capacity(self.tree.bones.len());
        for (a, &index) in self.tree.bones.iter().enumerate() {
            let joint = self.joint(index);
            joints.push(if joint.flags & ROTCTL != 0 {
                let kind = built.kinds[a];
                let rotation = local_rotation(&sample.local[index])?.as_dmat3();
                Some(JointValues {
                    values: joint_rotation(rotation, kind),
                    weight: f64::from(joint.rot_weight),
                    kind: kind & !TRANSY,
                })
            } else {
                None
            });
        }
        let goals: Vec<Goal> = sample.targets.iter().zip(&built.rest).map(|(target, &rest)| Goal {
            frame: self.goal(rest, sample, target),
            weight: target.weight,
            orient_weight: target.orient_weight,
            distance: target.distance,
            mode: target.mode,
        }).collect();
        let (root, base) = self.base(sample, built.scale);
        let simulation = params.flags & SIMULATION != 0;
        let inputs = Inputs {
            goals: &goals,
            root,
            base,
            polar: sample.pole.filter(|_| self.targets.len() == 1)
                .and_then(|pole| self.targets[0].pole.map(|angle| (pole, angle))),
            joints: &joints,
            simulation,
            feedback: params.feedback,
        };

        let time = f64::from(sample.frame * sample.frame_time) + 2147483.648;
        let mut step = f64::from(sample.frame_time);
        let mut reiterate = params.flags & REITERATION != 0;
        let mut substeps = if params.flags & AUTO_STEP != 0 { 0 } else { params.steps.max(0) as u32 };
        let mut interpolate = true;
        if simulation {
            built.scene.solver.max_velocity = f64::from(params.max_velocity);
        } else {
            // Start from the posed joints and take a one second step, so that
            // velocities are radians and feedback a fraction of the error.
            let q = self.joint_array(built, sample);
            built.scene.armature.set_joints(&q);
            reiterate = true;
            interpolate = false;
            step = 1.0;
            substeps = 0;
        }
        if simulation && !reiterate {
            let milliseconds = (time * 1000.0).round() as u32;
            match built.scene.armature.cached_time(milliseconds) {
                Some(previous) if previous != 0 => step = f64::from(milliseconds - previous) / 1000.0,
                _ => reiterate = params.flags & INITIAL_REITERATION != 0,
            }
        }
        let scene = &mut built.scene;
        scene.update(&inputs, time, step, substeps, false, !reiterate, interpolate);
        if reiterate {
            let precision = f64::from(params.precision);
            for _ in 0..params.iterations.max(0) {
                if scene.armature.max_joint_change() < precision
                    || scene.armature.max_effector_change() < precision
                {
                    break;
                }
                scene.update(&inputs, time, step, substeps, true, false, interpolate);
            }
            if interpolate {
                // One more pass only to cache the result.
                scene.update(&inputs, time, 0.0, 1, true, true, true);
            }
        }

        let mut frames: Vec<Frame> = Vec::with_capacity(self.tree.bones.len());
        let mut out = Vec::with_capacity(self.tree.bones.len());
        for (a, &segment) in built.tails.iter().enumerate() {
            let frame = match self.tree.parents[a] {
                None => scene.base_frame * scene.armature.relative_frame(segment, None),
                Some(p) => frames[p] * scene.armature.relative_frame(segment, Some(built.tails[p])),
            };
            frames.push(frame);
            let (joint, q, rest, tip) = scene.armature.segment_values(segment);
            let (stretch, length) = if joint == JointType::TransY {
                ((q / rest) as f32, q as f32)
            } else {
                (1.0, tip as f32)
            };
            let mut m = frame.to_mat4();
            let end = m.w_axis.truncate() * built.inverse_scale;
            let start = end - m.y_axis.truncate() * (length * built.inverse_scale);
            m.x_axis *= stretch;
            m.y_axis *= stretch;
            m.z_axis *= stretch;
            m.w_axis = start.extend(1.0);
            ensure!(m.is_finite(), "invalid IK result");
            out.push(m);
        }
        Ok(Some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_chains_share_one_tree() {
        // 0 - 1 - 2 - 3 and 1 - 4.
        let parent = |b: usize| [None, Some(0), Some(1), Some(2), Some(1)][b];
        let request = |bone, length| Request { bone, flags: IK_TIP, length };
        let built = trees(&[request(3, 0), request(4, 0)], parent);
        assert_eq!(built.len(), 1);
        assert_eq!(built[0].bones, [0, 1, 2, 3, 4]);
        assert_eq!(built[0].parents, [None, Some(0), Some(1), Some(2), Some(1)]);
        assert_eq!(built[0].targets, [(3, 0), (4, 1)]);
        // A shorter chain inside another one reaches up to its root and, with
        // no bone of its own to add, takes the last bone as its tip.
        let built = trees(&[request(3, 0), request(2, 1)], parent);
        assert_eq!((built.len(), &built[0].targets[..]), (1, &[(3, 0), (3, 1)][..]));
    }
}
