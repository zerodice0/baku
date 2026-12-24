//! Saved-frame world constraints for mesh leaves. Applying a partial stack,
//! reusing an unevaluated constrained target, or moving a parent without
//! recomputing its children would give a different space to later operations.
use super::animation;
use super::rigs::Pose;
use super::{Id, Scene, matrix};
use ba_anim::constraints::{self as kernel, rig_constraints as extra};
use ba_blend::pose::Constraint;
use ba_blend::{Blend, Value};
use anyhow::{Context, Result, bail, ensure};
use glam::{Mat4, Vec3};
use std::collections::{HashMap, HashSet};

const KIND_TRANSFORM: i32 = 19;
const KIND_SHRINKWRAP: i32 = 20;
const KIND_ARMATURE: i32 = 30;
const SPACE_WORLD: i32 = 0;
const SPACE_LOCAL: i32 = 1;
const SPACE_POSE: i32 = 2;
const CONSTRAINT_DISABLE: i32 = 1 << 2;
const CONSTRAINT_OFF: i32 = 1 << 9;

pub(super) fn apply(
    blend: &Blend<'_>,
    dir: &std::path::Path,
    scene: &mut Scene,
    rigs: &HashMap<u64, Pose>,
    sampled: &animation::Influences,
    id: impl Fn(u64) -> Id,
) {
    let unposed = solve(blend, dir, scene, rigs, sampled, &id, &mut Vec::new());
    // Collection copies take the poses their Empty and prototype have after
    // this stage. An unresolved stack leaves no evaluated pose to copy.
    super::eval::nonmesh::instances(blend, scene, &id, |old| !unposed.contains(&old));
}

