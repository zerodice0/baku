//! Bind each armature once per import, then evaluate its pose and skins at
//! the saved sample. The CPU backend avoids a GPU context and readback for
//! an import whose result must immediately be available to the BSG1 writer.
use crate::dom::frame_data::{self, BoneMatrices, BoneSampleMap};
use anyhow::{Context, Result, ensure};
use ba_anim::{constraints::rig_constraints::GeometryRequest, rig::Rig};
use ba_blend::{
    Blend,
    library::resolve_file_libraries,
    mesh::Mesh,
    scene::{Object, ObjectType},
};
use ba_geonodes_gpu::{AnimatedRig, Armature, Engine, Mesh as Cage, Topology};
use ba_scene_graph::MeshArray;
use glam::{Mat4, Vec3};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{Arc, OnceLock},
};

fn apply_bone_overrides(rig: &Rig, pose: &mut ba_anim::rig::Frame, overrides: &BoneMatrices) {
    for (bone, matrix) in rig.pose().armature().bones.iter().zip(&mut pose.bones) {
        if let Some(&override_matrix) = overrides.get(&bone.name) {
            *matrix = override_matrix;
        }
    }
}

fn stored_bone_override(file: &Blend<'_>, id: u64) -> Option<BoneMatrices> {
    let bytes = file.get(id).and_then(frame_data::actor_bones)?;
    frame_data::decode_actor_bones(bytes).ok()
}

fn describe_pose(rig: &Rig, pose: &ba_anim::rig::Frame, collect_channels: bool) -> Result<Pose> {
    let armature = rig.pose().armature();
    let rest = armature.bones.iter().map(|b| (b.name.clone(), Mat4::from_cols_array_2d(&b.rest))).collect();
    let local = armature.bones.iter().enumerate().filter_map(|(i, b)| {
        rig.pose().bone_local(i, &pose.bones, pose.bones[i])
            .ok().map(|m| (b.name.clone(), m))
    }).collect();
    let envelopes = armature.bones.iter().map(|b| {
        (b.name.clone(), (ba_anim::rig::Envelope::from(b), b.flag & ba_anim::rig::MULT_VG_ENV != 0))
    }).collect();
    let mut bbones = HashMap::new();
    if rig.segmented() {
        let palette = rig.deformation_palette(pose)?;
        let rings = rig.palette_rest();
        for (i, b) in armature.bones.iter().enumerate() {
            let Some(locator) = rig.bbone(i) else { continue };
            let range = locator.start..=locator.start + locator.segments;
            let segmented = Segmented {
                joints: rig.bbone_joints(pose, i, false)?,
                deform: palette.get(range.clone()).context("B-Bone palette")?.to_vec(),
                rest: rings.get(range).context("B-Bone rest rings")?.to_vec(),
                locator,
            };
            bbones.insert(b.name.clone(), segmented);
        }
    }
    let bones = armature.bones.iter().zip(&pose.bones)
        .map(|(b, m)| (b.name.clone(), (*m, b.length)))
        .collect();
    let node_channels = if collect_channels {
        armature.bones.iter().zip(&pose.channels).map(|(bone, transform)| {
            (bone.name.clone(), NodeChannel {
                parent: bone.parent_bone(armature).map(|parent| parent.name.clone()),
                transform: *transform,
                connected: bone.flag & (1 << 4) != 0,
                envelope: [bone.envelope_distance, bone.head_radius, bone.tail_radius],
            })
        }).collect()
    } else { HashMap::new() };
    Ok(Pose { world: pose.world, bones, rest, local, envelopes, bbones, node_channels })
}

/// Pre-bound armature rigs with zero skinned meshes, used to sample bone poses
/// across many frames for bone-parented or bone-constrained objects without
/// skinning geometry or building a BSG1 snapshot.
pub(super) struct BoneRigs {
    players: Vec<(u64, AnimatedRig)>,
    fallbacks: HashMap<u64, BoneMatrices>,
}

