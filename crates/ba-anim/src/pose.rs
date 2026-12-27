//! Compile bone, target and IK dependencies once, independently of frame time.
use crate::constraints::rig_constraints::{self as extra, CurvePath, Data, GeometryQuery, GeometryRequest, IkJoint, IkSettings, SplineIk};
use crate::{
    armature::{Transform, convert_local, solve_bone},
    constraints, ik::{itasc, qsolver},
};
use anyhow::{Context, Result, bail, ensure};
use ba_blend::{
    pose::{Constraint, Pose},
    rig::Armature,
};
use glam::{Mat3, Mat4, Vec4};
use std::{collections::{HashMap, VecDeque}, sync::{Arc, Mutex, TryLockError}};

const IK: i32 = 3;
const DISABLED: i32 = (1 << 2) | (1 << 9);
const CONNECTED: i32 = 1 << 4;
/// Largest relative difference between a saved and an evaluated pose
/// matrix entry that single precision evaluation of one pose produces.
const SETTLED: f32 = 1e-4;
const CYCLIC: &str = "cyclic pose constraints";
const RELATIONS: &str = "unsupported pose relations";

/// Whether an evaluated matrix still is the saved one.
fn settled(now: Mat4, before: Mat4) -> bool {
    let (now, before) = (now.to_cols_array(), before.to_cols_array());
    let size = before.iter().fold(1.0f32, |a, b| a.max(b.abs()));
    now.iter()
        .zip(before)
        .all(|(a, b)| (a - b).abs() <= SETTLED * size)
}

fn inverse(m: Mat4) -> Result<Mat4> {
    ensure!(
        m.is_finite() && m.determinant().abs() > 1e-20,
        "singular transform"
    );
    Ok(m.inverse())
}

#[derive(Debug, Clone, Copy)]
enum Target {
    Bone(usize),
    Object(u64),
}

struct Operation {
    slot: usize,
    path: (String, i32),
    eval_time: Option<(String, i32)>,
    constraint: Constraint,
    target: Option<Target>,
    custom: Option<Target>,
    deform_targets: Vec<(f32, Option<Target>)>,
    transform: Option<constraints::transform_constraint::TransformConstraint>,
    stretch: Option<constraints::stretch_to::StretchTo>,
    extra: Option<constraints::rig_constraints::Data>,
}
#[derive(Debug, Clone, Copy)]
struct IkTargets {
    main: Target,
    pole: Option<Target>,
    custom: Option<Target>,
    space: i32,
    head_tail: f32,
    flags: i32,
}

impl IkTargets {
    fn iter(self) -> impl Iterator<Item = Target> {
        [Some(self.main), self.pole, self.custom].into_iter().flatten()
    }
}

#[derive(Clone)]
struct ChainTarget {
    tip: usize,
    path: (String, i32),
    targets: IkTargets,
    angle: f32,
    influence: f32,
    ik: Option<IkSettings>,
}

struct LegacyTree {
    bones: Vec<usize>,
    parents: Vec<Option<usize>>,
    targets: Vec<ChainTarget>,
    stretch: bool,
    iterations: usize,
}

struct LegacyGroup {
    trees: Vec<LegacyTree>,
}

struct Chain {
    path: (String, i32),
    bones: Vec<usize>,
    targets: IkTargets,
    angle: f32,
    influence: f32,
    iterations: usize,
    spline: Option<SplineIk>,
    ik: Option<IkSettings>,
    /// The tree of the iTaSC solver, which replaces the fields above but
    /// `bones`.
    tree: Option<Box<ItascTree>>,
    legacy: Option<Box<LegacyGroup>>,
}

struct ItascTree {
    tree: itasc::Tree,
    specs: Vec<itasc::TargetSpec>,
    targets: Vec<ItascTarget>,
    state: Arc<itasc::State>,
}

#[derive(Debug, Clone)]
struct ItascTarget {
    path: (String, i32),
    targets: IkTargets,
    influence: f32,
    ik: IkSettings,
}

/// The iTaSC solver of a pose.
struct Itasc {
    params: itasc::Params,
    object: String,
    /// Seconds per scene frame.
    frame_time: f32,
}

impl Chain {
    /// Every bone or object the chain reads besides its own bones.
    fn targets(&self) -> impl Iterator<Item = Target> + '_ {
        let single = self.legacy.is_none() && self.tree.is_none();
        single.then(|| self.targets).into_iter().flat_map(IkTargets::iter)
            .chain(self.legacy.iter().flat_map(|group| &group.trees)
                .flat_map(|tree| &tree.targets).flat_map(|target| target.targets.iter()))
            .chain(self.tree.iter().flat_map(|tree| &tree.targets).flat_map(|t| t.targets.iter()))
    }
}

impl Itasc {
    /// The solver settings of an armature object, when it uses iTaSC.
    fn read(owner: ba_blend::Value<'_>) -> Option<Self> {
        let pose = owner.follow("pose")?;
        if pose.int("iksolver") != 1 {
            return None;
        }
        let file = owner.file();
        let scene = file.ids("GLOB").next()
            .and_then(|v| v.follow("curscene"))
            .filter(|v| v.ty() == "Scene")
            .or_else(|| file.ids("SC").next());
        let frame_time = scene.map_or(1.0 / 24.0, |scene| {
            let rate = scene.int("r.frs_sec") as i16;
            scene.float("r.frs_sec_base") / f32::from(rate.max(1))
        });
        Some(Self {
            params: itasc::Params::read(pose),
            object: owner.id_name().to_owned(),
            frame_time,
        })
    }

    /// What a converted tree depends on besides the pose it is built from.
    fn fingerprint(
        &self,
        armature: &Armature,
        tree: &itasc::Tree,
        specs: &[itasc::TargetSpec],
        targets: &[ItascTarget],
        joints: &[IkJoint],
    ) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let bones: Vec<_> = tree.bones.iter().map(|&i| {
            let bone = &armature.bones[i];
            (&bone.name, bone.parent, bone.flag, bone.length, bone.rest, joints.get(i))
        }).collect();
        let settings: Vec<_> = targets.iter()
            .map(|t| (t.targets, t.ik))
            .collect();
        let mut hasher = DefaultHasher::new();
        format!("{:?}", (&self.object, self.params, self.frame_time, tree, specs, bones, settings))
            .hash(&mut hasher);
        hasher.finish()
    }
}

/// Decoded Action, Floor, Limit Distance and Locked Track constraint data
/// aligned with the pose channels, and the actions it refers to.
pub type Extras = (
    Vec<Vec<Option<constraints::rig_constraints::Data>>>,
    Vec<ba_blend::rig::Action>,
);

/// Input object transforms. Local is relative to the parent, without parent inverse.
#[derive(Clone, Copy, PartialEq)]
pub struct ObjectSpace {
    pub world: Mat4,
    pub local: Mat4,
}

#[derive(Default)]
struct PreviousPose {
    ready: bool,
    world: Mat4,
    frame: f32,
    objects: HashMap<u64, ObjectSpace>,
    channels: Vec<Transform>,
    values: crate::action::Values,
    // Snapshot each writer at its own schedule step, not after later IK writes.
    matrices: Vec<Mat4>,
    dirty: Vec<bool>,
}