/// Evaluate the stacks in place and return the objects left authored.
pub(super) fn solve(
    blend: &Blend<'_>,
    dir: &std::path::Path,
    scene: &mut Scene,
    rigs: &HashMap<u64, Pose>,
    sampled: &animation::Influences,
    id: &impl Fn(u64) -> Id,
    warnings: &mut Vec<String>,
) -> HashSet<u64> {
    let mut parent_of = HashMap::new();
    let mut targets = HashMap::new();
    let mut active = HashSet::new();
    // An Empty that instances a collection positions renderable copies.
    let instancers: HashSet<_> = blend
        .ids("OB")
        .filter(|v| {
            if v.int("type") != 0 {
                return false;
            }
            let transflag = v.int("transflag") as i16;
            if transflag & (1 << 8) == 0 {
                return false;
            }
            let instance_type = if v.field("instance_type").is_some() {
                v.int("instance_type") as i32
            } else {
                -1
            };
            if !(instance_type < 0 || instance_type == 3) {
                return false;
            }
            ["instance_collection", "dup_group", "dupli_group"]
                .into_iter()
                .any(|field| v.ptr(field) != 0)
        })
        .map(|v| v.old())
        .collect();
    for object in blend.ids("OB") {
        let old = object.old();
        let parent = object.ptr("parent");
        if parent != 0 {
            parent_of.insert(old, parent);
        }
        if object.ptr("constraints.first") != 0
            && let Some(list) = constraint_targets(object)
        {
            targets.insert(old, list);
        }
        if scene.entities.contains_key(&id(old)) || instancers.contains(&old) {
            active.insert(old);
        }
    }
    // Pull in parents and constraint targets so they are evaluated before
    // their dependents, including constrained helpers above render meshes.
    let mut stack: Vec<u64> = active.iter().copied().collect();
    while let Some(old) = stack.pop() {
        if let Some(&parent) = parent_of.get(&old)
            && scene.entities.contains_key(&id(parent))
            && active.insert(parent)
        {
            stack.push(parent);
        }
        if let Some(list) = targets.get(&old) {
            for &target in list {
                if target != 0 && scene.entities.contains_key(&id(target)) && active.insert(target)
                {
                    stack.push(target);
                }
            }
        }
    }
    let initial: HashMap<u64, Mat4> = active
        .iter()
        .filter_map(|&old| {
            scene
                .entities
                .get(&id(old))
                .map(|entity| (old, matrix(entity.transform)))
        })
        .collect();
    let mut needs = HashMap::<u64, Vec<u64>>::new();
    for &old in &active {
        let mut dependencies = Vec::new();
        if let Some(&parent) = parent_of.get(&old)
            && parent != 0
            && active.contains(&parent)
        {
            dependencies.push(parent);
        }
        if let Some(list) = targets.get(&old) {
            dependencies.extend(
                list.iter()
                    .copied()
                    .filter(|target| *target != 0 && active.contains(target)),
            );
        }
        needs.insert(old, dependencies);
    }
    let mut dependents = HashMap::<u64, Vec<u64>>::new();
    let mut indegree = HashMap::<u64, usize>::new();
    for &old in &active {
        let mut unique = HashSet::new();
        let mut count = 0;
        for &dependency in needs.get(&old).map(Vec::as_slice).unwrap_or(&[]) {
            if unique.insert(dependency) {
                count += 1;
                dependents.entry(dependency).or_default().push(old);
            }
        }
        indegree.insert(old, count);
    }
    let mut order = Vec::with_capacity(active.len());
    let mut ready: Vec<u64> = active
        .iter()
        .copied()
        .filter(|old| indegree.get(old) == Some(&0))
        .collect();
    while let Some(old) = ready.pop() {
        order.push(old);
        if let Some(next) = dependents.get(&old) {
            for &child in next {
                if let Some(remaining) = indegree.get_mut(&child) {
                    *remaining -= 1;
                    if *remaining == 0 {
                        ready.push(child);
                    }
                }
            }
        }
    }
    // Nodes left with remaining dependencies form parent, bone-parent or
    // constraint cycles. Leave their saved transforms untouched.
    let mut valid = HashMap::<u64, bool>::new();
    let empty = HashMap::new();
    for old in order {
        let Some(object) = blend.get(old) else {
            continue;
        };
        let Some(&original) = initial.get(&old) else {
            continue;
        };
        let key = id(old);
        let parent = parent_of.get(&old).copied().unwrap_or(0);
        // A child can inherit only a completely evaluated parent. A
        // failed constraint invalidates the dependency, not just the
        // local delta; leave the entire dependent subtree authored.
        if parent != 0 && valid.get(&parent) != Some(&true) {
            valid.insert(old, false);
            continue;
        }
        let bone_parented = parent != 0
            && object.int("partype") & 15 == 7
            && !object.string("parsubstr").is_empty();
        let parent_old = (parent != 0 && active.contains(&parent))
            .then(|| initial.get(&parent).copied())
            .flatten();
        let parent_now = (parent != 0 && active.contains(&parent))
            .then(|| {
                scene
                    .entities
                    .get(&id(parent))
                    .map(|entity| matrix(entity.transform))
            })
            .flatten();
        let shift = match (parent_old, parent_now) {
            (Some(before), Some(now)) if now != before => {
                if before.determinant().abs() > 1e-20 {
                    Some(now * before.inverse())
                } else {
                    valid.insert(old, false);
                    continue;
                }
            }
            _ => None,
        };
        let mut pose = original;
        if bone_parented {
            let Some(before) = parent_old else {
                valid.insert(old, false);
                continue;
            };
            if before.determinant() == 0. {
                valid.insert(old, false);
                continue;
            }
            let Some(rig) = rigs.get(&parent) else {
                valid.insert(old, false);
                continue;
            };
            let bone_name = object.string("parsubstr");
            let Some(&(bone_pose, bone_len)) = rig.bones.get(bone_name) else {
                valid.insert(old, false);
                continue;
            };
            let version = (
                blend.header().version,
                blend.ids("GLOB").next().map_or(0, |v| v.int("subversion")),
            );
            let head_tail =
                if version >= (502, 35) && object.field("parent_bone_head_tail_factor").is_some() {
                    object.float("parent_bone_head_tail_factor")
                } else {
                    1.0
                };
            let rest_bone = blend
                .get(parent)
                .map(|v| v.ptr("data"))
                .and_then(|arm_old| blend.armatures().find(|a| a.old == arm_old))
                .and_then(|arm| arm.bones.into_iter().find(|b| b.name == bone_name));
            let relative = rest_bone.as_ref().is_some_and(|b| b.flag & (1 << 23) != 0);
            let frame = scene.frame as f32 + scene.subframe;
            if let Some(parent_local) = animation::parent_local(blend, object, frame) {
                let bone_local = if relative
                    && let Some(rb) = &rest_bone
                    && let rest_m = Mat4::from_cols_array_2d(&rb.rest)
                    && rest_m.determinant().abs() > 1e-20
                {
                    bone_pose * rest_m.inverse()
                } else {
                    bone_pose * Mat4::from_translation(Vec3::new(0., bone_len * head_tail, 0.))
                };
                pose = rig.world * bone_local * parent_local;
            } else {
                pose = bone_parented_initial(
                    rig.world,
                    bone_pose,
                    bone_len * head_tail,
                    before.inverse(),
                    original,
                );
            }
            if let Some(shift) = shift {
                pose = shift * pose;
            }
        } else if let Some(shift) = shift {
            pose = shift * original;
        }
        let mut ok = true;
        if object.ptr("constraints.first") != 0 {
            match ba_blend::pose::constraints(object) {
                Err(error) => {
                    warnings.push(format!(
                        "Object '{}': constraint stack failed: {error:#}", object.id_name()
                    ));
                    ok = false;
                }
                Ok(constraints) => {
                    let raw: Vec<_> = object.list("constraints").collect();
                    if raw.len() != constraints.len() {
                        ok = false;
                    } else {
                        let influences = sampled.get(&old).unwrap_or(&empty);
                        let owner_basis = object_local_basis(
                            blend,
                            scene,
                            id,
                            &parent_of,
                            &initial,
                            old,
                            bone_parented,
                        );
                        let rot_order = i32::try_from(object.int("rotmode")).unwrap_or(1);
                        let resolve = |target, subtarget: &str, tail, space, use_bbone| {
                            if use_bbone && rigs.get(&target).and_then(|r| r.special_bones.get(subtarget))
                                .is_some_and(|&(bendy, _)| bendy)
                            {
                                return None;
                            }
                            resolve_target_in_space(blend, scene, rigs, id, &parent_of, &initial,
                                &valid, (target, subtarget, tail, space))
                        };
                        let surface = |data: Value<'_>, owner: Mat4, target: Mat4| {
                            let target_old = data.ptr("target");
                            let world = |old| scene.entities.get(&id(old)).map(|e| matrix(e.transform));
                            use super::eval::shrinkwrap_geometry as mesh;
                            let mesh = mesh::constraint_mesh(blend, target_old, scene.frame as f32 + scene.subframe, None, &world, rigs)?;
                            mesh::constraint_on_mesh(extra::SurfaceSettings::read(data)?, owner, target, mesh)
                        };
                        match evaluate(
                            &constraints,
                            &raw,
                            influences,
                            pose,
                            owner_basis,
                            rot_order,
                            scene.frame as f32 + scene.subframe,
                            |raw| {
                                let parent = if parent == 0 { None } else { Some(owner_basis.context("missing Transform Cache parent basis")?) };
                                super::alembic::transform_cache(blend, dir, object, raw, f64::from(scene.frame) + f64::from(scene.subframe), parent)
                            },
                            resolve,
                            surface,
                            |target, subtarget| {
                                if rigs.get(&target).is_some_and(|r| r.special_bones.contains_key(subtarget)) {
                                    bail!("unsupported Armature B-Bone deformation or envelope");
                                }
                                Ok((|| {
                                    let rig = rigs.get(&target)?;
                                    let (&(bone, _), rest) = (rig.bones.get(subtarget)?, rig.rest.get(subtarget)?);
                                    let world = scene.entities.get(&id(target)).map(|e| matrix(e.transform))?;
                                    let world_rest = world * *rest;
                                    (world_rest.determinant().abs() > 1e-20)
                                        .then(|| world * bone * world_rest.inverse())
                                })())
                            },
                        ) {
                            Ok(solved) if solved.is_finite() => {
                                pose = solved;
                            }
                            Ok(_) => ok = false,
                            Err(error) => {
                                warnings.push(format!(
                                    "Object '{}': constraint stack skipped: {error:#}", object.id_name()
                                ));
                                ok = false;
                            }
                        }
                    }
                }
            }
        }
        let solved = ok && pose.is_finite();
        if solved && pose != original {
            let cols = pose.to_cols_array_2d();
            scene.entities.get_mut(&key).unwrap().transform =
                std::array::from_fn(|i| cols[i % 4][i / 4]);
        }
        valid.insert(old, solved);
    }
    let mut cyclic: Vec<_> = active.iter().filter(|old| !valid.contains_key(old)).copied().collect();
    cyclic.sort_unstable();
    for old in cyclic {
        if let Some(object) = blend.get(old) {
            warnings.push(format!("Object '{}': cyclic parent or constraint dependency", object.id_name()));
        }
    }
    active.retain(|old| valid.get(old) != Some(&true));
    active
}