impl BoneRigs {
    pub(super) fn prepare(
        file: &Blend<'_>,
        dir: &Path,
        objects: &[Object],
        needed: &std::collections::BTreeSet<u64>,
    ) -> Self {
        if needed.is_empty() {
            return Self {
                players: Vec::new(),
                fallbacks: HashMap::new(),
            };
        }
        let by_old: HashMap<_, _> = objects.iter().map(|o| (o.old, o)).collect();
        let mut names = HashMap::<String, usize>::new();
        for v in file.ids("OB") {
            *names.entry(v.id_name().to_owned()).or_insert(0) += 1;
        }
        let linked = file
            .libraries()
            .next()
            .and_then(|_| resolve_file_libraries(file, dir));
        let engine = Engine::cpu();
        let mut players = Vec::with_capacity(needed.len());
        let mut fallbacks = HashMap::new();
        for &id in needed {
            let Some(&arm) = by_old.get(&id) else {
                continue;
            };
            if arm.ty != ObjectType::Armature
                || arm.name.is_empty()
                || names.get(&arm.name) != Some(&1)
            {
                continue;
            }
            let rig = match &linked {
                Some((graph, files)) => Rig::read_linked(graph, files, &arm.name, &[]),
                None => Rig::read(file, &arm.name, &[]),
            };
            let Ok(rig) = rig else {
                continue;
            };
            if let Some(fallback) = stored_bone_override(file, id) {
                fallbacks.insert(id, fallback);
            }
            let Ok(player) = AnimatedRig::prepare_positions(&engine, rig) else {
                continue;
            };
            players.push((id, player));
        }
        Self { players, fallbacks }
    }

    pub(super) fn evaluate(
        &self, file: &Blend<'_>, dir: &Path, objects: &[Object], frame: f32,
        sampled_bones: &BoneSampleMap,
    ) -> HashMap<u64, Pose> {
        let mut poses = HashMap::with_capacity(self.players.len());
        if !frame.is_finite() { return poses; }
        let worlds: HashMap<_, _> = objects.iter().map(|o| (o.old, Mat4::from_cols_array_2d(&o.matrix_world))).collect();
        let world = |old| worlds.get(&old).copied();
        for (id, player) in &self.players {
            let rig = player.rig();
            let Ok(mut pose) = evaluate_rig_in(file, dir, rig, *id, frame, &world, &poses) else { continue; };
            if let Some(overrides) = sampled_bones.get(id).map(AsRef::as_ref).or_else(|| self.fallbacks.get(id)) {
                apply_bone_overrides(rig, &mut pose, overrides);
            }
            if let Ok(pose) = describe_pose(rig, &pose, false) { poses.insert(*id, pose); }
        }
        poses
    }
}

pub(super) struct Pose {
    pub world: Mat4,
    pub bones: HashMap<String, (Mat4, f32)>,
    pub rest: HashMap<String, Mat4>,
    pub local: HashMap<String, Mat4>,
    /// Rest deform envelope and `BONE_MULT_VG_ENV` of every bone.
    pub envelopes: HashMap<String, (ba_anim::rig::Envelope, bool)>,
    pub bbones: HashMap<String, Segmented>,
    pub node_channels: HashMap<String, NodeChannel>,
}

pub(super) struct NodeChannel {
    pub parent: Option<String>,
    pub transform: ba_anim::armature::Transform,
    pub connected: bool,
    pub envelope: [f32; 3],
}

/// One posed B-Bone, for targets that follow its curve or segments.
pub(super) struct Segmented {
    pub locator: ba_anim::rig::BBone,
    /// Segment joint matrices in bone space (`bbone_pose_mats`).
    pub joints: Vec<Mat4>,
    /// Deform and rest matrices of the joint rings, in armature space.
    pub deform: Vec<Mat4>,
    pub rest: Vec<Mat4>,
}

impl Pose {
    /// The armature-space matrix a `head_tail` target samples on a bone;
    /// `bbone` follows the B-Bone curve (`Some(true)`: its full transform).
    pub fn head_tail(&self, name: &str, local: Mat4, head_tail: f32, bbone: Option<bool>) -> Option<Mat4> {
        let &(_, length) = self.bones.get(name)?;
        if let Some(full) = bbone
            && let Some(segmented) = self.bbones.get(name)
            && (head_tail >= 1e-6 || full)
        {
            return ba_anim::constraints::bbone_shape(&segmented.joints, local, head_tail, full);
        }
        Some(if head_tail != 0. {
            local * Mat4::from_translation(Vec3::new(0., length * head_tail, 0.))
        } else {
            local
        })
    }
}

pub(super) struct SkinDelta {
    previous: SkinOutput,
    pub current: Arc<OnceLock<ba_scene_graph::H>>,
    pub ranges: Vec<std::ops::Range<usize>>,
}

