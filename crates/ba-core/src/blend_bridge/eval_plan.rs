//! Per-object, per-datablock static vs dynamic dependency classification and
//! incremental frame evaluation for [`super::EvalCache`].
//!
//! Built once per authored scene mutation revision. Any datablock with F-curves,
//! NLA strips, drivers, animated parents, constraints, armature skinning, shape
//! keys, time-dependent modifiers, animated modifier targets, or animated shader
//! inputs is classified dynamic (transitively via fixed-point closure). Every
//! remaining frame-invariant object, mesh, material, light, camera, and world
//! reuses its evaluated BSG1 slabs across `frame_set` calls without re-decoding,
//! re-evaluating, cloning, or re-hashing.

use super::{
    CachedLower, ParentCage, PreviewPolygonMap, PreviewTopology, animation, background, camera, constraints,
    camera_focus_target, eval, generated, geometry, key, lower_light_with_context, matrix, mesh_key_animated,
    modifier_targets, object_color_property, rigs, shapes, source_scene, surface, time_modifier,
    parent_vertex, triangle_parent_matrix, vertex_parent_objects, visibility, world_transform,
};
use anyhow::{Context, Result};
use ba_blend::{
    Blend, Value,
    mesh::{Mesh as BlendMesh, MeshDomain},
    scene::{Object, ObjectType},
};
use ba_scene_graph::{
    self as graph, Entity, H, Id, MaterialGraph, MeshDeformPatch, RenderSettings, Scene, Snapshot, SnapshotPatch,
    wire,
};
use glam::{Mat4, Vec3};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

pub(super) struct CachedDynMesh {
    pub base_mesh: Arc<BlendMesh>,
    pub prepared_shapes: Option<shapes::PreparedShapes>,
    /// Triangles of the smooth base mesh `topo` is built for.
    base_indices: Option<graph::MeshArray<[u32; 3]>>,
    topo: std::sync::OnceLock<Option<geometry::DeformTopologyCache>>,
    pub default_color: Option<String>,
    pub base_indices_hash: H,
}

impl CachedDynMesh {
    /// Built by the first frame that deforms the mesh: opening a file needs none.
    fn deform_topo(&self) -> Option<&geometry::DeformTopologyCache> {
        self.topo.get_or_init(|| {
            geometry::DeformTopologyCache::build(&self.base_mesh, self.base_indices.clone()?)
        }).as_ref()
    }
}

#[derive(Clone)]
pub(super) enum CachedStagedAttrKind {
    StaticPoint {
        raw_bytes: Arc<Vec<u8>>,
        expected_verts: usize,
    },
    StaticCornerOrFace {
        domain: MeshDomain,
        values: Arc<Vec<[f32; 4]>>,
        cached_raw_bytes: Arc<Vec<u8>>,
        cached_indices_hash: H,
    },
    StaticUv {
        #[allow(dead_code)]
        uv_name: String,
        cached_raw_bytes: Arc<Vec<u8>>,
        cached_indices_hash: H,
    },
    Pointiness,
}

#[derive(Clone)]
pub(super) struct CachedStagedAttr {
    pub label: String,
    pub kind: CachedStagedAttrKind,
}

#[derive(Clone)]
pub(super) struct DynStagedAttrEntry {
    pub entity_id: Id,
    pub geom_id: Id,
    pub mesh_old: u64,
    pub attrs: Vec<CachedStagedAttr>,
}

#[derive(Clone)]
pub(super) struct PlainObjects {
    pub collections: HashSet<u64>,
    pub links: HashMap<u64, usize>,
    pub parents: HashMap<u64, u64>,
    pub children: HashMap<u64, HashSet<u64>>,
    pub camera_targets: HashSet<u64>,
    pub light_data: HashMap<u64, u64>,
    pub light_settings: Option<surface::light_settings::LocalRecords>,
    pub render_order: Option<Id>,
    /// The view layer whose base list is the render order, when the order
    /// asset holds exactly those bases. Base events then update it directly.
    pub order_layer: Option<u64>,
}

/// Classified dependency graph for one authored revision of a `.blend` document.
#[derive(Clone)]
pub(super) struct DependencyPlan {
    /// Whether this authored revision is eligible for incremental frame-only
    /// snapshot patching.
    pub can_incremental: bool,
    /// Local pose transforms can be resampled without rebuilding topology or reading files.
    pub can_pose_incremental: bool,
    /// Disk-affecting features that require an explicit refresh even when
    /// the current engine has not changed an authored block or frame.
    pub path_dependent: bool,
    /// Authored transforms that affect only their own entity in a scene with
    /// no disk-backed evaluation inputs. Empty when that proof is unavailable.
    pub isolated_transforms: HashSet<u64>,
    pub plain_objects: Option<PlainObjects>,
    /// Without derived geometry, a mesh row can be patched without a reverse scan.
    pub all_plain_meshes: bool,
    pub geometry_users: HashMap<Id, usize>,
    /// Object geometry consumed by another object, including collection operands.
    pub geometry_targets: HashSet<u64>,
    pub has_object_slot_overrides: bool,
    pub isolated_materials: bool,
    /// Local cages can be validated before any render attribute staging.
    pub can_validate_mesh_rows: bool,
    /// Active scene block address.
    pub scene_old: u64,
    /// Active world datablock address (authored on Scene).
    pub world_old: u64,
    /// Active scene object membership (from view layers / master collection).
    pub membership: Option<HashSet<u64>>,
    /// Visibility contributed by the view layer, independent of the playhead.
    layers: Option<animation::layer_geometry::Visibility>,
    /// Objects whose world transform, visibility, or pose may vary with frame.
    pub dyn_xform_obs: HashSet<u64>,
    /// Objects whose evaluated mesh geometry may vary with frame.
    pub dyn_geom_obs: HashSet<u64>,
    /// Material datablocks (`MA`) whose channels, node tree, groups, or TexCoord vary with frame.
    pub dyn_materials: HashSet<u64>,
    /// Per-dynamic-material skip metadata: `(tex_coord_target_obs, can_skip_by_digest)`.
    pub dyn_mat_meta: HashMap<u64, (Vec<u64>, bool)>,
    /// Last frame's sampled-channel + texcoord-world digest per dynamic material.
    pub last_mat_digests: HashMap<u64, [u8; 32]>,
    /// Asset IDs emitted per dynamic material (preserved when that material is skipped unchanged).
    pub dyn_mat_assets: HashMap<u64, Vec<Id>>,
    /// Light objects (`OB` of type Light) whose transform, visibility, or `LA` data vary with frame.
    pub dyn_light_obs: HashSet<u64>,
    /// Camera objects (`OB` of type Camera) whose transform, `CA` data, or DOF target vary with frame.
    pub dyn_camera_obs: HashSet<u64>,
    /// Cameras that have constraints (require `BACAM001` tracking if active).
    pub cameras_with_constraints: HashSet<u64>,
    /// Whether the active World varies with frame.
    pub world_dynamic: bool,
    /// Transitive closure of all objects needed when evaluating dynamic transforms,
    /// constraints, rigs, vertex parents, and modifier targets.
    pub dyn_closure_obs: Vec<u64>,
    /// Pre-decoded base `Object`s for `dyn_closure_obs` plus whether each carries drivers.
    pub dyn_base_objects: Vec<(Object, bool)>,
    /// Whether any object in `dyn_closure_obs` uses constraints, armatures, or vertex/bone parenting.
    pub dyn_has_constraints_or_rigs: bool,
    /// Static transforms available to frame-varying consumers, when present.
    pub static_worlds: Option<HashMap<u64, Mat4>>,
    /// Asset IDs owned exclusively by static materials/world/lights/settings (never removed on dynamic updates).
    pub static_asset_ids: HashSet<Id>,
    /// Asset IDs emitted by dynamic materials/world/lights on the previous frame (replaced on next frame).
    pub dyn_asset_ids: Vec<Id>,
    /// Dynamic `BAATTR02` asset IDs emitted on the previous frame (replaced on next frame).
    pub dyn_baattr_ids: Vec<Id>,
    /// Last `BACYC001` settings asset (refreshed cheaply if `denoising_use_gpu` etc. toggles).
    pub last_bacyc_asset: Option<(Id, Vec<u8>)>,
    /// Map of `(code_pair, id_old)` for all IDs (OB/CA/LA/MA/WO/NT) that have `adt != 0`
    /// or an embedded nodetree with `adt != 0`, used to accelerate `compute_channel_patches`.
    pub adt_owners: Vec<([u8; 2], u64)>,
    /// Pre-decoded actions and F-modifier stacks shared across frames of this `plan_rev`.
    pub cached_actions: Arc<Vec<ba_blend::rig::Action>>,
    pub cached_stacks: Arc<ba_anim::fmodifier::Stacks>,
    /// Cached base meshes, prepared shape keys, and CSR normal/triangulation caches for dynamic meshes.
    pub dyn_mesh_cache: Arc<HashMap<u64, CachedDynMesh>>,
    /// Pre-extracted staged shader attributes (`BAATTR02`) for dynamic geometry objects.
    pub dyn_staged_attrs: Vec<DynStagedAttrEntry>,
    /// For dynamic materials that had generic attributes rewritten to `.cycles.attr.*`,
    /// the set of raw generic attribute names that must stay rewritten after re-lowering.
    pub mat_staged_generic_names: HashMap<u64, BTreeSet<String>>,
    /// For dynamic materials that had active UV attribute nodes rewritten to `texture_coordinate`,
    /// the set of `.cycles.uv.*` labels that were promoted to active UV.
    pub mat_active_uv_labels: HashMap<u64, BTreeSet<String>>,
}

fn value_has_adt(v: Value<'_>) -> bool {
    v.field("adt").is_some() && v.ptr("adt") != 0
}

fn id_or_nodetree_has_adt(v: Value<'_>) -> bool {
    if value_has_adt(v) {
        return true;
    }
    v.follow("nodetree")
        .filter(|t| t.ty() == "bNodeTree")
        .is_some_and(value_has_adt)
}

/// Collect all `NT` node-group addresses transitively referenced by `tree`.
fn referenced_node_groups(blend: &Blend<'_>, tree: Value<'_>, out: &mut HashSet<u64>) {
    let mut stack = vec![tree];
    let mut seen_trees = HashSet::new();
    seen_trees.insert(tree.old());
    while let Some(cur) = stack.pop() {
        for node in cur.list("nodes") {
            let group_ptr = node.ptr("id");
            if group_ptr == 0 {
                continue;
            }
            if let Some(target) = blend.get(group_ptr)
                && target.ty() == "bNodeTree"
            {
                out.insert(group_ptr);
                if seen_trees.insert(group_ptr) {
                    stack.push(target);
                }
            }
        }
    }
}

/// Check if a node tree (or any referenced node group) has a `ShaderNodeTexCoord`
/// referencing an object, returning all referenced object pointers (and `true` if
/// an unresolved name reference exists, which we treat conservatively as dynamic).
fn tree_tex_coord_targets(
    blend: &Blend<'_>,
    tree: &ba_blend::material::NodeTree,
    out_obs: &mut Vec<u64>,
) -> bool {
    let mut unknown = false;
    for coord in tree.nodes_of("ShaderNodeTexCoord") {
        if coord.custom1 != 0 {
            continue;
        }
        if coord.id != 0 {
            out_obs.push(coord.id);
        } else if coord.tex_coord().is_some_and(|c| {
            !c.from_instancer
                && c.object_name
                    .as_deref()
                    .is_some_and(|name| !name.is_empty())
        }) {
            unknown = true;
        }
    }
    for group in tree.nodes_of("ShaderNodeGroup") {
        if group.id != 0
            && let Some(val) = blend.get(group.id).filter(|v| v.ty() == "bNodeTree")
        {
            let sub = ba_blend::material::NodeTree::from_value(val);
            unknown |= tree_tex_coord_targets(blend, &sub, out_obs);
        }
    }
    unknown
}

/// Check whether a material graph uses shader-level attributes staged by
/// `shader_attributes::stage_evaluated` (`.cycles.uv.*`, `.cycles.pointiness`,
/// `.cycles.attr.*`, `.cycles.obj.*`, `.cycles.inst.*`).
#[allow(dead_code)]
fn material_uses_staged_attributes(graph: &MaterialGraph) -> bool {
    graph.nodes.values().any(|node| {
        node.ty == "attribute"
            && matches!(
                node.params.get("attribute"),
                Some(graph::shader::Value::Str(name))
                    if name.starts_with(".cycles.")
            )
    })
}

/// Collect constraint target object addresses (both object-level and pose-bone constraints).
fn object_constraint_targets(raw: Value<'_>, scene:Option<Value<'_>>, out: &mut Vec<u64>) {
    if raw.ptr("constraints.first") != 0 {
        for con in raw.list("constraints") {
            out.extend(Some(con.ptr("space_object")).filter(|p| *p != 0));
            if let Some(data) = con.follow("data") {
                if matches!(con.int("type"),26|28){
                    out.extend(super::motion_tracking::targets(data,scene).into_iter().filter(|&p|p!=0));
                }
                for field in ["tar", "target"] {
                    let p = data.ptr(field);
                    if p != 0 {
                        out.push(p);
                    }
                }
                for sub in data.list("targets") {
                    let p = sub.ptr("tar");
                    if p != 0 {
                        out.push(p);
                    }
                }
            }
        }
    }
    if let Some(pose) = raw.follow("pose") {
        for chan in pose.list("chanbase") {
            if chan.ptr("constraints.first") == 0 {
                continue;
            }
            for con in chan.list("constraints") {
                out.extend(Some(con.ptr("space_object")).filter(|p| *p != 0));
                if let Some(data) = con.follow("data") {
                    for field in ["tar", "poletar", "target"] {
                        let p = data.ptr(field);
                        if p != 0 {
                            out.push(p);
                        }
                    }
                    for sub in data.list("targets") {
                        let p = sub.ptr("tar");
                        if p != 0 {
                            out.push(p);
                        }
                    }
                }
            }
        }
    }
}

/// Collect objects inside a Collection (recursively) for modifiers like Boolean with collection operand.
fn collect_collection_objects(blend: &Blend<'_>, coll_old: u64, out: &mut Vec<u64>, seen: &mut HashSet<u64>) {
    if coll_old == 0 || !seen.insert(coll_old) {
        return;
    }
    let Some(coll) = blend.get(coll_old).filter(|v| v.ty() == "Collection") else {
        return;
    };
    for item in coll.list("gobject") {
        let ob = item.ptr("ob");
        if ob != 0 {
            out.push(ob);
        }
    }
    for child in coll.list("children") {
        let sub = child.ptr("collection");
        if sub != 0 {
            collect_collection_objects(blend, sub, out, seen);
        }
    }
}

/// Extended modifier target extraction including Boolean collection operands.
fn all_modifier_targets(blend: &Blend<'_>, o: &Object) -> Vec<u64> {
    let mut targets = modifier_targets(blend, o);
    let mut seen_colls = HashSet::new();
    for m in &o.modifiers {
        if let Some(raw) = blend.get(m.old) {
            let coll = raw.ptr("collection");
            if coll != 0 {
                collect_collection_objects(blend, coll, &mut targets, &mut seen_colls);
            }
        }
    }
    targets.sort_unstable();
    targets.dedup();
    targets
}

/// Shared, ordered action inputs for sampling and dependency classification.
#[derive(Clone)]
pub(crate) struct ActionInputs {
    pub actions: Arc<Vec<ba_blend::rig::Action>>,
    pub stacks: Arc<ba_anim::fmodifier::Stacks>,
}

impl ActionInputs {
    pub(super) fn read(blend: &Blend<'_>) -> Self {
        let mut actions: Vec<_> = blend.actions().collect();
        actions.sort_unstable_by_key(|a| a.old);
        let stacks = ba_anim::fmodifier::stacks(blend, &actions);
        Self { actions: Arc::new(actions), stacks: Arc::new(stacks) }
    }
}

/// The last decoded actions, with the revision of every action ID they came from.
#[derive(Default)]
pub(super) struct ActionCache(std::sync::Mutex<Option<(Vec<(u64, u64)>, ActionInputs)>>);

impl ActionCache {
    pub(super) fn read(&self, blend: &Blend<'_>) -> ActionInputs {
        let revisions: Option<Vec<_>> = blend.ids("AC")
            .map(|id| Some((id.old(), blend.id_revision(id.old())?))).collect();
        let Some(revisions) = revisions else { return ActionInputs::read(blend); };
        let mut last = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some((_, inputs)) = last.as_ref().filter(|(read, _)| *read == revisions) {
            return inputs.clone();
        }
        let inputs = ActionInputs::read(blend);
        *last = Some((revisions, inputs.clone()));
        inputs
    }
}

pub(super) fn remember_dynamic_pose(plan: &mut DependencyPlan, object: Object, animated: bool) {
    if animated {
        plan.dyn_xform_obs.insert(object.old);
    }
    if let Some((base, _)) = plan.dyn_base_objects.iter_mut().find(|(base, _)| base.old == object.old) {
        *base = object;
    } else {
        plan.dyn_closure_obs.push(object.old);
        plan.dyn_base_objects.push((object, false));
    }
}