/// Validated dependency schedule. IK runs after its chain's channels, before
/// reading any affected bone from another branch.
pub struct PosePlan {
    armature: Armature,
    names: HashMap<String, usize>,
    local: Vec<Transform>,
    ops: Vec<Vec<Operation>>,
    chains: Vec<Chain>,
    schedule: Vec<usize>,
    previous: Mutex<PreviousPose>,
    /// `bPoseChannel.pose_mat` per bone: what a bone holds until evaluated.
    saved: Vec<Mat4>,
    /// (bone, constraint) reads whose order Blender leaves to its scheduler.
    racy: Vec<(usize, usize)>,
    /// The relations between the enabled constraints form a cycle.
    cyclic: bool,
    /// Bones on a dependency cycle of Blender's relations, which include
    /// muted and disabled constraints. `None` where those relations are
    /// not modelled; empty where the previous evaluator's order stands.
    settled: Option<Vec<bool>>,
    /// Actions of the Action constraints.
    actions: Vec<ba_blend::rig::Action>,
    paths: HashMap<u64, CurvePath>,
    /// B-Bone settings, for constraints that sample a segmented bone.
    segments: Option<Arc<crate::bendy::Segments>>,
    joints: Vec<IkJoint>,
    /// Set when the pose selects the iTaSC solver.
    itasc: Option<Itasc>,
    /// The file carries a saved pose matrix for every channel.
    has_saved: bool,
    /// Evaluate by returning the saved pose matrices directly.
    saved_only: bool,
    has_constraints: bool,
}

