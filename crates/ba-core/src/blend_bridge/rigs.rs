//! Bind each armature once per import, then evaluate its pose and skins at
//! the saved sample. The CPU backend avoids a GPU context and readback for
//! an import whose result must immediately be available to the BSG1 writer.
use anyhow::{Context, Result, ensure};
use ba_anim::{constraints::rig_constraints::GeometryRequest, rig::Rig};
use ba_blend::{
    Blend,
    library::resolve_file_libraries,
    mesh::Mesh,
    scene::{Object, ObjectType},
};
use ba_geonodes_gpu::{AnimatedRig, Armature, Engine, Mesh as Cage, Topology};
use glam::{Mat4, Vec3, Vec4};
use rayon::prelude::*;
use std::{
    cell::OnceCell,
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};

pub(super) struct Pose {
    pub world: Mat4,
    pub bones: HashMap<String, (Mat4, f32)>,
    pub rest: HashMap<String, Mat4>,
    pub local: HashMap<String, Mat4>,
    pub special_bones: HashMap<String, (bool, bool)>,
}

#[derive(Default)]
pub(super) struct Sample {
    pub skins: HashMap<u64, Vec<[f32; 3]>>,
    pub poses: HashMap<u64, Pose>,
    pub linked: BTreeMap<u64, Mesh>,
    pub cache_meshes: HashMap<u64, super::eval::cache_geometry::StagedCache>,
    pub cache_warnings: Vec<String>,
}

pub(crate) use super::constraints::child_of_inverse;

pub(crate) fn evaluate_rig(file: &Blend<'_>, rig: &Rig, old: u64, frame: f32) -> Result<ba_anim::rig::Frame> {
    let world = |old| file.object_world(old).map(|m| Mat4::from_cols_array_2d(&m));
    evaluate_rig_in(file, rig, old, frame, &world, &HashMap::new())
}

fn evaluate_rig_in(
    file: &Blend<'_>,
    rig: &Rig,
    old: u64,
    frame: f32,
    world: &impl Fn(u64) -> Option<Mat4>,
    poses: &HashMap<u64, Pose>,
) -> Result<ba_anim::rig::Frame> {
    let transforms = OnceCell::new();
    rig.evaluate_pose_with_geometry(frame, &[], Some(&|request| {
        use super::eval::shrinkwrap_geometry as mesh;
        match request {
            GeometryRequest::ObjectWorld { object } => {
                let (scene, invalid) = transforms.get_or_init(|| {
                    let mut objects: Vec<_> = file.objects().collect();
                    let controls = super::animation::sample(file, &mut objects, frame);
                    let id = |old: u64| u128::from(old).to_le_bytes();
                    let mut scene = ba_scene_graph::Scene {
                        frame: frame.floor() as i32,
                        subframe: frame - frame.floor(),
                        ..Default::default()
                    };
                    for object in objects {
                        let mut entity = ba_scene_graph::Entity::new(id(object.old));
                        entity.transform = super::world_transform(&object);
                        scene.entities.insert(id(object.old), entity);
                    }
                    let invalid = super::constraints::solve(file, Path::new("."), &mut scene, poses, &controls,
                        &id, &mut Vec::new());
                    (scene, invalid)
                });
                ensure!(!invalid.contains(&object), "unresolved or cyclic constrained rig object");
                scene.entities.get(&u128::from(object).to_le_bytes())
                    .map(|entity| super::matrix(entity.transform))
                    .context("missing constrained rig object")
            }
            GeometryRequest::Surface { object, settings, owner, world: target } => {
                let world = |old| if old == object { Some(target) } else { world(old) };
                mesh::constraint_on_mesh(settings, owner, target, mesh::constraint_mesh(file, object, frame, Some(old), &world, poses)?)
            }
            GeometryRequest::VertexGroup { object, name, world: target } => {
                let world = |old| if old == object { Some(target) } else { world(old) };
                mesh::vertex_group(mesh::constraint_mesh(file, object, frame, Some(old), &world, poses)?, name, target)
            }
        }
    }))
}