fn single_undriven_action(raw: Value<'_>) -> Option<u64> {
    let data = ba_anim::action::anim_data(raw)?;
    (data.action != 0 && data.tracks.is_empty()
        && raw.follow("adt").is_none_or(|adt| adt.ptr("drivers.first") == 0)).then_some(data.action)
}

pub(super) fn transform_action(blend: &Blend<'_>, raw: Value<'_>, inputs: &[ba_blend::rig::Action]) -> Option<u64> {
    let id = single_undriven_action(raw)?;
    let act = inputs.binary_search_by_key(&id, |a| a.old).ok().map(|i| &inputs[i])?;
    (blend.get(act.old).is_some() && act.all_fcurves().all(|curve| {
        crate::dom::eval::is_transform_animation_path(curve.path())
    })).then_some(id)
}

impl DependencyPlan {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn analyze(
        blend: &Blend<'_>,
        objects: &[Object],
        worlds: &HashMap<u64, Mat4>,
        scene: &Scene,
        authored_materials: &[ba_blend::material::Material],
        membership: Option<HashSet<u64>>,
        namespace: Id,
        inputs: ActionInputs,
    ) -> Self {
        let source = source_scene(blend);
        let scene_old = source.map_or(0, |s| s.old());
        let active_camera_old = source.map_or(0, |s| s.ptr("camera"));
        let world_old = source.map_or(0, |s| s.ptr("world"));

        let ActionInputs { actions: cached_actions, stacks: cached_stacks } = inputs;

        // Collect ONLY IDs with `adt` that can actually emit channel patches!
        // Object transforms are sampled separately; only patched channels need a payload edit.
        // skipping the ~99% of animated objects with pure transform F-curves eliminates
        // hundreds of redundant per-frame SDNA action scans.
        let mut patching_actions = HashSet::new();
        let mut transform_actions = HashSet::new();
        for action in cached_actions.iter() {
            let mut transform_only = true;
            let mut patches = false;
            for curve in action.all_fcurves() {
                transform_only &= crate::dom::eval::is_transform_animation_path(curve.path());
                patches |= crate::dom::eval::needs_object_patch(curve.path());
                if patches && !transform_only { break; }
            }
            if patches { patching_actions.insert(action.old); }
            if transform_only { transform_actions.insert(action.old); }
        }
        let transform_only = |raw| single_undriven_action(raw).is_some_and(|id| transform_actions.contains(&id));
        let mut adt_owners = Vec::new();
        for (code_str, pair) in [
            ("SC", *b"SC"),
            ("OB", *b"OB"),
            ("CA", *b"CA"),
            ("LA", *b"LA"),
            ("MA", *b"MA"),
            ("WO", *b"WO"),
            ("NT", *b"NT"),
        ] {
            for id in blend.ids(code_str) {
                if !id_or_nodetree_has_adt(id) {
                    continue;
                }
                if pair == *b"OB" {
                    let has_drivers = id
                        .follow("adt")
                        .is_some_and(|a| a.ptr("drivers.first") != 0);
                    let has_vis = ba_anim::action::anim_data(id).is_some_and(|d| {
                        !d.tracks.is_empty() || patching_actions.contains(&d.action)
                    });
                    if !has_drivers && !has_vis {
                        continue;
                    }
                }
                adt_owners.push((pair, id.old()));
            }
        }

        let patched_objects: HashSet<_> = adt_owners.iter()
            .filter_map(|&(kind, owner)| (kind == *b"OB").then_some(owner))
            .collect();

        // Check global features that require full `lower_impl`.
        let has_motion_blur = source.is_some_and(|sc| {
            sc.field("r")
                .is_some_and(|r| r.int("mode") & (1 << 14) != 0)
        });
        let has_linked_libs = blend.libraries().next().is_some();
        let has_volumes = blend.ids("VO").next().is_some();
        let has_scene_adt = source.is_some_and(value_has_adt);
        let has_collection_instances = objects.iter().any(Object::is_collection_instance);
        let has_particles = objects.iter().any(|o| {
            o.modifiers.iter().any(|m| {
                matches!(
                    m.kind.as_str(),
                    "PARTICLE_SYSTEM"
                        | "OCEAN"
                        | "MESH_SEQUENCE_CACHE"
                        | "MESH_CACHE"
                        | "CLOTH"
                        | "SOFT_BODY"
                        | "SOFTBODY"
                        | "FLUID"
                        | "FLUID_SIM"
                        | "DYNAMIC_PAINT"
                )
            })
        });
        let has_image_sequences = blend
            .ids("IM")
            .any(|img| matches!(img.int("source"), 2 | 3));
        let has_nonmesh_special = objects.iter().any(|o| {
            matches!(
                o.ty,
                ObjectType::Curve
                    | ObjectType::Font
                    | ObjectType::Curves
                    | ObjectType::PointCloud
                    | ObjectType::Metaball
                    | ObjectType::GreasePencil
            )
        });

        let pose_inputs_local = objects.iter().any(|o| o.ty == ObjectType::Armature)
            && !has_linked_libs && !has_particles && !has_nonmesh_special
            && !super::polygon_path_dependent(blend)
            && !blend.ids("OB").any(|object| object.follow("pose").is_some_and(|pose|
                pose.list("chanbase").any(|channel| channel.ptr("constraints.first") != 0)));

        let mut dyn_xform_obs = HashSet::<u64>::new();
        let mut dyn_geom_obs = HashSet::<u64>::new();
        let mut dyn_meshes = HashSet::<u64>::new();

        // 1) Seed dynamic meshes (animated shape keys or mesh-level adt).
        for me in blend.ids("ME") {
            let old = me.old();
            if value_has_adt(me) || mesh_key_animated(blend, old) {
                dyn_meshes.insert(old);
            }
        }

        // Map object address -> Object, constraints, modifier targets.
        let mut by_old: HashMap<u64, &Object> = HashMap::with_capacity(objects.len());
        let mut con_targets: HashMap<u64, Vec<u64>> = HashMap::new();
        let mut mod_targets: HashMap<u64, Vec<u64>> = HashMap::new();
        let mut parent_info: HashMap<u64, (u64, i64)> = HashMap::new();

        for o in objects {
            by_old.insert(o.old, o);
            let raw = blend.get(o.old);
            let ob_has_adt = raw.is_some_and(value_has_adt);
            let data_has_adt = o.data != 0 && blend.get(o.data).is_some_and(value_has_adt);

            if ob_has_adt || (o.ty == ObjectType::Armature && (data_has_adt || pose_inputs_local)) {
                dyn_xform_obs.insert(o.old);
            }
            if let Some(raw) = raw {
                crate::dom::eval::visit_foreign_modifier_targets(raw, Some(&cached_actions), |target| {
                    dyn_geom_obs.insert(target);
                });
                let p = raw.ptr("parent");
                if p != 0 {
                    parent_info.insert(o.old, (p, raw.int("partype") & 15));
                }
                let time_constraint = raw.ptr("constraints.first") != 0
                    && raw.list("constraints").any(|constraint| matches!(constraint.int("type"),26..=29));
                if time_constraint {
                    dyn_xform_obs.insert(o.old);
                }
                let mut ct = Vec::new();
                object_constraint_targets(raw, source, &mut ct);
                if time_constraint || !ct.is_empty() {
                    ct.sort_unstable();
                    ct.dedup();
                    con_targets.insert(o.old, ct);
                }
            }

            if o.ty == ObjectType::Mesh {
                let orig_data = raw.map_or(o.data, |v| v.ptr("data"));
                if dyn_meshes.contains(&orig_data) || dyn_meshes.contains(&o.data) {
                    dyn_geom_obs.insert(o.old);
                }
                if o.modifiers.iter().any(|m| time_modifier(&m.kind)) {
                    dyn_geom_obs.insert(o.old);
                }
                if !o.modifiers.is_empty()
                    && (patched_objects.contains(&o.old)
                        || (ob_has_adt && (!raw.is_some_and(transform_only)
                            || !super::eval::evaluated_geometry_cache::transform_independent(blend, o))))
                {
                    dyn_geom_obs.insert(o.old);
                }
                let mt = all_modifier_targets(blend, o);
                if !mt.is_empty() {
                    mod_targets.insert(o.old, mt);
                }
            }
        }

        // 2) Fixed-point transitive closure over parents, constraints, and modifier targets.
        loop {
            let mut changed = false;
            for o in objects {
                // Parent propagation (normal, bone, vertex).
                if let Some(&(parent, partype)) = parent_info.get(&o.old) {
                    let parent_moves = dyn_xform_obs.contains(&parent)
                        || (matches!(partype, 5 | 6) && dyn_geom_obs.contains(&parent));
                    if parent_moves {
                        changed |= dyn_xform_obs.insert(o.old);
                        if !o.modifiers.is_empty()
                            && !super::eval::evaluated_geometry_cache::transform_independent(blend, o)
                        {
                            changed |= dyn_geom_obs.insert(o.old);
                        }
                    }
                }
                // Constraint target propagation.
                if let Some(targets) = con_targets.get(&o.old)
                    && targets
                        .iter()
                        .any(|t| dyn_xform_obs.contains(t) || dyn_geom_obs.contains(t))
                    && dyn_xform_obs.insert(o.old)
                {
                    changed = true;
                }
                // Modifier target propagation (Armature, Boolean, Shrinkwrap, Mirror, Lattice, etc.).
                if let Some(targets) = mod_targets.get(&o.old)
                    && targets.iter().any(|t| {
                        dyn_xform_obs.contains(t)
                            || dyn_geom_obs.contains(t)
                            || dyn_meshes.contains(t)
                    })
                    && dyn_geom_obs.insert(o.old)
                {
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        // 3) Classify animated node groups (`NT`), materials (`MA`), lights (`LA`), cameras (`CA`), world (`WO`).
        let mut dyn_node_groups = HashSet::<u64>::new();
        for nt in blend.ids("NT") {
            if value_has_adt(nt) {
                dyn_node_groups.insert(nt.old());
            }
        }
        // Transitively propagate animated node groups.
        loop {
            let mut changed = false;
            for nt in blend.ids("NT") {
                if dyn_node_groups.contains(&nt.old()) {
                    continue;
                }
                let mut refs = HashSet::new();
                referenced_node_groups(blend, nt, &mut refs);
                if refs.iter().any(|g| dyn_node_groups.contains(g))
                    && dyn_node_groups.insert(nt.old())
                {
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let mut dyn_materials = HashSet::<u64>::new();
        let mut dyn_mat_meta = HashMap::<u64, (Vec<u64>, bool)>::new();
        let mut dyn_mat_tex_targets = Vec::<u64>::new();
        let mut tex_coord_obs = Vec::new();
        for ma in authored_materials {
            let mut is_dyn = has_image_sequences;
            let mut has_dyn_groups = false;
            if let Some(raw) = blend.get(ma.old) {
                if id_or_nodetree_has_adt(raw) {
                    is_dyn = true;
                }
                if let Some(tree_val) = raw.follow("nodetree").filter(|t| t.ty() == "bNodeTree") {
                    let mut refs = HashSet::new();
                    referenced_node_groups(blend, tree_val, &mut refs);
                    if refs.iter().any(|g| dyn_node_groups.contains(g)) {
                        is_dyn = true;
                        has_dyn_groups = true;
                    }
                }
            }
            tex_coord_obs.clear();
            let mut unknown_tc = false;
            if let Some(tree) = ma.node_tree() {
                unknown_tc = tree_tex_coord_targets(blend, tree, &mut tex_coord_obs);
                if !is_dyn && (unknown_tc || tex_coord_obs.iter().any(|t| dyn_xform_obs.contains(t)))
                {
                    is_dyn = true;
                }
            }
            if is_dyn {
                dyn_materials.insert(ma.old);
                dyn_mat_tex_targets.extend(tex_coord_obs.iter().copied());
                let mut tc_targets = tex_coord_obs.clone();
                tc_targets.sort_unstable();
                tc_targets.dedup();
                let can_skip = !has_image_sequences && !has_dyn_groups && !unknown_tc;
                dyn_mat_meta.insert(ma.old, (tc_targets, can_skip));
            }
        }

        // World classification.
        let mut world_dynamic = has_image_sequences;
        if !world_dynamic
            && let Some(wo_raw) = blend
                .ids("WO")
                .find(|w| w.old() == world_old || source.is_none())
        {
            if id_or_nodetree_has_adt(wo_raw) {
                world_dynamic = true;
            }
            if !world_dynamic
                && let Some(tree_val) = wo_raw.follow("nodetree").filter(|t| t.ty() == "bNodeTree")
            {
                let mut refs = HashSet::new();
                referenced_node_groups(blend, tree_val, &mut refs);
                if refs.iter().any(|g| dyn_node_groups.contains(g)) {
                    world_dynamic = true;
                }
                if !world_dynamic {
                    let parsed = ba_blend::material::NodeTree::from_value(tree_val);
                    tex_coord_obs.clear();
                    let unknown = tree_tex_coord_targets(blend, &parsed, &mut tex_coord_obs);
                    if unknown || tex_coord_obs.iter().any(|t| dyn_xform_obs.contains(t)) {
                        world_dynamic = true;
                    }
                }
            }
        }

        // Lights and cameras classification.
        let mut dyn_light_obs = HashSet::<u64>::new();
        let mut dyn_camera_obs = HashSet::<u64>::new();
        let mut cameras_with_constraints = HashSet::<u64>::new();
        let mut active_cam_has_constraints = false;
        for o in objects {
            if membership
                .as_ref()
                .is_some_and(|ids| !ids.contains(&o.old))
            {
                continue;
            }
            match o.ty {
                ObjectType::Light => {
                    let mut is_dyn = dyn_xform_obs.contains(&o.old);
                    if !is_dyn && let Some(la_raw) = blend.get(o.data) {
                        if id_or_nodetree_has_adt(la_raw) {
                            is_dyn = true;
                        }
                        if !is_dyn
                            && let Some(tree_val) =
                                la_raw.follow("nodetree").filter(|t| t.ty() == "bNodeTree")
                        {
                            let mut refs = HashSet::new();
                            referenced_node_groups(blend, tree_val, &mut refs);
                            if refs.iter().any(|g| dyn_node_groups.contains(g)) {
                                is_dyn = true;
                            }
                        }
                    }
                    if is_dyn {
                        dyn_light_obs.insert(o.old);
                    }
                }
                ObjectType::Camera => {
                    if con_targets.contains_key(&o.old) {
                        cameras_with_constraints.insert(o.old);
                    }
                    let mut is_dyn = dyn_xform_obs.contains(&o.old);
                    if !is_dyn && let Some(ca_raw) = blend.get(o.data) {
                        if value_has_adt(ca_raw) {
                            is_dyn = true;
                        }
                        if !is_dyn {
                            let focus_ob = ca_raw.ptr("dof.focus_object");
                            if focus_ob != 0 && dyn_xform_obs.contains(&focus_ob) {
                                is_dyn = true;
                            }
                        }
                    }
                    if is_dyn {
                        dyn_camera_obs.insert(o.old);
                        if o.old == active_camera_old && con_targets.contains_key(&o.old) {
                            active_cam_has_constraints = true;
                        }
                    }
                }
                _ => {}
            }
        }



        // Record staged attribute rewrites on dynamic materials so re-lowering them
        // incrementally preserves `.cycles.attr.*` labels and active UV promotion.
        let mut mat_staged_generic_names: HashMap<u64, BTreeSet<String>> = HashMap::new();
        let mut mat_active_uv_labels: HashMap<u64, BTreeSet<String>> = HashMap::new();
        let mut dyn_unsupported_staged_attrs = false;
        for authored in authored_materials.iter().filter(|ma| dyn_materials.contains(&ma.old)) {
            let ma_old = authored.old;
            let mid = key(namespace, b"MA", ma_old);
            let Some(graph) = scene.materials.get(&mid) else {
                continue;
            };
            let mut generic_set = BTreeSet::new();
            for node in graph.nodes.values() {
                if node.ty == "attribute"
                    && let Some(graph::shader::Value::Str(name)) = node.params.get("attribute")
                {
                    if let Some(raw) = name.strip_prefix(".cycles.attr.") {
                        generic_set.insert(raw.to_owned());
                    } else if name.starts_with(".cycles.obj.")
                        || name.starts_with(".cycles.inst.")
                        || name.starts_with(".cycles.view_layer.")
                    {
                        dyn_unsupported_staged_attrs = true;
                    }
                }
            }
            if !generic_set.is_empty() {
                mat_staged_generic_names.insert(ma_old, generic_set);
            }
            // Also detect if any ShaderNodeUVMap on this dynamic material was promoted
            // to active UV (no longer carries `.cycles.uv.<name>` in the base scene).
            if let Some(tree) = authored.node_tree() {
                let mut uv_labels = BTreeSet::new();
                for node in tree.nodes_of("ShaderNodeUVMap") {
                    if node.custom1 == 0
                        && let Some(raw_node) = blend.get(node.old)
                        && let Some(storage) = raw_node.follow("storage")
                    {
                        let uv_name = storage.string("uv_map");
                        if !uv_name.is_empty() {
                            let label = format!(".cycles.uv.{uv_name}");
                            let still_present = graph.nodes.values().any(|n| {
                                n.params
                                    .get("attribute")
                                    .is_some_and(|v| matches!(v, graph::shader::Value::Str(s) if s == &label))
                            });
                            if !still_present {
                                uv_labels.insert(label);
                            }
                        }
                    }
                }
                if !uv_labels.is_empty() {
                    mat_active_uv_labels.insert(ma_old, uv_labels);
                }
            }
        }

        // Pre-cache dynamic meshes (base BlendMesh, prepared shape keys, CSR normal/triangulation
        // cache) AND pre-extract static BAATTR02 attribute payloads for dynamic geometry objects.
        let geometry_id = |o: &Object| if eval::object_geometry_binding(blend, o) {
            key(namespace, b"evaluated", o.old)
        } else if o.material_slots.iter().any(|s| s.linked_to_object) {
            let mut slots: Vec<Id> = o.material_slots.iter()
                .map(|slot| key(namespace, b"MA", slot.material)).collect();
            if slots.is_empty() {
                slots.push(key(namespace, b"MA", 0));
            }
            super::override_geometry_key(namespace, o.data, &slots)
        } else {
            key(namespace, b"ME", o.data)
        };
        let mut cages: HashMap<u64, Id> = HashMap::new();
        let mut dyn_staged_attrs: Vec<DynStagedAttrEntry> = Vec::new();
        let mut dyn_entity_ids_with_baattr: HashSet<Id> = HashSet::new();
        let mut generic_attrs_by_mesh: HashMap<u64, Vec<ba_blend::mesh::GenericAttribute>> =
            HashMap::new();

        for &ob_old in &dyn_geom_obs {
            let Some(o) = by_old.get(&ob_old) else {
                continue;
            };
            if o.ty != ObjectType::Mesh
                || membership.as_ref().is_some_and(|ids| !ids.contains(&o.old))
            {
                continue;
            }
            let has_render_mods = o.modifiers.iter().any(|m| eval::modifier_visible(blend, m));
            // Pure skin and shape-key evaluation can reuse the same static cage.
            if !has_render_mods || armature_only(blend, o) {
                cages.entry(o.data).or_insert_with(|| geometry_id(o));
            }
        }
        let build_cage = |(data, geom_id): (u64, Id)| {
            let base_mesh = blend.mesh_shared(data).ok()?;
            let prepared_shapes = shapes::PreparedShapes::build(blend, &base_mesh).ok().flatten();
            let default_color = blend.get(data).and_then(|raw| {
                let render = raw.string("default_color_attribute");
                if !render.is_empty() {
                    return Some(render.to_owned());
                }
                let active = raw.string("active_color_attribute");
                (!active.is_empty()).then(|| active.to_owned())
            });
            let (base_indices, base_indices_hash) = if let Some(base_scene_mesh) =
                scene.meshes.get(&geom_id)
            {
                let ih = canonical_indices_hash(&base_scene_mesh.indices);
                ((!base_scene_mesh.corner_normals).then(|| base_scene_mesh.indices.clone()), ih)
            } else {
                (None, graph::NULL)
            };
            Some((data, CachedDynMesh {
                base_mesh,
                prepared_shapes,
                base_indices,
                topo: Default::default(),
                default_color,
                base_indices_hash,
            }))
        };
        let dyn_mesh_cache: HashMap<u64, CachedDynMesh> = if cages.len() > 1 {
            use rayon::prelude::*;
            cages.into_par_iter().filter_map(build_cage).collect()
        } else {
            cages.into_iter().filter_map(build_cage).collect()
        };

        for &ob_old in &dyn_geom_obs {
            let Some(o) = by_old.get(&ob_old) else {
                continue;
            };
            if o.ty != ObjectType::Mesh
                || membership.as_ref().is_some_and(|ids| !ids.contains(&o.old))
            {
                continue;
            }
            let has_render_mods = o.modifiers.iter().any(|m| eval::modifier_visible(blend, m));
            // Collect any staged shader attributes referenced by this dynamic object's materials.
            let mut needed_labels = BTreeSet::<String>::new();
            for slot in &o.material_slots {
                let mid = key(namespace, b"MA", slot.material);
                if let Some(mat) = scene.materials.get(&mid) {
                    for node in mat.nodes.values() {
                        if matches!(node.ty, "attribute" | "normal_map")
                            && let Some(graph::shader::Value::Str(name)) =
                                node.params.get("attribute")
                            && name.starts_with(".cycles.")
                            && name != ".cycles.default_color"
                        {
                            needed_labels.insert(name.clone());
                        }
                    }
                }
            }
            if needed_labels.is_empty() {
                continue;
            }
            // If this dynamic mesh has constructive modifiers AND staged attributes, fall back
            // conservatively to full lower_impl so modifier attribute interpolation stays exact.
            if has_render_mods {
                dyn_unsupported_staged_attrs = true;
                continue;
            }
            let Some(cached_mesh) = dyn_mesh_cache.get(&o.data) else {
                dyn_unsupported_staged_attrs = true;
                continue;
            };
            let entity_id = key(namespace, b"OB", o.old);
            let mut entry_attrs = Vec::new();
            for label in needed_labels {
                if label.starts_with(".cycles.obj.")
                    || label.starts_with(".cycles.inst.")
                    || label.starts_with(".cycles.view_layer.")
                {
                    dyn_unsupported_staged_attrs = true;
                    break;
                } else if label == ".cycles.pointiness" {
                    entry_attrs.push(CachedStagedAttr {
                        label,
                        kind: CachedStagedAttrKind::Pointiness,
                    });
                } else if let Some(uv_name) = label.strip_prefix(".cycles.uv.").map(str::to_owned) {
                    // Extract base BAATTR02 bytes for this UV layer from base scene assets.
                    let existing_bytes = find_baattr02_values(&scene.assets.0, entity_id, &label);
                    if let Some(raw) = existing_bytes {
                        entry_attrs.push(CachedStagedAttr {
                            label,
                            kind: CachedStagedAttrKind::StaticUv {
                                uv_name,
                                cached_raw_bytes: Arc::new(raw),
                                cached_indices_hash: cached_mesh.base_indices_hash,
                            },
                        });
                    }
                } else if let Some(raw_name) = label.strip_prefix(".cycles.attr.") {
                    let file_generic = generic_attrs_by_mesh
                        .entry(o.data)
                        .or_insert_with(|| {
                            blend
                                .generic_attributes(&cached_mesh.base_mesh)
                                .map_or_else(|_| Vec::new(), |(a, _)| a)
                        })
                        .as_slice();
                    let Some((domain, values)) =
                        surface::shader_attributes::attribute_values_from_cached(
                            &cached_mesh.base_mesh,
                            raw_name,
                            None,
                            Some(file_generic),
                        )
                    else {
                        continue;
                    };
                    if values.is_empty() || !values.iter().flatten().all(|v| v.is_finite()) {
                        continue;
                    }
                    match domain {
                        MeshDomain::Point
                            if values.len() == cached_mesh.base_mesh.positions.len() =>
                        {
                            let raw_bytes =
                                Arc::new(surface::shader_attributes::encode_rgba_bytes(&values));
                            entry_attrs.push(CachedStagedAttr {
                                label,
                                kind: CachedStagedAttrKind::StaticPoint {
                                    raw_bytes,
                                    expected_verts: values.len(),
                                },
                            });
                        }
                        MeshDomain::Corner | MeshDomain::Face => {
                            let existing_bytes =
                                find_baattr02_values(&scene.assets.0, entity_id, &label);
                            if let Some(raw) = existing_bytes {
                                entry_attrs.push(CachedStagedAttr {
                                    label,
                                    kind: CachedStagedAttrKind::StaticCornerOrFace {
                                        domain,
                                        values: Arc::new(values),
                                        cached_raw_bytes: Arc::new(raw),
                                        cached_indices_hash: cached_mesh.base_indices_hash,
                                    },
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            if !entry_attrs.is_empty() {
                dyn_entity_ids_with_baattr.insert(entity_id);
                dyn_staged_attrs.push(DynStagedAttrEntry {
                    entity_id,
                    geom_id: geometry_id(o),
                    mesh_old: o.data,
                    attrs: entry_attrs,
                });
            }
        }
        // Also check xform-only dynamic objects for unsupported .cycles.obj./.cycles.inst. attributes.
        for &ob_old in &dyn_xform_obs {
            if dyn_geom_obs.contains(&ob_old) {
                continue;
            }
            if let Some(o) = by_old.get(&ob_old) {
                for slot in &o.material_slots {
                    let mid = key(namespace, b"MA", slot.material);
                    if let Some(mat) = scene.materials.get(&mid)
                        && mat.nodes.values().any(|n| {
                            n.ty == "attribute"
                                && matches!(
                                    n.params.get("attribute"),
                                    Some(graph::shader::Value::Str(s))
                                        if s.starts_with(".cycles.obj.")
                                            || s.starts_with(".cycles.inst.")
                                            || s.starts_with(".cycles.view_layer.")
                                )
                        })
                    {
                        dyn_unsupported_staged_attrs = true;
                        break;
                    }
                }
            }
        }

        // Build `dyn_closure_obs`: all dynamic objects + their ancestors + constraint/modifier/armature targets.
        let mut closure_set: HashSet<u64> = HashSet::new();
        let mut work: Vec<u64> = dyn_xform_obs
            .iter()
            .chain(dyn_geom_obs.iter())
            .chain(dyn_light_obs.iter())
            .chain(dyn_camera_obs.iter())
            .chain(dyn_mat_tex_targets.iter())
            .copied()
            .collect();
        while let Some(old) = work.pop() {
            if !closure_set.insert(old) {
                continue;
            }
            if let Some(&(parent, _)) = parent_info.get(&old)
                && parent != 0
                && !closure_set.contains(&parent)
            {
                work.push(parent);
            }
            if let Some(targets) = con_targets.get(&old) {
                for &t in targets {
                    if !closure_set.contains(&t) {
                        work.push(t);
                    }
                }
            }
            if let Some(targets) = mod_targets.get(&old) {
                for &t in targets {
                    if by_old.contains_key(&t) && !closure_set.contains(&t) {
                        work.push(t);
                    }
                }
            }
            // If `old` is a camera with DOF focus object, pull focus object too.
            if let Some(o) = by_old.get(&old)
                && o.ty == ObjectType::Camera
                && let Some(ca_raw) = blend.get(o.data)
            {
                let focus_ob = ca_raw.ptr("dof.focus_object");
                if focus_ob != 0 && !closure_set.contains(&focus_ob) {
                    work.push(focus_ob);
                }
            }
        }

        let dyn_has_constraints_or_rigs = closure_set.iter().any(|old| {
            con_targets.contains_key(old)
                || by_old
                    .get(old)
                    .is_some_and(|o| o.ty == ObjectType::Armature
                        || o.modifiers.iter().any(|m| eval::modifier_visible(blend, m) && m.kind == "MESH_SEQUENCE_CACHE"))
                || parent_info
                    .get(old)
                    .is_some_and(|&(_, pt)| matches!(pt, 5..=7))
        });

        // Keep original file order for deterministic evaluation.
        let mut dyn_closure_obs = Vec::new();
        let mut dyn_base_objects = Vec::new();
        for o in objects {
            if closure_set.contains(&o.old) {
                dyn_closure_obs.push(o.old);
                let has_patched_fields = blend.get(o.old).is_some_and(|v| {
                    v.follow("adt").is_some_and(|a| a.ptr("drivers.first") != 0)
                        || (!o.modifiers.is_empty()
                            && ba_anim::action::anim_data(v).is_some_and(|data| {
                                !data.tracks.is_empty() || patching_actions.contains(&data.action)
                            }))
                });
                // Descendant sampling multiplies the parent's change against
                // the authored world, not against the previous frame's result.
                let authored = blend.object(o.old).unwrap_or_else(|| o.clone());
                dyn_base_objects.push((authored, has_patched_fields));
            }
        }
        // Compute initial dynamic-material channel+texcoord digests at the base frame.
        let base_frame = scene.frame as f32 + scene.subframe;
        let base_actions_pair = (cached_actions.as_slice(), cached_stacks.as_ref());
        let mut last_mat_digests = HashMap::with_capacity(dyn_materials.len());
        for (&ma_old, (tc_targets, can_skip)) in &dyn_mat_meta {
            if *can_skip
                && let Some(raw) = blend.get(ma_old)
            {
                let d = material_frame_digest(
                    blend,
                    raw,
                    base_frame,
                    tc_targets,
                    worlds,
                    None,
                    base_actions_pair,
                );
                last_mat_digests.insert(ma_old, d);
            }
        }

        // Partition base scene assets into truly static vs dynamic BAATTR02 vs BACYC001.
        let mut static_asset_ids = HashSet::new();
        let mut dyn_baattr_ids = Vec::new();
        let mut last_bacyc_asset = None;
        for (&aid, bytes) in &scene.assets.0 {
            if bytes.starts_with(b"BACYC001") {
                last_bacyc_asset = Some((aid, bytes.clone()));
                continue;
            }
            if bytes.starts_with(b"BAATTR02") && bytes.len() >= 8 + 32 + 32 + 16 {
                let owner_id: Id = bytes[8 + 32 + 32..8 + 32 + 32 + 16].try_into().unwrap();
                if dyn_entity_ids_with_baattr.contains(&owner_id) {
                    dyn_baattr_ids.push(aid);
                    continue;
                }
            }
            static_asset_ids.insert(aid);
        }

        let local_scene_inputs = !has_motion_blur
            && !has_linked_libs
            && !has_volumes
            && !super::image::has_movies(blend)
            && !has_scene_adt
            && !has_collection_instances
            && !has_particles
            && !has_nonmesh_special
            && !active_cam_has_constraints;
        let can_incremental = local_scene_inputs && !dyn_unsupported_staged_attrs;

        let path_dependent = super::path_dependent(blend);
        let has_rigid_world = super::rigid::has_world(source);
        // Pure transform F-curves are sampled separately. A sidecar containing
        // sampled RNA or driver fields must still take the general path.
        let has_channel_patches = !adt_owners.is_empty()
            || ["AR", "KE", "ME"].into_iter().any(|code| blend.ids(code).any(value_has_adt));
        let has_geometry_nodes = objects.iter().any(|o| o.modifiers.iter().any(|m| m.kind == "NODES"));
        let mut geometry_targets: HashSet<_> = mod_targets.values().flatten().copied().collect();
        geometry_targets.extend(con_targets.values().flatten().copied());
        geometry_targets.extend(parent_info.values().filter_map(|&(parent, ty)| {
            matches!(ty, 5 | 6).then_some(parent)
        }));
        let mut shader_targets = HashSet::new();
        // Group datablocks are scanned too, independent of which tree links them.
        // A name-only coordinate reference cannot prove that any rename is safe.
        let mut unknown_shader_target = false;
        let trees = ["MA", "WO", "LA", "SC"].into_iter().flat_map(|code| {
            blend.ids(code).filter_map(|id| id.follow("nodetree"))
        }).chain(blend.ids("NT"));
        for tree in trees {
            let mut name_lookup = false;
            for node in tree.list("nodes") {
                match node.string("idname") {
                    "ShaderNodeTexCoord" if node.int("custom1") == 0 => {
                        let target = node.ptr("id");
                        if target != 0 {
                            shader_targets.insert(target);
                        } else {
                            name_lookup = true;
                        }
                    }
                    "ShaderNodeScript" | "ShaderNodeTexIES" => unknown_shader_target = true,
                    _ => {}
                }
            }
            if name_lookup {
                // An unbound coordinate node has no serialized object matrix.
                let parsed = ba_blend::material::NodeTree::from_value(tree);
                unknown_shader_target |= parsed.nodes_of("ShaderNodeTexCoord").any(|coord| {
                    coord.id == 0 && coord.tex_coord().is_some_and(|c| {
                        !c.from_instancer && c.object_name.as_deref().is_some_and(|name| !name.is_empty())
                    })
                });
            }
        }
        geometry_targets.extend(shader_targets);
        // The authored graph can still describe independent objects when
        // another object has a constraint. Each local patch checks the
        // affected owners and the cached external inputs separately.
        let plain_visibility = animation::layer_geometry::plain_visibility(blend);
        let local_object_graph = can_incremental && !has_rigid_world
            && !has_channel_patches && !has_geometry_nodes && !unknown_shader_target
            && plain_visibility;
        let camera_targets: HashSet<_> = blend.cameras().filter_map(|cam| {
            blend.get(cam.old).map(|raw| raw.ptr("dof.focus_object")).filter(|&old| old != 0)
        }).collect();
        // Pure transform animation already carries its complete ancestor
        // closure. Only cross-object consumers need the static world table.
        let cache_static_worlds = !dyn_geom_obs.is_empty() || !dyn_materials.is_empty()
            || world_dynamic || dyn_has_constraints_or_rigs || !camera_targets.is_empty();
        let isolated_transforms = if local_object_graph {
            let parents: HashSet<_> = objects.iter().filter_map(|o| o.parent).collect();
            objects.iter().filter_map(|o| {
                (matches!(o.ty, ObjectType::Mesh | ObjectType::Empty)
                    && !parents.contains(&o.old) && !camera_targets.contains(&o.old)
                    && !geometry_targets.contains(&o.old) && !dyn_geom_obs.contains(&o.old)
                    && eval::evaluated_geometry_cache::transform_independent(blend, o)
                    && blend.get(o.old).is_some_and(|raw| {
                        raw.ptr("constraints.first") == 0 && raw.int("partype") & 15 == 0
                            && if dyn_xform_obs.contains(&o.old) {
                                transform_only(raw)
                            } else {
                                raw.ptr("adt") == 0
                            }
                    }))
                    .then_some(o.old)
            }).collect()
        } else {
            HashSet::new()
        };

        // Material inputs can reach geometry through node socket references
        // or drivers. Transform-only animation on other objects is independent.
        let can_validate_mesh_rows = local_scene_inputs && !has_channel_patches && !has_rigid_world && !has_geometry_nodes;
        let isolated_materials = can_validate_mesh_rows && !dyn_unsupported_staged_attrs;
        let all_plain_meshes = objects.iter().all(|o| o.modifiers.is_empty()
            && (o.ty != ObjectType::Mesh || o.data == 0
                || blend.get(o.data).is_some_and(|data| data.ty() == "Mesh" && data.ptr("key") == 0)));
        let plain_objects = if local_object_graph && isolated_materials {
            source.and_then(|source| {
                let mut links = HashMap::new();
                let collections = super::visit_scene_collections(source, |old| {
                    *links.entry(old).or_default() += 1;
                })?;
                let mut children = HashMap::<u64, HashSet<u64>>::new();
                let mut parents = HashMap::new();
                let mut light_data = HashMap::new();
                for o in objects {
                    if o.ty == ObjectType::Light {
                        light_data.insert(o.old, o.data);
                    }
                    if let Some(parent) = o.parent {
                        children.entry(parent).or_default().insert(o.old);
                        parents.insert(o.old, parent);
                    }
                }
                let order = scene.assets.0.iter().find(|(_, bytes)| bytes.starts_with(b"BAORD001"));
                let order_layer = order.and_then(|(_, bytes)| {
                    let (layer, bases) = super::render_base_order(Some(source));
                    let present = bases.into_iter().map(|old| super::key(namespace, b"OB", old))
                        .filter(|id| scene.entities.contains_key(id) || scene.lights.contains_key(id));
                    bytes[12..].as_chunks::<16>().0.iter().copied().eq(present).then_some(layer?)
                });
                let render_order = order.map(|(&id, _)| id);
                let light_settings = surface::light_settings::LocalRecords::prepare(blend, scene);
                Some(PlainObjects {
                    collections, links, parents, children, camera_targets, light_data, light_settings, render_order, order_layer,
                })
            })
        } else {
            None
        };
        let mut geometry_users = HashMap::new();
        for entity in scene.entities.values().filter(|e| e.geometry != [0; 16]) {
            *geometry_users.entry(entity.geometry).or_default() += 1;
        }
        Self {
            can_incremental,
            can_pose_incremental: pose_inputs_local && can_incremental && !has_channel_patches,
            path_dependent,
            isolated_transforms,
            plain_objects,
            all_plain_meshes,
            geometry_users,
            geometry_targets,
            has_object_slot_overrides: objects.iter().any(|o| o.material_slots.iter().any(|slot| slot.linked_to_object)),
            isolated_materials,
            can_validate_mesh_rows,
            scene_old,
            world_old,
            membership,
            layers: can_incremental.then(|| animation::layer_geometry::Visibility::prepare(blend, plain_visibility)).flatten(),
            dyn_xform_obs,
            dyn_geom_obs,
            dyn_materials,
            dyn_mat_meta,
            last_mat_digests,
            dyn_mat_assets: HashMap::new(),
            dyn_light_obs,
            dyn_camera_obs,
            cameras_with_constraints,
            world_dynamic,
            dyn_closure_obs,
            dyn_base_objects,
            dyn_has_constraints_or_rigs,
            static_worlds: cache_static_worlds.then(|| worlds.clone()),
            static_asset_ids,
            dyn_asset_ids: Vec::new(),
            dyn_baattr_ids,
            last_bacyc_asset,
            adt_owners,
            cached_actions,
            cached_stacks,
            dyn_mesh_cache: Arc::new(dyn_mesh_cache),
            dyn_staged_attrs,
            mat_staged_generic_names,
            mat_active_uv_labels,
        }
    }
}

fn hash_channel_values(h: &mut blake3::Hasher, vals: &ba_anim::action::Values) {
    h.update(&(vals.len() as u64).to_le_bytes());
    for ((path, index), &val) in vals {
        h.update(&(path.len() as u64).to_le_bytes());
        h.update(path.as_bytes());
        h.update(&index.to_le_bytes());
        let bits = if val == 0.0 { 0u32 } else { val.to_bits() };
        h.update(&bits.to_le_bytes());
    }
}

fn material_frame_digest(
    blend: &Blend<'_>,
    raw: Value<'_>,
    frame: f32,
    tc_targets: &[u64],
    static_worlds: &HashMap<u64, Mat4>,
    dyn_worlds: Option<&HashMap<u64, Mat4>>,
    actions_pair: (&[ba_blend::rig::Action], &ba_anim::fmodifier::Stacks),
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    if let Some((av, dv)) =
        animation::eval_owner_channels_with_actions(blend, raw, frame, Some(actions_pair))
    {
        h.update(&[1u8]);
        hash_channel_values(&mut h, &av);
        hash_channel_values(&mut h, &dv);
    } else {
        h.update(&[0u8]);
    }
    if let Some(tree_val) = raw.follow("nodetree").filter(|t| t.ty() == "bNodeTree")
        && let Some((av, dv)) =
            animation::eval_owner_channels_with_actions(blend, tree_val, frame, Some(actions_pair))
    {
        h.update(&[1u8]);
        hash_channel_values(&mut h, &av);
        hash_channel_values(&mut h, &dv);
    } else {
        h.update(&[0u8]);
    }
    for &ob_old in tc_targets {
        h.update(&ob_old.to_le_bytes());
        if let Some(m) = dyn_worlds
            .and_then(|dw| dw.get(&ob_old))
            .or_else(|| static_worlds.get(&ob_old))
        {
            for v in m.to_cols_array() {
                let bits = if v == 0.0 { 0u32 } else { v.to_bits() };
                h.update(&bits.to_le_bytes());
            }
        }
    }
    *h.finalize().as_bytes()
}

fn find_baattr02_values(
    assets: &BTreeMap<Id, Vec<u8>>,
    entity_id: Id,
    label: &str,
) -> Option<Vec<u8>> {
    for bytes in assets.values() {
        if !bytes.starts_with(b"BAATTR02") || bytes.len() < 8 + 32 + 32 + 16 + 4 + 1 {
            continue;
        }
        if bytes[8 + 32 + 32..8 + 32 + 32 + 16] != entity_id {
            continue;
        }
        let pos = 8 + 32 + 32 + 16;
        let len = u32::from_le_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
        let label_end = pos + 4 + len;
        if label_end + 1 > bytes.len() {
            continue;
        }
        if &bytes[pos + 4..label_end] == label.as_bytes() {
            return Some(bytes[label_end + 1..].to_vec());
        }
    }
    None
}

fn current_cycles(blend: &Blend<'_>) -> Result<(u32, Option<(Id, Vec<u8>)>)> {
    let mut s = Scene::default();
    surface::world_settings::apply(blend, &mut s)?;
    Ok((s.render.seed,s.assets
        .0
        .into_iter()
        .find(|(_, data)| data.starts_with(b"BACYC001"))))
}

fn current_active_camera_id(
    blend: &Blend<'_>,
    namespace: Id,
    prev_snap: &Snapshot,
) -> Option<(u64, Id)> {
    let source = source_scene(blend)?;
    let cam_old = super::render_camera_old(blend, source,
        (source.int("r.views_format") == 1 && crate::dom::render::active_render_view(Some(source)).is_some())
            .then(|| super::members(source)).flatten().as_ref());
    if cam_old == 0 {
        return Some((0, prev_snap.render_settings().camera));
    }
    let cid = key(namespace, b"OB", cam_old);
    if prev_snap.camera(cid).is_some() {
        Some((cam_old, cid))
    } else {
        None
    }
}

/// Fast check for same-frame cache hits when `plan_rev` matches: ensure neither
/// `scene.camera` nor the Cycles seed or profile changed.
pub(super) fn camera_and_cycles_unchanged(
    blend: &Blend<'_>,
    namespace: Id,
    cached: &CachedLower,
) -> bool {
    let Some(snap) = cached.snapshot.as_ref() else {
        return false;
    };
    let Some(plan) = cached.plan.as_ref() else {
        return false;
    };
    if let Some((cam_old, cid)) = current_active_camera_id(blend, namespace, snap) {
        if plan.cameras_with_constraints.contains(&cam_old)
            || cid != snap.render_settings().camera
        {
            return false;
        }
    } else {
        return false;
    }
    match current_cycles(blend) {
        Ok((seed,cur)) => seed == snap.render_settings().seed && cur == plan.last_bacyc_asset,
        Err(_) => false,
    }
}

fn refresh_object_visibility(blend: &Blend<'_>, o: &mut Object) {
    let Some(raw) = blend.get(o.old) else {
        return;
    };
    let bits = if raw.field("visibility_flag").is_some() {
        raw.int("visibility_flag")
    } else {
        raw.int("restrictflag")
    };
    let bit = |n: u32| (bits & (1i64 << n)) != 0;
    o.visibility.hide_viewport = bit(0);
    o.visibility.hide_select = bit(1);
    o.visibility.hide_render = bit(2);
    o.visibility.hide_camera = bit(3);
    o.visibility.hide_diffuse = bit(4);
    o.visibility.hide_glossy = bit(5);
    o.visibility.hide_transmission = bit(6);
    o.visibility.hide_volume_scatter = bit(7);
    o.visibility.hide_shadow = bit(8);
    o.visibility.holdout = bit(9);
    o.visibility.shadow_catcher = bit(10);
    o.visibility.hide_probe_volume = bit(11);
    o.visibility.hide_probe_cubemap = bit(12);
    o.visibility.hide_probe_planar = bit(13);
    o.visibility.hide_surface_pick = bit(14);
    o.visibility.hide_raycast = bit(15);
    o.hide_viewport = o.visibility.hide_viewport;
    o.hide_select = o.visibility.hide_select;
    o.hide_render = o.visibility.hide_render;
    o.hide_camera = o.visibility.hide_camera;
    o.holdout = o.visibility.holdout;
    o.shadow_catcher = o.visibility.shadow_catcher;
    o.visible = !o.hide_render;
}

pub(super) fn canonical_positions_hash(positions: &[[f32; 3]]) -> H {
    let count = positions.len() as u64;
    let mut h = wire::slab_hasher(13, 7, 12, count, count * 12);
    // Fast chunked canonicalization without allocating a multi-MB Vec.
    let mut buf = [0u8; 4096 * 12];
    for chunk in positions.chunks(4096) {
        let mut at = 0usize;
        for &[x, y, z] in chunk {
            let xb = if x == 0.0 { 0u32 } else { x.to_bits() }.to_le_bytes();
            let yb = if y == 0.0 { 0u32 } else { y.to_bits() }.to_le_bytes();
            let zb = if z == 0.0 { 0u32 } else { z.to_bits() }.to_le_bytes();
            buf[at..at + 4].copy_from_slice(&xb);
            buf[at + 4..at + 8].copy_from_slice(&yb);
            buf[at + 8..at + 12].copy_from_slice(&zb);
            at += 12;
        }
        h.update(&buf[..at]);
    }
    *h.finalize().as_bytes()
}

fn canonical_indices_hash(indices: &[[u32; 3]]) -> H {
    let count = indices.len() as u64;
    let mut h = wire::slab_hasher(13, 9, 12, count, count * 12);
    if cfg!(target_endian = "little") {
        // SAFETY: [u32; 3] has no padding and matches LE wire representation.
        let bytes = unsafe {
            std::slice::from_raw_parts(indices.as_ptr().cast::<u8>(), std::mem::size_of_val(indices))
        };
        h.update(bytes);
    } else {
        for tri in indices {
            for &v in tri {
                h.update(&v.to_le_bytes());
            }
        }
    }
    *h.finalize().as_bytes()
}

/// Evaluate ONLY the frame-dependent subset of the scene and patch it directly
/// onto the cached validated `Snapshot`, leaving all frame-invariant objects,
/// meshes, materials, lights, cameras, and assets completely untouched.
pub(super) type IncrementalFrameOutput = (Arc<Snapshot>, Vec<String>, PreviewPolygonMap);

fn armature_only(blend: &Blend<'_>, object: &Object) -> bool {
    let mut active = object.modifiers.iter()
        .filter(|m| eval::modifier_visible(blend, m) && !eval::skip_in_stack(&m.kind));
    active.next().is_some_and(|m| m.kind == "ARMATURE") && active.next().is_none()
}

pub(super) fn lower_frame_incremental(
    blend: &Blend<'_>,
    dir: &Path,
    namespace: Id,
    document_id: Id,
    cached: &mut CachedLower,
    geometry_cache: &super::GeometryCache,
    programs: Option<(u64, &rigs::SkinPrograms)>,
    pose_edits: Option<rigs::PoseEdits<'_>>,
) -> Result<Option<IncrementalFrameOutput>> {
    let resample_pose = pose_edits.is_some();
    let profile = resample_pose && std::env::var_os("BAKU_PROFILE_POSE").is_some();
    let mut trace = profile.then(std::time::Instant::now);
    let mut elapsed = |phase: &str| {
        if let Some(start) = &mut trace {
            let end = std::time::Instant::now();
            eprintln!("pose profile: {phase} {:.3} ms", (end - *start).as_secs_f64() * 1000.);
            *start = end;
        }
    };
    let Some(prev_snap) = cached.snapshot.as_ref().map(Arc::clone) else {
        return Ok(None);
    };
    let Some(plan) = cached.plan.as_ref() else {
        return Ok(None);
    };
    let source = source_scene(blend);
    if !plan.can_incremental || crate::dom::render::active_render_view(source).is_some() {
        return Ok(None);
    }
    if super::rigid::has_world(source) || source.map_or(0, |s| s.old()) != plan.scene_old {
        return Ok(None);
    }

    // Check active camera & BACYC001 updates (which preserve plan_rev).
    let Some((cur_cam_old, cur_cam_id)) = current_active_camera_id(blend, namespace, &prev_snap)
    else {
        return Ok(None);
    };
    if plan.cameras_with_constraints.contains(&cur_cam_old) {
        return Ok(None);
    }
    let (seed,cur_bacyc) = current_cycles(blend)?;
    let bacyc_changed = cur_bacyc != plan.last_bacyc_asset;
    let prev_render = prev_snap.render_settings();
    let render_changed = cur_cam_id != prev_render.camera || seed != prev_render.seed;
    let next_render = RenderSettings { camera:cur_cam_id,seed,..prev_render };

    let (frame_i32, subframe) = super::scene_frame(blend);
    let frame = frame_i32 as f32 + subframe;
    let key = |domain: &[u8], address| key(namespace, domain, address);

    let (fb, sb) = super::frame_bits(blend);
    let same_frame = cached.frame_bits == fb && cached.subframe_bits == sb;
    if same_frame && !cached.external_cache_inputs.unchanged() {
        return Ok(None);
    }

    // Fast path for a completely static scene OR a camera/BACYC001-only update on the same frame!
    if (same_frame && !resample_pose)
        || (plan.dyn_closure_obs.is_empty()
            && plan.dyn_materials.is_empty()
            && !plan.world_dynamic)
    {
        let mut patch = SnapshotPatch {
            document_id: Some(document_id),
            frame: Some(frame_i32),
            subframe: Some(subframe),
            ..SnapshotPatch::default()
        };
        if render_changed { patch.render = Some(next_render); }
        if bacyc_changed {
            if let Some((old_id, _)) = &plan.last_bacyc_asset {
                patch.assets_remove.push(*old_id);
            }
            if let Some((new_id, new_bytes)) = &cur_bacyc {
                patch.assets_put.push((*new_id, new_bytes.clone()));
            }
        }
        let next = Arc::new(prev_snap.patch_incremental(patch)?);
        let warnings = cached.warnings.clone();
        cached.snapshot = Some(Arc::clone(&next));
        cached.base_scene.frame = frame_i32;
        cached.base_scene.subframe = subframe;
        cached.frame_bits = fb;
        cached.subframe_bits = sb;
        if render_changed {
            cached.base_scene.render.camera = cur_cam_id;
            cached.base_scene.render.seed = seed;
        }
        if bacyc_changed && let Some(plan_mut) = cached.plan.as_mut() {
            plan_mut.last_bacyc_asset = cur_bacyc;
        }
        return Ok(Some((next, warnings, Arc::clone(&cached.polygons))));
    }

    // Frame patches do not restage NODES volume and Curves assets.
    if plan.dyn_closure_obs.iter().any(|&old| {
        let id = key(b"evaluated", old);
        cached.evaluated_volumes.contains_key(&id) || cached.evaluated_hair.contains_key(&id)
    }) {
        return Ok(None);
    }
    // An earlier sample's diagnostics may no longer apply at this frame.
    // Re-lower with the per-mesh cache instead of carrying stale warnings
    // forward for objects or stacks that will be resampled.
    let retain_warnings = !cached.warnings.is_empty();
    if retain_warnings
        && (cached.has_nonlocal_warnings() || plan.dyn_has_constraints_or_rigs
            || !plan.dyn_geom_obs.is_empty() || !plan.dyn_materials.is_empty()
            || !plan.dyn_light_obs.is_empty() || !plan.dyn_camera_obs.is_empty() || plan.world_dynamic)
    {
        return Ok(None);
    }
    let mut patch = SnapshotPatch {
        document_id: Some(document_id),
        frame: Some(frame_i32),
        subframe: Some(subframe),
        ..SnapshotPatch::default()
    };
    if render_changed { patch.render = Some(next_render); }
    if bacyc_changed {
        if let Some((old_id, _)) = &plan.last_bacyc_asset {
            patch.assets_remove.push(*old_id);
        }
        if let Some((new_id, new_bytes)) = &cur_bacyc {
            patch.assets_put.push((*new_id, new_bytes.clone()));
        }
    }
    let mut warnings = Vec::new();

    // Reuse decoded objects unless animation can alter more than their visibility.
    let mut dyn_objects: Vec<Object> = Vec::with_capacity(plan.dyn_base_objects.len());
    for (base_ob, has_patched_fields) in &plan.dyn_base_objects {
        if *has_patched_fields {
            let Some(ob) = blend.object(base_ob.old) else {
                return Ok(None);
            };
            dyn_objects.push(ob);
        } else {
            let mut ob = base_ob.clone();
            refresh_object_visibility(blend, &mut ob);
            dyn_objects.push(ob);
        }
    }

    let actions_pair = (plan.cached_actions.as_slice(), plan.cached_stacks.as_ref());
    elapsed("prepare objects");

    // 2) Sample actions & evaluate rigs ONLY on `dyn_objects` using pre-decoded actions!
    let influences = animation::sample_frame_objects(
        blend, &mut dyn_objects, frame, &mut warnings, actions_pair, plan.layers.as_ref(),
    );
    if retain_warnings && !warnings.is_empty() {
        return Ok(None);
    }
    elapsed("sample actions");
    let rigs::Sample {
        skins,
        skin_deltas,
        poses,
        linked,
        cache_meshes,
        cache_warnings,
    } = if plan.dyn_has_constraints_or_rigs {
        rigs::evaluate_with_pose_base(blend, dir, cached.source_stem.as_deref(), &dyn_objects, frame, programs, pose_edits)
    } else {
        rigs::Sample::default()
    };
    elapsed("sample skin programs");
    if !linked.is_empty() || !cache_meshes.is_empty() {
        return Ok(None);
    }
    warnings.extend(cache_warnings);

    // 3) Build initial Entity records for `dyn_objects` in a tiny local `Scene`
    //    so `constraints::solve` can run identically on the dynamic closure.
    let mut local_scene = Scene {
        frame: frame_i32,
        subframe,
        ..Scene::default()
    };
    let mut dyn_bindings: HashMap<u64, BTreeMap<Id, Vec<Id>>> = HashMap::new();
    let mut dyn_evaluated: HashMap<Id, usize> = HashMap::new();
    let mut dyn_camera_indices: Vec<(Id, usize)> = Vec::new();
    let mut dyn_light_indices: Vec<(Id, usize)> = Vec::new();

    for (idx, o) in dyn_objects.iter().enumerate() {
        if plan
            .membership
            .as_ref()
            .is_some_and(|ids| !ids.contains(&o.old))
        {
            continue;
        }
        let id = key(b"OB", o.old);
        let mut entity = Entity::new(id);
        if !o.name.is_empty() {
            entity.name = patch.resources.string(&o.name)?;
        }
        entity.visibility = visibility(o);
        entity.transform = world_transform(o);
        if matrix(entity.transform).determinant() == 0. {
            entity.visibility = 0;
            entity.transform = graph::IDENTITY;
            for i in 0..3 {
                entity.transform[i * 4 + 3] = o.matrix_world[3][i];
            }
        } else if entity.visibility == 0 {
            entity.flags |= Entity::AUTHORED_HIDDEN;
        }
        let dynamic_geometry = plan.dyn_geom_obs.contains(&o.old);
        if !dynamic_geometry && let Some(previous) = prev_snap.entity(id) {
            // A pose does not change the published binding. The decoded
            // pose row need not carry the object data used to derive it.
            entity.geometry = previous.geometry;
        }
        match o.ty {
            ObjectType::Mesh
                if dynamic_geometry && blend.get(o.data).is_some_and(|v| v.ty() == "Mesh") =>
            {
                let mut slots: Vec<Id> = o
                    .material_slots
                    .iter()
                    .map(|slot| key(b"MA", slot.material))
                    .collect();
                if slots.is_empty() {
                    slots.push(key(b"MA", 0));
                }
                entity.geometry = if eval::object_geometry_binding(blend, o) {
                    let gid = key(b"evaluated", o.old);
                    dyn_evaluated.insert(gid, idx);
                    gid
                } else if o.material_slots.iter().any(|s| s.linked_to_object) {
                    super::override_geometry_key(namespace, o.data, &slots)
                } else {
                    key(b"ME", o.data)
                };
                dyn_bindings
                    .entry(o.data)
                    .or_default()
                    .entry(entity.geometry)
                    .or_insert(slots);
            }
            ObjectType::Camera if plan.dyn_camera_obs.contains(&o.old) => {
                dyn_camera_indices.push((id, idx));
            }
            ObjectType::Light if plan.dyn_light_obs.contains(&o.old) => {
                let was_present = prev_snap.light(id).is_some();
                let is_present = entity.visibility != 0;
                // Visibility leaves the object entity (and render order)
                // intact. A node light can also change shared shader assets.
                if was_present != is_present && blend.get(o.data).is_some_and(|raw| raw.ptr("nodetree") != 0) {
                    return Ok(None);
                }
                if is_present {
                    dyn_light_indices.push((id, idx));
                } else if was_present {
                    patch.lights_remove.push(id);
                }
            }
            _ => {}
        }
        local_scene.entities.insert(id, entity);
    }

    if plan.dyn_has_constraints_or_rigs {
        constraints::solve_with_previous(blend, dir, &mut local_scene, &poses, &influences, &|old| {
            key(b"OB", old)
        }, &mut warnings, Some(&prev_snap), None);
    }

    // Build combined worlds map: only allocate a merged view if needed by materials or modifiers/vertex parenting.
    let mut dyn_worlds: HashMap<u64, Mat4> = HashMap::with_capacity(dyn_objects.len());
    for o in &dyn_objects {
        if let Some(e) = local_scene.entities.get(&key(b"OB", o.old)) {
            dyn_worlds.insert(o.old, matrix(e.transform));
        }
    }

    let empty_worlds = HashMap::new();
    let static_worlds = plan.static_worlds.as_ref().unwrap_or(&empty_worlds);
    let mut merged_worlds: Option<HashMap<u64, Mat4>> = None;
    let build_merged_worlds = || {
        let mut w = static_worlds.clone();
        for (&k, &v) in &dyn_worlds {
            w.insert(k, v);
        }
        w
    };

    // 4) Re-lower dynamic World, dynamic Materials, dynamic Cameras, dynamic Lights into a temp `Scene`
    //    so any newly created material/world/light assets are captured cleanly.
    let mut temp_scene = Scene {
        frame: frame_i32,
        subframe,
        provenance: cached.base_scene.provenance.clone(),
        world: cached.base_scene.world.clone(),
        ..Scene::default()
    };
    let mut new_dyn_asset_ids: Vec<Id> = Vec::new();

    if plan.world_dynamic
        && let Some(w) = blend
            .worlds()
            .find(|w| w.old == plan.world_old || source.is_none())
    {
        background(blend, &w, frame, &mut temp_scene, dir, &mut warnings)?;
        cached.base_scene.world = temp_scene.world.clone();
        patch.world = Some(temp_scene.world.clone());
    }

    let mut updated_mat_digests: Vec<(u64, [u8; 32])> = Vec::new();
    let mut updated_mat_assets: Vec<(u64, Vec<Id>)> = Vec::new();
    let mut kept_mat_asset_ids: HashSet<Id> = HashSet::new();
    if !plan.dyn_materials.is_empty() {
        for &ma_old in &plan.dyn_materials {
            let Some(raw) = blend.get(ma_old) else {
                continue;
            };
            if let Some((tc_targets, true)) = plan.dyn_mat_meta.get(&ma_old) {
                let cur_digest = material_frame_digest(
                    blend,
                    raw,
                    frame,
                    tc_targets,
                    static_worlds,
                    Some(&dyn_worlds),
                    actions_pair,
                );
                if plan.last_mat_digests.get(&ma_old) == Some(&cur_digest) {
                    if let Some(aids) = plan.dyn_mat_assets.get(&ma_old) {
                        kept_mat_asset_ids.extend(aids.iter().copied());
                    }
                    continue;
                }
                updated_mat_digests.push((ma_old, cur_digest));
            }
            let before_assets: HashSet<Id> = temp_scene.assets.0.keys().copied().collect();
            let mut m = ba_blend::material::Material::from_value(raw);
            animation::sample_material_with_actions(blend, raw, frame, &mut m, Some(actions_pair));
            let worlds_ref = merged_worlds.get_or_insert_with(build_merged_worlds);
            let mut graph = super::surface::material_with_context(
                blend,
                &m,
                &mut temp_scene,
                dir,
                Some(worlds_ref),
                true,
                &mut warnings,
            )
            .with_context(|| format!("material {}", m.name))?;
            let mat_new_assets: Vec<Id> = temp_scene
                .assets
                .0
                .keys()
                .filter(|k| !before_assets.contains(*k))
                .copied()
                .collect();
            updated_mat_assets.push((ma_old, mat_new_assets));
            // Preserve staged shader attribute rewrites (`.cycles.attr.*` and active UV promotion).
            if let Some(generic_set) = plan.mat_staged_generic_names.get(&ma_old) {
                for node in graph.nodes.values_mut() {
                    if node.ty == "attribute"
                        && let Some(graph::shader::Value::Str(name)) =
                            node.params.get("attribute").cloned()
                        && generic_set.contains(&name)
                    {
                        node.params.insert(
                            "attribute",
                            graph::shader::Value::Str(format!(".cycles.attr.{name}")),
                        );
                    }
                }
            }
            if let Some(uv_set) = plan.mat_active_uv_labels.get(&ma_old) {
                for (&node_id, node) in &mut graph.nodes {
                    if matches!(node.ty, "attribute" | "normal_map")
                        && let Some(graph::shader::Value::Str(name)) =
                            node.params.get("attribute").cloned()
                        && uv_set.contains(&name)
                    {
                        if node.ty == "attribute" {
                            if let Some(tc) = graph::shader::Node::named("texture_coordinate") { *node = tc; }
                            for link in graph.links.iter_mut().filter(|l| l.src == node_id) {
                                link.out = "UV";
                            }
                        } else {
                            node.params.remove("attribute");
                        }
                    }
                }
            }
            let id = key(b"MA", m.old);
            let new_axis = generated::lower(&m, &mut graph, &mut temp_scene, &dyn_objects)?;
            let old_axis = cached.axes.get(&id).copied();
            if new_axis != old_axis {
                // Generated projection axis changed; fall back so all meshes using this material re-project.
                return Ok(None);
            }
            // Check if UV requirement changed for a static mesh using this material.
            let old_needs_uv = cached.base_scene.materials.get(&id).is_some_and(|old_m| {
                old_m
                    .nodes
                    .values()
                    .any(|n| matches!(n.ty, "image_texture" | "normal_map"))
                    || old_m.links.iter().any(|l| l.out == "UV")
            });
            let new_needs_uv = graph
                .nodes
                .values()
                .any(|n| matches!(n.ty, "image_texture" | "normal_map"))
                || graph.links.iter().any(|l| l.out == "UV");
            if new_needs_uv && !old_needs_uv {
                return Ok(None);
            }
            cached.base_scene.materials.insert(id, graph.clone());
            patch.materials_put.push((id, graph));
        }
    }

    for (id, idx) in dyn_camera_indices {
        let o = &dyn_objects[idx];
        let Some(c) = blend.camera(o.data) else {
            continue;
        };
        let focus = camera_focus_target(&c).and_then(|old| {
            dyn_worlds.get(&old).copied().or_else(|| static_worlds.get(&old).copied())
        });
        let pose = matrix(local_scene.entities[&id].transform);
        let cam = camera(id, &c, pose, focus)?;
        if cached.base_scene.cameras.get(&id) != Some(&cam) {
            cached.base_scene.cameras.insert(id, cam.clone());
            patch.cameras_put.push((id, cam));
        }
    }

    for (id, idx) in dyn_light_indices {
        let o = &dyn_objects[idx];
        let Some(l_data) = blend.light(o.data) else {
            continue;
        };
        let pose = matrix(local_scene.entities[&id].transform);
        let l = lower_light_with_context(
            blend,
            id,
            &l_data,
            pose,
            &mut temp_scene,
            dir,
            &mut warnings,
        )?;
        if cached.base_scene.lights.get(&id) != Some(&l) {
            cached.base_scene.lights.insert(id, l.clone());
            patch.lights_put.push((id, l));
        }
    }

    // Reconcile any newly emitted dynamic material/world/light assets and resources.
    patch.resources.extend_from(temp_scene.resources);
    let mut new_asset_set = kept_mat_asset_ids;
    for &aid in &new_asset_set {
        new_dyn_asset_ids.push(aid);
    }
    for (aid, bytes) in temp_scene.assets.0 {
        if super::is_settings_asset(&bytes) {
            continue;
        }
        if new_asset_set.insert(aid) {
            new_dyn_asset_ids.push(aid);
        }
        patch.assets_put.push((aid, bytes));
    }
    for &old_aid in &plan.dyn_asset_ids {
        if !new_asset_set.contains(&old_aid) && !plan.static_asset_ids.contains(&old_aid) {
            patch.assets_remove.push(old_aid);
        }
    }

    // 5) Re-evaluate ONLY dynamic meshes (`dyn_bindings`)!
    let vertex_parents = vertex_parent_objects(blend, &dyn_objects);
    let mut eval_cages = HashMap::<u64, ParentCage>::new();
    // Track (positions_hash, indices_hash, optional deformed positions+normals for pointiness)
    // for dynamic meshes that have staged BAATTR02 attributes.
    let mut preview_topology = PreviewTopology::default();
    let staged_geom_ids: HashSet<Id> = plan.dyn_staged_attrs.iter().map(|e| e.geom_id).collect();
    let pointiness_geom_ids: HashSet<Id> = plan
        .dyn_staged_attrs
        .iter()
        .filter(|e| {
            e.attrs
                .iter()
                .any(|a| matches!(a.kind, CachedStagedAttrKind::Pointiness))
        })
        .map(|e| e.geom_id)
        .collect();
    let mut dyn_mesh_hashes: HashMap<Id, (H, H, usize)> = HashMap::new();
    let mut skin_row_digests = Vec::new();
    type PointinessInput = (graph::MeshArray<[f32; 3]>, graph::MeshArray<[f32; 3]>);
    let mut dyn_pointiness_data: HashMap<Id, PointinessInput> = HashMap::new();

    elapsed("build graph deltas");
    if !dyn_bindings.is_empty() {
        let mut remaining = usize::MAX;
        // Temporary scene to intern color attribute streams for dynamic meshes.
        let mut mesh_res_scene = Scene::default();
        for (mesh_old, users) in dyn_bindings {
            // Ultra-fast topology-preserving deform path for cached shape-key-only meshes:
            // zero .blend mesh decode, zero shape-key prepare, parallel SIMD blend,
            // bit-exact CSR parallel normals, zero UV/indices/tri_material/tri_flags rebuild!
            let all_no_mods = users.keys().all(|id| !dyn_evaluated.contains_key(id));
            let any_generated_axis = users
                .values()
                .any(|slots| slots.iter().any(|s| cached.axes.contains_key(s)));
            let plain_skin = if users.len() == 1 && !all_no_mods {
                let id = *users.keys().next().unwrap();
                dyn_evaluated.get(&id).and_then(|&idx| {
                    let owner = &dyn_objects[idx];
                    armature_only(blend, owner)
                        .then(|| skins.get(&owner.old).map(|positions| (id, positions, skin_deltas.get(&owner.old))))
                        .flatten()
                })
            } else {
                None
            };
            let previous_skin = plain_skin.and_then(|(id, _, _)| prev_snap.mesh(id));
            if let Some((id, positions, Some(delta))) = plain_skin
                && !any_generated_axis && !pointiness_geom_ids.contains(&id)
                && let Some(cached_dm) = plan.dyn_mesh_cache.get(&mesh_old)
                && let Some(deform_topo) = cached_dm.deform_topo()
                && let Some(previous) = &previous_skin
                && previous.indices == cached_dm.base_indices_hash
                && previous.vertices as usize == positions.len()
                && delta.ranges.iter().map(|range| range.len()).sum::<usize>() <= positions.len() / 32
                && previous.positions == delta.previous_hash()
            {
                let staged = staged_geom_ids.contains(&id);
                elapsed("match sparse skin streams");
                if delta.ranges.is_empty() {
                    if staged {
                        dyn_mesh_hashes.insert(id, (previous.positions, previous.indices, positions.len()));
                    }
                    continue;
                }
                if previous.flags == 0 && previous.normals != graph::NULL
                    && let Some(normals) = deform_topo.try_patch_skin_normals(&cached_dm.base_mesh, positions, &delta.ranges)
                {
                    if staged {
                        dyn_mesh_hashes.insert(id, (delta.positions_hash(positions), previous.indices, positions.len()));
                    }
                    elapsed("update sparse normal fans");
                    let rows = delta.ranges.iter().flat_map(|range| range.clone()).map(|row| (row, positions[row])).collect();
                    patch.mesh_rows.push(graph::MeshRowsPatch { id, positions: rows, normals });
                    skin_row_digests.push((id, &delta.current));
                    elapsed("stage sparse skin positions");
                    continue;
                }
            }
            if (all_no_mods || plain_skin.is_some())
                && !any_generated_axis
                && let Some(cached_dm) = plan.dyn_mesh_cache.get(&mesh_old)
                && let Some(deform_topo) = cached_dm.deform_topo()
                && let Some(deformed_positions) = if let Some((_, positions, _)) = plain_skin {
                    previous_skin.as_ref()
                        .filter(|mesh| mesh.indices == cached_dm.base_indices_hash)
                        .map(|_| positions.clone())
                } else {
                    cached_dm.prepared_shapes.as_ref().and_then(|prepared| {
                        prepared.evaluate(blend, frame, Some(actions_pair), &mut warnings).ok().map(graph::MeshArray::from)
                    })
                }
                && let Some(deformed_normals) =
                    deform_topo.try_deform_normals(&cached_dm.base_mesh, &deformed_positions)
            {
                elapsed("rebuild full normal stream");
                let any_baattr = users.keys().any(|id| staged_geom_ids.contains(id));
                let p_hash_opt = any_baattr.then(|| canonical_positions_hash(&deformed_positions));
                if users.len() == 1 {
                    let (id, _) = users.into_iter().next().unwrap();
                    if let Some(p_hash) = p_hash_opt {
                        dyn_mesh_hashes.insert(
                            id,
                            (p_hash, cached_dm.base_indices_hash, deformed_positions.len()),
                        );
                    }
                    if pointiness_geom_ids.contains(&id) {
                        dyn_pointiness_data.insert(
                            id,
                            (deformed_positions.clone(), deformed_normals.clone().into()),
                        );
                    }
                    patch.meshes_deform_put.push(MeshDeformPatch {
                        id,
                        positions: deformed_positions,
                        positions_hash: p_hash_opt,
                        normals: deformed_normals,
                        corner_normals: false,
                        attrs: None,
                    });
                } else {
                    for (id, _slots) in users {
                        if let Some(p_hash) = p_hash_opt
                            && staged_geom_ids.contains(&id)
                        {
                            dyn_mesh_hashes.insert(
                                id,
                                (p_hash, cached_dm.base_indices_hash, deformed_positions.len()),
                            );
                        }
                        if pointiness_geom_ids.contains(&id) {
                            dyn_pointiness_data.insert(
                                id,
                                (deformed_positions.clone(), deformed_normals.clone().into()),
                            );
                        }
                        patch.meshes_deform_put.push(MeshDeformPatch {
                            id,
                            positions: deformed_positions.clone(),
                            positions_hash: p_hash_opt,
                            normals: deformed_normals.clone(),
                            corner_normals: false,
                            attrs: None,
                        });
                    }
                }
                continue;
            }

            elapsed("enter full modifier fallback");
            let mut mesh = if let Some(cached_dm) = plan.dyn_mesh_cache.get(&mesh_old) {
                BlendMesh::clone(&cached_dm.base_mesh)
            } else {
                blend
                    .mesh(mesh_old)
                    .with_context(|| format!("mesh {mesh_old}"))?
            };
            let prepared = plan.dyn_mesh_cache.get(&mesh_old).and_then(|c| c.prepared_shapes.as_ref());
            let owner_of = |id: &Id| dyn_evaluated.get(id).map(|&idx| &dyn_objects[idx]);
            let needs_shape = |id: &Id| !owner_of(id).is_some_and(|o| skins.contains_key(&o.old));
            let mut cold_keys = None;
            if prepared.is_none() && users.keys().any(needs_shape) {
                match shapes::mesh_keys(blend, &mesh) {
                    Ok(keys) => cold_keys = keys,
                    Err(error) => warnings.push(format!("Mesh '{}': shape keys failed: {error}", mesh.name)),
                }
            }
            let keys = prepared.map(|p| &p.keys).or(cold_keys.as_ref());
            let active_key = |id: &Id| owner_of(id).and_then(|o| shapes::locked_key(blend, o.old));
            if let Some(keys) = keys && users.keys().any(|id| needs_shape(id) && active_key(id).is_none()) {
                let res = if let Some(prepared) = prepared {
                    prepared.evaluate(blend, frame, Some(actions_pair), &mut warnings)
                } else {
                    shapes::positions_with_keys(blend, keys, &mesh, frame, &mut warnings)
                };
                match res {
                    Ok(positions) => {
                        mesh.positions = positions;
                        mesh.normals.clear();
                        mesh.custom_normals = None;
                    }
                    Err(error) => {
                        warnings.push(format!("Mesh '{}': shape keys failed: {error}", mesh.name))
                    }
                }
            }
            for (mut id, slots) in users {
                let locked = if needs_shape(&id) {
                    active_key(&id).and_then(|i| shapes::locked_positions(keys?, i, &mesh))
                        .map(std::borrow::Cow::into_owned)
                } else {
                    None
                };
                let has_snapshot = locked.is_some();
                let mut cage_input = eval::MeshPositions::new(&mut mesh, locked);
                let mesh = cage_input.mesh();
                let mut eval_cage = None;
                let mut lowered_result = None;
                if let Some(&owner_idx) = dyn_evaluated.get(&id) {
                    let owner_object = &dyn_objects[owner_idx];
                    let worlds_ref = merged_worlds.get_or_insert_with(build_merged_worlds);
                    let nodes_context = eval::NodesContext::new(&dyn_objects, &skins, worlds_ref, &poses)
                        .with_vertex_parents(&vertex_parents)
                        .with_simzone_dir(dir)
                        .with_geometry_cache(Some(geometry_cache));
                    match eval::lower_in_with_cage_warnings(
                        blend,
                        mesh,
                        owner_object,
                        &slots,
                        skins.get(&owner_object.old).map(|points| points.to_vec()),
                        &mut remaining,
                        &nodes_context,
                        Some(&mut eval_cage),
                        &mut warnings,
                    ) {
                        Ok(result) => {
                            if !nodes_context.volume_outputs.borrow().is_empty()
                                || !nodes_context.curve_outputs.borrow().is_empty()
                            {
                                return Ok(None);
                            }
                            if vertex_parents.contains(&owner_object.old)
                                && let Some(cage) = &eval_cage
                            {
                                eval_cages.insert(owner_object.old, ParentCage::new(cage));
                            }
                            if result.indices.is_empty()
                                && blend.evaluation() == ba_blend::scene::InstanceMode::Render
                            {
                                // Empty evaluated mesh toggles geometry removal; fall back cleanly.
                                return Ok(None);
                            }
                            lowered_result = Some(result);
                        }
                        Err(error) => warnings.push(format!(
                            "Object '{}': modifier stack failed: {error}",
                            owner_object.name
                        )),
                    }
                }
                let mut lowered = if let Some(result) = lowered_result {
                    Arc::unwrap_or_clone(result)
                } else {
                    if let Some(&owner_idx) = dyn_evaluated.get(&id) {
                        let owner_object = &dyn_objects[owner_idx];
                        if !has_snapshot && !owner_object
                            .material_slots
                            .iter()
                            .any(|s| s.linked_to_object)
                        {
                            id = key(b"ME", mesh.old);
                            if let Some(ent) =
                                local_scene.entities.get_mut(&key(b"OB", owner_object.old))
                            {
                                ent.geometry = id;
                            }
                        }
                    }
                    geometry::lower(&mesh, slots)
                        .with_context(|| format!("mesh {}", mesh.name))?
                };
                if lowered.uv.is_empty()
                    && lowered.slots.iter().any(|slot| {
                        cached.base_scene.materials.get(slot).is_some_and(|material| {
                            material
                                .nodes
                                .values()
                                .any(|n| matches!(n.ty, "image_texture" | "normal_map"))
                                || material.links.iter().any(|link| link.out == "UV")
                        })
                    })
                {
                    lowered.uv = vec![[0.; 2]; lowered.indices.len() * 3].into();
                }
                generated::project(&mut lowered, &cached.axes);
                let color_source = eval_cage.as_deref().unwrap_or(&mesh);
                geometry::island_attribute(&color_source.edges, color_source.positions.len(),
                    &mut lowered, &cached.base_scene.materials, &mut mesh_res_scene.resources)?;
                if !color_source.colors.is_empty() {
                    let default_color = plan
                        .dyn_mesh_cache
                        .get(&mesh.old)
                        .and_then(|c| c.default_color.clone())
                        .or_else(|| {
                            blend.get(mesh.old).and_then(|raw| {
                                let render = raw.string("default_color_attribute");
                                if !render.is_empty() {
                                    return Some(render.to_owned());
                                }
                                let active = raw.string("active_color_attribute");
                                (!active.is_empty()).then(|| active.to_owned())
                            })
                        });
                    geometry::colors_with_default(
                        color_source,
                        default_color.as_deref(),
                        geometry::workbench_active_color(blend.get(mesh.old)),
                        &mut lowered,
                        &cached.base_scene.materials,
                        &mut mesh_res_scene.resources,
                    )?;
                }
                if staged_geom_ids.contains(&id) {
                    let p_hash = canonical_positions_hash(&lowered.positions);
                    let i_hash = canonical_indices_hash(&lowered.indices);
                    dyn_mesh_hashes.insert(id, (p_hash, i_hash, lowered.positions.len()));
                }
                if pointiness_geom_ids.contains(&id) {
                    dyn_pointiness_data.insert(
                        id,
                        (lowered.positions.clone(), lowered.normals.clone()),
                    );
                }
                if color_source.positions.len() == lowered.positions.len()
                    && color_source.face_offsets.len() >= 2
                {
                    // Skip cloning PreviewPolygons if topology is unchanged.
                    let poly_unchanged = cached.polygons.get(&id).is_some_and(|p| {
                        let p = p.view();
                        p.vertex_count == color_source.positions.len()
                            && p.face_offsets.len() == color_source.face_offsets.len()
                            && p.corner_verts.len() == color_source.corner_verts.len()
                            && !dyn_evaluated.contains_key(&id)
                    });
                    if !poly_unchanged {
                        let polygon = eval_cage.map(|cage| preview_topology.lower(cage))
                            .or_else(|| super::preview_polygons(&mesh, &lowered));
                        if let Some(polygon) = polygon {
                            Arc::make_mut(&mut cached.polygons).insert(id, polygon);
                        }
                    }
                } else {
                    Arc::make_mut(&mut cached.polygons).remove(&id);
                }
                patch.meshes_put.push((id, lowered));
            }
        }
        patch.resources.extend_from(mesh_res_scene.resources);
    }

    // 5b) Emit updated BAATTR02 assets for dynamic geometry objects in parallel,
    //     and remove previous frame's dynamic BAATTR02 assets so RSS stays flat!
    elapsed("finish dynamic meshes");
    let mut new_dyn_baattr_ids: Vec<Id> = Vec::new();
    if !plan.dyn_staged_attrs.is_empty() {
        enum BaattrJob {
            Ready {
                p_hash: H,
                i_hash: H,
                entity_id: Id,
                label: String,
                corners: bool,
                raw_bytes: Arc<Vec<u8>>,
            },
            Owned {
                p_hash: H,
                i_hash: H,
                entity_id: Id,
                label: String,
                corners: bool,
                raw_bytes: Vec<u8>,
            },
        }
        let mut jobs: Vec<BaattrJob> = Vec::new();
        for entry in &plan.dyn_staged_attrs {
            let Some(&(p_hash, i_hash, v_count)) = dyn_mesh_hashes.get(&entry.geom_id) else {
                continue;
            };
            for attr in &entry.attrs {
                match &attr.kind {
                    CachedStagedAttrKind::StaticPoint {
                        raw_bytes,
                        expected_verts,
                    } if *expected_verts == v_count => {
                        jobs.push(BaattrJob::Ready {
                            p_hash,
                            i_hash,
                            entity_id: entry.entity_id,
                            label: attr.label.clone(),
                            corners: false,
                            raw_bytes: Arc::clone(raw_bytes),
                        });
                    }
                    CachedStagedAttrKind::StaticCornerOrFace {
                        domain,
                        values,
                        cached_raw_bytes,
                        cached_indices_hash,
                    } => {
                        if *cached_indices_hash == i_hash {
                            jobs.push(BaattrJob::Ready {
                                p_hash,
                                i_hash,
                                entity_id: entry.entity_id,
                                label: attr.label.clone(),
                                corners: true,
                                raw_bytes: Arc::clone(cached_raw_bytes),
                            });
                        } else if let Some(cached_dm) = plan.dyn_mesh_cache.get(&entry.mesh_old) {
                            // Quad diagonal flipped -> fall back cleanly to full lower_impl for exact corner expansion!
                            let _ = (domain, values, cached_dm);
                            return Ok(None);
                        }
                    }
                    CachedStagedAttrKind::StaticUv {
                        uv_name: _,
                        cached_raw_bytes,
                        cached_indices_hash,
                    } => {
                        if *cached_indices_hash == i_hash {
                            jobs.push(BaattrJob::Ready {
                                p_hash,
                                i_hash,
                                entity_id: entry.entity_id,
                                label: attr.label.clone(),
                                corners: true,
                                raw_bytes: Arc::clone(cached_raw_bytes),
                            });
                        } else {
                            return Ok(None);
                        }
                    }
                    CachedStagedAttrKind::Pointiness => {
                        if let Some(cached_dm) = plan.dyn_mesh_cache.get(&entry.mesh_old)
                            && let Some((pos, nrm)) = dyn_pointiness_data.get(&entry.geom_id)
                        {
                            let mut cage = BlendMesh::clone(&cached_dm.base_mesh);
                            cage.positions.clear();
                            cage.positions.extend_from_slice(pos);
                            if let Some(raw) =
                                surface::shader_attributes::compute_pointiness_bytes(&cage, nrm)
                            {
                                jobs.push(BaattrJob::Owned {
                                    p_hash,
                                    i_hash,
                                    entity_id: entry.entity_id,
                                    label: attr.label.clone(),
                                    corners: false,
                                    raw_bytes: raw,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let encoded: Vec<(Id, H, Vec<u8>)> = if jobs.len() > 1 {
            std::thread::scope(|scope| {
                let handles: Vec<_> = jobs
                    .into_iter()
                    .map(|job| {
                        scope.spawn(move || match job {
                            BaattrJob::Ready {
                                p_hash,
                                i_hash,
                                entity_id,
                                label,
                                corners,
                                raw_bytes,
                            } => surface::shader_attributes::encode_baattr02_hashed(
                                p_hash,
                                i_hash,
                                entity_id,
                                &label,
                                corners,
                                &raw_bytes,
                            ),
                            BaattrJob::Owned {
                                p_hash,
                                i_hash,
                                entity_id,
                                label,
                                corners,
                                raw_bytes,
                            } => surface::shader_attributes::encode_baattr02_hashed(
                                p_hash,
                                i_hash,
                                entity_id,
                                &label,
                                corners,
                                &raw_bytes,
                            ),
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("baattr02 worker"))
                    .collect()
            })
        } else {
            jobs.into_iter()
                .map(|job| match job {
                    BaattrJob::Ready {
                        p_hash,
                        i_hash,
                        entity_id,
                        label,
                        corners,
                        raw_bytes,
                    } => surface::shader_attributes::encode_baattr02_hashed(
                        p_hash,
                        i_hash,
                        entity_id,
                        &label,
                        corners,
                        &raw_bytes,
                    ),
                    BaattrJob::Owned {
                        p_hash,
                        i_hash,
                        entity_id,
                        label,
                        corners,
                        raw_bytes,
                    } => surface::shader_attributes::encode_baattr02_hashed(
                        p_hash,
                        i_hash,
                        entity_id,
                        &label,
                        corners,
                        &raw_bytes,
                    ),
                })
                .collect()
        };
        let mut new_baattr_set = HashSet::with_capacity(encoded.len());
        for (aid, slab_h, data) in encoded {
            new_baattr_set.insert(aid);
            new_dyn_baattr_ids.push(aid);
            patch.assets_put_prehashed.push((aid, slab_h, data));
        }
        for &old_aid in &plan.dyn_baattr_ids {
            if !new_baattr_set.contains(&old_aid) && !plan.static_asset_ids.contains(&old_aid) {
                patch.assets_remove.push(old_aid);
            }
        }
    }

    // 6) Vertex parenting (`partype == 5 | 6`) for any dynamic objects.
    if plan.dyn_has_constraints_or_rigs {
        for o in &dyn_objects {
            let Some(raw) = blend.get(o.old) else {
                continue;
            };
            let partype = raw.int("partype") & 15;
            if !matches!(partype, 5 | 6) {
                continue;
            }
            let parent = raw.ptr("parent");
            let parent_eval_id = key(b"evaluated", parent);
            let cage = eval_cages.get(&parent)
                .or_else(|| cached.cages.get(&parent_eval_id).map(Arc::as_ref));
            let vertices = skins.get(&parent);
            if cage.is_none() && vertices.is_none() {
                // The full path also resolves unmodified and non-mesh parents.
                return Ok(None);
            }
            let Some(&par_world) = dyn_worlds
                .get(&parent)
                .or_else(|| static_worlds.get(&parent))
            else {
                continue;
            };
            let Some(parent_local) = animation::parent_local(blend, raw, frame) else {
                continue;
            };
            let get_v = |idx: i64| {
                if let Some(cage) = cage { cage.vertex(raw, idx) }
                else { parent_vertex(vertices?.as_slice(), idx) }
            };
            let parentinv = raw.field("parentinv")
                .map(|_| Mat4::from_cols_array(&raw.floats::<16>("parentinv")))
                .unwrap_or(Mat4::IDENTITY);
            let parmat = if partype == 5 {
                let Some(v1) = get_v(raw.int("par1")) else {
                    continue;
                };
                Mat4::from_translation(par_world.transform_point3(v1))
            } else {
                let (Some(v1), Some(v2), Some(v3)) = (
                    get_v(raw.int("par1")),
                    get_v(raw.int("par2")),
                    get_v(raw.int("par3")),
                ) else {
                    continue;
                };
                triangle_parent_matrix(par_world, [v1, v2, v3])
            };
            let solved = parmat * parentinv * parent_local;
            if solved.is_finite()
                && solved.determinant() != 0.0
                && let Some(ent) = local_scene.entities.get_mut(&key(b"OB", o.old))
            {
                let cols = solved.to_cols_array_2d();
                ent.transform = std::array::from_fn(|i| cols[i % 4][i / 4]);
            }
        }
    }

    // 7) Attach `object_info` color attribute on dynamic mesh entities if used,
    //    and collect ONLY actually dynamic entities into `patch.entities_put`.
    for o in &dyn_objects {
        if !plan.dyn_xform_obs.contains(&o.old) && !plan.dyn_geom_obs.contains(&o.old) {
            continue;
        }
        let eid = key(b"OB", o.old);
        let Some(mut ent) = local_scene.entities.remove(&eid) else {
            continue;
        };
        if o.ty == ObjectType::Mesh {
            let slots: Vec<Id> = if o.material_slots.is_empty() {
                vec![key(b"MA", 0)]
            } else {
                o.material_slots
                    .iter()
                    .map(|slot| key(b"MA", slot.material))
                    .collect()
            };
            let uses_object_info = slots.iter().any(|mid| {
                cached
                    .base_scene
                    .materials
                    .get(mid)
                    .is_some_and(|m| m.nodes.values().any(|node| node.ty == "object_info"))
            });
            if uses_object_info
                && let Some(color) = object_color_property(blend.get(o.old))
                && color != [1.; 4]
                && color.iter().all(|v| v.is_finite())
            {
                let name = patch.resources.string("color")?;
                let data = patch.resources.raw(
                    8,
                    color.into_iter().flat_map(geometry::color_bytes).collect(),
                )?;
                let attrs = patch.resources.attributes(&mut [graph::Attribute {
                    name,
                    domain: 9,
                    format: 8,
                    semantic: 0,
                    flags: 0,
                    count: 1,
                    data,
                }])?;
                ent.attrs = attrs;
            }
        }
        if prev_snap.entity(eid).as_ref() != Some(&ent) {
            cached.base_scene.entities.insert(eid, ent.clone());
            patch.entities_put.push(ent);
        }
    }

    // 8) Patch the previous validated snapshot incrementally!
    elapsed("finish material and entity deltas");
    let removed_lights = patch.lights_remove.clone();
    let next = Arc::new(prev_snap.patch_incremental(patch)?);
    for id in removed_lights {
        cached.base_scene.lights.remove(&id);
    }
    elapsed("patch and validate snapshot");
    for (id, digest) in skin_row_digests {
        if let Some((positions, _)) = next.mesh_stream_hashes(id) {
            let _ = digest.set(positions);
        }
    }
    cached.snapshot = Some(Arc::clone(&next));
    cached.base_scene.frame = frame_i32;
    cached.base_scene.subframe = subframe;
    cached.frame_bits = fb;
    cached.subframe_bits = sb;
    // Incremental frame patching mutates `base_scene` without recomputing
    // full-scene `worlds_hash`/`skins_hash`; invalidate them so a later
    // `authored_rev` miss at the original frame cannot reuse this frame.
    cached.pose_hashes_valid = false;
    if render_changed {
        cached.base_scene.render.camera = cur_cam_id;
        cached.base_scene.render.seed = seed;
    }
    if let Some(plan_mut) = cached.plan.as_mut() {
        plan_mut.dyn_asset_ids = new_dyn_asset_ids;
        for (ma_old, digest) in updated_mat_digests {
            plan_mut.last_mat_digests.insert(ma_old, digest);
        }
        for (ma_old, aids) in updated_mat_assets {
            plan_mut.dyn_mat_assets.insert(ma_old, aids);
        }
        if !plan_mut.dyn_staged_attrs.is_empty() {
            plan_mut.dyn_baattr_ids = new_dyn_baattr_ids;
        }
        if bacyc_changed {
            plan_mut.last_bacyc_asset = cur_bacyc;
        }
    }
    let warnings = if retain_warnings {
        debug_assert!(warnings.is_empty());
        cached.warnings.clone()
    } else {
        let warnings = super::unique_warnings(warnings);
        cached.warnings.clone_from(&warnings);
        cached.modifier_diagnostics = None;
        warnings
    };
    Ok(Some((next, warnings, Arc::clone(&cached.polygons))))
}

#[derive(Clone, Copy)]
struct OwnerDigest {
    revision: u64,
    all: H,
    geometry: H,
}

#[derive(Default)]
pub(super) struct OwnerHashes(HashMap<u64, OwnerDigest>);

/// Combine the per-owner digests in file order. The full dependency rebuild
/// can visit the ID directory without rehashing untouched payloads.
pub(super) struct BlendHashes {
    pub non_scene: H,
    pub geometry_assets: H,
    pub materials: H,
    pub world: H,
    pub scene_struct: H,
}

impl BlendHashes {
    pub(super) fn compute(blend: &Blend<'_>, cached: &mut OwnerHashes) -> Self {
        let mut non_scene_h = blake3::Hasher::new();
        let mut geom_h = blake3::Hasher::new();
        let mut mat_h = blake3::Hasher::new();
        let mut world_h = blake3::Hasher::new();
        let mut scene_h = blake3::Hasher::new();

        // Scene header metadata for scene_struct_hash.
        scene_h.update(&blend.header().version.to_le_bytes());
        if let Some(glob) = blend.ids("GLOB").next() {
            scene_h.update(&glob.ptr("curscene").to_le_bytes());
            scene_h.update(&glob.ptr("cur_view_layer").to_le_bytes());
            scene_h.update(&glob.int("subversion").to_le_bytes());
        }
        let source = source_scene(blend);
        let source_old = source.map_or(0, |s| s.old());
        let excluded = source
            .map(super::excluded_scene_data)
            .unwrap_or_default();
        if let Some(scene) = source {
            scene_h.update(&scene.old().to_le_bytes());
            if let Some(view) = crate::dom::render::active_render_view(source) {
                scene_h.update(&[1]).update(view.as_bytes());
                scene_h.update(&scene.int("r.views_format").to_le_bytes());
                mat_h.update(&[1]).update(view.as_bytes());
            }
            for field in ["world", "master_collection", "toolsettings", "adt"] {
                scene_h.update(&scene.ptr(field).to_le_bytes());
            }
            for field in [
                "view_layers.first",
                "view_layers.last",
                "base.first",
                "base.last",
            ] {
                scene_h.update(&scene.ptr(field).to_le_bytes());
            }
            if let Some(render) = scene.field("r") {
                scene_h.update(&render.int("mode").to_le_bytes());
                scene_h.update(&render.float("blurfac").to_bits().to_le_bytes());
                scene_h.update(&render.int("motion_blur_position").to_le_bytes());
                scene_h.update(&render.int("alphamode").to_le_bytes());
                scene_h.update(&render.int("actlay").to_le_bytes());
                scene_h.update(&render.int("simplify_subsurf").to_le_bytes());
                scene_h.update(&render.int("simplify_subsurf_render").to_le_bytes());
                scene_h.update(
                    &render
                        .float("simplify_particles_render")
                        .to_bits()
                        .to_le_bytes(),
                );
            }
        }

        let is_scene_meta = |owner: &ba_blend::BlockMeta| matches!(
            &owner.code,
            b"SC\0\0" | b"GLOB" | b"WM\0\0" | b"SCR\0" | b"WS\0\0"
        );
        let is_patchable = |owner: &ba_blend::BlockMeta| super::CHANNEL_PATCHABLE.contains(&&owner.code);
        let tracked_revision = |owner: &ba_blend::BlockMeta| blend.id_revision(owner.old).filter(|_| {
            blend.id_block_meta(owner.old).is_some_and(|b| b.code == owner.code)
        });
        fn owner_digest<'p>(
            owner: ba_blend::BlockMeta, patchable: bool, revision: u64,
            group: impl Iterator<Item = (ba_blend::BlockMeta, &'p [u8])>,
        ) -> OwnerDigest {
            let mut all = blake3::Hasher::new();
            let mut data = blake3::Hasher::new();
            for (block, payload) in group {
                super::hash_block(&mut all, block, payload);
                if owner.code == *b"OB\0\0" && block.code == *b"DATA" {
                    super::hash_block(&mut data, block, payload);
                }
            }
            let all = *all.finalize().as_bytes();
            OwnerDigest {
                revision,
                all,
                geometry: if patchable { *data.finalize().as_bytes() } else { all },
            }
        }
        // A newly opened file has no digest yet. Fill them on the worker
        // pool; the ordered pass below then only combines them.
        if cached.0.is_empty() {
            use rayon::prelude::*;
            let mut owners = Vec::new();
            blend.visit_file_owners(|owner, group| {
                if !is_scene_meta(&owner) && let Some(revision) = tracked_revision(&owner) {
                    owners.push((owner, revision, group.collect::<Vec<_>>()));
                }
            });
            let digests: Vec<_> = owners.into_par_iter().map(|(owner, revision, group)| {
                (owner.old, owner_digest(owner, is_patchable(&owner), revision, group.into_iter()))
            }).collect();
            for (old, digest) in digests {
                cached.0.entry(old).or_insert(digest);
            }
        }

        let block_count = blend.visit_file_owners(|owner, group| {
            let is_scene_meta = is_scene_meta(&owner);
            if is_scene_meta {
                if owner.code == *b"SC\0\0" && source.is_some() && owner.old == source_old {
                    for (block, payload) in group.skip(1).filter(|(b, _)| !excluded.contains(&b.old)) {
                        super::hash_block(&mut scene_h, block, payload);
                    }
                }
                return;
            }
            let patchable = is_patchable(&owner);
            let revision = tracked_revision(&owner);
            let mut compute = |revision| owner_digest(owner, patchable, revision, &mut *group);
            let digest = if let Some(revision) = revision {
                let entry = cached.0.entry(owner.old);
                *match entry {
                    std::collections::hash_map::Entry::Occupied(mut entry) => {
                        if entry.get().revision != revision {
                            *entry.get_mut() = compute(revision);
                        }
                        entry.into_mut()
                    }
                    std::collections::hash_map::Entry::Vacant(entry) => entry.insert(compute(revision)),
                }
            } else {
                compute(0)
            };
            non_scene_h.update(&owner.old.to_le_bytes()).update(&digest.all);
            if !patchable || owner.code == *b"OB\0\0" {
                geom_h.update(&owner.old.to_le_bytes()).update(&digest.geometry);
            }
            if patchable {
                geom_h.update(&owner.code).update(&owner.old.to_le_bytes());
            }
            if matches!(&owner.code, b"MA\0\0" | b"NT\0\0") {
                mat_h.update(&owner.old.to_le_bytes()).update(&digest.all);
            }
            if owner.code == *b"WO\0\0" {
                world_h.update(&owner.old.to_le_bytes()).update(&digest.all);
            }
        });
        geom_h.update(&(block_count as u64).to_le_bytes());
        if cached.0.len() > block_count.saturating_mul(2) {
            cached.0.retain(|&old, _| blend.id_revision(old).is_some());
        }

        Self {
            non_scene: *non_scene_h.finalize().as_bytes(),
            geometry_assets: *geom_h.finalize().as_bytes(),
            materials: *mat_h.finalize().as_bytes(),
            world: *world_h.finalize().as_bytes(),
            scene_struct: *scene_h.finalize().as_bytes(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::dom::{Kind, NativeEngine, ResetSpec};
    use serde_json::json;

    fn factory() -> NativeEngine {
        let bytes = ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()
        .unwrap();
        NativeEngine::from_bytes(&bytes).unwrap()
    }

    fn assert_matches_uncached(engine: &NativeEngine, names: &[&str], label: &str) {
        let fresh = NativeEngine::from_bytes(engine.exact_save()).unwrap();
        let cached_snap = engine.snapshot();
        let fresh_snap = fresh.snapshot();
        for &name in names {
            let c_id = engine.object_entity_id(name).unwrap_or_else(|| panic!("{label}: missing cached {name}"));
            let f_id = fresh.object_entity_id(name).unwrap_or_else(|| panic!("{label}: missing fresh {name}"));
            let c_ent = cached_snap.entity(c_id).unwrap();
            let f_ent = fresh_snap.entity(f_id).unwrap();
            assert_eq!(c_ent.visibility, f_ent.visibility, "{label} {name} visibility");
            for i in 0..12 {
                assert!(
                    (c_ent.transform[i] - f_ent.transform[i]).abs() < 1e-5,
                    "{label} {name} transform[{i}]: cached={} fresh={}",
                    c_ent.transform[i],
                    f_ent.transform[i]
                );
            }
            if c_ent.geometry != [0; 16] {
                let c_mesh = crate::dom::eval::evaluated_mesh(&cached_snap, c_id).unwrap();
                let f_mesh = crate::dom::eval::evaluated_mesh(&fresh_snap, f_id).unwrap();
                assert_eq!(c_mesh.positions.len(), f_mesh.positions.len(), "{label} {name} vert count");
                assert_eq!(c_mesh.triangles, f_mesh.triangles, "{label} {name} triangles");
                for (vi, (a, b)) in c_mesh.positions.iter().zip(&f_mesh.positions).enumerate() {
                    for axis in 0..3 {
                        assert!(
                            (a[axis] - b[axis]).abs() < 1e-5,
                            "{label} {name} pos[{vi}][{axis}]: cached={} fresh={}",
                            a[axis],
                            b[axis]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn shared_mesh_shape_preview_keeps_each_objects_active_key() {
        let mut eng = factory();
        let first = eng.find(Kind::Object, "Cube").unwrap();
        let mesh = eng.ptr(first, "data").unwrap().unwrap();
        let second = eng.create_object("Second", Some(mesh)).unwrap();
        eng.create_object("Mixed", Some(mesh)).unwrap();
        let basis = eng.shape_key_add(first, "Basis", false).unwrap();
        let points = eng.key_block_points(basis).unwrap();
        let low = eng.shape_key_add(first, "Low", false).unwrap();
        let high = eng.shape_key_add(first, "High", false).unwrap();
        for (key, height) in [(low, 3.), (high, 6.)] {
            let mut moved = points.clone();
            for p in &mut moved {
                p[2] += height;
            }
            eng.key_block_set_points_flat(key, moved.as_flattened()).unwrap();
        }
        eng.keyframes_insert(low, "value", &[(1.0, vec![0.0]), (10.0, vec![0.5])]).unwrap();
        eng.set_json(high, "value", json!(0.25)).unwrap();
        for (object, index) in [(first, 1), (second, 2)] {
            eng.set_json(object, "show_only_shape_key", json!(true)).unwrap();
            eng.set_json(object, "active_shape_key_index", json!(index)).unwrap();
        }
        let expect = |eng: &NativeEngine, heights: [f32; 3]| {
            let names = ["Cube", "Second", "Mixed"];
            assert_matches_uncached(eng, &names, "per-object shape preview");
            for (name, height) in names.into_iter().zip(heights) {
                let mesh = eng.evaluated_mesh_named(name).unwrap();
                let z_min = |pts: &[[f32; 3]]| pts.iter().map(|p| p[2]).fold(f32::INFINITY, f32::min);
                assert!((z_min(&mesh.positions) - z_min(&points) - height).abs() < 1e-6, "{name}");
            }
        };
        eng.frame_set(1).unwrap();
        expect(&eng, [3., 6., 1.5]);
        eng.frame_set(10).unwrap();
        expect(&eng, [3., 6., 3.]);
        eng.set_json(high, "mute", json!(true)).unwrap();
        expect(&eng, [3., 0., 1.5]);
        eng.set_json(second, "active_shape_key_index", json!(1)).unwrap();
        expect(&eng, [3., 3., 1.5]);
        eng.set_json(second, "show_only_shape_key", json!(false)).unwrap();
        expect(&eng, [3., 1.5, 1.5]);
        eng.vertex_group_new(first, "Quarter").unwrap();
        eng.vertex_group_assign(first, "Quarter", &[], &vec![0.25; points.len()], 0).unwrap();
        eng.set_json(high, "mute", json!(false)).unwrap();
        eng.set_json(high, "vertex_group", json!("Quarter")).unwrap();
        eng.set_json(second, "active_shape_key_index", json!(2)).unwrap();
        eng.set_json(second, "show_only_shape_key", json!(true)).unwrap();
        expect(&eng, [3., 1.5, 1.875]);
    }

    #[test]
    fn adversarial_animated_parent_driven_material_shape_key_modifier_target_and_constraints() {
        let mut eng = factory();
        let cube = eng.find(Kind::Object, "Cube").unwrap();

        // 1) Animated parent + static child (child has ZERO F-curves of its own!)
        let parent = eng.create_object("AnimParent", None).unwrap();
        eng.keyframes_insert(
            parent,
            "location",
            &[(1.0, vec![0.0, 0.0, 0.0]), (10.0, vec![9.0, -4.0, 3.0])],
        )
        .unwrap();
        let child_mesh = eng.copy_id(eng.ptr(cube, "data").unwrap().unwrap()).unwrap();
        let child = eng.create_object("StaticChild", Some(child_mesh)).unwrap();
        eng.set_json(child, "location", json!([1.0, 2.0, 0.0])).unwrap();
        eng.set_ptr(child, "parent", Some(parent)).unwrap();

        // 2) Static follower with COPY_LOCATION constraint targeting animated parent
        let follower_mesh = eng.copy_id(eng.ptr(cube, "data").unwrap().unwrap()).unwrap();
        let follower = eng.create_object("ConstrainedFollower", Some(follower_mesh)).unwrap();
        let con = eng.create_constraint(follower, "COPY_LOCATION", "CopyLoc").unwrap();
        eng.set_ptr(con, "target", Some(parent)).unwrap();

        // 3) Animated shape key on mesh
        let sk_mesh = eng.copy_id(eng.ptr(cube, "data").unwrap().unwrap()).unwrap();
        let sk_obj = eng.create_object("ShapeKeyObj", Some(sk_mesh)).unwrap();
        let _basis = eng.shape_key_add(sk_obj, "Basis", false).unwrap();
        let morph = eng.shape_key_add(sk_obj, "Morph", false).unwrap();
        let mut pts = eng.key_block_points(morph).unwrap();
        for p in &mut pts {
            p[2] += 1.5;
        }
        let flat: Vec<f32> = pts.iter().flat_map(|p| *p).collect();
        eng.key_block_set_points_flat(morph, &flat).unwrap();
        eng.keyframes_insert(morph, "value", &[(1.0, vec![0.0]), (10.0, vec![1.0])]).unwrap();

        // 4) Static object with MIRROR modifier targeting animated Empty (modifier target!)
        let mirror_axis = eng.create_object("AnimMirrorAxis", None).unwrap();
        eng.keyframes_insert(
            mirror_axis,
            "location",
            &[(1.0, vec![2.0, 0.0, 0.0]), (10.0, vec![5.0, 0.0, 0.0])],
        )
        .unwrap();
        let mir_mesh = eng.copy_id(eng.ptr(cube, "data").unwrap().unwrap()).unwrap();
        let mir_obj = eng.create_object("MirroredObj", Some(mir_mesh)).unwrap();
        let mir_mod = eng.create_modifier(mir_obj, "MIRROR", "Mirror").unwrap();
        eng.set_ptr(mir_mod, "mirror_object", Some(mirror_axis)).unwrap();

        // 5) Driven material on Cube
        let mat = eng.create(Kind::Material, "DrivenMat").unwrap();
        eng.enable_nodes(mat).unwrap();
        let drv = eng.driver_add(mat, "roughness", 0).unwrap()[0];
        eng.driver_set_expression(drv, "0.1 + frame * 0.05").unwrap();
        let cube_mesh = eng.ptr(cube, "data").unwrap().unwrap();
        eng.clear_materials(cube_mesh).unwrap();
        eng.append_material(cube_mesh, mat).unwrap();

        // 6) Static props with Subsurf that MUST stay cached across frames
        for i in 0..10 {
            let sm = eng.copy_id(cube_mesh).unwrap();
            let so = eng.create_object(&format!("StaticProp_{i}"), Some(sm)).unwrap();
            eng.set_json(so, "location", json!([i as f32 * 3.0, 10.0, 0.0])).unwrap();
            let sub = eng.create_modifier(so, "SUBSURF", "Subsurf").unwrap();
            eng.set_json(sub, "render_levels", json!(1)).unwrap();
        }

        // Warm frame 1
        eng.frame_set(1).unwrap();
        let _ = eng.snapshot();
        let (h0, m0) = eng.eval_cache_stats();

        let checked = [
            "Cube",
            "StaticChild",
            "ConstrainedFollower",
            "ShapeKeyObj",
            "MirroredObj",
            "StaticProp_0",
            "StaticProp_9",
        ];

        for frame in [2, 5, 10, 3] {
            eng.frame_set(frame).unwrap();
            assert_matches_uncached(&eng, &checked, &format!("frame {frame}"));
        }

        let (h1, m1) = eng.eval_cache_stats();
        assert!(h1 >= h0 + 4, "expected cache hits across frame seeks: h0={h0} h1={h1}");
        assert_eq!(m1, m0, "no full cache misses during frame seeks");

        // 7) Dirty invalidation: mutate StaticProp_0 location & verify immediate update + authored_rev bump
        let rev_before = eng.authored_rev();
        let prop0 = eng.find(Kind::Object, "StaticProp_0").unwrap();
        eng.set_json(prop0, "location", json!([42.0, -7.0, 3.0])).unwrap();
        assert_ne!(eng.authored_rev(), rev_before, "mutation must bump authored_rev");
        assert_matches_uncached(&eng, &checked, "after static prop mutation");

        // 8) Ephemeral denoise_use_gpu_override preserves authored_rev, updates BACYC001,
        //    and reverts cleanly without copying or mutating the authored blend.
        let rev_before_ov = eng.authored_rev();
        let prev_ov = eng.set_denoise_use_gpu_override(Some(true));
        assert_eq!(prev_ov, None);
        eng.flush_deferred().unwrap();
        assert_eq!(eng.authored_rev(), rev_before_ov);
        let scene_h = eng.active_scene().unwrap();
        assert_eq!(
            eng.get_json(scene_h, "cycles.denoising_use_gpu")
                .unwrap()
                .as_bool(),
            Some(true)
        );
        eng.set_denoise_use_gpu_override(prev_ov);
        eng.flush_deferred().unwrap();

        // 9) Reset / open isolation: file_reset clears cache and bumps authored_rev
        let rev_before_reset = eng.authored_rev();
        eng.file_reset(320, 240, 4, 24).unwrap();
        assert_ne!(eng.authored_rev(), rev_before_reset);
        assert!(eng.find(Kind::Object, "StaticProp_0").is_err());
    }

    #[test]
    fn same_frame_pose_edit_updates_skinned_mesh_and_bone_children() {
        let mut eng = factory();
        let cube = eng.find(Kind::Object, "Cube").unwrap();
        let data = eng.create(Kind::Armature, "Rig").unwrap();
        let rig = eng.create_object("Rig", Some(data)).unwrap();
        eng.create_bone(data, "Bone", [0.; 3], [0., 1., 0.], None).unwrap();
        eng.ensure_object_pose(rig).unwrap();
        let bone = eng.find_pose_bone(rig, "Bone").unwrap();
        eng.vertex_group_assign(cube, "Bone", &[], &[1.; 8], 0).unwrap();
        let modifier = eng.create_modifier(cube, "ARMATURE", "Skin").unwrap();
        eng.set_ptr(modifier, "object", Some(rig)).unwrap();
        let child_mesh = eng.copy_id(eng.ptr(cube, "data").unwrap().unwrap()).unwrap();
        let child = eng.create_object("Bone Child", Some(child_mesh)).unwrap();
        eng.set_ptr(child, "parent", Some(rig)).unwrap();
        eng.set_json(child, "parent_type", json!("BONE")).unwrap();
        eng.set_json(child, "parent_bone", json!("Bone")).unwrap();
        eng.depsgraph_update().unwrap();
        let mesh_positions = |eng: &NativeEngine| {
            let id = eng.object_entity_id("Cube").unwrap();
            crate::dom::eval::evaluated_mesh(&eng.snapshot(), id).unwrap().positions
        };
        let start = mesh_positions(&eng);
        for z in [0.5f32, -0.25] {
            let (hits, misses) = eng.eval_cache_stats();
            eng.set_json(bone, "location", json!([0., 0., z])).unwrap();
            eng.depsgraph_update().unwrap();
            let (after_hits, after_misses) = eng.eval_cache_stats();
            assert!(after_hits > hits && after_misses == misses, "pose edit rebuilt the scene");
            for (before, after) in start.iter().zip(mesh_positions(&eng)) {
                assert!((after[2] - before[2] - z).abs() < 1e-5);
            }
            assert_matches_uncached(&eng, &["Cube", "Bone Child"], "same-frame pose edit");
        }
    }

    /// Every edit starts from the skins, meshes and actions the last evaluation kept.
    #[test]
    fn edits_to_a_rigged_scene_match_a_fresh_open() {
        let mut eng = factory();
        let cube = eng.find(Kind::Object, "Cube").unwrap();
        let source = eng.ptr(cube, "data").unwrap().unwrap();
        let data = eng.create(Kind::Armature, "Rig").unwrap();
        let rig = eng.create_object("Rig", Some(data)).unwrap();
        eng.create_bone(data, "Bone", [0.; 3], [0., 1., 0.], None).unwrap();
        eng.create_bone(data, "Tip", [0., 1., 0.], [0., 2., 1.], None).unwrap();
        eng.ensure_object_pose(rig).unwrap();
        let bone = eng.find_pose_bone(rig, "Bone").unwrap();
        eng.keyframes_insert(rig, "pose.bones[\"Tip\"].location",
            &[(1., vec![0.; 3]), (10., vec![0., 2., 1.])]).unwrap();
        let parent = eng.create_object("Parent", None).unwrap();
        let names = ["Weighted", "Envelope", "Child"];
        let mut objects = Vec::new();
        for name in names {
            let mesh = eng.copy_id(source).unwrap();
            let object = eng.create_object(name, Some(mesh)).unwrap();
            eng.vertex_group_assign(object, "Bone", &[], &[0.75; 8], 0).unwrap();
            eng.vertex_group_assign(object, "Tip", &[], &[0.25; 8], 0).unwrap();
            let skin = eng.create_modifier(object, "ARMATURE", "Skin").unwrap();
            eng.set_ptr(skin, "object", Some(rig)).unwrap();
            eng.set_bool(skin, "use_bone_envelopes", name == "Envelope").unwrap();
            if name != "Weighted" {
                eng.set_ptr(object, "parent", Some(parent)).unwrap();
            }
            objects.push(object);
        }
        let material = eng.create(Kind::Material, "Paint").unwrap();
        eng.append_material(objects[0], material).unwrap();
        eng.depsgraph_update().unwrap();
        type Edit = Box<dyn Fn(&mut NativeEngine, f32)>;
        let (weighted, envelope, child) = (objects[0], objects[1], objects[2]);
        let edits: Vec<(&str, Edit)> = vec![
            ("move weighted", Box::new(move |e, t| e.set_vec(weighted, "location", &[t, 0., 0.]).unwrap())),
            ("turn envelope", Box::new(move |e, t| e.set_vec(envelope, "rotation_euler", &[0., t, 0.]).unwrap())),
            ("scale child", Box::new(move |e, t| e.set_vec(child, "scale", &[1. + t, 1., 1.]).unwrap())),
            ("move parent", Box::new(move |e, t| e.set_vec(parent, "location", &[0., t, t]).unwrap())),
            ("move rig", Box::new(move |e, t| e.set_vec(rig, "location", &[t, t, 0.]).unwrap())),
            ("pose", Box::new(move |e, t| e.set_vec(bone, "location", &[0., 0., t]).unwrap())),
            ("frame", Box::new(|e, t| { e.frame_set((t * 8.) as i32).unwrap(); })),
            ("material", Box::new(move |e, t| e.set_vec(material, "diffuse_color", &[t, 0., 0., 1.]).unwrap())),
            ("weights", Box::new(move |e, t| {
                e.vertex_group_assign(weighted, "Tip", &[0, 1, 2], &[t; 3], 0).unwrap();
            })),
            ("group name", Box::new(move |e, t| {
                let mesh = e.ptr(child, "data").unwrap().unwrap();
                e.set_str(mesh, "name", &format!("Renamed{t}")).unwrap();
                e.vertex_group_assign(child, &format!("Extra{t}"), &[0], &[1.], 0).unwrap();
            })),
        ];
        let all = |eng: &NativeEngine| names.map(|name| {
            let id = eng.object_entity_id(name).unwrap();
            let mesh = crate::dom::eval::evaluated_mesh(&eng.snapshot(), id).unwrap();
            mesh.positions.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>()
        });
        for round in 1..4 {
            for (label, edit) in &edits {
                edit(&mut eng, round as f32 * 0.25);
                eng.depsgraph_update().unwrap();
                assert_matches_uncached(&eng, &names, label);
                let fresh = NativeEngine::from_bytes(eng.exact_save()).unwrap();
                assert_eq!(all(&eng), all(&fresh), "{label} round {round}");
            }
        }
    }

    /// Vertex colours stay on a mesh that moves, with a material that reads them and with
    /// none, whether shape keys or a rig move it.
    #[test]
    fn a_deformed_mesh_keeps_its_vertex_colours() {
        use crate::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
        let mut eng = factory();
        let cube = eng.find(Kind::Object, "Cube").unwrap();
        let source = eng.ptr(cube, "data").unwrap().unwrap();
        eng.clear_materials(source).unwrap();
        let paint: Vec<f32> = (0..24).flat_map(|i| [i as f32 / 24.0, 0.5, 0.25, 1.0]).collect();
        eng.mesh_attribute_set(
            source,
            "Paint",
            MeshAttributeDomain::Corner,
            MeshAttributeType::FloatColor,
            MeshAttributeValues::Floats(&paint),
        )
        .unwrap();
        let reader = eng.create(Kind::Material, "Reader").unwrap();
        eng.enable_nodes(reader).unwrap();
        let tree = eng.node_tree(reader).unwrap().unwrap();
        let node = eng.create_node(tree, "ShaderNodeAttribute", "Paint").unwrap();
        let colour = eng.create_output_socket(node, "NodeSocketColor", "Color", "Color").unwrap();
        eng.set_str(node, "attribute_name", "Paint").unwrap();
        let shader = eng.nodes(tree).unwrap().into_iter()
            .find(|&n| eng.value(n).unwrap().string("idname") == "ShaderNodeBsdfPrincipled")
            .unwrap();
        let input = eng.find_socket(shader, "Base Color").unwrap();
        eng.create_link(tree, node, colour, shader, input).unwrap();

        let data = eng.create(Kind::Armature, "Rig").unwrap();
        let rig = eng.create_object("Rig", Some(data)).unwrap();
        eng.create_bone(data, "Bone", [0.0; 3], [0.0, 0.0, 1.0], None).unwrap();
        eng.ensure_object_pose(rig).unwrap();
        eng.keyframes_insert(
            rig,
            "pose.bones[\"Bone\"].location",
            &[(1.0, vec![0.0; 3]), (10.0, vec![0.0, 2.0, 0.0])],
        )
        .unwrap();
        let names = ["KeyPlain", "KeyRead", "RigPlain", "RigRead"];
        for name in names {
            let mesh = eng.copy_id(source).unwrap();
            if name.ends_with("Read") {
                eng.append_material(mesh, reader).unwrap();
            }
            let object = eng.create_object(name, Some(mesh)).unwrap();
            if name.starts_with("Rig") {
                eng.vertex_group_assign(object, "Bone", &[], &[1.0; 8], 0).unwrap();
                let skin = eng.create_modifier(object, "ARMATURE", "Skin").unwrap();
                eng.set_ptr(skin, "object", Some(rig)).unwrap();
            } else {
                eng.shape_key_add(object, "Basis", false).unwrap();
                let key = eng.shape_key_add(object, "Up", false).unwrap();
                let points = eng.key_block_points(key).unwrap();
                let raised: Vec<f32> = points.iter().flat_map(|p| [p[0], p[1], p[2] + 1.0]).collect();
                eng.key_block_set_points_flat(key, &raised).unwrap();
                eng.keyframes_insert(key, "value", &[(1.0, vec![0.0]), (10.0, vec![1.0])]).unwrap();
            }
        }
        for frame in [1, 5, 10, 3] {
            eng.frame_set(frame).unwrap();
            assert_matches_uncached(&eng, &names, &format!("frame {frame}"));
            let fresh = NativeEngine::from_bytes(eng.exact_save()).unwrap();
            let [here, there] = [&eng, &fresh].map(|engine| {
                let scene = crate::scene::rebuild(&engine.snapshot()).unwrap();
                let mut streams: Vec<Vec<u8>> = (scene.assets.0.values())
                    .filter(|data| data.starts_with(b"BAATTR"))
                    // Without the identity of the object, which every document gives anew.
                    .map(|data| [&data[..72], &data[88..]].concat())
                    .collect();
                streams.sort();
                streams
            });
            assert_eq!(here.len(), 2, "frame {frame}: both that read the colours have them");
            assert!(here == there, "frame {frame}: colours differ from a fresh evaluation");
        }
    }
}