impl SkinDelta {
    pub fn previous_hash(&self) -> ba_scene_graph::H {
        *self.previous.hash.get_or_init(|| {
            skin_positions_hash(self.previous.unhashed.as_ref().expect("unhashed skin sample"))
        })
    }

    pub fn positions_hash(&self, points: &[[f32; 3]]) -> ba_scene_graph::H {
        *self.current.get_or_init(|| skin_positions_hash(points))
    }
}

#[derive(Default)]
pub(super) struct Sample {
    pub skins: HashMap<u64, MeshArray<[f32; 3]>>,
    pub skin_deltas: HashMap<u64, SkinDelta>,
    pub poses: HashMap<u64, Pose>,
    pub linked: BTreeMap<u64, Mesh>,
    pub cache_meshes: HashMap<u64, super::eval::cache_geometry::StagedCache>,
    pub cache_warnings: Vec<String>,
}

pub(crate) use super::constraints::child_of_inverse;

pub(crate) fn evaluate_rig(file: &Blend<'_>, rig: &Rig, old: u64, frame: f32) -> Result<ba_anim::rig::Frame> {
    evaluate_rig_with_path(file, Path::new("."), rig, old, frame)
}

pub(crate) fn evaluate_rig_with_path(file: &Blend<'_>, dir: &Path, rig: &Rig, old: u64, frame: f32) -> Result<ba_anim::rig::Frame> {
    let world = |old| file.object_world(old).map(|m| Mat4::from_cols_array_2d(&m));
    evaluate_rig_in(file, dir, rig, old, frame, &world, &HashMap::new())
}

fn evaluate_rig_in(
    file: &Blend<'_>,
    dir: &Path,
    rig: &Rig,
    old: u64,
    frame: f32,
    world: &impl Fn(u64) -> Option<Mat4>,
    poses: &HashMap<u64, Pose>,
) -> Result<ba_anim::rig::Frame> {
    let transforms = OnceCell::new();
    let evaluated_world = |object: u64| -> Result<Mat4> {
        let id = |old: u64| u128::from(old).to_le_bytes();
        let (scene, invalid) = transforms.get_or_init(|| {
            let mut objects: Vec<_> = file.objects().collect();
            let controls = super::animation::sample(file, &mut objects, frame);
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
            let invalid = super::constraints::solve(file, dir, &mut scene, poses, &controls,
                &id, &mut Vec::new());
            (scene, invalid)
        });
        ensure!(!invalid.contains(&object), "unresolved or cyclic constrained rig object");
        scene.entities.get(&id(object)).map(|entity| super::matrix(entity.transform)).context("missing constrained rig object")
    };
    rig.evaluate_pose_with_geometry(frame, &[], Some(&|request| {
        use super::{motion_tracking, eval::shrinkwrap_geometry as mesh};
        match request {
            GeometryRequest::ObjectWorld { object } => evaluated_world(object),
            GeometryRequest::SceneConstraint { bone, constraint, owner } => {
                let Some(object) = file.get(old) else { return Ok(owner); };
                let raw = object.follow("pose")
                    .and_then(|pose| pose.list("chanbase").find(|raw| raw.string("name") == bone))
                    .and_then(|channel| channel.list("constraints").find(|raw| raw.string("name") == constraint));
                let Some(raw) = raw else { return Ok(owner); };
                if raw.int("type") == i64::from(ba_anim::constraints::rig_constraints::TRANSFORM_CACHE) {
                    if raw.follow("data").is_none_or(|d| d.ptr("cache_file") == 0) {
                        return Ok(owner);
                    }
                    return super::alembic::transform_cache(file, dir, object, raw, f64::from(frame), None);
                }
                let camera_world = |old| evaluated_world(old).ok();
                let depth = |target, from, to| {
                    let surface = mesh::constraint_mesh(file, target, frame, Some(old), &camera_world, poses).ok()?;
                    mesh::tracking_depth_hit(&surface, camera_world(target)?, from, to)
                };
                Ok(motion_tracking::constraint(super::source_scene(file), raw, frame, owner, camera_world, world, depth).unwrap_or(owner))
            }
            GeometryRequest::Surface { object, settings, owner, world: target } => {
                let world = |old| if old == object { Some(target) } else { world(old) };
                mesh::constraint_on_mesh(settings, owner, target, mesh::constraint_mesh(file, object, frame, Some(old), &world, poses)?)
            }
            GeometryRequest::Attribute { object, settings, owner, world: target } => {
                let world = |old| if old == object { Some(target) } else { world(old) };
                let mesh = mesh::constraint_mesh(file, object, frame, Some(old), &world, poses)?;
                super::constraints::sample_geometry_attribute(file, settings, &mesh, target, owner)
            }
            GeometryRequest::VertexGroup { object, name, world: target } => {
                let world = |old| if old == object { Some(target) } else { world(old) };
                mesh::vertex_group(mesh::constraint_mesh(file, object, frame, Some(old), &world, poses)?, name, target)
            }
        }
    }))
}