pub(super) fn evaluate(file: &Blend<'_>, dir: &Path, objects: &[Object], frame: f32) -> Sample {
    evaluate_with_programs(file, dir, objects, frame, None)
}

/// Reuse prepared rig streams across seeks of the same authored revision.
/// `revision` must not be reused for a channel-patched input.
pub(super) fn evaluate_with_programs(
    file: &Blend<'_>, dir: &Path, objects: &[Object], frame: f32,
    programs: Option<(u64, &SkinPrograms)>,
) -> Sample {
    let mut sample = evaluate_pose_impl(file, dir, objects, frame, std::iter::empty(), programs, true);
    super::eval::cache_geometry::stage(
        file,
        dir,
        objects,
        frame,
        &mut sample.skins,
        &mut sample.cache_meshes,
        &mut sample.cache_warnings,
    );
    sample
}

// Shutter samples only consume armature skins. Keep disk cache I/O in
// the saved-frame evaluation, outside this per-sample hot path.
pub(super) fn evaluate_pose(
    file: &Blend<'_>,
    dir: &Path,
    objects: &[Object],
    frame: f32,
) -> Sample {
    evaluate_pose_with_targets(file, dir, objects, frame, std::iter::empty())
}

/// [`evaluate_pose`] without binding or deforming any skin.
pub(super) fn evaluate_poses(
    file: &Blend<'_>,
    dir: &Path,
    objects: &[Object],
    frame: f32,
) -> Sample {
    evaluate_pose_impl(file, dir, objects, frame, std::iter::empty(), None, false)
}

pub(super) fn evaluate_pose_with_targets(
    file: &Blend<'_>,
    dir: &Path,
    objects: &[Object],
    frame: f32,
    extra_targets: impl Iterator<Item = u64>,
) -> Sample {
    evaluate_pose_impl(file, dir, objects, frame, extra_targets, None, true)
}

#[derive(Default)]
pub(super) struct SkinPrograms(std::sync::Mutex<PreparedSkins>);

#[derive(Default)]
struct PreparedSkins {
    revision: Option<u64>,
    entries: HashMap<u64, PreparedSkin>,
    units: usize,
}

struct PreparedSkin {
    users: Vec<u64>,
    units: usize,
    player: AnimatedRig,
}

impl SkinPrograms {
    fn sample<T>(
        &self, revision: u64, armature: u64, users: &[&Object], units: usize,
        charge_hit: impl FnOnce(), make: impl FnOnce() -> Result<AnimatedRig>,
        run: impl FnOnce(&mut AnimatedRig) -> Result<T>,
    ) -> Result<T> {
        const LIMIT: usize = 2_000_000;
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if cache.revision != Some(revision) {
            *cache = PreparedSkins { revision: Some(revision), ..Default::default() };
        }
        if let Some(entry) = cache.entries.get_mut(&armature)
            && entry.users.iter().copied().eq(users.iter().map(|o| o.old))
        {
            charge_hit();
            return run(&mut entry.player);
        }
        if let Some(old) = cache.entries.remove(&armature) {
            cache.units -= old.units;
        }
        if cache.units > LIMIT.saturating_sub(units) || cache.entries.len() == 64 {
            cache.units = 0;
            cache.entries.clear();
        }
        let mut player = make()?;
        let result = run(&mut player)?;
        if units <= LIMIT && player.rig().skins().len() == users.len() {
            cache.units += units;
            cache.entries.insert(armature, PreparedSkin {
                users: users.iter().map(|o| o.old).collect(),
                units,
                player,
            });
        }
        Ok(result)
    }
}

