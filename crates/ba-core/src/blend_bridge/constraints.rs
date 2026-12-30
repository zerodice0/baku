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
const KIND_GEOMETRY_ATTRIBUTE: i32 = 31;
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
    solve_with_previous(blend, dir, scene, rigs, sampled, id, warnings, None, None)
}

pub(super) fn solve_with_previous(
    blend: &Blend<'_>,
    dir: &std::path::Path,
    scene: &mut Scene,
    rigs: &HashMap<u64, Pose>,
    sampled: &animation::Influences,
    id: &impl Fn(u64) -> Id,
    warnings: &mut Vec<String>,
    previous: Option<&ba_scene_graph::Snapshot>,
    authored: Option<&[ba_blend::scene::Object]>,
) -> HashSet<u64> {
    let source = super::source_scene(blend);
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
    // An already finite, independent set of transforms needs no dependency graph.
    // Keep the normal invalid-transform and instance fallback for all other scenes.
    if instancers.is_empty()
        && scene.entities.values().all(|entity| matrix(entity.transform).is_finite())
        && !blend.ids("OB").any(|object| object.ptr("parent") != 0 || object.ptr("constraints.first") != 0)
    {
        return HashSet::new();
    }
    for object in blend.ids("OB") {
        let old = object.old();
        let parent = object.ptr("parent");
        if parent != 0 {
            parent_of.insert(old, parent);
        }
        if object.ptr("constraints.first") != 0
            && let Some(list) = constraint_targets(object, source)
        {
            targets.insert(old, list);
        }
        if scene.entities.contains_key(&id(old)) || instancers.contains(&old) {
            active.insert(old);
        }
    }
    // An object unlinked from this scene may still be used by a parent or
    // constraint relation. Give those dependencies a transform, not geometry
    // or visibility. Ordinary scenes need no additional object lookup table.
    let mut authored_by_id = None;
    let mut stack: Vec<u64> = active.iter().copied().collect();
    while let Some(old) = stack.pop() {
        let dependencies = parent_of.get(&old).into_iter().chain(targets.get(&old).into_iter().flatten());
        for &dependency in dependencies {
            if active.contains(&dependency) {
                continue;
            }
            let key = id(dependency);
            if !scene.entities.contains_key(&key) {
                let Some(authored) = authored else { continue; };
                let by_id = authored_by_id.get_or_insert_with(|| {
                    authored.iter().map(|object| (object.old, object)).collect::<HashMap<_, _>>()
                });
                let Some(object) = by_id.get(&dependency) else { continue; };
                let mut entity = ba_scene_graph::Entity::new(key);
                super::set_object_transform(&mut entity, object);
                entity.visibility = 0;
                scene.entities.insert(key, entity);
            }
            active.insert(dependency);
            stack.push(dependency);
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
            // A self-target reads the object's own matrix so far; it is not a cycle.
            dependencies.extend(
                list.iter()
                    .copied()
                    .filter(|&target| target != 0 && target != old && active.contains(&target)),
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
    let mut ordered = HashSet::with_capacity(active.len());
    let mut warned = Vec::new();
    let mut cycle_edges = HashMap::<u64, Vec<u64>>::new();
    let mut ready: Vec<u64> = active
        .iter()
        .copied()
        .filter(|old| indegree.get(old) == Some(&0))
        .collect();
    loop {
        while let Some(old) = ready.pop() {
            if !ordered.insert(old) {
                continue;
            }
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
        if order.len() == active.len() {
            break;
        }
        let Some(entry) = cycle_entry(source, &active, &needs, &ordered) else {
            break;
        };
        let edges = needs[&entry].iter().copied().filter(|target| !ordered.contains(target)).collect();
        cycle_edges.insert(entry, edges);
        warned.push(entry);
        ready.push(entry);
    }
    warned.sort_unstable();
    for old in warned {
        if let Some(object) = blend.get(old) {
            warnings.push(format!("Object '{}': cyclic parent or constraint dependency", object.id_name()));
        }
    }
    let mut valid = HashMap::<u64, bool>::new();
     let empty = HashMap::new();
     let mut armature_cache = HashMap::<u64, Option<ba_blend::rig::Armature>>::new();
     for old in order {
        let Some(object) = blend.get(old) else {
            continue;
        };
        let Some(&original) = initial.get(&old) else {
            continue;
        };
        let key = id(old);
        let parent = parent_of.get(&old).copied().unwrap_or(0);
        // Where a cycle was entered, the dependency not evaluated yet is read
        // as it stands, the way Blender drops the relation that closes it.
        for &dependency in needs.get(&old).map(Vec::as_slice).unwrap_or(&[]) {
            valid.entry(dependency).or_insert(true);
        }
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
        // Dependencies behind a cut edge have not run yet. Their last
        // evaluated matrix is still available, for targets as well as parents.
        let old_dependency = |target| {
            cycle_edges.get(&old).filter(|edges| edges.contains(&target))?;
            previous.and_then(|graph| graph.entity_transform(id(target))).map(matrix)
        };
        let parent_now = (parent != 0 && active.contains(&parent))
            .then(|| {
                (object.int("partype") & 15 == 0).then(|| old_dependency(parent)).flatten()
                    .or_else(|| scene.entities.get(&id(parent)).map(|entity| matrix(entity.transform)))
            }).flatten();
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
                 .and_then(|arm_old| {
                     armature_cache
                         .entry(arm_old)
                         .or_insert_with(|| blend.armature(arm_old))
                         .as_ref()
                         .and_then(|arm| arm.bone(&bone_name))
                         .cloned()
                 });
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
        // A constraint aimed at its own object reads that object's matrix.
        let self_targeted = targets.get(&old).is_some_and(|list| list.contains(&old));
        if self_targeted {
            let cols = pose.to_cols_array_2d();
            scene.entities.get_mut(&key).unwrap().transform =
                std::array::from_fn(|i| cols[i % 4][i / 4]);
            valid.insert(old, true);
        }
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
                        let world = |target| old_dependency(target)
                            .or_else(|| scene.entities.get(&id(target)).map(|e| matrix(e.transform)));
                        let resolve = |target, subtarget: &str, tail, space, bbone| {
                            resolve_target_in_space(blend, scene, rigs, id, &parent_of, &initial,
                                &valid, &world, (target, subtarget, tail, space, bbone))
                        };
                        let surface = |data: Value<'_>, owner: Mat4, target: Mat4| {
                            let target_old = data.ptr("target");
                            use super::eval::shrinkwrap_geometry as mesh;
                            let mesh = mesh::constraint_mesh(blend, target_old, scene.frame as f32 + scene.subframe, None, &world, rigs)?;
                            if data.ty() == "bGeometryAttributeConstraint" {
                                let target_world = world(target_old).context("missing attribute target")?;
                                let settings = extra::AttributeSettings::read(data)?;
                                return sample_geometry_attribute(blend, &settings, &mesh, target_world, owner);
                            }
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
                            |raw, frame, owner| {
                                let world = |old| {
                                    if valid.get(&old)!=Some(&true){return None;}
                                    old_dependency(old).or_else(|| scene.entities.get(&id(old)).map(|e|matrix(e.transform)))
                                };
                                let authored = |old| initial.get(&old).copied();
                                let depth = |target, from, to| {
                                    use super::eval::shrinkwrap_geometry as mesh;
                                    let pose = world(target)?;
                                    let geometry = mesh::constraint_mesh(blend,target,frame,None,&world,rigs).ok()?;
                                    mesh::tracking_depth_hit(&geometry,pose,from,to)
                                };
                                super::motion_tracking::constraint(source,raw,frame,owner,world,authored,depth)
                            },
                            surface,
                            |target, subtarget, pivot, envelope| {
                                let rig = rigs.get(&target)?;
                                let (&(bone, _), rest) = (rig.bones.get(subtarget)?, *rig.rest.get(subtarget)?);
                                let &(shape, multiply) = rig.envelopes.get(subtarget)?;
                                let world = world(target)?;
                                if world.determinant().abs() <= 1e-20 || rest.determinant().abs() <= 1e-20 {
                                    return None;
                                }
                                let world_inv = world.inverse();
                                let co = world_inv.transform_point3(pivot);
                                let factor = if envelope || multiply { shape.factor(co) } else { 1. };
                                Some(if let Some(segmented) = rig.bbones.get(subtarget) {
                                    let (i, blend) = segmented.locator.index(co);
                                    let part = |i: usize, share| Some((
                                        world * *segmented.deform.get(i)? * world_inv,
                                        world * *segmented.rest.get(i)?,
                                        share,
                                    ));
                                    extra::ArmatureSample { factor, parts: [part(i, 1. - blend)?, part(i + 1, blend)?] }
                                } else {
                                    extra::ArmatureSample::bone(
                                        factor, world * bone * rest.inverse() * world_inv, world * rest)
                                })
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
        if self_targeted || solved && pose != original {
            let cols = if solved { pose } else { original }.to_cols_array_2d();
            scene.entities.get_mut(&key).unwrap().transform =
                std::array::from_fn(|i| cols[i % 4][i / 4]);
        }
        valid.insert(old, solved);
    }
    active.retain(|old| valid.get(old) != Some(&true));
    active
}

/// Where a dependency cycle is entered: the first view-layer object of a cycle
/// that waits for nothing outside itself.
fn cycle_entry(
    source: Option<Value<'_>>,
    active: &HashSet<u64>,
    needs: &HashMap<u64, Vec<u64>>,
    ordered: &HashSet<u64>,
) -> Option<u64> {
    let reach = |from: u64| {
        let mut seen = HashSet::new();
        let mut pending = vec![from];
        while let Some(old) = pending.pop() {
            for &next in needs.get(&old).map(Vec::as_slice).unwrap_or(&[]) {
                if !ordered.contains(&next) && seen.insert(next) {
                    pending.push(next);
                }
            }
        }
        seen
    };
    let rank: HashMap<u64, usize> = source
        .and_then(|scene| scene.list("view_layers").next())
        .map(|layer| layer.list("object_bases").enumerate().map(|(i, base)| (base.ptr("object"), i)).collect())
        .unwrap_or_default();
    let mut waiting: Vec<u64> = active.iter().copied().filter(|old| !ordered.contains(old)).collect();
    waiting.sort_unstable_by_key(|old| (rank.get(old).copied().unwrap_or(usize::MAX), *old));
    waiting.into_iter().find(|&old| {
        let ahead = reach(old);
        ahead.contains(&old) && ahead.iter().all(|&other| reach(other).contains(&old))
    })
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
    let target_world = |old| scene.entities.get(&id(old)).map(|entity| matrix(entity.transform));
    let resolve = |target, subtarget: &str, tail, space, bbone| {
        resolve_target_in_space(file, &scene, &rigs, &id, &parent_of, &initial,
            &valid, &target_world, (target, subtarget, tail, space, bbone)).flatten()
    };
    let bbone = (constraint.flags & (1 << 10) != 0).then(|| constraint.kind == 23 || constraint.flags & (1 << 12) != 0);
    let mut target = resolve(constraint.target, &constraint.subtarget, constraint.head_tail,
        if constraint.target_space == 5 { SPACE_WORLD } else { constraint.target_space }, bbone)
        .context("cannot evaluate the Child Of target")?;
    if constraint.target_space == 5 && constraint.space_object != 0 {
        let custom = resolve(constraint.space_object, &constraint.space_subtarget, 0., SPACE_WORLD, None)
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

pub(crate) const OBJECT_SOLVER_SET_INVERSE: i64 = 1 << 1;

fn tracking_clip<'a>(data: Value<'a>, scene: Value<'a>) -> Option<Value<'a>> {
    if data.int("flag") & 1 != 0 { scene.follow("clip") } else { data.follow("clip") }
}

pub(crate) fn tracking_camera(data: Value<'_>, scene: Value<'_>) -> u64 {
    let camera = data.ptr("camera");
    if camera == 0 { scene.ptr("camera") } else { camera }
}

fn object_reconstruction<'a>(data: Value<'a>, scene: Value<'a>, frame: f32) -> Option<(Value<'a>, f32)> {
    let clip = tracking_clip(data, scene)?;
    let object = clip.list("tracking.objects").find(|o| o.string("name") == data.string("object"))?;
    Some((object, frame - clip.int("start_frame") as f32 + 1.))
}

pub(crate) fn object_solver_inverse(
    data: Value<'_>, scene: Value<'_>, frame: f32, world: impl FnOnce(u64) -> Option<Mat4>,
) -> Option<Mat4> {
    let (object, frame) = object_reconstruction(data, scene, frame)?;
    let sample = super::motion_tracking::reconstructed(object, frame).unwrap_or(Mat4::IDENTITY);
    let inverse = sample * world(tracking_camera(data, scene))?.inverse();
    inverse.is_finite().then_some(inverse)
}

pub(crate) fn evaluate_constraint_object(file: &Blend<'_>, dir: &std::path::Path, root: u64, frame: f32) -> Result<Mat4> {
    let source = super::source_scene(file);
    let mut pending = vec![root];
    let mut seen = HashSet::new();
    let mut objects = Vec::new();
    while let Some(old) = pending.pop() {
        if old == 0 || !seen.insert(old) { continue; }
        let Some(raw) = file.get(old).filter(|v| v.ty() == "Object") else { continue; };
        pending.push(raw.ptr("parent"));
        pending.extend(constraint_targets(raw, source).into_iter().flatten());
        if let Some(object) = file.object(old) { objects.push(object); }
    }
    let controls = animation::sample(file, &mut objects, frame);
    let rigs = super::rigs::evaluate_pose_with_targets(file, dir, &objects, frame, std::iter::empty()).poses;
    let id = |old: u64| u128::from(old).to_le_bytes();
    let mut scene = Scene { frame: frame.floor() as i32, subframe: frame - frame.floor(), ..Default::default() };
    for object in &objects {
        let mut entity = ba_scene_graph::Entity::new(id(object.old));
        entity.transform = super::world_transform(object);
        scene.entities.insert(entity.id, entity);
    }
    let mut warnings = Vec::new();
    let invalid = solve(file, dir, &mut scene, &rigs, &controls, &id, &mut warnings);
    ensure!(!invalid.contains(&root), "{}", warnings.join("; "));
    scene.entities.get(&id(root)).map(|entity| matrix(entity.transform)).context("missing constraint owner")
}

pub(super) fn constraint_targets(object: Value<'_>, source: Option<Value<'_>>) -> Option<Vec<u64>> {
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
            if matches!(data.ty(), "bObjectSolverConstraint" | "bFollowTrackConstraint") {
                targets.extend(super::motion_tracking::targets(data, source));
            }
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
    initial: &HashMap<u64, Mat4>,
    valid: &HashMap<u64, bool>,
    world: &impl Fn(u64) -> Option<Mat4>,
    (target, subtarget, head_tail, bbone): (u64, &str, f32, Option<bool>),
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
            let cage = mesh::constraint_mesh(blend, target, scene.frame as f32 + scene.subframe, None, world, rigs).ok()?;
            return mesh::vertex_group(cage, subtarget, world(target)?).ok().map(Some);
        }
        let rig = rigs.get(&target)?;
        let &(bone, _) = rig.bones.get(subtarget)?;
        let mut bone_world = rig.world * rig.head_tail(subtarget, bone, head_tail, bbone)?;
        if let Some(before) = initial.get(&target)
            && let Some(now) = world(target)
            && now != *before && before.determinant().abs() > 1e-20
        {
            bone_world = now * before.inverse() * bone_world;
        }
        return Some(Some(bone_world));
    }
    world(target).map(Some)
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
    world: &impl Fn(u64) -> Option<Mat4>,
    (target, subtarget, head_tail, target_space, bbone): (u64, &str, f32, i32, Option<bool>),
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
        let &(bone, _) = rig.bones.get(subtarget)?;
        let local = match target_space {
            SPACE_LOCAL => *rig.local.get(subtarget)?,
            SPACE_POSE => bone,
            _ => rig.rest.get(subtarget)?.inverse() * bone,
        };
        let local = rig.head_tail(subtarget, local, head_tail, bbone)?;
        return local.is_finite().then_some(Some(local));
    }
    let world = resolve_target(
        blend,
        scene,
        rigs,
        initial,
        valid,
        world,
        (target, subtarget, head_tail, bbone),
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

/// `geometry_attribute_get_tarmat` on the target mesh, then the mix.
pub(super) fn sample_geometry_attribute(
    blend: &Blend<'_>,
    settings: &extra::AttributeSettings,
    mesh: &ba_blend::mesh::Mesh,
    target_world: Mat4,
    owner: Mat4,
) -> Result<Mat4> {
    let (name, domain) = (settings.name.as_str(), settings.domain);
    let data_type = settings.data_type;
    let index = settings.sample_index;
    let floats = if data_type == 0 && name == "position" && domain == 0 {
        usize::try_from(index.clamp(0, mesh.positions.len().saturating_sub(1) as i64))
            .ok()
            .and_then(|i| mesh.positions.get(i))
            .map(|p| p.to_vec())
    } else {
        let code = match data_type { 0 => 7, 1 => 11, 2 => 8, _ => bail!("invalid attribute data type") };
        blend.attribute_floats(mesh, name, domain, code, index)?
    };
    let target = match floats.as_deref() {
        Some(&[x, y, z]) => Mat4::from_translation(Vec3::new(x, y, z)),
        Some(&[w, x, y, z]) => Mat4::from_quat(glam::Quat::from_xyzw(x, y, z, w).normalize()),
        Some(values) if values.len() == 16 => Mat4::from_cols_slice(values),
        _ => Mat4::IDENTITY,
    };
    let out = extra::geometry_attribute(data_type, settings.mix_mode, settings.flags, owner, target);
    Ok(if settings.apply_target_transform { target_world * out } else { out })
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
    resolve: impl Fn(u64, &str, f32, i32, Option<bool>) -> Option<Option<Mat4>>,
    tracking: impl Fn(Value<'_>, f32, Mat4) -> Option<Mat4>,
    surface: impl Fn(Value<'_>, Mat4, Mat4) -> Result<Mat4>,
    deform: impl Fn(u64, &str, Vec3, bool) -> Option<extra::ArmatureSample>,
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
            if matches!(c.kind, 26..=28) {
                let Some(solved) = tracking(raw, frame, pose) else { return Ok(pose); };
                return Ok(if c.influence < 1. { kernel::interp_m4_m4m4(pose, solved, c.influence) } else { solved });
            }
            if c.kind == 29 {
                let target = transform_cache(raw).context("Transform Cache")?;
                return Ok(if c.influence < 1. { kernel::interp_m4_m4m4(pose, target, c.influence) } else { target });
            }
            let custom = if c.owner_space == 5 || c.target_space == 5 {
                resolve(raw.ptr("space_object"), raw.string("space_subtarget"), 0., SPACE_WORLD, None)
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
            let bbone = (c.flags & (1 << 10) != 0).then(|| c.kind == 23 || c.flags & (1 << 12) != 0);
            let target = resolve(target_old, subtarget, c.head_tail, target_space, bbone)
                .context("unresolved target")?;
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
            } else if c.kind == KIND_GEOMETRY_ATTRIBUTE {
                let data = data.context("missing Geometry Attribute data")?;
                // Without a mesh target Blender's constraint does nothing.
                if data.ptr("target") == 0 { owner } else { surface(data, owner, Mat4::IDENTITY)? }
            } else if c.kind == KIND_ARMATURE {
                let pivot = owner.w_axis.truncate();
                let envelope = c.data_flags & 2 != 0;
                extra::armature(i64::from(c.data_flags), pivot, owner, c.targets.iter().map(|t| {
                    (t.weight, if t.weight > 0. { deform(t.object, &t.subtarget, pivot, envelope) } else { None })
                }))?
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