/// Resolve the parent as the constraint would at this frame, then store its inverse.
pub(crate) fn child_of_inverse(
    file: &Blend<'_>,
    dir: &std::path::Path,
    frame: f32,
    owner: u64,
    bone: bool,
    constraint: &Constraint,
) -> Result<Mat4> {
    let mut objects: Vec<_> = file.objects().collect();
    let controls = animation::sample(file, &mut objects, frame);
    let rig_targets = [
        (!constraint.subtarget.is_empty()).then_some(constraint.target),
        (!constraint.space_subtarget.is_empty()).then_some(constraint.space_object),
    ];
    let rigs = super::rigs::evaluate_pose_with_targets(file, dir, &objects, frame,
        rig_targets.into_iter().flatten()).poses;
    let id = |old: u64| u128::from(old).to_le_bytes();
    let mut scene = Scene { frame: frame.floor() as i32, subframe: frame - frame.floor(), ..Default::default() };
    let mut initial = HashMap::new();
    let mut parent_of = HashMap::new();
    for object in &objects {
        let mut entity = ba_scene_graph::Entity::new(id(object.old));
        entity.transform = super::world_transform(object);
        initial.insert(object.old, matrix(entity.transform));
        scene.entities.insert(id(object.old), entity);
        let parent = file.get(object.old).map_or(0, |o| o.ptr("parent"));
        if parent != 0 {
            parent_of.insert(object.old, parent);
        }
    }
    let invalid = solve(file, dir, &mut scene, &rigs, &controls, &id, &mut Vec::new());
    let valid = initial.keys().map(|&old| (old, !invalid.contains(&old))).collect();
    let resolve = |target, subtarget: &str, tail, space| {
        resolve_target_in_space(file, &scene, &rigs, &id, &parent_of, &initial,
            &valid, (target, subtarget, tail, space)).flatten()
    };
    ensure!(constraint.flags & (1 << 10) == 0
        || !rigs.get(&constraint.target).and_then(|r| r.special_bones.get(&constraint.subtarget))
            .is_some_and(|&(bendy, _)| bendy), "unsupported B-Bone target shape");
    let mut target = resolve(constraint.target, &constraint.subtarget, constraint.head_tail,
        if constraint.target_space == 5 { SPACE_WORLD } else { constraint.target_space })
        .context("cannot evaluate the Child Of target")?;
    if constraint.target_space == 5 && constraint.space_object != 0 {
        let custom = resolve(constraint.space_object, &constraint.space_subtarget, 0., SPACE_WORLD)
            .context("cannot evaluate Child Of custom space")?;
        ensure!(custom.determinant().abs() > 1e-20, "singular Child Of custom space");
        target = custom.inverse() * target;
    }
    let world = if bone {
        ensure!(!invalid.contains(&owner), "cannot evaluate the Child Of armature object");
        scene.entities.get(&id(owner)).map(|e| matrix(e.transform)).context("missing Child Of armature")?
    } else {
        Mat4::IDENTITY
    };
    kernel::child_of_inverse(constraint, target, world)
}