/// Blender's legacy solve of one temporary auto-IK chain (`pose_grab_with_ik`), root first:
/// every bone turns so the chain's tip reaches `target` in armature space. Each channel is paired
/// with the rotation-lock bits a transform adds to its `ikflag` while dragging.
pub fn solve_auto_ik(
    armature: &Armature, pose: &[Mat4], chain: &[usize], channels: &[(ba_blend::Value<'_>, i64)], target: glam::Vec3, stretch: bool,
) -> Result<Vec<Mat4>> {
    const ITERATIONS: usize = 500;
    let bones = &armature.bones;
    ensure!(!chain.is_empty() && chain.len() == channels.len(), "IK chain must contain at least one bone");
    let joints: Vec<_> = channels.iter().map(|&(channel, locks)| {
        let mut joint = IkJoint::read(channel);
        joint.flags |= locks;
        joint
    }).collect();
    let lengths: Vec<_> = chain.iter().map(|&j| bones[j].length * pose[j].y_axis.truncate().length()).collect();
    if !stretch && !joints.iter().any(|joint| joint.active(false)) {
        let mut mats: Vec<_> = chain.iter().map(|&j| pose[j]).collect();
        let connected = mats.windows(2).zip(&lengths).all(|(pair, &length)| {
            let tail = pair[0].w_axis.truncate() + pair[0].y_axis.truncate().normalize_or_zero() * length;
            tail.distance(pair[1].w_axis.truncate()) <= 1e-5
        });
        if connected && crate::planar::solve(&mut mats, &lengths, target, None, ITERATIONS) {
            return Ok(mats);
        }
    }
    let saved: Vec<_> = chain.iter().zip(joints).map(|(&j, joint)| qsolver::SavedBone {
        pose: pose[j],
        length: bones[j].length,
        rest: Mat3::from_cols_array_2d(&bones[j].bone_mat),
        joint,
    }).collect();
    qsolver::solve(&saved, &qsolver::SavedTask {
        parent: bones[chain[0]].parent.map(|p| (pose[p], bones[p].length)),
        target: Mat4::from_translation(target),
        pole: None,
        position_weight: 1.,
        rotation_weight: 0.,
        stretch,
        influence: 1.,
        iterations: ITERATIONS,
    })
}

impl PosePlan {
    pub(crate) fn refresh_local_channels(
        &mut self, owner: ba_blend::Value<'_>, channels: impl Iterator<Item = u64>,
    ) -> Result<bool> {
        if self.saved_only || self.has_constraints {
            return Ok(false);
        }
        for old in channels {
            let raw = owner.local_get(old).context("missing pose channel")?;
            let channel = ba_blend::pose::read_channel(raw)?;
            let i = *self.names.get(&channel.name).context("missing pose bone")?;
            self.local[i] = Transform::from_channel(&channel);
        }
        Ok(true)
    }

    pub fn new(armature: Armature, object: u64, pose: &Pose) -> Result<Self> {
        Self::new_with_decoded(armature, object, pose, &[], &[], None, None, None, None)
    }

    /// Build a plan with decoded Transformation constraint data aligned with
    /// `pose.channels` and each channel's constraint list.
    pub fn new_with_transforms(
        armature: Armature,
        object: u64,
        pose: &Pose,
        transforms: &[Vec<Option<constraints::transform_constraint::TransformConstraint>>],
    ) -> Result<Self> {
        Self::new_with_decoded(armature, object, pose, transforms, &[], None, None, None, None)
    }

    /// Build a plan that may evaluate a cyclic pose where it still is the
    /// one `saved` in the file.
    pub fn new_with_saved(
        armature: Armature,
        object: u64,
        pose: &Pose,
        extras: Extras,
        saved: &crate::pose_order::Saved,
    ) -> Result<Self> {
        Self::new_with_decoded(armature, object, pose, &[], &[], Some(extras), Some(saved), None, None)
    }

    /// Build a plan with decoded Transformation and Stretch To constraint data.
    /// `saved` lets a cyclic pose evaluate where it is settled. `owner` is the
    /// armature object, whose IK solver and joint settings apply.
    pub(crate) fn new_with_decoded(
        armature: Armature,
        object: u64,
        pose: &Pose,
        transforms: &[Vec<Option<constraints::transform_constraint::TransformConstraint>>],
        stretches: &[Vec<Option<constraints::stretch_to::StretchTo>>],
        extras: Option<Extras>,
        saved: Option<&crate::pose_order::Saved>,
        segments: Option<Arc<crate::bendy::Segments>>,
        owner: Option<ba_blend::Value<'_>>,
    ) -> Result<Self> {
        let (extras, actions) = extras.unwrap_or_default();
        ensure!(
            extras.is_empty() || extras.len() == pose.channels.len(),
            "constraint channel count mismatch"
        );
        ensure!(
            transforms.is_empty() || transforms.len() == pose.channels.len(),
            "transform constraint channel count mismatch"
        );
        ensure!(
            stretches.is_empty() || stretches.len() == pose.channels.len(),
            "stretch constraint channel count mismatch"
        );
        let n = armature.bones.len();
        let mut names = HashMap::new();
        for (i, bone) in armature.bones.iter().enumerate() {
            ensure!(bone.parent.is_none_or(|p| p < i), "invalid bone parent");
            ensure!(
                names.insert(bone.name.clone(), i).is_none(),
                "duplicate bone"
            );
            inverse(Mat4::from_cols_array_2d(&bone.rest))?;
            ensure!(
                bone.length.is_finite() && bone.length >= 0.0,
                "invalid bone length"
            );
        }
        let target = |id: u64, name: &str| -> Result<Option<Target>> {
            if id == 0 {
                return Ok(None);
            }
            if name.is_empty() {
                return Ok(Some(Target::Object(id)));
            }
            ensure!(
                id == object,
                "external armature target {name} requires a separate pose"
            );
            Ok(Some(Target::Bone(
                *names
                    .get(name)
                    .with_context(|| format!("missing target bone {name}"))?,
            )))
        };
        let mut local = vec![Transform::default(); n];
        let mut seen = vec![false; n];
        let mut ops: Vec<Vec<Operation>> = (0..n).map(|_| Vec::new()).collect();
        let mut chains = Vec::new();
        let mut solved_by = vec![None; n];
        let itasc = owner.and_then(Itasc::read);
        let mut requests = Vec::new();
        let mut requested = Vec::new();
        let mut legacy_trees: Vec<LegacyTree> = Vec::new();
        let mut legacy_flags = vec![false; n];
        let mut legacy_groups_meta: Vec<(usize, Vec<usize>, usize)> = Vec::new();
        for (channel_index, channel) in pose.channels.iter().enumerate() {
            let Some(&i) = names.get(&channel.name) else {
                bail!("missing bone {}", channel.name)
            };
            ensure!(!seen[i], "duplicate pose channel");
            seen[i] = true;
            local[i] = Transform::from_channel(channel);
            let transform_row = transforms.get(channel_index).map(Vec::as_slice);
            if let Some(row) = transform_row {
                ensure!(
                    row.len() == channel.constraints.len(),
                    "transform constraint count mismatch"
                );
            }
            let mut legacy_tip = i;
            let mut legacy_stop = false;
            let stretch_row = stretches.get(channel_index).map(Vec::as_slice);
            if let Some(row) = stretch_row {
                ensure!(
                    row.len() == channel.constraints.len(),
                    "stretch constraint count mismatch"
                );
            }
            for (constraint_index, c) in channel.constraints.iter().enumerate() {
                if c.flags & DISABLED != 0 {
                    continue;
                }
                ensure!((0.0..=1.0).contains(&c.influence), "invalid influence");
                let t = target(c.target, &c.subtarget).with_context(|| {
                    format!("bone '{}', constraint '{}' (type {})", channel.name, c.name, c.kind)
                })?;
                let path = (
                    format!(
                        "pose.bones[{:?}].constraints[{:?}].influence",
                        channel.name, c.name
                    ),
                    0,
                );
                let extra = extras
                    .get(channel_index)
                    .and_then(|row| row.get(constraint_index).cloned().flatten());
                if c.kind != IK && c.kind != extra::SPLINE_IK {
                    let transform = transform_row.and_then(|row| row[constraint_index].clone());
                    if c.kind == constraints::transform_constraint::KIND {
                        ensure!(
                            transform.is_some(),
                            "missing decoded Transformation constraint data"
                        );
                    }
                    let stretch = stretch_row.and_then(|row| row[constraint_index].clone());
                    if c.kind == constraints::stretch_to::KIND {
                        ensure!(
                            stretch.is_some(),
                            "missing decoded Stretch To constraint data"
                        );
                    }
                    let custom = if c.owner_space == 5 || c.target_space == 5 {
                        target(c.space_object, &c.space_subtarget)?
                    } else {
                        None
                    };
                    let deform_targets = c.targets.iter().map(|t| {
                        Ok((t.weight, if t.weight > 0. { target(t.object, &t.subtarget)? } else { None }))
                    }).collect::<Result<_>>()?;
                    let eval_time = matches!(extra.as_ref(), Some(Data::Action(_))).then(|| (
                        format!("pose.bones[{:?}].constraints[{:?}].eval_time", channel.name, c.name), 0,
                    ));
                    ops[i].push(Operation {
                        slot: constraint_index,
                        path,
                        eval_time,
                        constraint: c.clone(),
                        target: t,
                        custom,
                        deform_targets,
                        transform,
                        stretch,
                        extra,
                    });
                    continue;
                }
                let Some(t) = t else { continue };
                let (spline, ik) = match extra {
                    Some(Data::Spline(spline)) => (Some(spline), None),
                    Some(Data::Kinematic { flags, position_weight, rotation_weight, kind, mode, distance }) => {
                        (None, Some(IkSettings { flags, position_weight, rotation_weight, kind, mode, distance }))
                    }
                    _ if c.kind == IK => (None, None),
                    _ => bail!("missing Spline IK data"),
                };
                let targets = IkTargets {
                    main: t,
                    pole: target(c.pole_target, &c.pole_subtarget)?,
                    custom: if c.kind == IK && c.target_space == 5 {
                        target(c.space_object, &c.space_subtarget)?
                    } else {
                        None
                    },
                    space: c.target_space,
                    head_tail: c.head_tail,
                    flags: c.flags,
                };
                if itasc.is_some() && spline.is_none() {
                    // `constraint_valid`: an armature target names a bone.
                    if matches!(t, Target::Object(id) if id == object) {
                        continue;
                    }
                    let ik = ik.context("missing IK data")?;
                    requests.push(itasc::Request { bone: i, flags: ik.flags, length: c.chain_length });
                    requested.push((
                        c.name.clone(),
                        c.pole_angle,
                        ItascTarget { path, targets, influence: c.influence, ik },
                    ));
                    continue;
                }
                if spline.is_none() {
                    if legacy_stop {
                        continue;
                    }
                    if c.data_flags & 1 == 0
                        && let Some(parent) = armature.bones[legacy_tip].parent
                    {
                        legacy_tip = parent;
                    }
                    let mut chanlist = Vec::new();
                    let mut next = Some(legacy_tip);
                    while let Some(j) = next {
                        legacy_flags[j] = true;
                        chanlist.push(j);
                        if chanlist.len() == c.chain_length || chanlist.len() > 255 {
                            break;
                        }
                        next = armature.bones[j].parent;
                    }
                    if chanlist.is_empty() {
                        continue;
                    }
                    let root = *chanlist.last().unwrap();
                    let mut target = ChainTarget {
                        tip: 0,
                        path: path.clone(),
                        targets,
                        angle: c.pole_angle,
                        influence: c.influence,
                        ik,
                    };
                    legacy_flags[legacy_tip] = false;
                    let mut merge_tree = None;
                    for (index, tree) in legacy_trees.iter().enumerate() {
                        if tree.bones.first() != Some(&root) {
                            continue;
                        }
                        let mut all_in = true;
                        for existing in &tree.targets {
                            let tip_bone = tree.bones[existing.tip];
                            if legacy_flags[tip_bone] {
                                legacy_flags[tip_bone] = false;
                            } else {
                                all_in = false;
                                break;
                            }
                        }
                        if !all_in {
                            merge_tree = Some(index);
                            break;
                        }
                    }
                    if let Some(index) = merge_tree {
                        let tree = &mut legacy_trees[index];
                        tree.iterations = tree.iterations.max(c.iterations);
                        tree.stretch = tree.stretch && (c.data_flags & 16 == 0);
                        let original = chanlist.len();
                        let size = original.min(tree.bones.len());
                        let (mut common, mut t) = (0usize, 0usize);
                        while common < size && t < tree.bones.len() {
                            while t < tree.bones.len()
                                && tree.bones[t] != chanlist[original - common - 1]
                            {
                                t += 1;
                            }
                            if t >= tree.bones.len() {
                                break;
                            }
                            while common < size
                                && t < tree.bones.len()
                                && tree.bones[t] == chanlist[original - common - 1]
                            {
                                common += 1;
                                t += 1;
                            }
                        }
                        let suffix = original - common;
                        target.tip = tree.bones.len() + suffix.saturating_sub(1);
                        if suffix > 0 {
                            let suffix_root = chanlist[suffix - 1];
                            let wanted_parent = armature.bones[suffix_root].parent;
                            let old_len = tree.bones.len();
                            let mut new_parent = old_len as isize;
                            let mut parent = common as isize - 1;
                            while parent < old_len as isize {
                                if parent >= 0
                                    && Some(tree.bones[parent as usize]) == wanted_parent
                                {
                                    new_parent = parent;
                                    break;
                                }
                                parent += 1;
                            }
                            if new_parent == old_len as isize {
                                new_parent = common as isize - 1;
                            }
                            for k in 0..suffix {
                                let bone = chanlist[suffix - k - 1];
                                tree.bones.push(bone);
                                tree.parents.push(if k == 0 {
                                    (new_parent >= 0).then_some(new_parent as usize)
                                } else {
                                    Some(old_len + k - 1)
                                });
                            }
                        }
                        tree.targets.push(target);
                    } else {
                        let mut bones = chanlist;
                        bones.reverse();
                        let len = bones.len();
                        target.tip = len - 1;
                        let parents = (0..len).map(|a| a.checked_sub(1)).collect();
                        legacy_trees.push(LegacyTree {
                            bones,
                            parents,
                            targets: vec![target],
                            stretch: c.data_flags & 16 != 0,
                            iterations: c.iterations,
                        });
                    }
                    if c.influence != 0.0 {
                        legacy_stop = true;
                    }
                    continue;
                }
                let mut next = if c.data_flags & 1 != 0 {
                    Some(i)
                } else {
                    armature.bones[i].parent
                };
                let mut bones = Vec::new();
                while let Some(j) = next {
                    ensure!(
                        solved_by[j].replace(n + chains.len()).is_none(),
                        "overlapping IK chains"
                    );
                    bones.push(j);
                    if bones.len() == c.chain_length {
                        break;
                    }
                    next = armature.bones[j].parent;
                }
                if bones.is_empty() {
                    continue;
                }
                bones.reverse();
                chains.push(Chain {
                    path,
                    bones,
                    targets,
                    angle: c.pole_angle,
                    influence: c.influence,
                    iterations: c.iterations,
                    spline,
                    ik,
                    tree: None,
                    legacy: None,
                });
            }
        }
        let mut groups_by_root: std::collections::BTreeMap<usize, Vec<LegacyTree>> =
            std::collections::BTreeMap::new();
        for tree in legacy_trees {
            if let Some(&root) = tree.bones.first() {
                groups_by_root.entry(root).or_default().push(tree);
            }
        }
        for (root, trees) in groups_by_root {
            let mut bones = Vec::new();
            for bone in trees.iter().flat_map(|tree| tree.bones.iter().copied()) {
                if !bones.contains(&bone) {
                    bones.push(bone);
                }
            }
            let first = &trees[0].targets[0];
            let index = chains.len();
            for &bone in &bones {
                if solved_by[bone].is_none() {
                    solved_by[bone] = Some(n + index);
                }
            }
            legacy_groups_meta.push((root, bones.clone(), index));
            chains.push(Chain {
                path: first.path.clone(),
                bones,
                targets: first.targets,
                angle: first.angle,
                influence: first.influence,
                iterations: trees.iter().map(|tree| tree.iterations).max().unwrap_or(0),
                spline: None,
                ik: None,
                tree: None,
                legacy: Some(Box::new(LegacyGroup { trees })),
            });
        }
        let mut joints = Vec::new();
        let posed = owner.and_then(|owner| owner.follow("pose"));
        if let Some(posed) = posed
            && (!requests.is_empty()
                || chains.iter().any(|chain| chain.ik.is_some() || chain.legacy.is_some()))
        {
            joints.resize(n, IkJoint::default());
            for channel in posed.list("chanbase") {
                if let Some(&i) = names.get(channel.string("name")) {
                    joints[i] = IkJoint::read(channel);
                }
            }
        }
        if let (Some(itasc), Some(owner)) = (&itasc, owner) {
            let revision = owner.file().id_revision(owner.ptr("data")).unwrap_or_default();
            for tree in itasc::trees(&requests, |bone| armature.bones[bone].parent) {
                for &j in &tree.bones {
                    ensure!(solved_by[j].replace(n + chains.len()).is_none(), "overlapping IK chains");
                }
                let mut specs = Vec::with_capacity(tree.targets.len());
                let mut targets = Vec::with_capacity(tree.targets.len());
                for &(tip, source) in &tree.targets {
                    let (name, angle, target): &(String, f32, ItascTarget) = &requested[source];
                    specs.push(itasc::TargetSpec {
                        tip,
                        name: name.clone(),
                        flags: target.ik.flags,
                        kind: target.ik.kind,
                        pole: target.targets.pole.map(|_| *angle),
                    });
                    targets.push(target.clone());
                }
                let version = (revision, itasc.fingerprint(&armature, &tree, &specs, &targets, &joints));
                let root = tree.bones.first().copied().unwrap_or_default();
                let state = itasc::state(&itasc.object, root, version);
                let first = targets.first().context("IK tree without a target")?;
                chains.push(Chain {
                    path: first.path.clone(),
                    bones: tree.bones.clone(),
                    targets: first.targets,
                    angle: 0.0,
                    influence: first.influence,
                    iterations: 0,
                    spline: None,
                    ik: None,
                    tree: Some(Box::new(ItascTree { tree, specs, targets, state })),
                    legacy: None,
                });
            }
        }
        let count = n + chains.len();
        let mut edges = vec![vec![]; count];
        let mut incoming = vec![0usize; count];
        let mut edge = |from: usize, to: usize| {
            edges[from].push(to);
            incoming[to] += 1;
        };
        for (i, b) in armature.bones.iter().enumerate() {
            if let Some(p) = b.parent {
                edge(
                    if solved_by[i] == solved_by[p] {
                        p
                    } else {
                        solved_by[p].unwrap_or(p)
                    },
                    i,
                );
            }
            for op in &ops[i] {
                for j in [op.target, op.custom].into_iter()
                    .chain(op.deform_targets.iter().map(|&(_, target)| target))
                    .filter_map(|target| if let Some(Target::Bone(j)) = target { Some(j) } else { None })
                {
                    edge(
                        if solved_by[i] == solved_by[j] {
                            j
                        } else {
                            solved_by[j].unwrap_or(j)
                        },
                        i,
                    );
                    // A segmented target also follows its handle bones.
                    let Some(segments) = &segments else { continue };
                    if armature.bones[j].segments <= 1 {
                        continue;
                    }
                    for handle in segments.handle_bones(&armature, j) {
                        let below = std::iter::successors(Some(handle), |&b| armature.bones[b].parent).any(|b| b == i);
                        if !below && solved_by[i] != solved_by[handle] {
                            edge(solved_by[handle].unwrap_or(handle), i);
                        }
                    }
                }
            }
        }
        for (i, chain) in chains.iter().enumerate() {
            // Branched and legacy trees wait for every one of their bones.
            let waited = if chain.tree.is_some() || chain.legacy.is_some() { chain.bones.len() } else { 1 };
            ensure!(!chain.bones.is_empty(), "missing IK tip");
            for &bone in &chain.bones[chain.bones.len() - waited..] {
                edge(bone, n + i);
            }
            for t in chain.targets() {
                if let Target::Bone(j) = t {
                    let from = solved_by[j].unwrap_or(j);
                    if from != n + i {
                        edge(from, n + i);
                    }
                }
            }
        }
        for (a, (root_a, bones_a, chain_a)) in legacy_groups_meta.iter().enumerate() {
            for (root_b, bones_b, chain_b) in legacy_groups_meta.iter().skip(a + 1) {
                if root_a < root_b && bones_a.iter().any(|bone| bones_b.contains(bone)) {
                    edge(n + *chain_a, n + *chain_b);
                }
            }
        }
        let mut ready: VecDeque<_> = (0..count).filter(|&i| incoming[i] == 0).collect();
        let mut schedule = Vec::with_capacity(count);
        while let Some(i) = ready.pop_front() {
            schedule.push(i);
            for &j in &edges[i] {
                incoming[j] -= 1;
                if incoming[j] == 0 {
                    ready.push_back(j)
                }
            }
        }
        let mut racy = Vec::new();
        let mut settled = Some(Vec::new());
        let cyclic = schedule.len() != count;
        // The relations above leave out muted and disabled constraints.
        // Blender's do not, and its order matters for every pose the
        // previous evaluator declined.
        if cyclic {
            let order = saved
                .context(CYCLIC)
                .and_then(|saved| crate::pose_order::schedule(&armature, pose, &names, saved));
            match order {
                Ok(order) => {
                    if cyclic {
                        schedule = order.steps;
                        racy = order.racy;
                    }
                    settled = Some(order.settled);
                }
                Err(error) if cyclic => return Err(error),
                Err(_) => settled = None,
            }
        }
        let has_saved = saved.is_some_and(|saved| saved.matrices.len() == n);
        let saved = match saved {
            Some(saved) => {
                let mut matrices: Vec<_> = armature.bones.iter()
                    .map(|bone| Mat4::from_cols_array_2d(&bone.rest))
                    .collect();
                for (channel, &m) in pose.channels.iter().zip(&saved.matrices) {
                    matrices[names[&channel.name]] = m;
                }
                matrices
            }
            None => vec![Mat4::IDENTITY; n],
        };
        Ok(Self {
            armature,
            names,
            local,
            ops,
            chains,
            schedule,
            previous: Mutex::default(),
            saved,
            racy,
            cyclic,
            settled,
            actions,
            paths: HashMap::new(),
            segments,
            joints,
            itasc,
            has_saved,
            saved_only: false,
            has_constraints: pose.channels.iter().any(|channel| !channel.constraints.is_empty()),
        })
    }

    /// Plan whose pose is the pose saved in the file. Constraint data is not
    /// needed: Blender keeps those matrices for the channels it cannot
    /// re-evaluate before their writer runs, and at the frame the file was
    /// saved they are the pose itself.
    pub(crate) fn from_saved(
        armature: Armature,
        pose: &Pose,
        saved: &crate::pose_order::Saved,
    ) -> Result<Self> {
        let n = armature.bones.len();
        let mut names = HashMap::new();
        for (i, bone) in armature.bones.iter().enumerate() {
            ensure!(bone.parent.is_none_or(|p| p < i), "invalid bone parent");
            ensure!(
                names.insert(bone.name.clone(), i).is_none(),
                "duplicate bone"
            );
            inverse(Mat4::from_cols_array_2d(&bone.rest))?;
            ensure!(
                bone.length.is_finite() && bone.length >= 0.0,
                "invalid bone length"
            );
        }
        ensure!(
            pose.channels.len() == saved.matrices.len(),
            "pose channel list mismatch"
        );
        let mut local = vec![Transform::default(); n];
        let mut matrices: Vec<_> = armature.bones.iter()
            .map(|bone| Mat4::from_cols_array_2d(&bone.rest))
            .collect();
        let mut seen = vec![false; n];
        for (channel, &m) in pose.channels.iter().zip(&saved.matrices) {
            let &i = names.get(&channel.name).context("missing bone")?;
            ensure!(!seen[i], "duplicate pose channel");
            seen[i] = true;
            local[i] = Transform::from_channel(channel);
            ensure!(m.is_finite(), "non-finite saved pose channel");
            matrices[i] = m;
        }
        Ok(Self {
            armature,
            names,
            local,
            ops: (0..n).map(|_| Vec::new()).collect(),
            chains: Vec::new(),
            schedule: Vec::new(),
            previous: Mutex::default(),
            saved: matrices,
            racy: Vec::new(),
            cyclic: false,
            settled: None,
            actions: Vec::new(),
            paths: HashMap::new(),
            segments: None,
            joints: Vec::new(),
            itasc: None,
            has_saved: true,
            saved_only: true,
            has_constraints: pose.channels.iter().any(|channel| !channel.constraints.is_empty()),
        })
    }

    /// The caller has checked the armature-data revision. A pose edit can
    /// retain per-stage matrices when neither plan has a constraint writer.
    pub(crate) fn retain_plain_evaluation(&mut self, old: &mut Self) {
        if !self.saved_only && !old.saved_only && !self.cyclic && !old.cyclic
            && self.schedule == old.schedule && self.chains.is_empty() && old.chains.is_empty()
            && self.ops.iter().all(Vec::is_empty) && old.ops.iter().all(Vec::is_empty)
        {
            std::mem::swap(&mut self.previous, &mut old.previous);
        }
    }

    pub(crate) fn set_paths(&mut self, paths: HashMap<u64, CurvePath>) {
        self.paths = paths;
    }

    pub(crate) fn saved_only(&self) -> bool {
        self.saved_only
    }

    pub(crate) fn saved_matrices(&self) -> Option<&[Mat4]> {
        self.has_saved.then_some(&self.saved)
    }
    pub fn armature(&self) -> &Armature {
        &self.armature
    }
    pub fn names(&self) -> &HashMap<String, usize> {
        &self.names
    }
    pub(crate) fn unconstrained(&self, bone: usize) -> bool {
        self.ops[bone].is_empty() && !self.chains.iter().any(|c| c.bones.contains(&bone))
    }
    pub fn channels(&self) -> &[Transform] {
        &self.local
    }

    /// Convert a pose-space bone target into the bone's local channel space.
    pub fn bone_local(&self, i: usize, bones: &[Mat4], matrix: Mat4) -> Result<Mat4> {
        convert_local(&self.armature, i, bones, matrix, true)
    }

    /// Matrix that maps a constraint-space value back to pose space.
    fn basis(&self, i: usize, space: i32, world_inv: Mat4) -> Result<Mat4> {
        let bone = &self.armature.bones[i];
        match space {
            0 => Ok(world_inv),
            2 => Ok(Mat4::IDENTITY),
            3 => Ok(Mat4::from_cols_array_2d(&bone.rest)),
            _ => bail!("unsupported constraint space {space}"),
        }
    }

    fn to_space(
        &self,
        i: usize,
        space: i32,
        m: Mat4,
        pose: &[Mat4],
        world_inv: Mat4,
    ) -> Result<Mat4> {
        if space == 1 {
            return convert_local(&self.armature, i, pose, m, true);
        }
        Ok(inverse(self.basis(i, space, world_inv)?)? * m)
    }
    /// Evaluate in armature space. `objects` contains evaluated object targets,
    /// including the armature itself when targeted without a bone name.
    pub fn evaluate(
        &self,
        local: &[Transform],
        world: Mat4,
        objects: &HashMap<u64, ObjectSpace>,
        values: &crate::action::Values,
    ) -> Result<Vec<Mat4>> {
        self.evaluate_at(local, world, objects, values, 0., None)
            .map(|(pose, _)| pose)
    }

    pub(crate) fn evaluate_at(
        &self,
        local: &[Transform],
        world: Mat4,
        objects: &HashMap<u64, ObjectSpace>,
        values: &crate::action::Values,
        frame: f32,
        geometry: Option<&GeometryQuery<'_>>,
    ) -> Result<(Vec<Mat4>, Vec<(String, String, f32)>)> {
        let mut stretch_writes: Vec<(String, String, f32)> = Vec::new();
        let bones = &self.armature.bones;
        ensure!(local.len() == bones.len(), "pose channel count");
        let world_inv = inverse(world)?;
        let mut pose = self.saved.clone();
        let object = |id: &u64| objects.get(id).context("missing constraint target object");
        // The previous evaluator declined a cyclic pose and one with an
        // active constraint of a kind it did not know. Such a pose follows
        // Blender's relations and has no IK solver; any other pose keeps
        // the previous evaluation.
        let ported = self.cyclic;
        let settled_bones = if ported {
            self.settled.as_deref().context(RELATIONS)?
        } else {
            &[]
        };
        let mut retained = if ported {
            None
        } else {
            match self.previous.try_lock() {
                Ok(state) => Some(state),
                Err(TryLockError::Poisoned(error)) => Some(error.into_inner()),
                Err(TryLockError::WouldBlock) => None,
            }
        };
        let mut previous = retained.as_mut().map(|r| std::mem::take(&mut **r));
        if let Some(state) = previous.as_mut() {
            state.dirty.clear();
            state.dirty.resize(bones.len(), true);
            if !state.ready {
                state.matrices.clear();
                state.matrices.resize(bones.len() + self.chains.iter().map(|c| c.bones.len()).sum::<usize>(), Mat4::IDENTITY);
            }
        }
        let mut offset = 0;
        for &i in &self.schedule {
            let chain = i.checked_sub(bones.len()).map(|n| &self.chains[n]);
            let writes = chain.map_or(std::slice::from_ref(&i), |c| c.bones.as_slice());
            let end = offset + writes.len();
            if let Some(state) = &mut previous {
                let bone = |j: usize| state.dirty[j];
                let object = |id: u64| state.objects.get(&id) != objects.get(&id);
                let target = |t: Target| match t {
                    Target::Bone(j) => bone(j),
                    Target::Object(id) => object(id),
                };
                let parameter = |path: &(String, i32)| state.values.get(path) != values.get(path);
                let world_changed = state.world != world;
                let dirty = !state.ready || if let Some(chain) = chain {
                    // iTaSC carries joint values and caches between
                    // evaluations, so it runs every time.
                    let path_changed = chain.legacy.as_ref().is_some_and(|group| {
                        group.trees.iter().flat_map(|tree| &tree.targets).any(|target| parameter(&target.path))
                    }) || parameter(&chain.path);
                    chain.tree.is_some() || world_changed || path_changed
                        || chain.bones.iter().copied().any(bone) || chain.targets().any(target)
                } else {
                    let target_with_parent = |t| target(t) || match t {
                        Target::Bone(j) if j != i => bones[j].parent.is_some_and(bone),
                        _ => false,
                    };
                    state.channels[i] != local[i] || bones[i].parent.is_some_and(bone)
                        || self.ops[i].iter().any(|op| {
                            world_changed || parameter(&op.path) || op.eval_time.as_ref().is_some_and(parameter)
                                || op.target.is_some_and(target_with_parent)
                                || op.custom.is_some_and(target)
                                || op.deform_targets.iter().any(|&(_, t)| t.is_some_and(target))
                                || matches!(op.extra.as_ref(), Some(Data::Curve(_))) && state.frame != frame
                                || matches!(op.extra.as_ref(), Some(Data::Surface { .. } | Data::Attribute { .. }))
                                // Handle bones shape a segmented target.
                                || op.target.into_iter().chain(op.deform_targets.iter().filter_map(|&(_, t)| t))
                                    .any(|t| matches!(t, Target::Bone(j) if bones[j].segments > 1))
                                || matches!(op.constraint.kind, extra::FOLLOW_TRACK | extra::CAMERA_SOLVER | extra::OBJECT_SOLVER)
                        })
                };
                if !dirty {
                    for (&j, &m) in writes.iter().zip(&state.matrices[offset..end]) {
                        pose[j] = m;
                        state.dirty[j] = false;
                    }
                    offset = end;
                    continue;
                }
            }

            (|| -> Result<()> {
            if i >= bones.len() {
                let chain = &self.chains[i - bones.len()];
                // Blender's two IK solvers request the constraint target matrix with
                // an object owner, then interpret it in world axes regardless of space.
                let matrix = |spec: IkTargets, target: Target, pose: &[Mat4]| -> Result<Mat4> {
                    let m = match target {
                        Target::Object(id) => {
                            let o = object(&id)?;
                            if spec.space == 1 { o.local } else { o.world }
                        }
                        Target::Bone(j) => {
                            let mut m = pose[j];
                            let full = spec.flags & (1 << 12) != 0;
                            if spec.flags & (1 << 10) != 0 && bones[j].segments > 1
                                && (spec.head_tail >= 1e-6 || full)
                            {
                                let segments = self.segments.as_ref().context("IK target requires B-Bone segments")?;
                                let joints = segments.joints(&self.armature, &pose, j, Some(values))?;
                                m = constraints::bbone_shape(&joints, m, spec.head_tail, full)
                                    .context("missing B-Bone target segments")?;
                            } else {
                                m.w_axis += m.y_axis * (bones[j].length * spec.head_tail);
                            }
                            match spec.space {
                                5 => world * m,
                                6 => {
                                    let mut axes = Mat4::from_cols_array_2d(&bones[j].rest);
                                    axes.w_axis = Vec4::W;
                                    axes * self.to_space(j, 1, m, &pose, world_inv)? * inverse(axes)?
                                }
                                space => self.to_space(j, space, m, &pose, world_inv)?,
                            }
                        }
                    };
                    Ok(match spec.custom {
                        Some(Target::Bone(j)) => inverse(world * pose[j])? * m,
                        Some(Target::Object(id)) => inverse(object(&id)?.world)? * m,
                        None => m,
                    })
                };
                if let Some(group) = &chain.legacy {
                    let mut done = vec![false; bones.len()];
                    for tree in &group.trees {
                        for &j in &tree.bones {
                            if !done[j]
                                && let Some(parent) = bones[j].parent
                                && done[parent]
                            {
                                pose[j] = solve_bone(&self.armature, j, local[j], Some(pose[parent]))?;
                            }
                        }
                        let saved: Vec<_> = tree.bones.iter().enumerate().map(|(a, &j)| {
                            qsolver::SavedTreeBone {
                                pose: pose[j],
                                length: bones[j].length,
                                rest: Mat3::from_cols_array_2d(&bones[j].bone_mat),
                                joint: self.joints.get(j).copied().unwrap_or_default(),
                                parent: tree.parents[a],
                            }
                        }).collect();
                        let mut goals = Vec::with_capacity(tree.targets.len());
                        let mut any_influence = false;
                        for target in &tree.targets {
                            let influence = values.get(&target.path).copied()
                                .unwrap_or(target.influence).clamp(0.0, 1.0);
                            any_influence |= influence != 0.0;
                            let main = world_inv * matrix(target.targets, target.targets.main, &pose)?;
                            let pole = match target.targets.pole {
                                Some(p) => {
                                    let m = matrix(target.targets, p, &pose)?;
                                    Some(((world_inv * m.w_axis).truncate(), target.angle))
                                }
                                None => None,
                            };
                            let (position_weight, rotation_weight) = target.ik.map_or((1., 0.), |s| (
                                if s.flags & 32 != 0 { s.position_weight } else { 0. },
                                if s.flags & 2 != 0 && s.flags & 4 == 0 { s.rotation_weight } else { 0. },
                            ));
                            goals.push(qsolver::SavedGoal {
                                tip: target.tip,
                                target: main,
                                pole,
                                position_weight,
                                rotation_weight,
                                influence,
                            });
                        }
                        if !any_influence {
                            for &j in &tree.bones { done[j] = true; }
                            continue;
                        }
                        let parent_pose = tree.bones.first()
                            .and_then(|&j| bones[j].parent)
                            .map(|p| (pose[p], bones[p].length));
                        let solved = qsolver::solve_tree(&saved, &qsolver::SavedTreeTask {
                            parent: parent_pose,
                            goals,
                            stretch: tree.stretch,
                            iterations: tree.iterations.min(10_000),
                        })?;
                        for (&j, m) in tree.bones.iter().zip(solved) {
                            ensure!(m.is_finite(), "invalid IK result");
                            pose[j] = m;
                            done[j] = true;
                        }
                    }
                    return Ok(());
                }
                if let Some(tree) = &chain.tree {
                    let solver = self.itasc.as_ref().context("missing iTaSC settings")?;
                    let samples = tree.targets.iter().map(|t| Ok(itasc::TargetSample {
                        world: matrix(t.targets, t.targets.main, &pose)?,
                        influence: values.get(&t.path).copied().unwrap_or(t.influence).clamp(0.0, 1.0),
                        weight: t.ik.position_weight,
                        orient_weight: t.ik.rotation_weight,
                        distance: t.ik.distance,
                        mode: t.ik.mode,
                    })).collect::<Result<Vec<_>>>()?;
                    let pole = tree.targets.first()
                        .and_then(|t| t.targets.pole.map(|pole| matrix(t.targets, pole, &pose)))
                        .transpose()?;
                    let described = itasc::Chain {
                        armature: &self.armature,
                        tree: &tree.tree,
                        targets: &tree.specs,
                        joints: &self.joints,
                        object: &solver.object,
                    };
                    let solved = described.solve(&tree.state, &solver.params, &itasc::Sample {
                        frame,
                        frame_time: solver.frame_time,
                        world,
                        pose: &pose,
                        local,
                        targets: &samples,
                        pole,
                    })?;
                    for (&j, m) in chain.bones.iter().zip(solved.into_iter().flatten()) {
                        pose[j] = m;
                    }
                    return Ok(());
                }
                let influence = values
                    .get(&chain.path)
                    .copied()
                    .unwrap_or(chain.influence)
                    .clamp(0.0, 1.0);
                if influence == 0.0 {
                    return Ok(());
                }
                if let Some(spline) = &chain.spline {
                    let Target::Object(target) = chain.targets.main else {
                        bail!("Spline IK requires a curve object");
                    };
                    let path = self.paths.get(&target).context("missing Spline IK path")?;
                    spline.evaluate(&chain.bones, bones, &mut pose, &path.path,
                        world_inv, object(&target)?.world, influence)?;
                    return Ok(());
                }
                let spec = chain.targets;
                let target = world_inv * matrix(spec, spec.main, &pose)?;
                // The pole uses the same space and head/tail as the primary target.
                let pole = spec.pole.map(|t| matrix(spec, t, &pose)).transpose()?
                    .map(|m| ((world_inv * m.w_axis).truncate(), chain.angle));
                // `CONSTRAINT_IK_*`: TIP 1, ROT 2, AUTO 4, STRETCH 16, POS 32.
                let (position_weight, rotation_weight, stretch) = chain.ik.map_or((1., 0., false), |s| (
                    if s.flags & 32 != 0 { s.position_weight } else { 0. },
                    if s.flags & 2 != 0 && s.flags & 4 == 0 { s.rotation_weight } else { 0. },
                    s.flags & 16 != 0,
                ));
                let constrained = chain.bones.iter()
                    .any(|&j| self.joints.get(j).is_some_and(|joint| joint.active(stretch)));
                let mut solved = None;
                if position_weight == 1. && rotation_weight == 0. && !constrained && influence == 1.0 {
                    let mut mats: Vec<_> = chain.bones.iter().map(|&j| pose[j]).collect();
                    let lengths: Vec<_> = chain
                        .bones
                        .iter()
                        .map(|&j| bones[j].length * pose[j].y_axis.truncate().length())
                        .collect();
                    let connected = mats.windows(2).zip(&lengths).all(|(pair, &length)| {
                        let tail = pair[0].w_axis.truncate()
                            + pair[0].y_axis.truncate().normalize_or_zero() * length;
                        tail.distance(pair[1].w_axis.truncate()) <= 1e-5
                    });
                    if connected
                        && crate::planar::solve(&mut mats, &lengths, target.w_axis.truncate(), pole, chain.iterations)
                    {
                        solved = Some(mats);
                    }
                }
                let solved = match solved {
                    Some(mats) => mats,
                    None => {
                        let saved: Vec<_> = chain.bones.iter().map(|&j| qsolver::SavedBone {
                            pose: pose[j],
                            length: bones[j].length,
                            rest: Mat3::from_cols_array_2d(&bones[j].bone_mat),
                            joint: self.joints.get(j).copied().unwrap_or_default(),
                        }).collect();
                        qsolver::solve(&saved, &qsolver::SavedTask {
                            parent: chain.bones.first().and_then(|&j| bones[j].parent)
                                .map(|p| (pose[p], bones[p].length)),
                            target,
                            pole,
                            position_weight,
                            rotation_weight,
                            stretch,
                            influence,
                            iterations: chain.iterations.min(10_000),
                        })?
                    }
                };
                for (&j, m) in chain.bones.iter().zip(solved) {
                    ensure!(m.is_finite(), "invalid IK result");
                    pose[j] = m;
                }
                return Ok(());
            }
            let b = &bones[i];
            let mut m = solve_bone(&self.armature, i, local[i], b.parent.map(|p| pose[p]))?;
            // On a cycle Blender may run any reader at any stage of this
            // bone, so every stage has to hold the saved matrix.
            let cyclic = settled_bones.get(i).is_some_and(|&cyclic| cyclic);
            ensure!(!cyclic || settled(m, self.saved[i]), "{CYCLIC}");
            let head = m.w_axis;
            // A constraint that converts through this bone sees it as
            // BKE_pose_where_is_bone left it before solving the stack.
            pose[i] = m;
            for op in &self.ops[i] {
                let animated;
                let c = if let Some(&value) = values.get(&op.path) {
                    animated = Constraint {
                        influence: value.clamp(0.0, 1.0),
                        ..op.constraint.clone()
                    };
                    &animated
                } else {
                    &op.constraint
                };
                let ordered;
                let c = if c.euler_order == 0
                    && matches!(c.kind, 5 | 8)
                    && (1..=6).contains(&local[i].rotation_mode)
                {
                    ordered = Constraint {
                        euler_order: local[i].rotation_mode,
                        ..c.clone()
                    };
                    &ordered
                } else {
                    c
                };
                if c.influence == 0.0 {
                    continue;
                }
                ensure!(
                    !self.racy.contains(&(i, op.slot)),
                    "cyclic pose constraints"
                );
                let custom = match op.custom {
                    None => Mat4::IDENTITY,
                    Some(Target::Object(id)) => object(&id)?.world,
                    Some(Target::Bone(j)) => world * pose[j],
                };
                let world_target = matches!(op.extra.as_ref(),
                    Some(Data::Curve(_) | Data::Surface { .. } | Data::Attribute { .. }));
                let target_space = if world_target || c.target_space == 5 { 0 } else { c.target_space };
                let target = match op.target {
                    None => None,
                    Some(Target::Object(id)) => {
                        let obj = object(&id)?;
                        Some(match target_space {
                            0 => obj.world,
                            1 => obj.local,
                            2 => obj.world,
                            3 if id > u64::MAX / 2 => obj.local,
                            _ => bail!("invalid object target space"),
                        })
                    }
                    Some(Target::Bone(j)) => {
                        let full = c.kind == 23 || c.flags & (1 << 12) != 0;
                        let shaped = c.flags & (1 << 10) != 0 && bones[j].segments > 1
                            && (c.head_tail >= 1e-6 || full);
                        let t = if shaped {
                            let segments = self.segments.as_ref()
                                .context("B-Bone target requires the armature's segment settings")?;
                            let joints = segments.joints(&self.armature, &pose, j, Some(values))?;
                            constraints::bbone_shape(&joints, pose[j], c.head_tail, full)
                                .context("missing B-Bone segments")?
                        } else {
                            let mut t = pose[j];
                            t.w_axis += t.y_axis * (c.head_tail * bones[j].length);
                            t
                        };
                        if target_space == 6 {
                            let mut diff = inverse(Mat4::from_cols_array_2d(&b.rest))?
                                * Mat4::from_cols_array_2d(&bones[j].rest);
                            diff.w_axis = Vec4::W;
                            Some(diff * self.to_space(j, 1, t, &pose, world_inv)? * inverse(diff)?)
                        } else {
                            Some(self.to_space(j, target_space, t, &pose, world_inv)?)
                        }
                    }
                };
                let target = if c.target_space == 5 && !world_target {
                    let inverse = inverse(custom)?;
                    target.map(|m| inverse * m)
                } else {
                    target
                };
                let owner = if c.owner_space == 5 {
                    inverse(custom)? * world * m
                } else {
                    self.to_space(i, c.owner_space, m, &pose, world_inv)
                        .with_context(|| format!("bone '{}', constraint '{}' (type {})", b.name, c.name, c.kind))?
                };
                let from_space = |solved| {
                    if solved == owner {
                        Ok(m)
                    } else if c.owner_space == 5 {
                        Ok(world_inv * custom * solved)
                    } else if c.owner_space == 1 {
                        convert_local(&self.armature, i, &pose, solved, false)
                    } else {
                        Ok(self.basis(i, c.owner_space, world_inv)? * solved)
                    }
                };
                let owner_rotation_order = if (1..=6).contains(&local[i].rotation_mode) {
                    local[i].rotation_mode
                } else {
                    1
                };
                let solution = if matches!(c.kind, extra::FOLLOW_TRACK | extra::CAMERA_SOLVER | extra::OBJECT_SOLVER | extra::TRANSFORM_CACHE) {
                    let query = geometry.context("constraint requires scene evaluation")?;
                    from_space(query(GeometryRequest::SceneConstraint { bone: &b.name, constraint: &c.name, owner })?)?
                } else if c.kind == extra::ARMATURE {
                    ensure!(self.segments.is_some() || !op.deform_targets.iter().any(|&(weight, t)| {
                        weight > 0. && matches!(t, Some(Target::Bone(j)) if bones[j].segments > 1)
                    }), "B-Bone target requires the armature's segment settings");
                    // Envelopes bind at the rest head unless the constraint
                    // uses the current location.
                    let pivot = if c.data_flags & 4 != 0 {
                        owner.w_axis.truncate()
                    } else {
                        world.transform_point3(glam::Vec3::from_array(b.arm_head))
                    };
                    let solved = extra::armature(i64::from(c.data_flags), pivot, owner, op.deform_targets.iter().map(|&(weight, t)| {
                        let sample = match t {
                            Some(Target::Bone(j)) => {
                                let rest = Mat4::from_cols_array_2d(&bones[j].rest);
                                let factor = if c.data_flags & 2 != 0 || bones[j].flag & crate::rig::MULT_VG_ENV != 0 {
                                    crate::rig::Envelope::from(&bones[j]).factor(world_inv.transform_point3(pivot))
                                } else {
                                    1.
                                };
                                match &self.segments {
                                    Some(segments) if bones[j].segments > 1 => {
                                        let co = world_inv.transform_point3(pivot);
                                        segments.rings_at(&self.armature, &pose, j, co, values).ok().map(|rings| {
                                            let parts = rings.map(|(deform, rest, share)| {
                                                (world * deform * world_inv, world * rest, share)
                                            });
                                            extra::ArmatureSample { factor, parts }
                                        })
                                    }
                                    _ => inverse(rest).ok().map(|rest_inv| extra::ArmatureSample::bone(
                                        factor, world * pose[j] * rest_inv * world_inv, world * rest)),
                                }
                            }
                            Some(Target::Object(id)) => objects.get(&id)
                                .map(|o| extra::ArmatureSample::bone(1., o.world, o.world)),
                            None => None,
                        };
                        (weight, sample)
                    }))?;
                    from_space(solved)?
                } else if let Some(Data::Attribute { target: old, settings }) = &op.extra {
                    // Without a mesh target Blender's constraint does nothing.
                    if let Some(target) = target {
                        let query = geometry.context("Geometry Attribute requires evaluated target geometry")?;
                        from_space(query(GeometryRequest::Attribute { object: *old, settings,
                            owner, world: target })?)?
                    } else {
                        m
                    }
                } else if let Some(Data::Surface { target: old, settings }) = &op.extra {
                    if let Some(target) = target {
                        let query = geometry.context("Shrinkwrap requires evaluated target geometry")?;
                        from_space(query(GeometryRequest::Surface { object: *old, settings: *settings,
                            owner, world: target })?)?
                    } else {
                        m
                    }
                } else if let Some(Data::Curve(curve)) = &op.extra {
                    match (op.target, target) {
                        (Some(Target::Object(id)), Some(target)) => {
                            let path = self.paths.get(&id).context("missing constraint path")?;
                            from_space(curve.evaluate(path, frame, owner, target)?)?
                        }
                        (None, _) => m,
                        _ => bail!("path constraint target is not a curve object"),
                    }
                } else if let Some(extra) = &op.extra {
                    let animated;
                    let extra = if let (Data::Action(action), Some(&time)) =
                        (extra, op.eval_time.as_ref().and_then(|p| values.get(p)))
                    {
                        animated = Data::Action(extra::ActionData { eval_time: time, ..*action });
                        &animated
                    } else {
                        extra
                    };
                    let solved = extra
                        .evaluate(
                            &self.actions,
                            &constraints::rig_constraints::Owner {
                                name: &b.name,
                                rotation_mode: local[i].rotation_mode,
                                connected: b.flag & CONNECTED != 0,
                            },
                            owner,
                            target,
                        )
                        .with_context(|| format!("{}: {}", b.name, c.name))?;
                    from_space(solved)?
                } else if c.kind == ba_blend::pose::CHILD_OF && target.is_some() {
                    // Child Of returns world space directly (SPACEONCE).
                    world_inv * constraints::child_of(c, owner, target, world)?
                } else {
                    let (solved, first_length) = constraints::evaluate_bone_tracked(
                        c,
                        owner,
                        target,
                        op.transform.as_ref(),
                        op.stretch.as_ref(),
                        owner_rotation_order,
                    )
                    .with_context(|| format!("{}: {}", b.name, c.name))?;
                    if let Some(length) = first_length {
                        stretch_writes.push((b.name.clone(), c.name.clone(), length));
                    }
                    from_space(solved)?
                };
                // Influence is applied after converting back to world space.
                // Blending in local space is not equivalent with scaled parents.
                m = if c.influence < 1.0 {
                    world_inv
                        * constraints::interp_m4_m4m4(world * m, world * solution, c.influence)
                } else {
                    solution
                };
            }
            // BKE_pose_where_is_bone restores the head after solving the
            // constraint stack so translation cannot break a connected chain.
            if b.flag & CONNECTED != 0 {
                m.w_axis = head;
            }
            ensure!(m.is_finite(), "invalid pose matrix");
            ensure!(!cyclic || settled(m, self.saved[i]), "{CYCLIC}");
            pose[i] = m;
            Ok(())
            })()?;
            if let Some(state) = &mut previous {
                for (&j, last) in writes.iter().zip(&mut state.matrices[offset..end]) {
                    state.dirty[j] = !state.ready || *last != pose[j];
                    *last = pose[j];
                }
                offset = end;
            }
        }
        if let (Some(mut retained), Some(mut previous)) = (retained, previous) {
            previous.ready = true;
            previous.world = world;
            previous.frame = frame;
            previous.objects.clone_from(objects);
            previous.channels.clear();
            previous.channels.extend_from_slice(local);
            previous.values.clone_from(values);
            *retained = previous;
        }
        // A cyclic rig is only defined where the saved pose already is the
        // evaluated one: then no order of its constraints changes it.
        for (i, _) in settled_bones.iter().enumerate().filter(|(_, c)| **c) {
            ensure!(settled(pose[i], self.saved[i]), "{CYCLIC}");
        }
        Ok((pose, stretch_writes))
    }
}