pub(super) fn evaluate(file: &Blend<'_>, dir: &Path, objects: &[Object], frame: f32) -> Sample {
    evaluate_with_programs(file, dir, None, objects, frame, None)
}

/// Reuse prepared rig streams across seeks of the same authored revision.
/// `revision` must not be reused for a channel-patched input.
pub(super) fn evaluate_with_programs(
    file: &Blend<'_>, dir: &Path, stem: Option<&std::ffi::OsStr>, objects: &[Object], frame: f32,
    programs: Option<(u64, &SkinPrograms)>,
) -> Sample {
    evaluate_with_pose_base(file, dir, stem, objects, frame, programs, None)
}

pub(super) type PoseEdits<'a> = (u64, &'a im::HashMap<u64, im::HashSet<u64>>);

pub(super) fn evaluate_with_pose_base(
    file: &Blend<'_>, dir: &Path, stem: Option<&std::ffi::OsStr>, objects: &[Object], frame: f32,
    programs: Option<(u64, &SkinPrograms)>,
    pose_edits: Option<PoseEdits<'_>>,
) -> Sample {
    let mut sample = evaluate_pose_impl(file, dir, objects, frame, std::iter::empty(), programs, pose_edits, true, true, None);
    super::eval::cache_geometry::stage(
        file,
        dir,
        stem,
        objects,
        frame,
        &mut sample.skins,
        &mut sample.cache_meshes,
        &mut sample.cache_warnings,
        programs.map(|(rev, programs)| (rev, programs.physics(file.evaluation()))), None,
    );
    sample
}