fn constraint_targets(object: Value<'_>) -> Option<Vec<u64>> {
    let mut targets = Vec::new();
    for raw in object.list("constraints") {
        if raw.int("flag") as i32 & (CONSTRAINT_DISABLE | CONSTRAINT_OFF) != 0 {
            continue;
        }
        if raw.int("ownspace") == 5 || raw.int("tarspace") == 5 {
            targets.push(raw.ptr("space_object"));
        }
        if let Some(data) = raw.follow("data") {
            targets.push(data.ptr("tar").max(data.ptr("target")));
            targets.extend(data.list("targets").filter(|t| t.float("weight") > 0.).map(|t| t.ptr("tar")));
        }
    }
    targets.retain(|&target| target != 0);
    Some(targets)
}

pub(super) fn bone_parented_initial(
    armature_world: Mat4,
    bone_pose: Mat4,
    bone_length: f32,
    authored_parent_world_inv: Mat4,
    initial: Mat4,
) -> Mat4 {
    armature_world
        * bone_pose
        * Mat4::from_translation(Vec3::new(0., bone_length, 0.))
        * authored_parent_world_inv
        * initial
}

/// Resolve a constraint target to world space. `None` fails closed when a
/// referenced object or bone cannot be evaluated in its authored space.
fn resolve_target(
    blend: &Blend<'_>,
    scene: &Scene,
    rigs: &HashMap<u64, Pose>,
    id: &impl Fn(u64) -> Id,
    initial: &HashMap<u64, Mat4>,
    valid: &HashMap<u64, bool>,
    (target, subtarget, head_tail): (u64, &str, f32),
) -> Option<Option<Mat4>> {
    if target == 0 {
        return Some(None);
    }
    if valid.get(&target) != Some(&true) {
        return None;
    }
    if !subtarget.is_empty() {
        if blend.get(target).is_some_and(|o| o.int("type") == 1) {
            use super::eval::shrinkwrap_geometry as mesh;
            let world = |old| scene.entities.get(&id(old)).map(|e| matrix(e.transform));
            let cage = mesh::constraint_mesh(blend, target, scene.frame as f32 + scene.subframe, None, &world, rigs).ok()?;
            return mesh::vertex_group(cage, subtarget, world(target)?).ok().map(Some);
        }
        let rig = rigs.get(&target)?;
        let (bone, length) = rig.bones.get(subtarget)?;
        let mut local = *bone;
        if head_tail != 0. {
            local *= Mat4::from_translation(Vec3::new(0., *length * head_tail, 0.));
        }
        let mut world = rig.world * local;
        if let Some(before) = initial.get(&target)
            && let Some(entity) = scene.entities.get(&id(target))
        {
            let now = matrix(entity.transform);
            if now != *before && before.determinant().abs() > 1e-20 {
                world = now * before.inverse() * world;
            }
        }
        return Some(Some(world));
    }
    let entity = scene.entities.get(&id(target))?;
    Some(Some(matrix(entity.transform)))
}