fn evaluate_pose_impl(
    file: &Blend<'_>,
    dir: &Path,
    objects: &[Object],
    frame: f32,
    extra_targets: impl Iterator<Item = u64>,
    programs: Option<(u64, &SkinPrograms)>,
    skins: bool,
) -> Sample {
    let mut sample = Sample::default();
    super::eval::nonmesh::collect(file, objects, &mut sample.linked);
    for mesh in sample.linked.values_mut() {
        if mesh.sharp_edge.contains(&true)
            && file
                .get(mesh.old)
                .is_some_and(|v| v.ty() == "Object" && v.int("type") == 1)
        {
            super::eval::cap_geometry::split(mesh);
        }
    }
    let mut groups: BTreeMap<u64, Vec<&Object>> =
        extra_targets.filter(|&old| old != 0).map(|old| (old, Vec::new())).collect();
    for o in objects {
        // A rig can drive an entire hierarchy via a bone target on an
        // object constraint, without having any skin or parent binding.
        if let Some(v) = file.get(o.old)
            && v.ptr("constraints.first") != 0
        {
            for constraint in v.list("constraints") {
                if constraint.int("flag") & (4 | 512) != 0 {
                    continue;
                }
                if !constraint.string("space_subtarget").is_empty() {
                    groups.entry(constraint.ptr("space_object")).or_default();
                }
                if let Some(data) = constraint.follow("data") {
                    if !data.string("subtarget").is_empty() && data.ptr("tar") != 0 {
                        groups.entry(data.ptr("tar")).or_default();
                    }
                    if data.ty() == "bArmatureConstraint" {
                        for target in data.list("targets").filter(|t| t.float("weight") > 0.) {
                            groups.entry(target.ptr("tar")).or_default();
                        }
                    }
                }
            }
        }
        if let Some(v) = file.get(o.old)
            && v.int("partype") & 15 == 7
            && !v.string("parsubstr").is_empty()
        {
            groups.entry(o.parent_old).or_default();
        }
        if o.ty != ObjectType::Mesh {
            continue;
        }
        let active = || o.modifiers.iter()
            .filter(|m| super::eval::modifier_visible(file, m) && !super::eval::skip_in_stack(&m.kind));
        for m in active().filter(|m| m.kind == "ARMATURE")
        {
            if let Some(target) = m.target {
                groups.entry(target).or_default();
            }
        }
        let Some(first) = active().next() else {
            continue;
        };
        if !skins
            || first.kind != "ARMATURE"
            || active().filter(|m| m.kind == "ARMATURE").count() != 1
        {
            continue;
        }
        if let Some(target) = first.target
            && file
                .get(first.old)
                .is_some_and(|m| m.int("deformflag") & 3 == 1)
        {
            groups.entry(target).or_default().push(o);
        }
    }
    if groups.is_empty() || !frame.is_finite() {
        return sample;
    }
    let by_old: HashMap<_, _> = objects.iter().map(|o| (o.old, o)).collect();
    let mut names = HashMap::new();
    for o in objects {
        *names.entry(&o.name).or_insert(0) += 1;
    }
    let unique = |o: &Object| !o.name.is_empty() && names.get(&o.name) == Some(&1);
    let linked = file
        .libraries()
        .next()
        .and_then(|_| resolve_file_libraries(file, dir));
    let engine = Engine::cpu();
    // Rig::read materializes a separate basis and key deltas per skinned
    // object, even for linked users of one cage. Account before binding.
    let remaining = std::cell::Cell::new(usize::MAX);
    for (id, users) in groups {
        let Some(&arm) = by_old.get(&id) else {
            continue;
        };
        if !unique(arm) || arm.ty != ObjectType::Armature {
            continue;
        }
        let cost = users.iter().try_fold(0usize, |sum, o| {
            if !unique(o) {
                return None;
            }
            let mut data = file.get(o.data)?;
            if data.ty() == "ID" {
                let (graph, files) = linked.as_ref()?;
                let loc = graph.id(0, o.data)?.original.as_ref()?;
                data = files.get(loc.file)?.get(loc.old)?;
            }
            let n = usize::try_from(data.int("verts_num").max(data.int("totvert"))).ok()?;
            let corners = usize::try_from(data.int("corners_num").max(data.int("totloop"))).ok()?;
            let keys =
                usize::try_from(data.follow("key").map_or(0, |key| key.int("totkey"))).ok()?;
            sum.checked_add(corners.max(n.checked_mul(keys.checked_add(1)?)?))
        });
        let bind = |meshes: &[&str]| match &linked {
            Some((graph, files)) => Rig::read_linked(graph, files, &arm.name, meshes),
            None => Rig::read(file, &arm.name, meshes),
        };
        // An unsupported skin must not suppress pose evaluation for
        // bone-parented leaf objects.
        let units = cost.filter(|_| !users.is_empty() && unique(arm));
        let make = || {
            let skinned = units.and_then(|n| remaining.get().checked_sub(n)).and_then(|left| {
                let names: Vec<_> = users.iter().map(|o| o.name.as_str()).collect();
                let rig = bind(&names).ok()?;
                remaining.set(left);
                Some(rig)
            });
            AnimatedRig::prepare(&engine, skinned.map_or_else(|| bind(&[]), Ok)?)
        };
        let run = |player: &mut AnimatedRig| {
            if programs.is_some() && linked.is_none() {
                player.rig_mut().refresh_saved_frame(file);
            }
            let world = |old| by_old.get(&old).map(|o| Mat4::from_cols_array_2d(&o.matrix_world));
            let pose = evaluate_rig_in(file, player.rig(), arm.old, frame, &world, &sample.poses)?;
            let (pose, meshes) = player.deform(pose)?;
            let armature = player.rig().pose().armature();
            let rest = armature.bones.iter().map(|b| (b.name.clone(), Mat4::from_cols_array_2d(&b.rest))).collect();
            let local = armature.bones.iter().enumerate().filter_map(|(i, b)| {
                player.rig().pose().bone_local(i, &pose.bones, pose.bones[i])
                    .ok().map(|m| (b.name.clone(), m))
            }).collect();
            let special_bones = armature.bones.iter().filter_map(|b| {
                let (bendy, envelope) = (b.segments > 1, b.flag & (1 << 11) != 0);
                (bendy || envelope).then(|| (b.name.clone(), (bendy, envelope)))
            }).collect();
            let bones = armature.bones.iter().zip(pose.bones)
                .map(|(b, m)| (b.name.clone(), (m, b.length)))
                .collect();
            // The program's CPU output is reused on the next call; copy
            // coordinates while the caller still holds its program lease.
            let points: Vec<_> = meshes.iter().map(|mesh| {
                let points = mesh.positions.cpu().ok()?;
                points.iter().all(|p| p.is_finite()).then(|| {
                    points.iter().map(|p| p.truncate().to_array()).collect::<Vec<_>>()
                })
            }).collect();
            Ok((Pose { world: pose.world, bones, rest, local, special_bones }, pose.warnings, points))
        };
        let result = if let (Some((revision, cache)), None, Some(units)) = (programs, &linked, units) {
            // Reserve the same budget on hits as on freshly prepared skins.
            if let Some(left) = remaining.get().checked_sub(units) {
                cache.sample(revision, id, &users, units, || remaining.set(left), make, run)
            } else {
                make().and_then(|mut player| run(&mut player))
            }
        } else {
            make().and_then(|mut player| run(&mut player))
        };
        let (pose, warnings, points) = match result {
            Ok(result) => result,
            Err(error) => {
                sample.cache_warnings.push(format!(
                    "Object '{}': armature pose skipped: {error:#}", arm.name
                ));
                continue;
            }
        };
        sample.cache_warnings.extend(warnings.into_iter().map(|warning| {
            format!("Object '{}': {warning}", arm.name)
        }));
        sample.poses.insert(id, pose);
        for (user, points) in users.iter().zip(points) {
            let Some(mut points) = points else { continue };
            // Lattices that follow this rig deform with its evaluated pose.
            // A skin that cannot go through all of them is not published.
            let mut lattices = super::eval::lattice_geometry::following(file, user).peekable();
            if lattices.peek().is_some() {
                let world = |old: u64| {
                    by_old
                        .get(&old)
                        .map(|o| Mat4::from_cols_array_2d(&o.matrix_world))
                };
                let cage = file.mesh(user.data).ok();
                let deformed = cage.is_some_and(|cage| {
                    lattices.all(|m| {
                        super::eval::lattice_geometry::posed(
                            file,
                            user,
                            m.old,
                            &cage,
                            &mut points,
                            (id, &sample.poses[&id]),
                            world,
                        )
                        .is_some()
                    })
                });
                if !deformed {
                    continue;
                }
            }
            if let Some((graph, files)) = &linked
                && file.get(user.data).is_some_and(|v| v.ty() == "ID")
                && let Some(loc) = graph.id(0, user.data).and_then(|p| p.original.as_ref())
                && let Ok(mut cage) = files[loc.file].mesh(loc.old)
            {
                cage.old = user.data;
                sample.linked.insert(user.data, cage);
            }
            sample.skins.insert(user.old, points);
        }
    }
    sample
}