pub(super) fn evaluate_geometry_for(
    file: &Blend<'_>, dir: &Path, stem: Option<&std::ffi::OsStr>,
    objects: &[Object], frame: f32, owners: &HashSet<u64>, programs: Option<(u64, &SkinPrograms)>,
) -> Sample {
    // A demand read of one skin must not replace a program bound to all
    // users of the same armature.
    let mut sample = evaluate_pose_impl(file, dir, objects, frame, std::iter::empty(), None, None, true, false, Some(owners));
    super::eval::cache_geometry::stage(
        file, dir, stem, objects, frame, &mut sample.skins, &mut sample.cache_meshes,
        &mut sample.cache_warnings, programs.map(|(rev, programs)| (rev, programs.physics(file.evaluation()))),
        Some(owners),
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

/// Object constraints and bone parents need poses, not linked/render geometry.
pub(super) fn transform_poses(
    file: &Blend<'_>, dir: &Path, objects: &[Object], frame: f32,
) -> HashMap<u64, Pose> {
    evaluate_pose_impl(file, dir, objects, frame, std::iter::empty(), None, None, false, false, None).poses
}

/// [`evaluate_pose`] without binding or deforming any skin.
pub(super) fn evaluate_poses(
    file: &Blend<'_>,
    dir: &Path,
    objects: &[Object],
    frame: f32,
) -> Sample {
    evaluate_pose_impl(file, dir, objects, frame, std::iter::empty(), None, None, false, true, None)
}

pub(super) fn evaluate_pose_with_targets(
    file: &Blend<'_>,
    dir: &Path,
    objects: &[Object],
    frame: f32,
    extra_targets: impl Iterator<Item = u64>,
) -> Sample {
    evaluate_pose_impl(file, dir, objects, frame, extra_targets, None, None, true, true, None)
}

pub(super) fn surface_pose(file: &Blend<'_>, objects: &[Object], frame: f32) -> Sample {
    evaluate_pose_impl(file, Path::new("."), objects, frame, std::iter::empty(), None, None, true, false, None)
}

pub(super) fn node_pose(file: &Blend<'_>, dir: &Path, objects: &[Object], frame: f32, armature: u64) -> Option<Pose> {
    evaluate_pose_impl(file, dir, objects, frame, std::iter::once(armature), None, None, false, false, None)
        .poses.remove(&armature)
}

#[derive(Default)]
pub(super) struct SkinPrograms(
    std::sync::Mutex<PreparedSkins>,
    [std::sync::Mutex<super::eval::cache_geometry::LivePhysics>; 2],
);

impl SkinPrograms {
    pub(super) fn physics(&self, mode: ba_blend::scene::InstanceMode) -> &std::sync::Mutex<super::eval::cache_geometry::LivePhysics> {
        &self.1[usize::from(mode == ba_blend::scene::InstanceMode::Render)]
    }
}

#[derive(Default)]
struct PreparedSkins {
    entries: HashMap<u64, PreparedSkin>,
    units: usize,
}

/// What the retained skins were bound from. [`Rig::refresh_pose_binding`] reads
/// the armature object and every transform again.
#[derive(PartialEq, Eq)]
struct BindingRevision {
    armature: (u64, u64),
    meshes: Vec<(ba_scene_graph::H, u64, u64)>,
}

impl BindingRevision {
    fn read(file: &Blend<'_>, arm: &Object, users: &[&Object]) -> Option<Self> {
        let armature = (arm.data, file.id_revision(arm.data)?);
        let meshes = users.iter().map(|ob| {
            let data = file.get(ob.data).filter(|m| m.ty() == "Mesh" && m.ptr("key") == 0)?;
            Some((untransformed_digest(file, ob.old)?, data.old(), file.id_revision(data.old())?))
        }).collect::<Option<Vec<_>>>()?;
        Some(Self { armature, meshes })
    }
}

/// Digest of an object ID and the blocks it owns, without its own transform.
fn untransformed_digest(file: &Blend<'_>, old: u64) -> Option<ba_scene_graph::H> {
    let object = file.get(old)?;
    let mut bytes = object.bytes().to_vec();
    for name in ["loc", "dloc", "rot", "drot", "quat", "dquat", "rotAxis", "drotAxis",
        "rotAngle", "drotAngle", "scale", "dscale", "size", "dsize", "rotmode"]
    {
        if let Some(field) = object.field(name) {
            let start = field.offset() - object.offset();
            bytes.get_mut(start..start + field.bytes().len())?.fill(0);
        }
    }
    let mut hash = blake3::Hasher::new();
    super::hash_block(&mut hash, file.id_block_meta(old)?, &bytes);
    for (block, payload) in file.owned_data(old) {
        super::hash_block(&mut hash, block, payload);
    }
    Some(*hash.finalize().as_bytes())
}

struct SkinOutput {
    hash: Arc<OnceLock<ba_scene_graph::H>>,
    // Kept only until a snapshot publishes the BSG1 digest. A sample that
    // cannot use the row path may still compare against that preceding state.
    unhashed: Option<MeshArray<[f32; 3]>>,
}

fn skin_positions_hash(points: &[[f32; 3]]) -> ba_scene_graph::H {
    if cfg!(target_endian = "little") {
        ba_scene_graph::wire::slab_hash(13, 7, 12, points.len() as u64, bytemuck::cast_slice(points))
    } else {
        super::eval_plan::canonical_positions_hash(points)
    }
}

struct PreparedSkin {
    revision: u64,
    binding: Option<BindingRevision>,
    users: Vec<u64>,
    units: usize,
    player: AnimatedRig,
    output: Vec<Option<SkinOutput>>,
}

impl SkinPrograms {
    fn sample<T>(
        &self, file: &Blend<'_>, (revision, pose_edits): (u64, Option<PoseEdits<'_>>), arm: &Object, users: &[&Object], units: usize,
        charge_hit: impl FnOnce(), make: impl FnOnce() -> Result<AnimatedRig>,
        run: impl FnOnce(&mut AnimatedRig, Option<&mut Vec<Option<SkinOutput>>>) -> Result<T>,
    ) -> Result<T> {
        const LIMIT: usize = 2_000_000;
        let profile = std::env::var_os("BAKU_PROFILE_POSE").is_some().then(std::time::Instant::now);
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut binding = OnceCell::new();
        if let Some(entry) = cache.entries.get_mut(&arm.old)
            && entry.users.iter().copied().eq(users.iter().map(|o| o.old))
        {
            let local_pose = pose_edits.is_some_and(|(base, edits)| {
                base == entry.revision && file.get(arm.old).is_some_and(|owner| {
                    let channels = edits.get(&arm.old).into_iter().flatten().copied();
                    entry.player.rig_mut().refresh_local_pose(owner, channels).is_ok_and(|reused| reused)
                })
            });
            let reusable = entry.revision == revision || local_pose || (entry.binding.is_some()
                && entry.binding == *binding.get_or_init(|| BindingRevision::read(file, arm, users))
                && {
                    let names: Vec<_> = users.iter().map(|ob| ob.name.as_str()).collect();
                    entry.player.rig_mut().refresh_pose_binding(file, &arm.name, &names).is_ok()
                });
            if reusable {
                if let Some(start) = profile {
                    eprintln!("pose profile: reuse rig binding {:.3} ms", start.elapsed().as_secs_f64()*1000.);
                }
                entry.revision = revision;
                charge_hit();
                let result = run(&mut entry.player, Some(&mut entry.output));
                if result.is_err() { entry.output.clear(); }
                return result;
            }
        }
        if let Some(old) = cache.entries.remove(&arm.old) {
            cache.units -= old.units;
        }
        if cache.units > LIMIT.saturating_sub(units) || cache.entries.len() >= 4096 {
            cache.units = 0;
            cache.entries.clear();
        }
        let mut player = make()?;
        if let Some(start) = profile {
            eprintln!("pose profile: prepare rig binding {:.3} ms", start.elapsed().as_secs_f64()*1000.);
        }
        let mut output = Vec::new();
        let result = run(&mut player, Some(&mut output))?;
        if player.rig().skins().len() == users.len() {
            cache.units += units;
            cache.entries.insert(arm.old, PreparedSkin {
                revision,
                binding: binding.take().unwrap_or_else(|| BindingRevision::read(file, arm, users)),
                users: users.iter().map(|o| o.old).collect(),
                units,
                player,
                output,
            });
        }
        Ok(result)
    }
}

/// Whether a bone of armature object `arm` scales group weights by its envelope.
fn envelope_multiplies(file: &Blend<'_>, objects: &[Object], arm: u64) -> bool {
    objects.iter().find(|object| object.old == arm)
        .and_then(|object| file.armature(object.data))
        .is_some_and(|armature| armature.bones.iter().any(|b| b.flag & ba_anim::rig::MULT_VG_ENV != 0))
}

fn evaluate_pose_impl(
    file: &Blend<'_>,
    dir: &Path,
    objects: &[Object],
    frame: f32,
    extra_targets: impl Iterator<Item = u64>,
    programs: Option<(u64, &SkinPrograms)>,
    pose_edits: Option<PoseEdits<'_>>,
    skins: bool,
    collect_geometry: bool,
    geometry_owners: Option<&HashSet<u64>>,
) -> Sample {
    let mut sample = Sample::default();
    if collect_geometry {
        super::eval::nonmesh::collect(file, objects, &mut sample.linked,Some(dir));
    }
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
            || geometry_owners.is_some_and(|owners| !owners.contains(&o.old))
            || first.kind != "ARMATURE"
            || active().filter(|m| m.kind == "ARMATURE").count() != 1
        {
            continue;
        }
        if let Some(target) = first.target
            && let Some(flags) = file.get(first.old).map(|m| m.int("deformflag"))
            && flags & 3 != 0
            // A bound palette fixes its weights, but envelope factors follow
            // the shape-keyed points: those meshes deform in the modifier stack.
            && !(file.get(o.data).is_some_and(|data| data.ty() == "Mesh" && data.ptr("key") != 0)
                && (flags & 2 != 0 || envelope_multiplies(file, objects, target)))
        {
            groups.entry(target).or_default().push(o);
        }
    }
    if groups.is_empty() || !frame.is_finite() {
        return sample;
    }
    let needed: Vec<u64> = groups.keys().copied().collect();
    let sampled_bones = frame_data::sample_bones_for(file, &needed, frame);
    let by_old: HashMap<_, _> = objects.iter().map(|o| (o.old, o)).collect();
    let linked = file.ids("ID").next().and_then(|_| resolve_file_libraries(file, dir));
    let programs = programs.filter(|_| file.libraries().next().is_none());
    let unique = |o: &Object| !o.name.is_empty()
        && objects.iter().filter(|candidate| candidate.name == o.name).count() == 1;
    let engine = Engine::cpu();
    // Rig::read materializes a separate basis and key deltas per skinned
    // object, even for linked users of one cage. Account before binding.
    let remaining = std::cell::Cell::new(usize::MAX);
    for (id, users) in groups {
        let Some(&arm) = by_old.get(&id) else {
            continue;
        };
        if arm.ty != ObjectType::Armature {
            continue;
        }
        let cost = users.iter().try_fold(0usize, |sum, o| {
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
        let bind = |meshes: &[&Object]| {
            if let Some((graph, files)) = &linked
                && std::iter::once(arm).chain(meshes.iter().copied())
                    .any(|o| file.get(o.data).is_some_and(|data| data.ty() == "ID"))
            {
                ensure!(unique(arm) && meshes.iter().all(|o| unique(o)), "ambiguous unresolved rig");
                let names: Vec<_> = meshes.iter().map(|o| o.name.as_str()).collect();
                Rig::read_linked(graph, files, &arm.name, &names)
            } else {
                let addresses: Vec<_> = meshes.iter().map(|o| o.old).collect();
                Rig::read_objects(file, arm.old, &addresses)
            }
        };
        // An unsupported skin must not suppress pose evaluation for
        // bone-parented leaf objects.
        let make = || {
            let skinned = cost.and_then(|n| remaining.get().checked_sub(n)).and_then(|left| {
                let rig = bind(&users).ok()?;
                remaining.set(left);
                Some(rig)
            });
            AnimatedRig::prepare_positions(&engine, skinned.map_or_else(|| bind(&[]), Ok)?)
        };
        let run = |player: &mut AnimatedRig, mut output: Option<&mut Vec<Option<SkinOutput>>>| {
            if programs.is_some() && linked.is_none() {
                player.rig_mut().refresh_saved_frame(file);
            }
            let world = |old| by_old.get(&old).map(|o| Mat4::from_cols_array_2d(&o.matrix_world));
            let mut trace = std::env::var_os("BAKU_PROFILE_POSE").is_some().then(std::time::Instant::now);
            let mut elapsed = |phase: &str| {
                if let Some(start) = &mut trace {
                    let end = std::time::Instant::now();
                    eprintln!("pose profile: {phase} {:.3} ms", (end - *start).as_secs_f64() * 1000.);
                    *start = end;
                }
            };
            let pose = evaluate_rig_in(file, dir, player.rig(), arm.old, frame, &world, &sample.poses)?;
            elapsed("bone matrices");
            if let Some(output) = &mut output {
                for last in output.iter_mut().flatten() {
                    if last.hash.get().is_some() {
                        last.unhashed = None;
                    }
                }
            }
            let (mut pose, positions) = player.deform_positions(pose)?;
            elapsed("linear blend skinning");
            let fallback = (!sampled_bones.contains_key(&arm.old)).then(|| stored_bone_override(file, arm.old)).flatten();
            if let Some(overrides) = sampled_bones.get(&arm.old).map(AsRef::as_ref).or(fallback.as_ref()) {
                apply_bone_overrides(player.rig(), &mut pose, overrides);
            }
            let described = describe_pose(player.rig(), &pose, !skins && !collect_geometry)?;
            if let Some(out) = &mut output { out.resize_with(positions.len(), || None); }
            let finite = |rows: &[[f32; 3]]| rows.iter().flatten().all(|p| p.is_finite());
            let points: Vec<_> = positions.into_iter().enumerate().map(|(i, points)| {
                let Some(out) = output.as_deref_mut().map(|out| &mut out[i]) else {
                    return finite(&points).then_some((points, None));
                };
                let previous = out.take();
                let ranges = player.changed_positions(i);
                let delta = if let (Some(previous), Some(ranges)) = (previous, ranges) {
                    if !ranges.iter().all(|r| finite(&points[r.clone()])) { return None; }
                    let current = if ranges.is_empty() { previous.hash.clone() } else { Arc::default() };
                    Some(SkinDelta { previous, current, ranges: ranges.to_vec() })
                } else {
                    if !finite(&points) { return None; }
                    None
                };
                let hash = delta.as_ref().map_or_else(Arc::default, |delta| delta.current.clone());
                *out = Some(SkinOutput { hash, unhashed: Some(points.clone()) });
                Some((points, delta))
            }).collect();
            elapsed("collect skin position rows");
            Ok((described, pose.warnings, points))
        };
        let result = if let (Some((revision, cache)), Some(units)) = (programs, cost) {
            // Reserve the same budget on hits as on freshly prepared skins.
            if let Some(left) = remaining.get().checked_sub(units) {
                cache.sample(file, (revision, pose_edits), arm, &users, units, || remaining.set(left), make, run)
            } else {
                make().and_then(|mut player| run(&mut player, None))
            }
        } else {
            make().and_then(|mut player| run(&mut player, None))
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
            let Some((mut points, mut delta)) = points else { continue };
            // Lattices that follow this rig deform with its evaluated pose.
            // A skin that cannot go through all of them is not published.
            let mut lattices = super::eval::lattice_geometry::following(file, user).peekable();
            if lattices.peek().is_some() {
                delta = None;
                let world = |old: u64| {
                    by_old
                        .get(&old)
                        .map(|o| Mat4::from_cols_array_2d(&o.matrix_world))
                };
                let cage = file.mesh(user.data).ok();
                let deformed = cage.is_some_and(|cage| {
                    lattices.all(|m| {
                        let Some(deformed) = super::eval::lattice_geometry::posed(
                            file,
                            user,
                            m.old,
                            &cage,
                            &points,
                            (id, &sample.poses[&id]),
                            world,
                        ) else { return false; };
                        points = deformed.into();
                        true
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
            if let Some(delta) = delta { sample.skin_deltas.insert(user.old, delta); }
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
        return Ok(mesh.positions.to_vec());
    }
    let sources = ba_anim::rig::WeightSources::from_deformflag(raw.int("deformflag"));
    let target = modifier
        .target
        .context("armature modifier without target")?;
    let objects: Vec<Object> = if nodes.objects.is_empty() {
        file.objects().collect()
    } else {
        nodes.objects.to_vec()
    };
    let arm = objects
        .iter()
        .find(|o| o.old == target && o.ty == ObjectType::Armature)
        .context("missing armature")?;
    ensure!(
        file.get(arm.old).is_some_and(|v| v.ptr("id.lib") == 0),
        "linked rig"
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

    let skinned = [object.old];
    let rig = Rig::read_objects(file, arm.old, if bind_mesh { &skinned } else { &[] })?;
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
    let world = |old| nodes.worlds.get(&old).copied()
        .or_else(|| file.object_world(old).map(|m| Mat4::from_cols_array_2d(&m)));
    let to_armature = world(arm.old)
        .zip(world(object.old))
        .map(|(arm_w, obj_w)| arm_w.inverse() * obj_w)
        .filter(|m| m.is_finite());
    let weights = if bind_mesh && to_armature.is_none() {
        rig.bind_weights(0, &mesh.vertex_groups, &mesh.weights, &positions, sources)?
    } else {
        ensure!(bind_mesh || !rig.segmented(), "segmented bones bind through the stored mesh");
        let space = to_armature.context("missing armature bind transform")?;
        rig.bind_deform_weights(space, &mesh.vertex_groups, &mesh.weights, &positions, sources)?
    };
    let pose = evaluate_rig_in(file, nodes.simzone_dir.unwrap_or(Path::new(".")), &rig, arm.old, frame, &world, nodes.poses)?;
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

    let engine = Engine::cpu();
    // Skinning moves points alone; faces only feed normals, so a caller may
    // leave them out.
    let topology = Topology {
        indices: mesh.corner_verts.iter().map(|&i| i as u32).collect(),
        face_offsets: if mesh.corner_verts.is_empty() {
            vec![0]
        } else {
            mesh.face_offsets.iter().map(|&i| i as u32).collect()
        },
    };
    let cage = Cage::new(&engine, &positions, topology, &[])?;
    let armature = Armature {
        bones: vec![Mat4::IDENTITY; rig.palette_rest().len()],
        weights,
        dual_quaternion: raw.int("deformflag") & 4 != 0,
    };
    let mut program = armature.prepare_deform(&engine, &cage, &[])?;
    program.bind_rest(rig.palette_rest().iter().copied());
    let deformed = program.run_in_space(&engine, palette, &[], to_armature, to_mesh)?;
    let points = deformed.positions.cpu()?;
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