/// Object world-to-local basis matrix `diff_mat` from `BKE_constraint_mat_convertspace`
/// (`keep_scale = false`), such that `local = diff_mat.inverse() * world` and
/// `world = diff_mat * local`.
fn object_local_basis(
    blend: &Blend<'_>,
    scene: &Scene,
    id: &impl Fn(u64) -> Id,
    parent_of: &HashMap<u64, u64>,
    initial: &HashMap<u64, Mat4>,
    old: u64,
    bone_parented: bool,
) -> Option<Mat4> {
    if bone_parented {
        return None;
    }
    let object = blend.get(old)?;
    let parent = parent_of.get(&old).copied().unwrap_or(0);
    if parent != 0 {
        if object.int("partype") & 15 != 0 {
            return None;
        }
        let parent_now = matrix(scene.entities.get(&id(parent))?.transform);
        let pinv = read_parentinv(object)?;
        let diff = parent_now * pinv;
        (diff.is_finite() && diff.determinant().abs() > 1e-20).then_some(diff)
    } else {
        let orig = *initial.get(&old)?;
        let x = orig.x_axis.truncate().try_normalize().unwrap_or(Vec3::X);
        let y = orig.y_axis.truncate().try_normalize().unwrap_or(Vec3::Y);
        let z = orig.z_axis.truncate().try_normalize().unwrap_or(Vec3::Z);
        let diff = Mat4::from_cols(x.extend(0.0), y.extend(0.0), z.extend(0.0), glam::Vec4::W);
        (diff.is_finite() && diff.determinant().abs() > 1e-20).then_some(diff)
    }
}

fn read_parentinv(object: Value<'_>) -> Option<Mat4> {
    let field = object.field("parentinv")?;
    if field.bytes().len() != 64 {
        return None;
    }
    let vals = field.floats::<16>("");
    if !vals.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(Mat4::from_cols_array(&vals))
}

#[allow(clippy::too_many_arguments)]
fn resolve_target_in_space(
    blend: &Blend<'_>,
    scene: &Scene,
    rigs: &HashMap<u64, Pose>,
    id: &impl Fn(u64) -> Id,
    parent_of: &HashMap<u64, u64>,
    initial: &HashMap<u64, Mat4>,
    valid: &HashMap<u64, bool>,
    (target, subtarget, head_tail, target_space): (u64, &str, f32, i32),
) -> Option<Option<Mat4>> {
    if target == 0 {
        return Some(None);
    }
    if !subtarget.is_empty() && matches!(target_space, SPACE_LOCAL | SPACE_POSE | 3)
        && let Some(rig) = rigs.get(&target)
    {
        if valid.get(&target) != Some(&true) {
            return None;
        }
        let (bone, length) = rig.bones.get(subtarget)?;
        let mut local = match target_space {
            SPACE_LOCAL => *rig.local.get(subtarget)?,
            SPACE_POSE => *bone,
            _ => rig.rest.get(subtarget)?.inverse() * *bone,
        };
        if head_tail != 0. {
            local *= Mat4::from_translation(Vec3::new(0., *length * head_tail, 0.));
        }
        return local.is_finite().then_some(Some(local));
    }
    let world = resolve_target(
        blend,
        scene,
        rigs,
        id,
        initial,
        valid,
        (target, subtarget, head_tail),
    )??;
    match target_space {
        SPACE_WORLD => Some(Some(world)),
        SPACE_LOCAL => {
            let target_ob = blend.get(target)?;
            let bone_par = parent_of.get(&target).copied().unwrap_or(0) != 0
                && target_ob.int("partype") & 15 == 7
                && !target_ob.string("parsubstr").is_empty();
            let basis = object_local_basis(blend, scene, id, parent_of, initial, target, bone_par)?;
            let local = basis.inverse() * world;
            local.is_finite().then_some(Some(local))
        }
        _ => None,
    }
}