/// Work `skin_generated` spends binding the object: its base mesh and every
/// shape key are read, as for the skins of `evaluate_pose`.
pub(super) fn generated_skin_cost(file: &Blend<'_>, object: &Object) -> Result<usize> {
    let data = file
        .get(object.data)
        .filter(|v| v.ty() == "Mesh")
        .context("unsupported skinned mesh")?;
    let count = |new: &str, old: &str| usize::try_from(data.int(new).max(data.int(old))).ok();
    let verts = count("verts_num", "totvert").context("vertex count")?;
    let corners = count("corners_num", "totloop").context("corner count")?;
    let keys = usize::try_from(data.follow("key").map_or(0, |key| key.int("totkey")))
        .ok()
        .context("shape key count")?;
    Ok(corners.max(verts.saturating_mul(keys.saturating_add(1))))
}

/// Deform a mesh generated earlier in the object's stack with its armature
/// modifier at the saved frame. The base mesh skin of `evaluate` cannot be
/// reused: the generated vertices carry their own weights.
///
/// Without `bind_mesh` the object's stored mesh is not decoded for the rig;
/// segmented bones and unevaluated object spaces are rejected then.
pub(super) fn skin_generated(
    file: &Blend<'_>,
    object: &Object,
    modifier: &ba_blend::scene::ModifierSummary,
    mesh: &Mesh,
    prev_positions: Option<&[[f32; 3]]>,
    nodes: &super::eval::nodes_mesh::NodesContext,
    bind_mesh: bool,
) -> Result<Vec<[f32; 3]>> {
    ensure!(
        file.get(object.old).is_some_and(|v| v.ptr("id.lib") == 0),
        "linked rig"
    );
    let raw = file
        .get(modifier.old)
        .context("missing armature modifier")?;
    if raw.int("deformflag") & 3 == 0 {
        return Ok(mesh.positions.clone());
    }
    ensure!(
        raw.int("deformflag") & 3 == 1,
        "unsupported armature binding"
    );
    let target = modifier
        .target
        .context("armature modifier without target")?;
    ensure!(
        object
            .modifiers
            .iter()
            .filter(|m| super::eval::modifier_visible(file, m) && m.kind == "ARMATURE" && m.target == Some(target))
            .count()
            == 1,
        "several armature modifiers for the same rig"
    );
    let objects: Vec<Object> = if nodes.objects.is_empty() {
        file.objects().collect()
    } else {
        nodes.objects.to_vec()
    };
    let unique = |name: &str| objects.iter().filter(|o| o.name == name).count() == 1;
    let arm = objects
        .iter()
        .find(|o| o.old == target && o.ty == ObjectType::Armature)
        .context("missing armature")?;
    ensure!(
        file.get(arm.old).is_some_and(|v| v.ptr("id.lib") == 0),
        "linked rig"
    );
    ensure!(
        unique(&arm.name) && unique(&object.name),
        "ambiguous rig names"
    );
    let scene = file
        .ids("GLOB")
        .next()
        .and_then(|v| v.follow("curscene"))
        .filter(|v| v.ty() == "Scene")
        .or_else(|| file.ids("SC").next())
        .context("missing scene")?;
    let frame = scene.int("r.cfra") as i32 as f32 + scene.float("r.subframe");

    if nodes.worlds.is_empty() {
        let mut reached = HashSet::new();
        let mut pending = vec![object.old, arm.old];
        while let Some(old) = pending.pop() {
            if old == 0 || !reached.insert(old) {
                continue;
            }
            let value = file
                .get(old)
                .filter(|value| value.ty() == "Object")
                .context("missing object in the skin's dependencies")?;
            let parent = value.follow("parent");
            ensure!(
                (value.ptr("parent") == 0 || parent.is_some_and(|p| p.ty() == "Object"))
                    && parent.is_none_or(|p| {
                        let kind = value.int("partype") & 15;
                        (kind == 0 || (kind == 4 && old != object.old)) && p.int("type") != 2
                    })
                    && !value
                        .list("constraints")
                        .any(super::eval::lattice_geometry::constrains),
                "unsupported generated skin space"
            );
            pending.push(value.ptr("parent"));
            for data in value
                .follow("pose")
                .into_iter()
                .flat_map(|pose| pose.list("chanbase"))
                .flat_map(|channel| channel.list("constraints"))
                .filter_map(|constraint| constraint.follow("data"))
            {
                pending.extend([data.ptr("tar"), data.ptr("poletar")]);
                pending.extend(data.list("targets").map(|target| target.ptr("tar")));
            }
        }
    }

    let skinned = [object.name.as_str()];
    let rig = Rig::read(file, &arm.name, if bind_mesh { &skinned } else { &[] })?;
    let skin = rig.skins().first();
    ensure!(skin.is_some() || !bind_mesh, "missing skin");
    let use_multi = raw.int("multi") != 0
        && prev_positions.is_some_and(|prev| prev.len() == mesh.positions.len());
    let input_coords = if use_multi {
        prev_positions.unwrap()
    } else {
        mesh.positions.as_slice()
    };
    let positions: Vec<Vec3> = input_coords.iter().map(|&p| Vec3::from(p)).collect();
    ensure!(bind_mesh || !rig.segmented(), "segmented bones bind through the stored mesh");
    let world = |old| nodes.worlds.get(&old).copied()
        .or_else(|| file.object_world(old).map(|m| Mat4::from_cols_array_2d(&m)));
    let pose = evaluate_rig_in(file, &rig, arm.old, frame, &world, nodes.poses)?;
    let evaluated_space = if let (Some(&obj_w), Some(&arm_w)) =
        (nodes.worlds.get(&object.old), nodes.worlds.get(&arm.old))
        && obj_w.determinant() != 0.0
        && arm_w.determinant() != 0.0
    {
        let arm_to_obj = obj_w.inverse() * arm_w;
        let obj_to_arm = arm_to_obj.inverse();
        (arm_to_obj.is_finite() && obj_to_arm.is_finite()).then_some((obj_to_arm, arm_to_obj))
    } else {
        None
    };
    let frame_space = pose.skins.first();
    let (to_armature, to_mesh) = match evaluated_space {
        Some(spaces) => spaces,
        None => {
            let space = frame_space.context("missing skin frame")?;
            (space.to_armature, space.to_mesh)
        }
    };
    let generated_palette;
    let palette = match frame_space {
        Some(space) => &space.palette,
        None => {
            generated_palette = rig.deformation_palette(&pose)?;
            &generated_palette
        }
    };

    let dual_quaternion = match skin {
        Some(skin) => skin.dual_quaternion,
        None => raw.int("deformflag") & 4 != 0,
    };
    let bones = rig.palette_rest();
    // Skinning moves points alone; faces only feed normals.
    let deform = |positions: &[Vec3], weights, topology| -> Result<Vec<Vec4>> {
        let engine = Engine::cpu();
        let cage = Cage::new(&engine, positions, topology, &[])?;
        let armature = Armature { bones: vec![Mat4::IDENTITY; bones.len()], weights, dual_quaternion };
        let mut program = armature.prepare_deform(&engine, &cage, &[])?;
        program.bind_rest(bones.iter().copied());
        let deformed = program.run_in_space(&engine, palette, &[], to_armature, to_mesh)?;
        Ok(deformed.positions.cpu()?.to_vec())
    };
    let points = if bind_mesh {
        let weights = rig.bind_weights(0, &mesh.vertex_groups, &mesh.weights, &positions)?;
        let topology = Topology {
            indices: mesh.corner_verts.iter().map(|&i| i as u32).collect(),
            face_offsets: if mesh.corner_verts.is_empty() {
                vec![0]
            } else {
                mesh.face_offsets.iter().map(|&i| i as u32).collect()
            },
        };
        deform(&positions, weights, topology)?
    } else {
        // Points skin independently of each other, so chunks of them run in
        // parallel without faces.
        const CHUNK: usize = 1 << 16;
        ensure!(mesh.weights.len() == positions.len(), "vertex weight count");
        let chunks: Vec<Result<Vec<Vec4>>> = positions.par_chunks(CHUNK)
            .zip(mesh.weights.par_chunks(CHUNK))
            .map(|(positions, weights)| {
                let weights = rig.bind_point_weights(Mat4::IDENTITY, &mesh.vertex_groups, weights, positions)?;
                deform(positions, weights, Topology { indices: Vec::new(), face_offsets: vec![0] })
            })
            .collect();
        let mut points = Vec::with_capacity(positions.len());
        for chunk in chunks {
            points.extend(chunk?);
        }
        points
    };
    ensure!(points.iter().all(|p| p.is_finite()), "non-finite skin");

    let defgrp_name = raw.string("defgrp_name");
    let invert_vg = raw.int("deformflag") & (1 << 4) != 0;
    let mask_group = if defgrp_name.is_empty() {
        None
    } else {
        mesh.vertex_groups
            .iter()
            .position(|g| g == defgrp_name)
            .and_then(|i| u32::try_from(i).ok())
    };
    let has_dvert = !mesh.weights.is_empty();

    let mut out = Vec::with_capacity(points.len());
    for (i, p) in points.iter().enumerate() {
        let co_arm = p.truncate();
        if let Some(g) = mask_group
            && has_dvert
        {
            let mask_w = mesh
                .weights
                .get(i)
                .and_then(|l| l.iter().find(|&&(idx, _)| idx == g).map(|&(_, w)| w))
                .unwrap_or(0.0);
            // Binding a skin rejects these through its modifier mask.
            ensure!(bind_mesh || mask_w.is_finite(), "vertex group mask weight is not finite");
            if use_multi {
                let prevco_w = if invert_vg { mask_w } else { 1.0 - mask_w };
                let cur = Vec3::from(mesh.positions[i]);
                out.push(co_arm.lerp(cur, prevco_w).to_array());
            } else {
                let arm_w = if invert_vg { 1.0 - mask_w } else { mask_w };
                let cur = Vec3::from(mesh.positions[i]);
                out.push(cur.lerp(co_arm, arm_w).to_array());
            }
        } else {
            out.push(co_arm.to_array());
        }
    }
    Ok(out)
}