fn evaluate(
    constraints: &[Constraint],
    raw: &[Value<'_>],
    controls: &HashMap<String, animation::ConstraintControls>,
    mut pose: Mat4,
    owner_basis: Option<Mat4>,
    owner_rotation_order: i32,
    frame: f32,
    transform_cache: impl Fn(Value<'_>) -> Result<Mat4>,
    resolve: impl Fn(u64, &str, f32, i32, bool) -> Option<Option<Mat4>>,
    surface: impl Fn(Value<'_>, Mat4, Mat4) -> Result<Mat4>,
    deform: impl Fn(u64, &str) -> Result<Option<Mat4>>,
) -> Result<Mat4> {
    let mut actions = Vec::new();
    for (mut c, raw) in constraints.iter().cloned().zip(raw.iter().copied()) {
        let control = controls.get(&c.name);
        if let Some(influence) = control.and_then(|v| v.influence) {
            ensure!((0.0..=1.0).contains(&influence), "invalid influence for '{}'", c.name);
            c.influence = influence;
        }
        if c.flags & (CONSTRAINT_DISABLE | CONSTRAINT_OFF) != 0 || c.influence <= 0.0 {
            continue;
        }
        pose = (|| -> Result<Mat4> {
            if c.kind == 29 {
                let target = transform_cache(raw).context("Transform Cache")?;
                return Ok(if c.influence < 1. { kernel::interp_m4_m4m4(pose, target, c.influence) } else { target });
            }
            let custom = if c.owner_space == 5 || c.target_space == 5 {
                resolve(raw.ptr("space_object"), raw.string("space_subtarget"), 0., SPACE_WORLD, false)
                    .context("unresolved custom space")?.unwrap_or(Mat4::IDENTITY)
            } else {
                Mat4::IDENTITY
            };
            let basis = match c.owner_space {
                SPACE_WORLD => Mat4::IDENTITY,
                SPACE_LOCAL => owner_basis.context("missing local basis")?,
                5 => custom,
                _ => bail!("unsupported owner space {}", c.owner_space),
            };
            ensure!(basis.is_finite() && basis.determinant().abs() > 1e-20, "singular owner space");
            let owner = if c.owner_space == SPACE_WORLD { pose } else { basis.inverse() * pose };
            let data = raw.follow("data");
            let target_old = c.target;
            let subtarget = c.subtarget.as_str();
            let world_target = matches!(c.kind, extra::FOLLOW_PATH | extra::CLAMP_TO | KIND_SHRINKWRAP);
            let target_space = if world_target || c.target_space == 5 { SPACE_WORLD } else { c.target_space };
            let target = resolve(target_old, subtarget, c.head_tail, target_space, c.flags & (1 << 10) != 0)
                .context("unresolved target or unsupported B-Bone target shape")?;
            let target = if c.target_space == 5 && !world_target {
                ensure!(custom.determinant().abs() > 1e-20, "singular custom space");
                target.map(|m| custom.inverse() * m)
            } else {
                target
            };
            let solved = if let Some(mut extra) = extra::decode_object(raw, c.kind, &mut actions)? {
                if let (extra::Data::Action(action), Some(time)) = (&mut extra.data, control.and_then(|v| v.eval_time)) {
                    action.eval_time = time;
                }
                extra.data.evaluate(&actions, &extra::Owner { name: "", rotation_mode: owner_rotation_order,
                    connected: false }, owner, target)?
            } else if let Some(curve) = extra::CurveConstraint::read(c.kind, raw)? {
                if let Some(target) = target {
                    let path = extra::CurvePath::read(raw.get(target_old).context("missing target curve")?)?;
                    curve.evaluate(&path, frame, owner, target)?
                } else {
                    owner
                }
            } else if c.kind == KIND_SHRINKWRAP {
                if let Some(target) = target {
                    surface(data.context("missing Shrinkwrap data")?, owner, target)?
                } else {
                    owner
                }
            } else if c.kind == KIND_ARMATURE {
                let targets = c.targets.iter().map(|t| {
                    Ok((t.weight, if t.weight > 0. { deform(t.object, &t.subtarget)? } else { None }))
                }).collect::<Result<Vec<_>>>()?;
                extra::armature(i64::from(c.data_flags), owner, targets)?
            } else {
                let transform = if c.kind == KIND_TRANSFORM {
                    Some(kernel::transform_constraint::decode_constraint(raw, &c)?.transform)
                } else {
                    None
                };
                let stretch = if c.kind == kernel::stretch_to::KIND {
                    let d = data.context("missing Stretch To data")?;
                    Some(kernel::stretch_to::StretchTo { flag: d.int("flag") as i32,
                        volmode: d.int("volmode") as i32, plane: d.int("plane") as i32,
                        orglength: d.float("orglength"), bulge: d.float("bulge"),
                        bulge_min: d.float("bulge_min"), bulge_max: d.float("bulge_max"),
                        bulge_smooth: d.float("bulge_smooth") })
                } else {
                    None
                };
                if c.euler_order == 0 && matches!(c.kind, ba_blend::pose::COPY_ROTATION | ba_blend::pose::LIMIT_ROTATION)
                    && (1..=6).contains(&owner_rotation_order)
                {
                    c.euler_order = owner_rotation_order;
                }
                if matches!(c.kind, ba_blend::pose::IK | 22)
                    || (c.kind == kernel::stretch_to::KIND && target.is_none())
                {
                    owner
                } else {
                    kernel::evaluate_bone(&c, owner, target, transform.as_ref(), stretch.as_ref(), owner_rotation_order)?
                }
            };
            let solved = if solved == owner {
                pose
            } else if c.kind == ba_blend::pose::CHILD_OF && target.is_some() {
                solved
            } else {
                basis * solved
            };
            ensure!(solved.is_finite(), "non-finite transform");
            Ok(if solved != pose && c.influence < 1. {
                kernel::interp_m4_m4m4(pose, solved, c.influence)
            } else {
                solved
            })
        })().with_context(|| {
            let kind = raw.follow("data").map_or("unknown type", |data| data.ty());
            format!("constraint '{}' ({kind})", c.name)
        })?;
    }
    Ok(pose)
}

#[cfg(test)]
fn damped_track(pose: Mat4, target: Mat4, track_axis: i32) -> Option<Mat4> {
    let constraint = Constraint {
        kind: ba_blend::pose::DAMPED_TRACK,
        track_axis,
        ..Default::default()
    };
    ba_anim::constraints::apply(&constraint, pose, Some(target)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Quat, Vec3};

    fn mat(rows: [[f32; 4]; 4]) -> Mat4 {
        Mat4::from_cols_array_2d(&std::array::from_fn(|c| {
            std::array::from_fn(|r| rows[r][c])
        }))
    }

    #[test]
    fn parity_animation_skipped_object_constraint_warns() -> anyhow::Result<()> {
        use crate::dom::{Kind, NativeEngine, ResetSpec};

        let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        assert!(engine.warnings().is_empty());
        let constraint = engine.create_constraint(cube, "TRANSFORM_CACHE", "Cache")?;
        engine.depsgraph_update()?;
        assert!(engine.warnings().iter().any(|warning| {
            warning.contains("Object 'Cube': constraint stack skipped")
                && warning.contains("'Cache'")
        }), "{:?}", engine.warnings());

        engine.remove_constraint(cube, constraint)?;
        engine.depsgraph_update()?;
        assert!(engine.warnings().is_empty(), "{:?}", engine.warnings());
        Ok(())
    }

    #[test]
    fn world_xyz_limits_preserve_scale_and_translation() {
        let mut state = 0xc78a_0273u32;
        let mut scalar = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 8) as f32 / 8_388_608. - 1.
        };
        for _ in 0..1024 {
            let xyz = [scalar(), scalar(), scalar()];
            let rotation = |[x, y, z]: [f32; 3]| {
                Mat4::from_rotation_z(z) * Mat4::from_rotation_y(y) * Mat4::from_rotation_x(x)
            };
            let scale = Mat4::from_scale(Vec3::new(2. + scalar(), 2. + scalar(), 2. + scalar()));
            let translate = Mat4::from_translation(Vec3::new(scalar(), scalar(), scalar()));
            let pose = translate * rotation(xyz) * scale;
            let expected = translate * rotation(xyz.map(|a| a.clamp(-0.45, 0.45))) * scale;
            let constraint = Constraint {
                kind: ba_blend::pose::LIMIT_ROTATION,
                data_flags: 7,
                euler_order: 1,
                min: [-0.45; 3],
                max: [0.45; 3],
                ..Default::default()
            };
            let actual = ba_anim::constraints::apply(&constraint, pose, None).unwrap();
            assert!(actual.abs_diff_eq(expected, 3e-6));
        }
    }

    #[test]
    fn child_of_influence_blends_from_previous_transform() {
        let pose = Mat4::from_translation(Vec3::new(1., 2., 3.));
        let target = Mat4::from_translation(Vec3::new(5., 0., 0.));
        let constraint = Constraint {
            kind: ba_blend::pose::CHILD_OF,
            data_flags: 0x1ff,
            inverse: Mat4::from_translation(Vec3::new(-1., 0., 0.)).to_cols_array_2d(),
            influence: 0.5,
            ..Default::default()
        };
        let actual = ba_anim::constraints::apply(&constraint, pose, Some(target)).unwrap();
        assert!(actual.w_axis.truncate().distance(Vec3::new(3., 2., 3.)) < 1e-5);
    }

    #[test]
    fn damped_track_aligns_axis_preserves_transform_and_rejects_invalid_axis() {
        let pose = Mat4::from_scale_rotation_translation(
            Vec3::new(2., 3., 4.),
            Quat::from_rotation_z(0.4),
            Vec3::new(1., 2., 3.),
        );
        let target = Mat4::from_translation(Vec3::new(4., 6., 3.));
        let expected = (target.w_axis.truncate() - pose.w_axis.truncate()).normalize();
        let out = damped_track(pose, target, 1).unwrap();
        assert!(out.y_axis.truncate().normalize().distance(expected) < 1e-5);
        assert!(out.w_axis.truncate().distance(pose.w_axis.truncate()) < 1e-6);
        assert!((out.x_axis.truncate().length() - 2.).abs() < 1e-5);
        assert!((out.z_axis.truncate().length() - 4.).abs() < 1e-5);

        let negative = damped_track(pose, target, 4).unwrap();
        assert!(negative.y_axis.truncate().normalize().distance(-expected) < 1e-5);
        assert!(damped_track(pose, target, 9).is_none());
    }

    #[test]
    fn bone_parented_damped_track_matches_golden_eye_transforms() {
        let rig = Mat4::from_translation(Vec3::new(0., 0., 0.046_296_295));
        let head = mat([
            [0.244_829_54, 0.966_157_3, 0.081_230_775, -0.070_292_81],
            [0.054_831_587, 0.069_849_36, -0.996_049_46, 0.000_344_606_52],
            [-0.968_014_5, 0.248_316_35, -0.035_874_76, 2.017_250_8],
            [0., 0., 0., 1.],
        ]);
        let parent_inv = mat([
            [1., -0., 0., -0.],
            [-0., 0., 1.000_000_1, -2.420_000_3],
            [0., -1., 0., -0.],
            [-0., 0., -0., 1.],
        ]);
        let cases = [
            (
                Vec3::new(0.1, -0.295, 2.27),
                Vec3::new(1.934_832_8, -0.109_502_14, 2.807_142),
                mat([
                    [0.386_780_32, 0.905_215_8, 0.176_026_39, 0.219_692_8],
                    [0.241_066_96, 0.084_994_875, -0.966_779_53, -0.270_544_47],
                    [-0.890_105_25, 0.416_365_44, -0.185_343_31, 2.018_241_6],
                    [0., 0., 0., 1.],
                ]),
            ),
            (
                Vec3::new(-0.1, -0.295, 2.27),
                Vec3::new(-1.598_531_5, 0.472_996_44, 2.963_435_4),
                mat([
                    [-0.106_642_485, -0.856_761_6, 0.504_566_2, 0.170_726_9],
                    [0.564_964_4, 0.365_369_38, 0.739_811_1, -0.281_510_77],
                    [-0.818_194_8, 0.363_957_2, 0.445_075_93, 2.211_844_4],
                    [0., 0., 0., 1.],
                ]),
            ),
        ];
        for (local, target, expected) in cases {
            let initial = rig * parent_inv * Mat4::from_translation(local);
            let base = bone_parented_initial(rig, head, 0.400_000_15, rig.inverse(), initial);
            let actual = damped_track(base, Mat4::from_translation(target), 1).unwrap();
            assert!(
                actual.abs_diff_eq(expected, 1e-5),
                "{actual:?} != {expected:?}"
            );
        }
    }
}
