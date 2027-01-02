//! Authoring and evaluated data have different lifetimes. The original SDNA
//! document stays here, never in the BSG1 lease or on the UI wire.
mod animation;
pub(crate) use animation::eval_owner_channels;
pub(crate) use animation::rna_world_with_holds;
pub use animation::{ObjectTransformChannels, vse_audio_local_matrix};
mod camera_light;
mod closures;
mod constraints;
pub mod motion_tracking;
pub mod mask_pose;
mod stabilization;
pub(crate) use constraints::{evaluate_constraint_object, object_solver_inverse, tracking_camera, OBJECT_SOLVER_SET_INVERSE};
pub mod alembic;
mod alembic_particles;
pub use alembic_particles::{AlembicParticle, particle_export};
pub(crate) mod coordinates;
pub(crate) mod exact_geometry;
mod corner_uv;
pub use corner_uv::remap_corners_uv;
pub(crate) mod eval;
pub(crate) use eval::particles::{DeformableFields, Particle, PhysicsFrame, PhysicsHistory, PhysicsParticles, cloth_rest_index, paint_texture};
pub use eval::data_transfer::MeshDataTransfer;
pub use eval::{UnwrapSurface, unwrap_surface};
pub use eval::node_noise::paint_noise2;
pub(crate) use eval::multires_geometry;
pub(crate) use eval::{BmEditOp, BmEdited, ConnectInput, bm_edit, bevel_edit_mesh, coarse_limit_coordinates, coarse_limit_positions, geometry_randomization, interp_weights_poly, solver_triangles};
pub(crate) use eval::particles;
pub(crate) use eval::{viewport_particle_placements, viewport_particle_sources};
use eval::{cache_geometry::{CacheInputCapture, ExternalCacheInputs}, evaluated_geometry_cache::GeometryCache};
pub use eval::stack_geometry::CageEdgeColumns;

/// Derive the edge domain of a cage with corners but no corner-edge column.
pub fn cage_edge_columns(mesh: &ba_blend::mesh::Mesh) -> Arc<CageEdgeColumns> {
    eval::stack_geometry::cage_edge_columns(mesh)
}

pub(crate) fn complete_polygon_edges(mesh: &mut Arc<ba_blend::mesh::Mesh>) {
    eval::complete_cage(mesh);
}
pub(crate) use eval::cache_geometry::with_fresh_cache_archives;
pub(crate) use eval::lattice_geometry::grease_pencil_lattice;
pub(crate) use eval::lattice_geometry::hook_falloff;
pub(crate) use eval::{apply_armature_positions, apply_modifier_cage, decimate_face_count, edit_cage, last_edit_cage_modifier, hair_edit_emitter, hair_emitter_topology_modifiers, mesh_before_modifier, nonmesh::{conversion_mesh,evaluated_surface}};
pub(crate) use eval::geometry_viewer as read_geometry_viewer;
pub(crate) use eval::geometry_components as read_geometry_components;
pub(crate) use eval::nodes_mesh::grease_nodes;
pub(crate) use eval::stack_ops::wireframe::edit_wireframe;
pub(crate) use eval::stack_ops::decimate::edit_reduction;
pub(crate) fn with_scene_time(
    file: &Blend<'_>, scene: ba_blend::Value<'_>, frame: i32, subframe: f32,
) -> Result<Blend<'static>> {
    Ok(file.with_block_overrides([(scene.block_start(), scene_time_bytes(file, scene, frame, subframe)?)])?)
}

fn scene_time_bytes(file: &Blend<'_>, scene: ba_blend::Value<'_>, frame: i32, subframe: f32) -> Result<Vec<u8>> {
    let mut bytes = file.id_payload(scene.old()).context("missing scene payload")?.to_vec();
    for (name, bits) in [("r.cfra", frame as u32), ("r.subframe", subframe.to_bits())] {
        let field = scene.field(name).context("missing scene time field")?;
        let start = field.offset();
        let data = match file.header().endian {
            ba_blend::Endian::Little => bits.to_le_bytes(),
            ba_blend::Endian::Big => bits.to_be_bytes(),
        };
        bytes.get_mut(start..start + 4).context("invalid scene time field")?.copy_from_slice(&data);
    }
    Ok(bytes)
}

pub use eval::{ExternalReadResolver, with_external_read_resolver, without_external_reads};
pub(crate) use eval::{external_metadata, external_open, external_path, external_read, external_read_dir, external_reads_confined, note_external_lookup};
pub(crate) fn implicit_external_reads_allowed() -> bool { eval::external_reads_allowed() }
pub(crate) use eval::{SimzoneFiles, capture_simzone_frame, forget_simzone, simzone_disk_dir, simzone_scene_range};
mod adaptive_subd;
mod decode_ahead;
mod eval_plan;
mod generated;
mod geometry;
pub(crate) use geometry::corner_tris::corner_tris as apimesh_corner_tris;
/// `BLI_polyfill_calc` finding the winding itself: appends ring-index
/// triangles and returns whether the ring is clockwise.
pub(crate) fn polyfill_2d(ring:&[[f32;2]],out:&mut Vec<[usize;3]>)->Option<bool> {
    let Some(&(mut previous))=ring.last() else {return None;};
    let mut cross=0f32;
    for &p in ring {
        cross+=(previous[0]-p[0])*(p[1]+previous[1]);
        previous=p;
    }
    let clockwise=cross<=0.;
    if clockwise {
        return geometry::corner_tris::polyfill(ring,out).then_some(true);
    }
    // A counter-clockwise ring is walked backwards.
    let reversed=ring.iter().rev().copied().collect::<Vec<_>>();
    let start=out.len();
    if !geometry::corner_tris::polyfill(&reversed,out) {return None;}
    let last=ring.len()-1;
    for tri in &mut out[start..] {*tri=tri.map(|i|last-i);}
    Some(false)
}
pub(crate) fn sculpt_trim_cap(screen:&[[f32;2]],out:&mut Vec<[usize;3]>)->Result<bool> {
    polyfill_2d(screen,out).ok_or_else(||anyhow::anyhow!("trim cap tessellation failed"))
}
mod groups;
mod image;
pub use image::texture;
pub(crate) use image::exr_find_text;
pub use geometry::smooth_by_angle;
pub(crate) use geometry::corner_angle;
pub(crate) use surface::light_settings::check_links as check_light_links;
pub(crate) use surface::stage_vector_motion;
pub(crate) use surface::spectral::blackbody_rgb as light_temperature_rgb;
pub use surface::{add_medium, add_smoke, add_smoke_ex, material_graph, paint_cavity_curve};
pub fn paint_color_ramp(storage:ba_blend::Value<'_>)->Option<impl Fn(f32)->[f32;4]+use<>>{
    let ramp=ramp::Evaluator::new(&ba_blend::material::ColorRamp::from_storage(storage)).ok()?;
    Some(move |value|ramp.sample(value))
}
pub(crate) mod modifiers;
mod operations;
pub mod osl;
pub mod ocean_simulation;
pub(crate) mod pointcloud_instances;
pub(crate) mod ramp;
pub use eval::nodes_mesh::gn_pixels::{ColumnKind, FieldColumn, FieldNode, FieldResult, FieldValue, evaluate_field_node};
pub(crate) use eval::nodes_mesh::gn_pixels::{FieldInputs, shader_image::ShaderImage};
mod apidata;
pub(crate) use apidata::{apidata_colorband, instance_random_id};
pub(crate) mod rigs;
mod rigid;
mod rigid_solver;
pub(crate) mod shapes;
mod shared_plan;
mod smooth;
mod surface;
pub(crate) mod freestyle_graph;
pub(crate) use surface::eevee_variant::snapshot as eevee_shader_snapshot;
pub(crate) use surface::shader_inline::{BOOL_OPS, INT_OPS, ROTATE_TYPES};
pub(crate) use surface::volume_bounds;
pub(crate) use surface::volume_grid::volume_bytes as storm_volume_bytes;
pub(crate) use surface::world_settings::with_denoise_use_gpu_override;
mod textures;
mod topology;

use crate::{SceneStore, scene};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend, Compression,
    scene::{Camera, Light, LightType, Object, ObjectType, SensorFit},
    writer,
};
use ba_scene_graph::{self as graph, Entity, Id, MaterialGraph, NULL, Scene, Snapshot};
use glam::{EulerRot, Mat4, Vec3};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::File,
    io::Write,
    ops::ControlFlow,
    path::Path,
    sync::Arc,
};

pub use surface::world_view::{CurveHandle, ViewCurvePoint, ViewCurves, set_view_curves};
pub use surface::world_settings::{SceneColorSettings, extract_color_settings, extract_scene_color_settings};

/// Evaluated polygon topology preserved alongside BSG1 triangles so wireframe
/// and workbench preview rasters ink authored polygon boundaries (quads and
/// n-gons) without internal triangulation diagonals.
#[derive(Debug)]
pub struct PreviewPolygons {
    vertex_count: usize,
    face_offsets: ba_blend::mesh::MeshColumn<i32>,
    corner_verts: ba_blend::mesh::MeshColumn<i32>,
    sharp_face: ba_blend::mesh::MeshColumn<bool>,
    material_indices: ba_blend::mesh::MeshColumn<i32>,
    has_custom_normals: bool,
    flat_geometric_normals: bool,
    row_plan: std::sync::OnceLock<Option<geometry::MeshRowPlan>>,
}

#[derive(Clone, Copy)]
pub struct PreviewPolygonView<'a> {
    pub vertex_count: usize,
    pub face_offsets: &'a [i32],
    pub corner_verts: &'a [i32],
    pub sharp_face: &'a [bool],
    pub material_indices: &'a [i32],
}

impl PreviewPolygons {
    pub(crate) fn prepare_position_rows(&self) {
        let _ = self.position_row_plan();
    }

    fn position_row_plan(&self) -> Option<&geometry::MeshRowPlan> {
        let view = self.view();
        self.row_plan.get_or_init(|| {
            geometry::MeshRowPlan::build(view.vertex_count, view.corner_verts, view.face_offsets)
        }).as_ref()
    }

    pub(crate) fn vertex_normal(
        &self, vertex: usize, position: impl Fn(i32) -> ba_blend::Result<[f32; 3]>,
    ) -> Option<[f32; 3]> {
        let view = self.view();
        let plan = self.position_row_plan()?;
        ba_blend::mesh::incident_vertex_normal_with(
            position, view.corner_verts, view.face_offsets, vertex, plan.faces(vertex),
        ).ok()
    }

    pub fn view(&self) -> PreviewPolygonView<'_> {
        PreviewPolygonView {
            vertex_count: self.vertex_count,
            face_offsets: self.face_offsets.as_slice(),
            corner_verts: self.corner_verts.as_slice(),
            sharp_face: &self.sharp_face,
            material_indices: &self.material_indices,
        }
    }

    fn flat_geometric_normals(mesh: &ba_blend::mesh::Mesh) -> bool {
        mesh.custom_normals.is_none() && mesh.sharp_face.len() == mesh.face_count()
            && mesh.sharp_face.iter().all(|&flat| flat)
    }

    fn matches_mesh(&self, mesh: &ba_blend::mesh::Mesh) -> bool {
        fn same<T: PartialEq>(left: &ba_blend::mesh::MeshColumn<T>, right: &ba_blend::mesh::MeshColumn<T>) -> bool {
            let (left, right) = (left.as_slice(), right.as_slice());
            std::ptr::eq(left, right) || left == right
        }
        self.vertex_count == mesh.positions.len()
            && self.has_custom_normals == mesh.custom_normals.is_some()
            && same(&self.face_offsets, &mesh.face_offsets)
            && same(&self.corner_verts, &mesh.corner_verts)
            && same(&self.sharp_face, &mesh.sharp_face)
            && same(&self.material_indices, &mesh.material_indices)
    }

    fn from_mesh(mesh: &ba_blend::mesh::Mesh, vertex_count: usize) -> Self {
        Self {
            vertex_count,
            has_custom_normals: mesh.custom_normals.is_some(),
            flat_geometric_normals: Self::flat_geometric_normals(mesh),
            face_offsets: mesh.face_offsets.clone(),
            corner_verts: mesh.corner_verts.clone(),
            sharp_face: mesh.sharp_face.clone(),
            material_indices: mesh.material_indices.clone(),
            row_plan: Default::default(),
        }
    }
}

/// Share topology across previews whose positions differ. The preview never
/// keeps a full cage alive after its document or geometry cache is replaced.
#[derive(Default)]
struct PreviewTopology {
    entries: HashMap<[u8; 32], Arc<PreviewPolygons>>,
}

impl PreviewTopology {
    fn lower(&mut self, mesh: &ba_blend::mesh::Mesh) -> Arc<PreviewPolygons> {
        let key = eval::evaluated_geometry_cache::preview_key(mesh);
        Arc::clone(self.entries.entry(key)
            .or_insert_with(|| Arc::new(PreviewPolygons::from_mesh(mesh, mesh.positions.len()))))
    }
}

pub type PreviewPolygonMap = Arc<im::HashMap<Id, Arc<PreviewPolygons>>>;

pub struct LoadedBlend {
    pub revision: u64,
    pub sidecar: BlendSidecar,
}

#[derive(Clone)]
enum BlendIdentity {
    Ready(Id, Id),
    Deferred(Arc<DeferredIdentity>),
}

struct DeferredIdentity {
    ids: std::sync::OnceLock<(Id, Id)>,
    source: std::sync::Mutex<Option<Arc<Blend<'static>>>>,
    namespace: Option<Id>,
}

impl BlendIdentity {
    fn get(&self) -> (Id, Id) {
        match self {
            Self::Ready(namespace, document_id) => (*namespace, *document_id),
            Self::Deferred(identity) => *identity.ids.get_or_init(|| {
                let mut source = identity.source.lock().unwrap_or_else(|e| e.into_inner());
                let ids = derive_identity(source.as_ref().expect("open identity source"), identity.namespace, None);
                *source = None;
                ids
            }),
        }
    }
}

pub struct BlendSidecar {
    blend: Arc<Blend<'static>>,
    identity: BlendIdentity,
    original: Arc<Snapshot>,
    warnings: Vec<String>,
    polygons: PreviewPolygonMap,
}

impl BlendSidecar {
    pub(crate) fn unlowered(
        blend: Blend<'static>,
        namespace: Id,
        document_id: Id,
        original: Arc<Snapshot>,
    ) -> Self {
        Self::from_parts(blend, namespace, document_id, original)
    }

    pub(crate) fn from_open(
        blend: Blend<'static>,
        namespace: Option<Id>,
        document_id: Option<Id>,
        original: Arc<Snapshot>,
    ) -> Self {
        let blend = Arc::new(blend);
        let identity = match document_id {
            Some(id) => BlendIdentity::Ready(namespace.unwrap_or_else(|| key(id, b"import", 0)), id),
            // Keep the exact post-open authored stream, not a pathname or the mutable edit
            // sidecar. Its private mapping or owned bytes survive replacement of the file.
            None => BlendIdentity::Deferred(Arc::new(DeferredIdentity {
                ids: Default::default(),
                source: std::sync::Mutex::new(Some(Arc::clone(&blend))),
                namespace,
            })),
        };
        Self { blend, identity, original, warnings: Vec::new(), polygons: Arc::default() }
    }

    #[cfg(test)]
    pub(crate) fn identity_is_deferred(&self) -> bool {
        matches!(&self.identity, BlendIdentity::Deferred(identity) if identity.ids.get().is_none())
    }

    /// Wrap an authored blend stream without lowering it. Used by deferred
    /// editing paths that keep the SDNA document authoritative and lower the
    /// evaluated graph only when it is observed.
    pub fn from_parts(
        blend: Blend<'static>,
        namespace: Id,
        document_id: Id,
        original: Arc<Snapshot>,
    ) -> Self {
        Self {
            blend: Arc::new(blend),
            identity: BlendIdentity::Ready(namespace, document_id),
            original,
            warnings: Vec::new(),
            polygons: Arc::default(),
        }
    }
    /// Apply an incremental SDNA block delta to this sidecar without lowering.
    /// Mutates the underlying `Blend` in place when uniquely owned, avoiding
    /// copy-on-write cloning of overlay metadata across consecutive edits.
    pub(crate) fn apply_delta_unlowered(
        &mut self,
        delta: ba_blend::BlockDelta,
        relation_basis: Arc<Snapshot>,
    ) -> ba_blend::Result<()> {
        if let Some(blend) = Arc::get_mut(&mut self.blend) {
            blend.apply_delta_in_place(delta)?;
        } else {
            self.blend = Arc::new(self.blend.with_delta(delta)?);
        }
        self.original = relation_basis;
        self.warnings.clear();
        if !self.polygons.is_empty() {
            self.polygons = Arc::default();
        }
        Ok(())
    }
    /// Replace the authored stream without resolving its deferred open identity.
    pub(crate) fn with_unlowered_blend(&self, blend: Blend<'static>, original: Arc<Snapshot>) -> Self {
        Self {
            blend: Arc::new(blend),
            identity: self.identity.clone(),
            original,
            warnings: Vec::new(),
            polygons: Arc::default(),
        }
    }

    /// Apply UI state without discarding the evaluated scene or its polygon data.
    pub(crate) fn with_view_delta(&self, delta: ba_blend::BlockDelta) -> ba_blend::Result<Self> {
        Ok(Self {
            blend: Arc::new(self.blend.with_delta(delta)?),
            identity: self.identity.clone(),
            original: Arc::clone(&self.original),
            warnings: self.warnings.clone(),
            polygons: Arc::clone(&self.polygons),
        })
    }
    /// Share the parsed SDNA stream while updating the evaluated snapshot.
    pub fn with_original(&self, original: Arc<Snapshot>, warnings: Vec<String>) -> Self {
        Self {
            blend: Arc::clone(&self.blend),
            identity: self.identity.clone(),
            original,
            warnings,
            polygons: Arc::clone(&self.polygons),
        }
    }
    /// Retain authored storage and identity, but discard reproducible evaluated and serialized data.
    pub(crate) fn without_evaluation(&self, original: Arc<Snapshot>) -> Self {
        Self {
            blend: Arc::new(self.blend.clone_shared()),
            identity: self.identity.clone(),
            original,
            warnings: Vec::new(),
            polygons: Arc::default(),
        }
    }

    /// Share the parsed SDNA stream while updating the evaluated snapshot and
    /// evaluated polygon topology map.
    pub(crate) fn with_original_and_polygons(
        &self,
        original: Arc<Snapshot>,
        warnings: Vec<String>,
        polygons: PreviewPolygonMap,
    ) -> Self {
        Self {
            blend: Arc::clone(&self.blend),
            identity: self.identity.clone(),
            original,
            warnings,
            polygons,
        }
    }
    pub fn polygons(&self, id: Id) -> Option<PreviewPolygonView<'_>> {
        self.polygons.get(&id).map(|polygons| polygons.view())
    }
    pub(crate) fn polygons_map(&self) -> PreviewPolygonMap {
        Arc::clone(&self.polygons)
    }
    pub fn blend(&self) -> &Blend<'static> {
        &self.blend
    }
    pub(crate) fn blend_arc(&self) -> Arc<Blend<'static>> {
        Arc::clone(&self.blend)
    }
    pub(crate) fn into_blend(self) -> Arc<Blend<'static>> {
        self.blend
    }
    pub(crate) fn gp_object_id(&self, old: u64) -> Id {
        key(self.namespace(), b"OB", old)
    }
    pub fn namespace(&self) -> Id {
        if let BlendIdentity::Deferred(identity) = &self.identity
            && let Some(namespace) = identity.namespace
        {
            return namespace;
        }
        self.identity.get().0
    }
    pub fn document_id(&self) -> Id {
        self.identity.get().1
    }
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
    pub(crate) fn original(&self) -> &Arc<Snapshot> {
        &self.original
    }
    pub(crate) fn object_key(&self, old: u64) -> Id {
        key(self.namespace(), b"OB", old)
    }

    pub fn object_id(&self, name: &str) -> Option<Id> {
        self.blend
            .ids("OB")
            .find(|v| {
                v.id_name() == name
                    && self
                        .original
                        .entity(key(self.namespace(), b"OB", v.old()))
                        .is_some()
            })
            .map(|v| key(self.namespace(), b"OB", v.old()))
    }
    pub fn object_id_by_old(&self, old: u64) -> Option<Id> {
        let id = key(self.namespace(), b"OB", old);
        self.original.entity(id).is_some().then_some(id)
    }
    pub(crate) fn material_ids(&self) -> HashMap<String, Id> {
        let mut ids = HashMap::new();
        for material in self.blend.ids("MA") {
            ids.entry(material.id_name().to_owned())
                .or_insert_with(|| key(self.namespace(), b"MA", material.old()));
        }
        ids
    }

    pub fn material_id(&self, name: &str) -> Option<Id> {
        self.blend
            .materials()
            .find(|m| m.name == name)
            .map(|m| key(self.namespace(), b"MA", m.old))
    }

    pub(crate) fn material_ids_by_old(&self) -> HashMap<u64, Id> {
        self.blend.ids("MA").map(|material| {
            let old = material.old();
            (old, key(self.namespace(), b"MA", old))
        }).collect()
    }

    pub(crate) fn material_id_by_old(&self, old: u64) -> Option<Id> {
        self.blend.get(old).filter(|m| m.ty() == "Material")?;
        Some(key(self.namespace(), b"MA", old))
    }

    pub fn material_names(&self) -> impl Iterator<Item = (Id, String)> + '_ {
        self.blend.ids("MA").map(|material| {
            (key(self.namespace(), b"MA", material.old()), material.id_name().to_owned())
        })
    }
}

/// The standalone graph store can be initialized before it is shared. The
/// core store additionally publishes resource replacements to live readers.
pub trait BlendStore {
    fn base_revision(&self) -> u64;
    fn install(&mut self, base: u64, snapshot: Snapshot) -> Result<Arc<Snapshot>>;
    fn snapshot(&self, revision: u64) -> Option<Arc<Snapshot>>;
}
impl BlendStore for graph::SceneStore {
    fn base_revision(&self) -> u64 {
        self.head().revision()
    }
    fn install(&mut self, base: u64, snapshot: Snapshot) -> Result<Arc<Snapshot>> {
        ensure!(
            base == 0
                && self.head().revision() == 0
                && scene::entities(&self.head()).next().is_none(),
            "initialize a fresh graph store or use ba_core::SceneStore for live revisions"
        );
        *self = Self::new(snapshot);
        Ok(self.head())
    }
    fn snapshot(&self, revision: u64) -> Option<Arc<Snapshot>> {
        self.pin(revision)
    }
}
impl BlendStore for SceneStore {
    fn base_revision(&self) -> u64 {
        self.head().revision()
    }
    fn install(&mut self, base: u64, snapshot: Snapshot) -> Result<Arc<Snapshot>> {
        let revision = self.publish(base, "blend.load", snapshot)?.revision;
        self.pin(revision).context("missing imported revision")
    }
    fn snapshot(&self, revision: u64) -> Option<Arc<Snapshot>> {
        self.pin(revision)
    }
}

pub fn load_blend_to_store(
    path: impl AsRef<Path>,
    store: &mut impl BlendStore,
) -> Result<LoadedBlend> {
    let path = path.as_ref();
    let blend = Blend::from_reader(File::open(path)?, usize::MAX)?;
    install_blend(path, store, blend)
}

pub(crate) fn install_blend(
    path: &Path,
    store: &mut impl BlendStore,
    blend: Blend<'static>,
) -> Result<LoadedBlend> {
    let base = store.base_revision();
    // BHead addresses are local to a particular import. Reloading the same
    // file after deleting an object must not resurrect its tombstoned ID.
    let document_id = content_id(&blend);
    let namespace = key(document_id, b"import", base);
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let lowered = lower_impl(
        &blend,
        document_id,
        namespace,
        dir,
        path.file_stem(),
        None,
        None,
        false,
        false,
        None,
        None,
        None,
    )?;
    let warnings = lowered.warnings;
    let polygons = Arc::new(lowered.polygons);
    let snapshot = lowered.scene.build()?;
    let original = store.install(base, snapshot)?;
    Ok(LoadedBlend {
        revision: original.revision(),
        sidecar: BlendSidecar {
            blend: Arc::new(blend),
            identity: BlendIdentity::Ready(namespace, document_id),
            original,
            warnings,
            polygons,
        },
    })
}

pub const STATIC_GLB_ANIMATION_WARNING: &str =
    "animation is not exported: export.glb and ba run --out write the current frame; use asset.export --export_animations true";

/// Animation on the object, its parent chain, skin rig, or shape keys.
pub fn object_has_export_animation(blend: &Blend<'_>, old: u64) -> bool {
    fn animated(owner: ba_blend::Value<'_>) -> bool {
        owner.follow("adt").is_some_and(|adt| {
            adt.ptr("action") != 0 || adt.ptr("nla_tracks.first") != 0 || adt.ptr("drivers.first") != 0
        })
    }
    let mut pending = vec![old];
    let mut visited = HashSet::new();
    while let Some(old) = pending.pop() {
        if !visited.insert(old) {
            continue;
        }
        let Some(object) = blend.get(old).filter(|v| v.ty() == "Object") else {
            continue;
        };
        if animated(object)
            || object.follow("data").is_some_and(|data| {
                animated(data) || data.follow("key").is_some_and(animated)
            })
        {
            return true;
        }
        let parent = object.ptr("parent");
        if parent != 0 {
            pending.push(parent);
        }
        pending.extend(object.list("modifiers").filter_map(|m| {
            (m.ty() == "ArmatureModifierData" && m.int("modifier.mode") & 3 != 0)
                .then(|| m.ptr("object"))
                .filter(|&target| target != 0)
        }));
    }
    false
}

/// Whether exporting the active scene as a single frame drops animation.
pub fn scene_has_export_animation(blend: &Blend<'_>) -> bool {
    let membership = source_scene(blend).and_then(members);
    blend.ids("OB").any(|object| {
        membership.as_ref().is_none_or(|ids| ids.contains(&object.old()))
            && object_has_export_animation(blend, object.old())
    })
}

/// Hash the authored stream when issuing its graph IDs, including any pending overlay runs.
fn content_id(blend: &Blend<'_>) -> Id {
    // A private clone on macOS has cold pages even when its source is cached.
    #[cfg(target_os = "macos")]
    if let Some(source) = blend.mapping().and_then(|mapping| {
        (mapping.as_ref() as &dyn std::any::Any).downcast_ref::<crate::file_source::Source>()
    }) {
        source.read_ahead();
    }
    struct Hashed(blake3::Hasher, bool);
    impl std::io::Write for Hashed {
        fn write(&mut self, chunk: &[u8]) -> std::io::Result<usize> {
            if self.1 {
                self.0.update_rayon(chunk);
            } else {
                self.0.update(chunk);
            }
            Ok(chunk.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // A worker may be initializing a shared identity while its siblings wait for it.
    let mut hashed = Hashed(blake3::Hasher::new(), rayon::current_thread_index().is_none());
    blend
        .write(&mut hashed, ba_blend::Compression::Raw)
        .expect("validated overlay writes to memory");
    hashed.0.finalize().as_bytes()[..16].try_into().unwrap()
}

fn key(namespace: Id, domain: &[u8], address: u64) -> Id {
    let mut h = blake3::Hasher::new();
    h.update(&namespace)
        .update(domain)
        .update(&address.to_le_bytes());
    h.finalize().as_bytes()[..16].try_into().unwrap()
}

/// Objects that show the same unmodified mesh through the same object-linked slots
/// share one geometry, so a renderer builds it once.
fn override_geometry_key(namespace: Id, mesh: u64, slots: &[Id]) -> Id {
    let mut h = blake3::Hasher::new();
    h.update(&namespace)
        .update(b"override")
        .update(&mesh.to_le_bytes())
        .update(slots.as_flattened());
    h.finalize().as_bytes()[..16].try_into().unwrap()
}

pub(crate) fn derive_identity(
    blend: &Blend<'_>,
    namespace: Option<Id>,
    document_id: Option<Id>,
) -> (Id, Id) {
    let document_id = document_id.unwrap_or_else(|| content_id(blend));
    let namespace = namespace.unwrap_or_else(|| key(document_id, b"import", 0));
    (namespace, document_id)
}

fn render_camera_old(file: &Blend<'_>, scene: ba_blend::Value<'_>, members: Option<&HashSet<u64>>) -> u64 {
    let active = scene.ptr("camera");
    let Some(view) = crate::dom::render::active_render_view(Some(scene))
        .filter(|_| scene.int("r.views_format") == 1)
    else { return active; };
    let Some(name) = file.get(active).map(|v| v.id_name()) else { return active; };
    let mut views = scene.list("r.views");
    let Some(want) = views.find(|v| v.string("name") == view) else { return active; };
    let Some(suffix) = scene.list("r.views").map(|v| v.string("suffix"))
        .filter(|suffix| name.ends_with(suffix)).max_by_key(|suffix| suffix.len())
    else { return active; };
    let prefix = &name[..name.len() - suffix.len()];
    let desired = want.string("suffix");
    file.ids("OB").find(|object| {
        object.int("type") == 11 && members.is_none_or(|ids| ids.contains(&object.old())) &&
            object.id_name().strip_prefix(prefix) == Some(desired)
    }).map_or(active, |object| object.old())
}

fn spherical_stereo(data: ba_blend::Value<'_>) -> bool {
    matches!(data.int("type"), 0 | 2 | 3) && data.int("stereo.flag") & 1 != 0
}

fn stereo_camera_pose(data: ba_blend::Value<'_>, pose: Mat4, left: bool) -> (Mat4, f32) {
    let pivot = data.int("stereo.pivot");
    if (left && pivot == 0) || (!left && pivot == 1) {
        return (pose, 0.);
    }
    let mode = data.int("stereo.convergence_mode");
    let distance = data.float("stereo.interocular_distance");
    let convergence = data.float("stereo.convergence_distance");
    let factor = if pivot == 2 { 0.5 } else { 1. };
    let signed = if left { factor } else { -factor };
    let unit = |axis: glam::Vec4| axis.truncate().normalize_or_zero().extend(0.);
    let unscaled = Mat4::from_cols(unit(pose.x_axis), unit(pose.y_axis), unit(pose.z_axis), pose.w_axis);
    let scale = Mat4::from_scale(Vec3::new(pose.x_axis.length(), pose.y_axis.length(), pose.z_axis.length()));
    let offset = Mat4::from_translation(Vec3::new(-distance * signed, 0., 0.));
    let local = if mode == 2 && convergence > 0. {
        let angle = (distance * 0.5 / convergence).atan() * signed / factor;
        let rotate = Mat4::from_rotation_y(-angle);
        if pivot == 2 { offset * rotate } else { rotate * offset * rotate }
    } else { offset };
    let shift = if mode == 0 && convergence > 0. && data.int("type") != 2 {
        distance * data.float("lens") * signed / (data.float("sensor_x").max(1e-6) * convergence)
    } else { 0. };
    (unscaled * local * scale, shift)
}

fn camera_focus_target(camera: &Camera) -> Option<u64> {
    camera.focus_object.filter(|_| camera.use_dof && camera.focus_subtarget.is_empty())
}

fn camera(
    entity: Id,
    c: &Camera,
    camera_world: Mat4,
    focus_world: Option<Mat4>,
) -> Result<graph::Camera> {
    if c.use_dof {
        ensure!(
            c.aperture_fstop.is_finite()
                && c.aperture_fstop > 0.
                && c.aperture_ratio > 0.
                && c.aperture_ratio.is_finite()
                && c.aperture_ratio.recip().is_finite()
                && c.aperture_rotation.is_finite()
                && matches!(c.aperture_blades, 0 | 3..=16)
                && (focus_world.is_some()
                    || (c.focus_distance.is_finite() && c.focus_distance >= 0.)),
            "invalid depth of field"
        );
    }
    let near = c.clip_start.max(1e-6);
    Ok(graph::Camera {
        entity,
        projection: if c.is_ortho() { 2 } else { 1 },
        fit: match c.sensor_fit {
            SensorFit::Auto => 0,
            SensorFit::Horizontal => 1,
            SensorFit::Vertical => 2,
        },
        lens_mm: c.lens.max(1e-6),
        sensor_x_mm: c.sensor_x.max(1e-6),
        sensor_y_mm: c.sensor_y.max(1e-6),
        shift_x: c.shift_x,
        shift_y: c.shift_y,
        ortho_scale: c.ortho_scale.max(1e-6),
        near,
        far: c.clip_end.max(near.next_up()),
        focus_m: camera_light::focus_distance(c, camera_world, focus_world),
        fstop: if c.use_dof { c.aperture_fstop } else { 0. },
        aperture_ratio: c.aperture_ratio.max(1e-6),
        blade_rotation: c.aperture_rotation,
        blades: c.aperture_blades.max(0) as u32,
        options: NULL,
    })
}
fn light(entity: Id, l: &Light, pose: Mat4) -> graph::Light {
    let rgb = if l.use_temperature {
        let tint = surface::spectral::blackbody_rgb(l.temperature);
        [l.rgb[0] * tint[0], l.rgb[1] * tint[1], l.rgb[2] * tint[2]]
    } else {
        l.rgb
    };
    graph::Light {
        entity,
        kind: match l.ty {
            LightType::Sun => 2,
            LightType::Spot => 3,
            LightType::Area => 4,
            _ => 1,
        },
        // Bit zero selects the alternative emitter shape for the light kind.
        flags: u32::from(match l.ty {
            LightType::Area => matches!(l.area_shape_id, 4 | 5),
            LightType::Point | LightType::Spot => l.mode & (1 << 21) != 0,
            _ => false,
        }),
        rgb,
        energy: camera_light::power(l, pose),
        size_x: l.area_size_x,
        size_y: if matches!(l.area_shape_id, 0 | 4) {
            l.area_size_x
        } else {
            l.area_size_y
        },
        radius: l.radius,
        spot_angle: l.spot_size.clamp(0., std::f32::consts::PI),
        blend: l.spot_blend.clamp(0., 1.),
        sun_angle: l.sun_angle.clamp(0., std::f32::consts::PI),
        shader: NULL,
        options: NULL,
    }
}


/// Keep command-boundary validation for imported optics without packing them
/// into a graph. Animated data, node lights and depth of field need the actual
/// frame/surface reader and are not covered by this static proof.
pub(crate) fn static_import_optics_valid(blend: &Blend<'_>, object: ba_blend::Value<'_>) -> bool {
    let Some(data) = object.follow("data") else { return false };
    if data.ptr("adt") != 0 || data.ptr("nodetree") != 0 {
        return false;
    }
    let Some(matrix) = standalone_world_matrix(blend, object.old(), || true) else { return false };
    let pose = Mat4::from_cols_array(&matrix);
    match data.ty() {
        "Camera" => blend.camera(data.old()).is_some_and(|value| {
            !value.use_dof && camera([0; 16], &value, pose, None).is_ok_and(|c| {
                [c.lens_mm, c.sensor_x_mm, c.sensor_y_mm, c.shift_x, c.shift_y, c.ortho_scale,
                    c.near, c.far, c.focus_m, c.aperture_ratio, c.blade_rotation]
                    .into_iter().all(f32::is_finite) && c.focus_m >= 0.
            })
        }),
        "Light" => blend.light(data.old()).is_some_and(|value| {
            let l = light([0; 16], &value, pose);
            [l.energy, l.size_x, l.size_y, l.radius].into_iter().all(|f| f.is_finite() && f >= 0.)
                && l.rgb.into_iter().chain([l.spot_angle, l.blend, l.sun_angle]).all(f32::is_finite)
        }),
        _ => false,
    }
}

#[derive(Default)]
pub(crate) struct ColdOptics {
    scene: Option<Scene>,
    lights: HashSet<u64>,
}

impl ColdOptics {
    pub(crate) fn validate(&mut self, blend: &Blend<'_>, object: ba_blend::Value<'_>, path: &Path) -> bool {
        if static_import_optics_valid(blend, object) {
            return true;
        }
        let Some(raw) = object.follow("data").filter(|raw| matches!(raw.ty(), "Light" | "Lamp") && !id_or_tree_has_adt(*raw))
        else { return false; };
        let Some(pose) = standalone_world_matrix(blend, object.old(), || true) else { return false; };
        let Some(data) = blend.light(raw.old()) else { return false; };
        let light = light([0; 16], &data, Mat4::from_cols_array(&pose));
        if ![light.energy, light.size_x, light.size_y, light.radius].into_iter().all(|v| v.is_finite() && v >= 0.)
            || !light.rgb.into_iter().chain([light.spot_angle, light.blend, light.sun_angle]).all(f32::is_finite)
        {
            return false;
        }
        let Some(tree) = raw.follow("nodetree").filter(|v| v.ty() == "bNodeTree") else { return true; };
        // Light node lowering uses scene settings and the tree, not the
        // emitter's placement. Validate each shared tree only once.
        if self.lights.contains(&raw.old()) {
            return true;
        }
        let scene = self.scene.get_or_insert_with(|| {
            let (frame, subframe) = scene_frame(blend);
            Scene { frame, subframe, ..Scene::default() }
        });
        let external = CacheInputCapture::begin(true);
        let mut warnings = Vec::new();
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        let mut graph = ba_blend::material::NodeTree::from_value(tree);
        if tree_has_object_tex_coord(&graph) {
            return false;
        }
        animation::sample_node_tree(blend, tree, scene.frame as f32 + scene.subframe, &mut graph);
        if !surface::light_graph_with_warnings(blend, &graph, scene, dir, &mut warnings)
            .is_ok_and(|graph| graph.is_none_or(|graph| isolated_surface(&graph) && scene.resources.material(&graph).is_ok()))
            || !warnings.is_empty() || !external.finish().is_empty()
        {
            return false;
        }
        self.lights.insert(raw.old());
        true
    }
}

fn lower_light(
    blend: &Blend<'_>,
    entity: Id,
    l: &Light,
    pose: Mat4,
    scene: &mut Scene,
    dir: &Path,
) -> Result<graph::Light> {
    lower_light_with_context(blend, entity, l, pose, scene, dir, &mut Vec::new())
}

fn lower_light_with_context(
    blend: &Blend<'_>,
    entity: Id,
    l: &Light,
    pose: Mat4,
    scene: &mut Scene,
    dir: &Path,
    warnings: &mut Vec<String>,
) -> Result<graph::Light> {
    let frame = scene.frame as f32 + scene.subframe;
    let mut out = light(entity, l, pose);
    if let Some(tree_val) = blend
        .get(l.old)
        .and_then(|v| v.follow("nodetree"))
        .filter(|v| v.ty() == "bNodeTree")
    {
        let mut tree = ba_blend::material::NodeTree::from_value(tree_val);
        animation::sample_node_tree(blend, tree_val, frame, &mut tree);
        if let Some(graph) = surface::light_graph_with_warnings(blend, &tree, scene, dir, warnings)?
        {
            out.shader = scene.resources.material(&graph)?;
        }
    }
    Ok(out)
}

fn world_transform(o: &Object) -> graph::Affine {
    std::array::from_fn(|i| o.matrix_world[i % 4][i / 4])
}

/// The evaluated world matrix of an object that depends on nothing: no parent,
/// constraint, animation or rigid body. An identity transform is the identity
/// wherever the object is linked. A placed object must belong to the scene.
pub(crate) fn standalone_world_matrix(
    blend: &Blend<'_>, object: u64, member: impl FnOnce() -> bool,
) -> Option<[f32; 16]> {
    let raw = blend.get(object).filter(|v| v.ty() == "Object")?;
    if ["parent", "constraints.first", "adt", "rigidbody_object"].iter().any(|field| raw.ptr(field) != 0) {
        return None;
    }
    let identity = std::array::from_fn(|i| std::array::from_fn(|j| f32::from(u8::from(i == j))));
    let local = ba_blend::scene::local_matrix(raw);
    if local == identity {
        return Some(Mat4::IDENTITY.to_cols_array());
    }
    if !member() {
        return None;
    }
    // Without a parent the world matrix is the local one.
    let transform: graph::Affine = std::array::from_fn(|i| local[i % 4][i / 4]);
    if matrix(transform).determinant() == 0. || !transform.iter().all(|x| x.is_finite()) {
        return None;
    }
    // The wire format canonicalizes both signs of zero to +0.
    Some(matrix(transform.map(|x| if x == 0. { 0. } else { x })).to_cols_array())
}

fn set_object_transform(entity: &mut Entity, object: &Object) {
    entity.visibility = visibility(object);
    entity.flags &= !Entity::AUTHORED_HIDDEN;
    entity.transform = world_transform(object);
    if matrix(entity.transform).determinant() == 0. {
        // Keep the original location on the non-renderable zero-scale helper.
        entity.visibility = 0;
        entity.transform = graph::IDENTITY;
        for i in 0..3 {
            entity.transform[i * 4 + 3] = object.matrix_world[3][i];
        }
    } else if entity.visibility == 0 {
        entity.flags |= Entity::AUTHORED_HIDDEN;
    }
}

fn visibility(o: &Object) -> u32 {
    let v = o.visibility;
    if v.hide_render {
        return 0;
    }
    [
        v.hide_camera,
        v.hide_diffuse,
        v.hide_glossy,
        v.hide_transmission,
        v.hide_volume_scatter,
        v.hide_shadow,
    ]
    .into_iter()
    .enumerate()
    .fold(0, |mask, (bit, hide)| mask | (u32::from(!hide) << bit))
}

fn background(
    blend: &Blend<'_>,
    world: &ba_blend::scene::World,
    _frame: f32,
    scene: &mut Scene,
    dir: &Path,
    warnings: &mut Vec<String>,
) -> Result<()> {
    surface::world_with_warnings(blend, world, scene, dir, warnings)
}

// File-level OB blocks include other scenes, library helpers, and unlinked
// datablocks. Traverse membership, not view-layer visibility: a hidden
// Boolean operand still belongs to the scene. Older files use Scene.base.
pub(crate) fn members(scene: ba_blend::Value<'_>) -> Option<HashSet<u64>> {
    let mut out = HashSet::new();
    if scene.field("master_collection").is_none() {
        scene.field("base")?;
        out.extend(scene.list("base").map(|base| base.ptr("object")));
    } else {
        let _ = visit_scene_collections(scene, |object| {
            out.insert(object);
        })?;
    }
    (!out.contains(&0)).then_some(out)
}

/// A single positive membership proof suffices for a standalone matrix read.
pub(crate) fn scene_contains_object(
    scene: ba_blend::Value<'_>, mut contains: impl FnMut(ba_blend::Value<'_>) -> bool,
) -> bool {
    matches!(walk_scene_collections(scene, |collection| Some(if contains(collection) {
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(())
    })), Some(ControlFlow::Break(())))
}

/// Object bases of the render view layer in order, with that layer's address.
fn render_base_order(source: Option<ba_blend::Value<'_>>) -> (Option<u64>, Vec<u64>) {
    let Some(scene) = source else { return (None, Vec::new()) };
    let layer = scene.list("view_layers").find(|layer| layer.int("flag") & 1 != 0)
        .or_else(|| scene.list("view_layers").next());
    let objects = |base: ba_blend::Value<'_>| (base.ptr("object") != 0).then(|| base.ptr("object"));
    let mut order = layer.map(|layer| layer.list("object_bases").filter_map(objects).collect::<Vec<_>>())
        .unwrap_or_default();
    if order.is_empty() {
        order.extend(scene.list("base").filter_map(objects));
    }
    (layer.map(|layer| layer.old()), order)
}

fn render_order_asset(order: &[Id]) -> Option<(Id, Vec<u8>)> {
    let len = u32::try_from(order.len()).ok()?;
    if len == 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(12 + order.len() * 16);
    bytes.extend_from_slice(b"BAORD001");
    bytes.extend_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(order.as_flattened());
    Some(finish_render_order(bytes))
}

fn finish_render_order(bytes: Vec<u8>) -> (Id, Vec<u8>) {
    let h = graph::wire::slab_hash(13, 1, 1, bytes.len() as u64, &bytes);
    (h[..16].try_into().unwrap(), bytes)
}

fn visit_scene_collections(
    scene: ba_blend::Value<'_>, mut object: impl FnMut(u64),
) -> Option<HashSet<u64>> {
    walk_scene_collections(scene, |collection| {
        for link in collection.list("gobject") {
            let old = link.ptr("ob");
            if old == 0 {
                return None;
            }
            object(old);
        }
        Some(ControlFlow::Continue(()))
    })?.continue_value()
}

fn walk_scene_collections(
    scene: ba_blend::Value<'_>, mut visit: impl FnMut(ba_blend::Value<'_>) -> Option<ControlFlow<()>>,
) -> Option<ControlFlow<(), HashSet<u64>>> {
    let root = scene.follow("master_collection")?;
    if root.ty() != "Collection" {
        return None;
    }
    if visit(root)?.is_break() {
        return Some(ControlFlow::Break(()));
    }
    let mut visited = HashSet::from([root.old()]);
    let mut pending = root.list("children").map(|child| child.follow("collection"))
        .collect::<Option<Vec<_>>>()?;
    while let Some(collection) = pending.pop() {
        if !visited.insert(collection.old()) {
            continue;
        }
        if collection.ty() != "Collection" {
            // A library placeholder is not an empty collection.
            return None;
        }
        if visit(collection)?.is_break() {
            return Some(ControlFlow::Break(()));
        }
        for child in collection.list("children") {
            pending.push(child.follow("collection")?);
        }
    }
    Some(ControlFlow::Continue(visited))
}

#[cfg(test)]
#[test]
fn off_scene_light_is_preserved_only_in_source() -> Result<()> {
    let bytes = writer::Scene::default().encode(Compression::Raw)?;
    let mut file = Blend::parse(&bytes)?;
    let master = file
        .ids("SC")
        .next()
        .unwrap()
        .follow("master_collection")
        .unwrap();
    let first = master.list("gobject").next().unwrap();
    let (collection, tail, link, next) = (
        master.old(),
        master.field("gobject.last").unwrap().offset(),
        first.old(),
        first.field("next").unwrap().offset(),
    );
    file.data_mut(collection)?[tail..tail + 8].copy_from_slice(&link.to_le_bytes());
    file.data_mut(link)?[next..next + 8].fill(0);
    let scene = lower(&file, [1; 16], [2; 16], Path::new("."))?;
    assert_eq!(scene.cameras.len(), 1);
    assert!(scene.lights.is_empty());
    assert_eq!(file.lights().count(), 1);
    Ok(())
}

#[cfg(test)]
#[test]
fn sidecar_cannot_change_a_hidden_shared_user_or_child() -> Result<()> {
    let mesh = |name: &str| writer::MeshObject {
        name: name.into(),
        geometry: writer::Geometry {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            corner_verts: vec![0, 1, 2],
            face_offsets: vec![0, 3],
            ..Default::default()
        },
        ..Default::default()
    };
    let bytes = writer::Scene {
        meshes: vec![mesh("Parent"), mesh("Other")],
        ..Default::default()
    }
    .encode(Compression::Raw)?;
    let mut file = Blend::parse(&bytes)?;
    let parent = file.objects().find(|o| o.name == "Parent").unwrap();
    let child = file.objects().find(|o| o.name == "Other").unwrap();
    let master = file
        .ids("SC")
        .next()
        .unwrap()
        .follow("master_collection")
        .unwrap();
    let master_id = master.old();
    let last = master.list("gobject").nth(2).unwrap().old();
    for (block, field, value) in [
        (master_id, "gobject.last", last),
        (last, "next", 0),
        (child.old, "parent", parent.old),
        (child.old, "data", parent.data),
    ] {
        let start = file.get(block).unwrap().field(field).unwrap().offset();
        file.data_mut(block)?[start..start + 8].copy_from_slice(&value.to_le_bytes());
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("source.blend");
    std::fs::write(&path, file.as_bytes())?;
    let mut store = SceneStore::new(Scene::default().build()?);
    let sidecar = load_blend_to_store(&path, &mut store)?.sidecar;
    let id = sidecar.object_id("Parent").unwrap();
    assert!(sidecar.object_id("Other").is_none());
    let mut moved = scene::rebuild(&store.head())?;
    moved.entities.get_mut(&id).unwrap().transform[3] += 1.;
    assert!(
        patch(&moved.build()?, &sidecar)
            .unwrap_err()
            .to_string()
            .contains("off-scene child")
    );
    let mut edited = scene::rebuild(&store.head())?;
    edited
        .meshes
        .get_mut(&edited.entities[&id].geometry)
        .unwrap()
        .positions[1][0] += 1.;
    assert!(
        patch(&edited.build()?, &sidecar)
            .unwrap_err()
            .to_string()
            .contains("shared with an off-scene")
    );
    Ok(())
}

#[derive(Default)]
pub struct EvalCache(std::sync::Mutex<EvalCacheInner>, GeometryCache, AuthoredCages, rigs::SkinPrograms,
                     particles::playback::Cache, rigid::Playback, std::sync::atomic::AtomicBool,
                     ba_blend::mesh::DecodedMeshes, eval_plan::ActionCache, AuthoredStreams);

impl EvalCache {
    /// Whether an evaluation through this cache looked up a file outside the document.
    /// Results it reuses may come from that file without another lookup.
    pub(crate) fn external_reads(&self, since: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if eval::external_touches() != since { self.6.store(true, Relaxed); }
        self.6.load(Relaxed)
    }
    pub(crate) fn particle_playback(&self) -> &particles::playback::Cache { &self.4 }
    pub(crate) fn fluid_replay_frame(&self,domain:ba_blend::Value<'_>)->Option<i32> {self.1.fluid_replay_frame(domain)}
    pub(crate) fn remember_fluid_frame(&self,domain:ba_blend::Value<'_>,frame:i32) {self.1.remember_fluid_frame(domain,frame);}

    pub(crate) fn hair_positions(
        &self, file: &Blend<'_>, dir: &Path, object: &Object, system: ba_blend::Value<'_>, part: ba_blend::Value<'_>,
        mesh: &ba_blend::mesh::Mesh, frame: f32, warnings: &mut Vec<String>, revision: Option<u64>,
    ) -> Result<Option<Vec<[f32; 3]>>> {
        particles::hair_dynamics::playback_in(file, dir, object, system, part, mesh, frame, warnings,
            revision.map(|revision| (revision, self.3.physics(file.evaluation()))))
    }
}

/// An immutable seed for an in-memory document cache hit. Keep the render
/// snapshot and its dependency proof together.
#[derive(Clone)]
pub(crate) struct InitialEvaluation(Arc<CachedLower>);

/// Document-local decoded cage cache. A frame seek or modifier edit does not
/// change the mesh ID's revision; undo can also reuse a still-resident cage.
#[derive(Default)]
struct AuthoredCages(std::sync::Mutex<AuthoredCageEntries>);

type CageCounts = ([usize; 4], bool);

#[derive(Default)]
struct CageProof {
    revision: u64,
    counts: Option<Option<CageCounts>>,
    plain_render: Option<bool>,
}

#[derive(Default)]
struct AuthoredCageEntries {
    meshes: HashMap<u64, (u64, Arc<ba_blend::mesh::Mesh>, usize)>,
    counts: HashMap<u64, CageProof>,
    bytes: usize,
    shapes: Option<Arc<PolygonShapes>>,
}

impl CageProof {
    fn validate_plain(&mut self, mesh: ba_blend::Value<'_>) -> bool {
        if let Some(valid) = self.plain_render {
            return valid;
        }
        #[cfg(test)]
        EVAL_COUNTS.with(|counts| counts.borrow_mut().mesh_count_validations += 1);
        let counts = mesh.file().validated_plain_mesh_counts(mesh);
        self.set_plain(counts);
        counts.is_some()
    }

    fn set_plain(&mut self, counts: Option<[usize; 4]>) {
        self.plain_render = Some(counts.is_some());
        if let Some(counts) = counts {
            self.counts = Some(Some((counts, false)));
        }
    }
}

impl AuthoredCageEntries {
    fn proof(&mut self, old: u64, revision: u64) -> &mut CageProof {
        let proof = self.counts.entry(old).or_default();
        if proof.revision != revision {
            *proof = CageProof { revision, ..Default::default() };
        }
        proof
    }
}

impl EvalCache {
    pub(crate) fn validated_cage_counts(
        &self, mesh: ba_blend::Value<'_>,
    ) -> Option<CageCounts> {
        let file = mesh.file();
        let old = mesh.old();
        let revision = file.id_revision(old)?;
        let mut entries = self.2.0.lock().unwrap_or_else(|error| error.into_inner());
        *entries.proof(old, revision).counts.get_or_insert_with(|| {
            #[cfg(test)]
            EVAL_COUNTS.with(|counts| counts.borrow_mut().mesh_count_validations += 1);
            file.validated_mesh_counts(mesh)
        })
    }

    pub(crate) fn validated_plain_cage(&self, mesh: ba_blend::Value<'_>) -> bool {
        let Some(revision) = mesh.file().id_revision(mesh.old()) else { return false; };
        self.2.0.lock().unwrap_or_else(|error| error.into_inner())
            .proof(mesh.old(), revision).validate_plain(mesh)
    }

    fn plain_render_cages_valid(&self, file: &Blend<'_>) -> bool {
        let mut entries = self.2.0.lock().unwrap_or_else(|error| error.into_inner());
        file.ids("ME").all(|mesh| file.id_revision(mesh.old()).is_some_and(|rev| {
            entries.proof(mesh.old(), rev).validate_plain(mesh)
        }))
    }

    pub(crate) fn cached_plain_cage_counts(&self, mesh: ba_blend::Value<'_>) -> Option<[usize; 4]> {
        let revision = mesh.file().id_revision(mesh.old())?;
        let entries = self.2.0.lock().unwrap_or_else(|error| error.into_inner());
        let proof = entries.counts.get(&mesh.old())?;
        (proof.revision == revision && proof.plain_render == Some(true))
            .then_some(proof.counts.flatten()?.0)
    }

    /// The row writer changed only a packed position to another bounded value.
    pub(crate) fn preserve_plain_cage_counts(&self, mesh: ba_blend::Value<'_>, counts: [usize; 4]) {
        if let Some(revision) = mesh.file().id_revision(mesh.old()) {
            self.2.0.lock().unwrap_or_else(|error| error.into_inner())
                .proof(mesh.old(), revision).set_plain(Some(counts));
        }
    }

    /// Fill the same revision-keyed proof cache a scalar query uses. Rejected
    /// proofs remain opaque until a caller actually asks for that mesh.
    pub(crate) fn prevalidate_cage_counts<T>(
        &self, file: &Blend<'_>, read: impl FnOnce(&dyn Fn(u64) -> Option<[usize; 4]>) -> T,
    ) -> T {
        use rayon::prelude::*;
        let missing: Vec<_> = {
            let entries = self.2.0.lock().unwrap_or_else(|error| error.into_inner());
            file.ids("ME").filter_map(|mesh| {
                let revision = file.id_revision(mesh.old())?;
                (!entries.counts.get(&mesh.old()).is_some_and(|entry| {
                    entry.revision == revision && entry.counts.is_some()
                }))
                    .then_some((mesh, revision))
            }).collect()
        };
        let proved: Vec<_> = missing.into_par_iter().map(|(mesh, revision)| {
            #[cfg(test)]
            EVAL_COUNTS.with(|counts| counts.borrow_mut().mesh_count_validations += 1);
            (mesh.old(), (revision, file.validated_mesh_counts(mesh)))
        }).collect();
        let mut entries = self.2.0.lock().unwrap_or_else(|error| error.into_inner());
        for (mesh, (revision, counts)) in proved {
            entries.proof(mesh, revision).counts = Some(counts);
        }
        read(&|mesh| {
            let proof = entries.counts.get(&mesh)?;
            if proof.revision != file.id_revision(mesh)? {
                return None;
            }
            proof.counts.flatten().map(|(counts, _)| counts)
        })
    }
}

struct PolygonShapes {
    prepared: shapes::PreparedShapes,
    mesh_old: u64,
    mesh_revision: u64,
    key_revision: u64,
    /// Pins the raw coordinate arrays so their identity can safely be
    /// compared to a newer revision without hashing large shape blocks.
    source: Blend<'static>,
}

impl PolygonShapes {
    fn matches_positions(&self, key: ba_blend::Value<'_>, live: &ba_blend::shape::ShapeKeys) -> bool {
        let initial = &self.prepared.keys;
        initial.old == live.old && initial.relative == live.relative && initial.basis == live.basis
            && initial.blocks.len() == live.blocks.len()
            && initial.blocks.iter().zip(&live.blocks).all(|(old, new)| {
                old.relative == new.relative && old.vertex_group == new.vertex_group
            })
            && self.source.get(initial.old).is_some_and(|old_key| {
                old_key.int("elemsize") == key.int("elemsize")
                    && old_key.list("block").zip(key.list("block")).all(|(a, b)| {
                        a.int("totelem") == b.int("totelem")
                            && a.data("data").zip(b.data("data")).is_some_and(|(a, b)| std::ptr::eq(a, b))
                    })
            })
    }
}

impl AuthoredCages {
    /// `decoded` is the same authored mesh when the caller already read it.
    fn get(
        &self, blend: &Blend<'_>, old: u64, decoded: Option<Arc<ba_blend::mesh::Mesh>>,
    ) -> Result<Arc<ba_blend::mesh::Mesh>> {
        let read = || decoded.map_or_else(|| Ok::<_, anyhow::Error>(blend.mesh_shared(old)?), Ok);
        let Some(revision) = blend.id_revision(old) else {
            return read();
        };
        {
            let entries = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if let Some((cached, mesh, _)) = entries.meshes.get(&old)
                && *cached == revision
            {
                return Ok(Arc::clone(mesh));
            }
        }
        let mesh = read()?;
        let bytes = eval::evaluated_geometry_cache::cage_bytes(&mesh);
        const LIMIT: usize = 96 * 1024 * 1024;
        if bytes <= LIMIT {
            let mut entries = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if let Some((_, _, bytes)) = entries.meshes.remove(&old) {
                entries.bytes -= bytes;
            }
            if entries.bytes > LIMIT - bytes || entries.meshes.len() == 512 {
                *entries = AuthoredCageEntries::default();
            }
            entries.meshes.insert(old, (revision, Arc::clone(&mesh), bytes));
            entries.bytes += bytes;
        }
        Ok(mesh)
    }

    fn shape_positions(
        &self, blend: &Blend<'_>, mesh: &ba_blend::mesh::Mesh, locked: Option<usize>,
        frame: f32, warnings: &mut Vec<String>,
    ) -> Option<Result<Vec<[f32; 3]>>> {
        let value = blend.get(mesh.old)?;
        let key = value.follow("key")?;
        let mesh_revision = blend.id_revision(mesh.old)?;
        let key_revision = blend.id_revision(key.old())?;
        let cached = self.0.lock().unwrap_or_else(|error| error.into_inner()).shapes.clone();
        if let Some(cached) = cached.filter(|c| c.mesh_old == mesh.old && c.mesh_revision == mesh_revision) {
            if cached.key_revision == key_revision {
                return Some(cached.prepared.positions_for_polygon(
                    blend, locked, mesh, frame, &cached.prepared.keys, warnings,
                ));
            }
            if let Some(live) = ba_blend::shape::shape_key_metadata(key).ok().flatten()
                && cached.matches_positions(key, &live)
            {
                return Some(cached.prepared.positions_for_polygon(blend, locked, mesh, frame, &live, warnings));
            }
        }
        let prepared = shapes::PreparedShapes::build(blend, mesh).ok()??;
        let result = prepared.positions_for_polygon(blend, locked, mesh, frame, &prepared.keys, warnings);
        // Each key retains authored coordinates and one prepared delta stream.
        if prepared.vertex_count.saturating_mul(prepared.keys.blocks.len().saturating_mul(2).saturating_add(1))
            <= 8_000_000
        {
            self.0.lock().unwrap_or_else(|error| error.into_inner()).shapes = Some(Arc::new(PolygonShapes {
                prepared, mesh_old: mesh.old, mesh_revision, key_revision, source: blend.clone_shared(),
            }));
        }
        Some(result)
    }
}

pub(crate) fn position_page_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("BA_MESH_PAGE_TRACE").is_some_and(|value| value == "1"))
}

impl EvalCache {
    pub(crate) fn initial_evaluation(&self) -> Option<InitialEvaluation> {
        let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let last = guard.last.as_ref()?;
        if last.plan.as_ref().is_none_or(|plan| plan.path_dependent)
            || !last.external_cache_inputs.is_empty()
        {
            return None;
        }
        let mut remaining: usize = 8 << 20;
        for bytes in last.base_scene.assets.0.values().map(|asset| asset.len()).chain(
            last.meshes.values().map(|mesh| eval::evaluated_geometry_cache::render_bytes(&mesh.mesh)),
        ) {
            remaining = remaining.checked_sub(bytes)?;
        }
        Some(InitialEvaluation(Arc::new((**last).clone())))
    }

    /// A cache of its own that starts from this one's last evaluation, so that a copy of the
    /// document lowers only what it changes. Starts empty when that evaluation read files
    /// outside the document, which can have changed since.
    pub(crate) fn fork(&self) -> Self {
        let fork = Self::default();
        if !self.6.load(std::sync::atomic::Ordering::Relaxed) {
            let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
            // Copied, not shared: each cache updates its entry in place. Mesh columns,
            // slabs and assets stay shared.
            let last = guard.last.as_ref().filter(|last| last.external_cache_inputs.is_empty())
                .map(|last| Arc::new((**last).clone()));
            fork.0.lock().unwrap_or_else(|error| error.into_inner()).last = last;
        }
        fork
    }

    pub(crate) fn seed_initial_evaluation(&self, seed: &InitialEvaluation, plan_rev: u64) {
        let mut last = (*seed.0).clone();
        last.authored_rev = Some(plan_rev);
        self.0.lock().unwrap_or_else(|error| error.into_inner()).last = Some(Arc::new(last));
    }

    pub(crate) fn authored_cage(&self, blend: &Blend<'_>, old: u64) -> Result<Arc<ba_blend::mesh::Mesh>> {
        self.2.get(blend, old, None)
    }

    pub fn hits(&self) -> u64 {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .hits
    }
    pub fn misses(&self) -> u64 {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .misses
    }
    pub fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .last = None;
    }
    /// The document moved without changing any evaluation inputs. Keep the
    /// cached snapshot (and its incremental plan) keyed by the new location.
    pub(crate) fn rebase_path(&self, old: &Path, new: &Path) {
        fn dir(path: &Path) -> &Path {
            path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
        }
        let mut guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(last) = guard.last.as_mut().and_then(Arc::get_mut)
            && last.dir == dir(old) && last.source_stem.as_deref() == old.file_stem()
        {
            last.dir = dir(new).to_owned();
            last.source_stem = new.file_stem().map(std::ffi::OsStr::to_os_string);
        }
    }

    pub(crate) fn reclaim(&self) {
        // The last lowering describes the published graph and is the basis for
        // patching the next edit. The decoded working cages are expendable.
        self.1.reclaim();
        *self.2.0.lock().unwrap_or_else(|e| e.into_inner()) = AuthoredCageEntries::default();
        self.7.clear();
        self.9.clear();
    }

    pub(crate) fn can_reuse_static_snapshot(&self, plan_rev: u64, snapshot: &Snapshot) -> bool {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.last.as_ref().is_some_and(|last| {
            last.authored_rev == Some(plan_rev)
                && last.external_cache_inputs.is_empty()
                && last.plan.as_ref().is_some_and(|plan| plan.can_incremental
                    && (!plan.path_dependent || plan.can_pose_incremental))
                && last.snapshot.as_ref().is_some_and(|cached| cached.root() == snapshot.root())
        })
    }

    pub(crate) fn has_frame_invariant_lowering(
        &self, sidecar: &BlendSidecar, path: &Path, rev: u64,
    ) -> bool {
        let blend = sidecar.blend();
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        guard.last.as_ref().is_some_and(|last| {
            last.authored_rev == Some(rev)
                && last.namespace == sidecar.namespace() && last.document_id == sidecar.document_id()
                && last.dir == dir && last.source_stem.as_deref() == path.file_stem()
                && last.evaluation == blend.evaluation()
                && last.snapshot.is_some()
                && last.warnings.is_empty() && last.external_cache_inputs.is_empty()
                && !last.has_time_mods
                && last.plan.as_ref().is_some_and(|plan| {
                    plan.can_incremental && !plan.path_dependent
                        && plan.adt_owners.is_empty()
                        && plan.dyn_xform_obs.is_empty() && plan.dyn_geom_obs.is_empty()
                        && plan.dyn_materials.is_empty() && !plan.world_dynamic
                        && plan.dyn_light_obs.is_empty() && plan.dyn_camera_obs.is_empty()
                })
        })
    }

    pub(crate) fn lower_pose_edits(
        &self, sidecar: &BlendSidecar, dir: &Path, stem: Option<&std::ffi::OsStr>,
        base: u64, rev: u64, channels: &im::HashMap<u64, im::HashSet<u64>>,
    ) -> Result<Option<eval_plan::IncrementalFrameOutput>> {
        let blend = sidecar.blend();
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(last) = guard.last.as_mut().and_then(Arc::get_mut) else { return Ok(None); };
        if last.authored_rev != Some(base) || last.dir != dir || last.source_stem.as_deref() != stem
            || last.namespace != sidecar.namespace() || last.document_id != sidecar.document_id()
            || last.evaluation != blend.evaluation() || !last.external_cache_inputs.is_empty()
            || (last.frame_bits, last.subframe_bits) != frame_bits(blend)
            || !last.plan.as_ref().is_some_and(|plan| plan.can_pose_incremental
                && channels.keys().all(|owner| plan.dyn_xform_obs.contains(owner)))
        {
            return Ok(None);
        }
        let output = eval_plan::lower_frame_incremental(
            blend, dir, sidecar.namespace(), sidecar.document_id(), last, &self.1, Some((rev, &self.3)), Some((base, channels)),
        )?;
        if output.is_some() {
            last.authored_rev = Some(rev);
            last.non_scene_hash = None;
            guard.hits += 1;
        } else {
            guard.last = None;
        }
        Ok(output)
    }

    pub(crate) fn can_defer_frame_node_geometry(&self, sidecar: &BlendSidecar, rev: u64) -> bool {
        let blend = sidecar.blend();
        let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let reason = (|| {
            let last = guard.last.as_ref().ok_or("no cached lowering")?;
            let plan = last.plan.as_ref().ok_or("no evaluation plan")?;
            if last.authored_rev != Some(rev) { return Err("plan revision changed"); }
            if last.namespace != sidecar.namespace() || last.document_id != sidecar.document_id()
                || last.evaluation != blend.evaluation() { return Err("evaluation identity changed"); }
            if (last.frame_bits, last.subframe_bits) == frame_bits(blend) { return Err("same frame"); }
            if !last.external_cache_inputs.is_empty() || last.has_nonlocal_warnings() { return Err("external evaluation"); }
            // Only the viewport cage depends on time. An authored channel
            // reader must not see an unsampled action, driver, pose or solver.
            if !plan.adt_owners.is_empty() || !plan.dyn_xform_obs.is_empty() { return Err("animated channels"); }
            if plan.dyn_has_constraints_or_rigs { return Err("constraint or rig"); }
            if !plan.dyn_materials.is_empty() || plan.world_dynamic { return Err("animated shading"); }
            if rigid::has_world(source_scene(blend)) { return Err("rigid body world"); }
            if !plan.dyn_geom_obs.iter().any(|&old| {
                blend.get(old).is_some_and(|object| object.list("modifiers").any(|modifier| {
                    modifier.ty() == "NodesModifierData" && modifier.int("mode") & 1 != 0
                }))
            }) { return Err("no time-dependent viewport nodes"); }
            Ok(())
        })();
        if profile_geometry_frames() {
            eprintln!("GN frame plan: {}", reason.as_ref().err().copied().unwrap_or("deferred"));
        }
        reason.is_ok()
    }

    pub(crate) fn can_defer_local_modifier_render(
        &self, sidecar: &BlendSidecar, path: &Path, base: u64, owners: &im::HashSet<u64>,
        plain_mesh_basis: bool,
    ) -> bool {
        let blend = sidecar.blend();
        // A lazily opened plain-mesh file has validated cages but no render
        // plan. Only the stack changed since that validation, and stack-local
        // modifiers cannot create geometry dependencies on other objects.
        if plain_mesh_basis {
            if blend.ids("SC").any(|scene| scene.ptr("rigidbody_world") != 0) {
                return false;
            }
        } else {
            let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
            let Some(last) = &guard.last else { return false; };
            let Some(plan) = &last.plan else { return false; };
            // Staging clears the document graph. Match the retained plan to
            // its basis revision rather than to the empty staged graph.
            if last.authored_rev != Some(base)
                || last.dir != dir || last.source_stem.as_deref() != path.file_stem()
                || last.namespace != sidecar.namespace() || last.document_id != sidecar.document_id()
                || last.evaluation != blend.evaluation() || (last.frame_bits, last.subframe_bits) != frame_bits(blend)
                || !last.external_cache_inputs.is_empty() || last.has_nonlocal_warnings()
                || plan.path_dependent || !plan.can_incremental || last.snapshot.is_none()
                || !owners.iter().all(|old| plan.isolated_transforms.contains(old) && !plan.geometry_targets.contains(old))
            {
                return false;
            }
        }
        owners.iter().all(|&old| {
            let Some(owner) = blend.object(old) else { return false; };
            if owner.ty != ObjectType::Mesh || owner.material_slots.iter().any(|slot| slot.linked_to_object)
                || !blend.get(owner.data).is_some_and(|mesh| mesh.ty() == "Mesh" && mesh.ptr("key") == 0)
            {
                return false;
            }
            owner.modifiers.iter().all(|m| eval::evaluated_geometry_cache::independent(blend, m))
        })
    }

    pub(crate) fn object_property_is_metadata(
        &self, sidecar: &BlendSidecar, path: &Path, base: u64, object: u64, name: &str,
    ) -> bool {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        guard.last.as_ref().is_some_and(|last| {
            last.authored_rev == Some(base)
                && last.namespace == sidecar.namespace()
                && last.document_id == sidecar.document_id()
                && last.dir == dir && last.source_stem.as_deref() == path.file_stem()
                && last.evaluation == sidecar.blend().evaluation()
                && !last.has_nonlocal_warnings() && last.external_cache_inputs.is_empty()
                && last.plan.as_ref().is_some_and(|plan| {
                    plan.isolated_materials && (plan.isolated_transforms.contains(&object)
                        || last.row_geometry(sidecar.blend()).is_some_and(|geometry| geometry.objects.contains(&object)))
                })
                && !last.base_scene.materials.values().any(|material| material.nodes.values().any(|node| {
                    node.ty == "attribute"
                        && matches!(node.params.get("attribute"), Some(graph::shader::Value::Str(attr))
                            if attr.strip_prefix(".cycles.obj.").or_else(|| attr.strip_prefix(".cycles.inst.")) == Some(name))
                }))
        })
    }

    pub(crate) fn mesh_mode_is_metadata(&self, base: u64) -> bool {
        let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        guard.last.as_ref().is_some_and(|last| {
            last.authored_rev == Some(base)
                && last.plan.as_ref().is_some_and(|plan| plan.isolated_materials)
        })
    }

    pub(crate) fn authored_normal_topology(
        &self, sidecar: &BlendSidecar, rev: u64, old: u64,
    ) -> Option<Arc<PreviewPolygons>> {
        let cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let last = cache.last.as_ref().filter(|last| {
            last.authored_rev == Some(rev) && last.document_id == sidecar.document_id()
                && last.namespace == sidecar.namespace()
        })?;
        let id = key(last.namespace, b"ME", old);
        last.polygons.get(&id).filter(|_| last.meshes.get(&id)
            .is_some_and(|mesh| mesh.safe_local_positions)).map(Arc::clone)
    }

    pub(crate) fn has_plain_position_basis(&self, base: u64) -> bool {
        let cache = self.0.lock().unwrap_or_else(|error| error.into_inner());
        cache.last.as_ref().is_some_and(|last| {
            last.authored_rev == Some(base)
                && last.plan.as_ref().is_some_and(|plan| {
                    plan.all_plain_meshes && !plan.path_dependent
                })
        })
    }

    /// Return the objects whose changed cage must be validated before commit.
    /// Unaffected outputs are already covered by the matching render revision.
    pub(crate) fn mesh_row_dependencies(
        &self, sidecar: &BlendSidecar, path: &Path, edits: &crate::dom::MeshRowEdits,
    ) -> Option<Vec<u64>> {
        let cache = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let last = cache.last.as_ref()?;
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let blend = sidecar.blend();
        if last.authored_rev != Some(edits.base_plan_rev())
            || last.namespace != sidecar.namespace()
            || last.document_id != sidecar.document_id()
            || last.dir != dir
            || last.source_stem.as_deref() != path.file_stem()
            || last.evaluation != blend.evaluation()
            || !last.warnings.is_empty()
            || !last.external_cache_inputs.is_empty()
            || !last.axes.is_empty()
        {
            return None;
        }
        let geometry = last.row_geometry(blend)?;
        let mut owners = Vec::new();
        for (old, kind, _) in edits.iter() {
            // The command validator checked the copied mesh has no object users.
            if kind == crate::dom::MeshEditKind::UnlinkedCopy {
                continue;
            }
            if let Some(derived) = geometry.derived.get(&old) {
                owners.extend_from_slice(derived);
            } else if !last.meshes.get(&key(last.namespace, b"ME", old))
                .is_some_and(|cached| cached.safe_local_positions)
            {
                return None;
            }
        }
        owners.sort_unstable();
        owners.dedup();
        Some(owners)
    }

    pub(crate) fn topology_basis(
        &self, sidecar: &BlendSidecar, path: &Path, revision: u64,
    ) -> Option<TopologyBasis> {
        let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let last = guard.last.as_ref()?;
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        (last.authored_rev == Some(revision)
            && last.namespace == sidecar.namespace() && last.document_id == sidecar.document_id()
            && last.dir == dir && last.source_stem.as_deref() == path.file_stem()
            && last.evaluation == sidecar.blend().evaluation()
            && last.external_cache_inputs.is_empty())
            .then(|| TopologyBasis(Arc::clone(last)))
    }

    pub(crate) fn prepared_apply_cage(
        &self, blend: &Blend<'_>, namespace: Id, object: u64, modifier: u64,
    ) -> Option<Arc<ba_blend::mesh::Mesh>> {
        use ba_blend::scene::InstanceMode;
        let viewport;
        let file = if blend.evaluation() == InstanceMode::Viewport {
            blend
        } else {
            viewport = blend.clone_shared().with_evaluation(InstanceMode::Viewport);
            &viewport
        };
        let mut owner = file.object(object).filter(|owner| owner.ty == ObjectType::Mesh)?;
        let [active] = owner.modifiers.as_slice() else { return None };
        if active.old != modifier || !active.show_viewport
            || file.get(owner.data)?.ptr("key") != 0
            || file.get(owner.old)?.ptr("adt") != 0
        {
            return None;
        }
        if !matches!(active.kind.as_str(), "SOLIDIFY" | "SUBSURF" | "WELD")
            && modifiers::direct_modifier(file.get(modifier)?).is_none()
        {
            return None;
        }
        animation::viewport_stack(&mut owner);
        let slots: Vec<_> = if owner.material_slots.is_empty() {
            vec![key(namespace, b"MA", 0)]
        } else {
            owner.material_slots.iter().map(|slot| key(namespace, b"MA", slot.material)).collect()
        };
        let revision = eval::evaluated_geometry_cache::key(file, None, &owner, &slots)?;
        self.1.polygon(revision, Some(&mut 64_000_000))
    }

    pub(crate) fn cage_valid_without_lowering(mesh: &ba_blend::mesh::Mesh) -> bool {
        geometry::cage_valid_without_lowering(mesh)
    }

    /// Replace only position and normal slabs for a strictly local edit.
    /// Preserve the original triangulation, UV and slot streams. If an
    /// affected face changes its tessellation or requires a custom normal
    /// fan, leave its evaluation to the general bridge.
    pub(crate) fn lower_position_edits(
        &self, sidecar: &BlendSidecar, path: &Path, plan_rev: u64,
        edits: &crate::dom::MeshRowEdits,
    ) -> Result<Option<(Arc<Snapshot>, PreviewPolygonMap)>> {
        use crate::dom::{MeshEditKind, position_payload};
        let trace = position_page_trace_enabled();
        let fallback = |reason| {
            if trace { eprintln!("BA_MESH_PAGES fallback={reason}"); }
            Ok(None)
        };
        let mut guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let Some(last) = guard.last.as_mut().and_then(Arc::get_mut) else { return fallback("shared-or-missing-cache") };
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let blend = sidecar.blend();
        if last.authored_rev != Some(edits.base_plan_rev())
            || last.namespace != sidecar.namespace()
            || last.document_id != sidecar.document_id()
            || last.dir != dir
            || last.source_stem.as_deref() != path.file_stem()
            || last.evaluation != blend.evaluation()
            || !last.warnings.is_empty()
            || !last.external_cache_inputs.is_empty()
            || !last.axes.is_empty()
            || last.has_staged_mesh_attributes
            || !last.plan.as_ref().is_some_and(|p| {
                p.isolated_materials && !p.has_object_slot_overrides && !p.isolated_transforms.is_empty()
            })
        {
            if trace {
                eprintln!("BA_MESH_PAGES basis rev={:?} expected={} namespace={} document={} path={} time={} warnings={} has_external={} axes={} attributes={} plan={}",
                    last.authored_rev, edits.base_plan_rev(), last.namespace == sidecar.namespace(),
                    last.document_id == sidecar.document_id(), last.dir == dir && last.source_stem.as_deref() == path.file_stem(),
                    last.evaluation == blend.evaluation(), last.warnings.len(), !last.external_cache_inputs.is_empty(),
                    last.axes.len(), last.has_staged_mesh_attributes, last.plan.as_ref().is_some_and(|p|
                        p.isolated_materials && !p.has_object_slot_overrides && !p.isolated_transforms.is_empty()));
            }
            return fallback("basis");
        }
        let Some(previous) = last.snapshot.as_ref() else { return fallback("snapshot") };
        // The transform proof can survive the addition of a local modifier.
        // In that case, also check whether any edited mesh has a derived binding.
        let row_geometry = if last.plan.as_ref().is_some_and(|plan| plan.all_plain_meshes) {
            None
        } else {
            let Some(geometry) = last.row_geometry(blend) else { return fallback("dependencies") };
            Some(geometry)
        };
        let mut patch = graph::SnapshotPatch::default();
        for (old, kind, rows) in edits.iter() {
            if row_geometry.is_some_and(|geometry| geometry.derived.contains_key(&old)) {
                return fallback("derived");
            }
            let Some(mesh) = blend.get(old).filter(|v| v.ty() == "Mesh" && v.ptr("key") == 0) else {
                return fallback("mesh-or-shape-key");
            };
            if kind != MeshEditKind::Positions
                || mesh.array("attribute_storage.dna_attributes").any(|attr| attr.string("name") == "custom_normal")
            {
                return fallback("edit-kind-or-custom-normal");
            }
            let id = key(last.namespace, b"ME", old);
            let (Some(cached), Some(polygon)) = (last.meshes.get(&id), last.polygons.get(&id)) else {
                return fallback("geometry-cache");
            };
            if !cached.safe_local_positions
                || rows.spans().any(|r| r.end > cached.mesh.positions.len())
                || rows.spans().map(|r| r.len()).sum::<usize>() > (cached.mesh.positions.len() / 4).max(256)
            {
                if trace {
                    eprintln!("BA_MESH_PAGES safe={} rows={} vertices={}", cached.safe_local_positions,
                        rows.spans().map(|r| r.len()).sum::<usize>(), cached.mesh.positions.len());
                }
                return fallback("position-eligibility");
            }
            let view = polygon.view();
            let Some(topology) = polygon.position_row_plan() else { return fallback("polygon-topology") };
            let Some(column) = position_payload(mesh).filter(|column| column.len() / 12 == view.vertex_count)
            else { return fallback("position-source") };
            let position = |i: usize| {
                let mut row = [0; 12];
                column.read_at(i * 12, &mut row).expect("validated mesh position row");
                row.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(f32::from_le_bytes)
            };
            let mut positions = Vec::new();
            for i in rows.spans().flatten() {
                let p = position(i);
                if !p.into_iter().all(safe_local_position) { return fallback("non-finite-position"); }
                positions.push((i, p));
            }
            let Some(normals) = topology.normal_rows(&cached.mesh, position, view.corner_verts,
                view.face_offsets, positions.iter().map(|&(row, _)| row), polygon.flat_geometric_normals)
            else { return fallback("normal-topology"); };
            if trace { eprintln!("BA_MESH_PAGES positions={} normals={}", positions.len(), normals.len()); }
            patch.mesh_rows.push(graph::MeshRowsPatch { id, positions, normals });
        }
        if patch.mesh_rows.is_empty() {
            return Ok(None);
        }
        let meshes = patch.mesh_rows.iter().map(|rows| rows.id).collect::<Vec<_>>();
        let start = trace.then(std::time::Instant::now);
        let snapshot = Arc::new(previous.patch_incremental(patch)?);
        if let Some(start) = start { eprintln!("BA_MESH_PAGES snapshot_us={}", start.elapsed().as_micros()); }
        for id in meshes {
            // The dense cache remains only as a topology basis; numeric reads
            // now come from the current snapshot or authored position pages.
            last.meshes.get_mut(&id).unwrap().reusable = false;
        }
        last.non_scene_hash = None;
        last.authored_rev = Some(plan_rev);
        last.snapshot = Some(Arc::clone(&snapshot));
        let polygons = Arc::clone(&last.polygons);
        guard.hits += 1;
        Ok(Some((snapshot, polygons)))
    }

    pub(crate) fn visit_parent_children(
        &self, revision: u64, parents: impl Iterator<Item = u64>, mut visit: impl FnMut(u64, u64),
    ) -> bool {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(plain) = guard.last.as_ref().filter(|last| last.authored_rev == Some(revision))
            .and_then(|last| last.plan.as_ref()?.plain_objects.as_ref())
        else { return false; };
        for parent in parents {
            if let Some(children) = plain.children.get(&parent) {
                for &child in children {
                    visit(parent, child);
                }
            }
        }
        true
    }

    /// A journal only records genuine frame writes, so the old timestamp can
    /// be restored in a temporary view without reverting any other edit.
    pub(crate) fn local_basis_frame(&self, revision: u64, sidecar: &BlendSidecar) -> Option<BlendSidecar> {
        let (frame, subframe) = {
            let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let last = guard.last.as_ref().filter(|last| last.authored_rev == Some(revision))?;
            (last.base_scene.frame, last.base_scene.subframe)
        };
        let blend = sidecar.blend();
        if scene_frame(blend) == (frame, subframe) {
            return None;
        }
        let scene = source_scene(blend)?;
        let bytes = scene_time_bytes(blend, scene, frame, subframe).ok()?;
        sidecar.with_view_delta(ba_blend::BlockDelta {
            changed_ids: vec![(scene.old(), bytes)],
            ..Default::default()
        }).ok()
    }

    /// Read an object and its ancestors without evaluating geometry. The
    /// journal carries links not yet reflected in the validated plan.
    pub(crate) fn pending_object_world(
        &self,
        sidecar: &BlendSidecar,
        path: &Path,
        base: u64,
        links: Option<&im::Vector<(u64, u64, bool)>>,
        keyframes_changed: bool,
        material_only: bool,
        object: u64,
    ) -> Option<[f32; 16]> {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let last = guard.last.as_ref()?;
        let blend = sidecar.blend();
        let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let plan = last.plan.as_ref()?;
        if last.authored_rev != Some(base)
            || last.dir != dir
            || last.source_stem.as_deref() != path.file_stem()
            || last.namespace != sidecar.namespace()
            || last.document_id != sidecar.document_id()
            || last.evaluation != blend.evaluation()
            || !last.external_cache_inputs.is_empty()
            || crate::dom::render::active_render_view(source_scene(blend)).is_some()
        {
            return None;
        }
        if material_only && plan.isolated_materials && (last.frame_bits, last.subframe_bits) == frame_bits(blend) {
            let snapshot = last.snapshot.as_ref()?;
            return Some(snapshot.entity_transform(sidecar.object_key(object)).map_or_else(
                || Mat4::IDENTITY.to_cols_array(),
                |a| [a[0], a[4], a[8], 0., a[1], a[5], a[9], 0., a[2], a[6], a[10], 0., a[3], a[7], a[11], 1.],
            ));
        }
        if last.has_nonlocal_warnings() {
            return None;
        }
        let plain = plan.plain_objects.as_ref()?;
        let mut count = plain.links.get(&object).copied().unwrap_or(0);
        for &(_, collection, added) in links.into_iter().flatten().filter(|event| event.0 == object) {
            if plain.collections.contains(&collection) {
                count = if added { count.checked_add(1)? } else { count.checked_sub(1)? };
            }
        }
        if count == 0 && plan.membership.is_some()
            && source_scene(blend).filter(|scene| scene.string("r.engine") == "CYCLES")
                .is_none_or(|scene| adaptive_subd::camera(scene) != object)
        {
            return Some(Mat4::IDENTITY.to_cols_array());
        }
        let world = if let Some(world) = blend.object_world(object) {
            world
        } else {
            let current = keyframes_changed.then(|| self.8.read(blend));
            let inputs = current.as_ref().map_or(
                (plan.cached_actions.as_slice(), plan.cached_stacks.as_ref()),
                |inputs| (inputs.actions.as_slice(), &inputs.stacks),
            );
            let mut chain = Vec::new();
            let mut seen = HashSet::new();
            let mut old = object;
            while old != 0 {
                let raw = blend.get(old).filter(|raw| raw.ty() == "Object")?;
                if !seen.insert(old) || raw.ptr("id.lib") != 0 || raw.ptr("constraints.first") != 0
                    || raw.int("partype") & 15 != 0
                    || (raw.ptr("adt") != 0 && eval_plan::transform_action(blend, raw, inputs.0).is_none())
                {
                    return None;
                }
                chain.push(blend.object(old)?);
                old = raw.ptr("parent");
            }
            let (frame, subframe) = scene_frame(blend);
            let mut warnings = Vec::new();
            animation::sample_actions(blend, &mut chain, frame as f32 + subframe, &mut warnings, None, Some(inputs));
            if !warnings.is_empty() {
                return None;
            }
            chain.first()?.matrix_world
        };
        let matrix = Mat4::from_cols_array_2d(&world);
        matrix.is_finite().then(|| matrix.to_cols_array().map(|v| if v == 0. { 0. } else { v }))
    }

    pub(crate) fn lower_transform_edits(
        &self,
        sidecar: &BlendSidecar,
        dir: &Path,
        source_stem: Option<&std::ffi::OsStr>,
        base: u64,
        plan_rev: u64,
        owners: &im::HashSet<u64>,
        keyframes_changed: bool,
    ) -> Result<Option<(Arc<Snapshot>, Vec<String>, PreviewPolygonMap)>> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(last) = guard.last.as_mut().and_then(Arc::get_mut) else {
            return Ok(None);
        };
        let blend = sidecar.blend();
        if last.authored_rev != Some(base)
            || last.dir != dir
            || last.source_stem.as_deref() != source_stem
            || last.namespace != sidecar.namespace()
            || last.document_id != sidecar.document_id()
            || last.evaluation != blend.evaluation()
            || last.has_nonlocal_warnings()
            || !last.external_cache_inputs.is_empty()
            || (last.frame_bits, last.subframe_bits) != frame_bits(blend)
        {
            return Ok(None);
        }
        let (Some(plan), Some(previous)) = (last.plan.as_mut(), last.snapshot.as_ref()) else {
            return Ok(None);
        };
        let frame = last.base_scene.frame as f32 + last.base_scene.subframe;
        let updated_inputs = keyframes_changed.then(|| self.8.read(blend));
        let inputs = updated_inputs.as_ref().map_or(
            (plan.cached_actions.as_slice(), plan.cached_stacks.as_ref()),
            |inputs| (inputs.actions.as_slice(), &inputs.stacks),
        );
        let children = plan.plain_objects.as_ref().map(|plain| &plain.children);
        let mut descendants = Vec::new();
        let mut visited = HashSet::new();
        let mut extend_children = |owner| {
            if let Some(next) = children.and_then(|children| children.get(&owner)) {
                descendants.extend(next.iter().copied().filter(|child| {
                    !owners.contains(child) && visited.insert(*child)
                }));
            }
        };
        for &owner in owners {
            extend_children(owner);
        }
        // Follow only ancestry edges changed by this command.
        let mut cursor = 0;
        while let Some(&owner) = descendants.get(cursor) {
            if let Some(next) = children.and_then(|children| children.get(&owner)) {
                descendants.extend(next.iter().copied().filter(|child| {
                    !owners.contains(child) && visited.insert(*child)
                }));
            }
            cursor += 1;
        }
        let mut entities = Vec::with_capacity(owners.len() + descendants.len());
        let mut animated = Vec::new();
        let mut static_ancestors = HashMap::new();
        let mut warnings = Vec::new();
        for &owner in owners.iter().chain(&descendants) {
            let Some(mut object) = blend.object(owner) else { return Ok(None); };
            let raw = blend.get(owner).expect("decoded object");
            if !plan.isolated_transforms.contains(&owner) {
                let Some(plain) = &plan.plain_objects else { return Ok(None); };
                // The cached leaf proof excludes parents. A static mesh parent
                // has the same pose proof once its child edges are in the batch.
                if !plain.children.contains_key(&owner) || plain.camera_targets.contains(&owner)
                    || plan.geometry_targets.contains(&owner) || plan.dyn_geom_obs.contains(&owner)
                    || !matches!(object.ty, ObjectType::Mesh | ObjectType::Empty)
                    || raw.ptr("adt") != 0 || raw.ptr("constraints.first") != 0
                    || raw.int("partype") & 15 != 0
                    || !eval::evaluated_geometry_cache::transform_independent(blend, &object)
                {
                    return Ok(None);
                }
            }
            if raw.ptr("adt") != 0 {
                let Some(action) = eval_plan::transform_action(blend, raw, inputs.0) else { return Ok(None); };
                if keyframes_changed && blend.id_referrers().of(action).into_iter().any(|block| {
                    block.owner != owner && block.owner != action
                }) {
                    return Ok(None);
                }
                animated.push(object.clone());
                if !sample_statically_parented(blend, &mut object, frame, &mut static_ancestors, &mut warnings, inputs) {
                    return Ok(None);
                }
            } else {
                if object.parent.is_some() && blend.object_world(owner).is_none() {
                    return Ok(None);
                }
                if plan.dyn_closure_obs.contains(&owner) {
                    static_ancestors.insert(owner, object.clone());
                }
            }
            if let Some(mut entity) = previous.entity(sidecar.object_key(owner)) {
                animation::layer_geometry::apply_plain_mode(blend, &mut object);
                set_object_transform(&mut entity, &object);
                entities.push((owner, entity));
            }
        }
        let snapshot = Arc::new(previous.patch_incremental(graph::SnapshotPatch {
            entities_put: entities.iter().map(|(_, entity)| entity.clone()).collect(),
            ..Default::default()
        })?);
        if let Some(inputs) = updated_inputs {
            plan.cached_actions = inputs.actions;
            plan.cached_stacks = inputs.stacks;
        }
        for ancestor in static_ancestors.into_values() {
            eval_plan::remember_dynamic_pose(plan, ancestor, false);
        }
        for object in animated {
            eval_plan::remember_dynamic_pose(plan, object, true);
        }
        for (owner, entity) in entities {
            if let Some(worlds) = &mut plan.static_worlds {
                worlds.insert(owner, matrix(entity.transform));
            }
            last.base_scene.entities.insert(entity.id, entity);
        }
        // Only the transform-inclusive digest became stale.
        last.non_scene_hash = None;
        last.authored_rev = Some(plan_rev);
        last.snapshot = Some(Arc::clone(&snapshot));
        let polygons = Arc::clone(&last.polygons);
        let warnings = last.warnings.clone();
        guard.hits += 1;
        Ok(Some((snapshot, warnings, polygons)))
    }

    pub(crate) fn lower_object_names(
        &self,
        sidecar: &BlendSidecar,
        dir: &Path,
        source_stem: Option<&std::ffi::OsStr>,
        base: u64,
        plan_rev: u64,
        owners: &im::HashSet<u64>,
    ) -> Result<Option<(Arc<Snapshot>, Vec<String>, PreviewPolygonMap)>> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(last) = guard.last.as_mut().and_then(Arc::get_mut) else { return Ok(None); };
        let blend = sidecar.blend();
        if last.authored_rev != Some(base)
            || last.dir != dir
            || last.source_stem.as_deref() != source_stem
            || last.namespace != sidecar.namespace()
            || last.document_id != sidecar.document_id()
            || last.evaluation != blend.evaluation()
            || last.has_nonlocal_warnings()
            || !last.external_cache_inputs.is_empty()
            || (last.frame_bits, last.subframe_bits) != frame_bits(blend)
        {
            return Ok(None);
        }
        let (Some(plan), Some(previous)) = (&mut last.plan, &last.snapshot) else {
            return Ok(None);
        };
        if plan.plain_objects.is_none() {
            return Ok(None);
        }
        let named_light_settings = last.base_scene.assets.0.values()
            .any(|data| surface::light_settings::has_object_records(data) && data.starts_with(b"BALIT001"));
        let mut puts = Vec::new();
        let mut renamed = Vec::new();
        for &owner in owners {
            let Some(raw) = blend.get(owner) else { return Ok(None); };
            if raw.ty() == "Mesh" {
                // Mesh bindings use the datablock address. The only warnings
                // admitted here are from independent stacks, which identify
                // the object and modifier rather than the mesh datablock.
                continue;
            }
            if raw.ty() != "Object" || named_light_settings || plan.geometry_targets.contains(&owner)
                || last.modifier_diagnostics.as_ref().is_some_and(|owners| owners.contains_key(&owner))
            {
                return Ok(None);
            }
            renamed.push((owner, raw.id_name()));
            if let Some(entity) = previous.entity(sidecar.object_key(owner)) {
                puts.push((entity, raw.id_name().to_owned()));
            }
        }
        let snapshot = if puts.is_empty() {
            Arc::clone(previous)
        } else if let Some(next) = previous.patch_plain_entities(&puts, &[], None)? {
            Arc::new(next)
        } else {
            let mut patch = graph::SnapshotPatch::default();
            for (entity, name) in &puts {
                let mut entity = entity.clone();
                entity.name = if name.is_empty() { NULL } else { patch.resources.string(name)? };
                patch.entities_put.push(entity);
            }
            Arc::new(previous.patch_incremental(patch)?)
        };
        for (mut entity, name) in puts {
            entity.name = if name.is_empty() { NULL } else { last.base_scene.resources.string(&name)? };
            last.base_scene.entities.insert(entity.id, entity);
        }
        for (owner, name) in renamed {
            if let Some((object, _)) = plan.dyn_base_objects.iter_mut().find(|(object, _)| object.old == owner) {
                name.clone_into(&mut object.name);
            }
        }
        last.non_scene_hash = None;
        last.authored_rev = Some(plan_rev);
        last.snapshot = Some(Arc::clone(&snapshot));
        let polygons = Arc::clone(&last.polygons);
        let warnings = last.warnings.clone();
        guard.hits += 1;
        Ok(Some((snapshot, warnings, polygons)))
    }

    pub(crate) fn lower_object_structure(
        &self,
        sidecar: &BlendSidecar,
        dir: &Path,
        source_stem: Option<&std::ffi::OsStr>,
        base: u64,
        plan_rev: u64,
        owners: &im::HashSet<u64>,
        mesh_edits: &im::HashSet<u64>,
        modifier_edits: &im::HashSet<u64>,
        applied_modifiers: &im::HashSet<u64>,
        keyframes: &im::HashSet<u64>,
        material_edits: &im::HashSet<u64>,
        links: &im::Vector<(u64, u64, bool)>,
        child_links: &im::Vector<(u64, u64)>,
        bases: &im::Vector<(u64, u64, bool)>,
        transforms_only: bool,
    ) -> Result<Option<(Arc<Snapshot>, Vec<String>, PreviewPolygonMap)>> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(last) = guard.last.as_mut().and_then(Arc::get_mut) else { return Ok(None) };
        let blend = sidecar.blend();
        if last.authored_rev != Some(base)
            || last.dir != dir
            || last.source_stem.as_deref() != source_stem
            || last.namespace != sidecar.namespace()
            || last.document_id != sidecar.document_id()
            || last.evaluation != blend.evaluation()
            || last.has_nonlocal_warnings()
            || !last.external_cache_inputs.is_empty()
            || !last.axes.is_empty()
            || last.has_staged_mesh_attributes
            || (last.frame_bits, last.subframe_bits) != frame_bits(blend)
            || crate::dom::render::active_render_view(source_scene(blend)).is_some()
        {
            return Ok(None);
        }
        let changed_materials = if material_edits.is_empty() {
            MaterialEdits::default()
        } else {
            let Some(edits) = MaterialEdits::prepare(last, blend, dir, material_edits)? else {
                return Ok(None);
            };
            edits
        };
        let material_geometry = |id: &Id| {
            changed_materials.fingerprints.get(id).or_else(|| last.material_fingerprints.get(id))
                .map(|fingerprint| &fingerprint.geometry)
        };
        let (Some(plan), Some(previous)) = (&mut last.plan, &last.snapshot) else { return Ok(None) };
        let Some(plain) = &mut plan.plain_objects else { return Ok(None) };
        if !applied_modifiers.is_empty() && (!plan.can_incremental
            || plan.path_dependent && polygon_path_dependent(blend))
        {
            return Ok(None);
        }
        let updated_inputs = (!keyframes.is_empty()).then(|| self.8.read(blend));
        let inputs = updated_inputs.as_ref().map_or(
            (plan.cached_actions.as_slice(), plan.cached_stacks.as_ref()),
            |inputs| (inputs.actions.as_slice(), &inputs.stacks),
        );
        // A collection edit can affect every receiver of linked lights.
        if !transforms_only && (!owners.is_empty() || !child_links.is_empty()) && plain.light_settings.is_none()
        {
            return Ok(None);
        }
        let mut added_collections = HashSet::new();
        for &(parent, child) in child_links {
            if !plain.collections.contains(&parent) && !added_collections.contains(&parent) {
                continue;
            }
            if plain.collections.contains(&child) {
                continue;
            }
            let Some(child) = blend.get(child).filter(|raw| {
                raw.ty() == "Collection" && raw.ptr("id.lib") == 0
                    && raw.ptr("gobject.first") == 0 && raw.ptr("children.first") == 0
            }) else { return Ok(None); };
            added_collections.insert(child.old());
        }

        let mut membership = HashMap::new();
        for &(old, collection, added) in links {
            if plain.collections.contains(&collection) || added_collections.contains(&collection) {
                let count = membership.entry(old).or_insert_with(|| plain.links.get(&old).copied().unwrap_or(0));
                if added {
                    *count += 1;
                } else if let Some(n) = count.checked_sub(1) {
                    *count = n;
                } else {
                    return Ok(None);
                }
            }
        }
        let mut affected: Vec<_> = owners.iter().copied().collect();
        let mut seen: HashSet<_> = affected.iter().copied().collect();
        for &old in mesh_edits {
            // Only users of the changed datablock need new geometry bindings.
            if blend.get(old).is_none_or(|raw| {
                raw.ty() != "Mesh" || raw.ptr("id.lib") != 0 || raw.ptr("key") != 0 || raw.ptr("adt") != 0
            }) {
                return Ok(None);
            }
            affected.extend(blend.object_data_users(old).into_iter().filter(|user| seen.insert(*user)));
        }
        let mut i = 0;
        while let Some(&old) = affected.get(i) {
            if let Some(children) = plain.children.get(&old) {
                affected.extend(children.iter().copied().filter(|child| seen.insert(*child)));
            }
            i += 1;
        }
        let mut puts = Vec::new();
        let mut removes = Vec::new();
        let mut geometry = HashMap::<Id, isize>::new();
        let mut transforms = Vec::with_capacity(affected.len());
        let mut extras = graph::SnapshotPatch::default();
        let mut mesh_updates = HashMap::new();
        let mut cameras = HashMap::new();
        let mut focus_targets = Vec::new();
        let mut active_camera = last.base_scene.render.camera;
        let default_id = key(last.namespace, b"MA", 0);
        let mut needs_default = false;
        let mut has_evaluated_geometry = false;
        let mut animated = Vec::new();
        let mut static_ancestors = HashMap::new();
        let mut warnings = Vec::new();
        let mut diagnostic_edits = Vec::new();
        let frame = last.base_scene.frame as f32 + last.base_scene.subframe;
        let dicing_camera = source_scene(blend).filter(|scene| scene.string("r.engine") == "CYCLES")
            .map_or(0, adaptive_subd::camera);
        for old in affected {
            let had_diagnostics = last.modifier_diagnostics.as_ref().is_some_and(|owners| owners.contains_key(&old));
            if blend.get(old).is_some_and(|raw| raw.ty() == "Mesh") {
                // A data-block rename coalesced with other structural edits.
                continue;
            }
            if plan.geometry_targets.contains(&old) || plan.dyn_geom_obs.contains(&old)
                || plan.dyn_camera_obs.contains(&old) || plan.dyn_light_obs.contains(&old)
            {
                return Ok(None);
            }
            if plain.camera_targets.contains(&old) {
                focus_targets.push(old);
            }
            let id = sidecar.object_key(old);
            let raw = blend.get(old);
            if !transforms_only && plain.light_settings.as_ref().is_some_and(|settings| !settings.unchanged(id, raw)) {
                return Ok(None);
            }
            let previous_entity = last.base_scene.entities.get(&id);
            if previous_entity.is_some_and(|entity| entity.parent != [0; 16] || entity.attrs != NULL
                || entity.motion != NULL || entity.override_slots != NULL)
            {
                return Ok(None);
            }
            let count = membership.get(&old).or_else(|| plain.links.get(&old)).copied().unwrap_or(0);
            if old == dicing_camera && count == 0 {
                // The dicing camera's membership is not described by collection links.
                return Ok(None);
            }
            let next = if let Some(raw) = raw {
                if raw.ty() != "Object" || raw.ptr("id.lib") != 0
                    || raw.ptr("constraints.first") != 0 || raw.int("partype") & 15 != 0
                    || raw.ptr("instance_collection") != 0
                {
                    return Ok(None);
                }
                let Some(mut object) = blend.object(old) else { return Ok(None) };
                if applied_modifiers.contains(&old)
                    && !isolated_modifier_apply(blend, &object, plan.isolated_transforms.contains(&old))
                {
                    return Ok(None);
                }
                let world = if raw.ptr("adt") != 0 {
                    let Some(action) = eval_plan::transform_action(blend, raw, inputs.0) else { return Ok(None); };
                    if !matches!(object.ty, ObjectType::Mesh | ObjectType::Empty)
                        || plain.children.contains_key(&old)
                        || keyframes.contains(&old) && blend.id_referrers().of(action).into_iter()
                            .any(|block| block.owner != old && block.owner != action)
                    {
                        return Ok(None);
                    }
                    let authored = object.clone();
                    if !sample_statically_parented(blend, &mut object, frame, &mut static_ancestors, &mut warnings, inputs) {
                        return Ok(None);
                    }
                    animated.push(authored);
                    Mat4::from_cols_array_2d(&object.matrix_world)
                } else {
                    let Some(world) = blend.object_world(old) else { return Ok(None); };
                    if plan.dyn_closure_obs.contains(&old) {
                        static_ancestors.insert(old, object.clone());
                    }
                    Mat4::from_cols_array_2d(&world)
                };
                animation::layer_geometry::apply_plain_mode(blend, &mut object);
                let evaluated = eval::object_geometry_binding(blend, &object);
                if !object.modifiers.is_empty()
                    && (object.ty != ObjectType::Mesh
                        || !eval::evaluated_geometry_cache::transform_independent(blend, &object))
                {
                    return Ok(None);
                }
                let (mut geometry, cap_geometry) = match object.ty {
                    ObjectType::Mesh if !object.material_slots.iter().any(|slot| slot.linked_to_object) => {
                        let Some(data) = blend.get(object.data).filter(|data| {
                            data.ty() == "Mesh" && data.ptr("id.lib") == 0 && data.ptr("key") == 0
                        }) else { return Ok(None); };
                        let caps = !evaluated && eval::nonmesh::polygon_caps::has_ngons(data);
                        if caps && blend.object_data_users(object.data).as_slice() != [old] {
                            // A shared cap takes its evaluated ID from the first
                            // authored object, even if that object is unlinked.
                            return Ok(None);
                        }
                        has_evaluated_geometry |= evaluated || caps;
                        let id = if evaluated { key(last.namespace, b"evaluated", old) }
                            else { key(last.namespace, b"ME", if caps { old } else { object.data }) };
                        (id, caps)
                    }
                    ObjectType::Empty | ObjectType::Light | ObjectType::Camera => ([0; 16], false),
                    _ => return Ok(None),
                };
                transforms.push((old, Some((object.parent, (count != 0).then_some(world)))));
                if count == 0 {
                    if had_diagnostics {
                        diagnostic_edits.push((old, None));
                    }
                    None
                } else {
                    if had_diagnostics && !evaluated {
                        diagnostic_edits.push((old, None));
                    }
                    if geometry != [0; 16]
                        && (mesh_edits.contains(&object.data) || modifier_edits.contains(&old)
                            || !last.meshes.contains_key(&geometry)
                            || had_diagnostics && !transforms_only && evaluated)
                        && !mesh_updates.contains_key(&geometry)
                    {
                        let slots = if object.material_slots.is_empty() {
                            needs_default = true;
                            vec![default_id]
                        } else {
                            let mut slots = Vec::with_capacity(object.material_slots.len());
                            for slot in &object.material_slots {
                                let id = key(last.namespace, b"MA", slot.material);
                                if slot.material == 0 {
                                    needs_default = true;
                                } else if !changed_materials.graphs.contains_key(&id)
                                    && !last.base_scene.materials.get(&id).is_some_and(isolated_surface)
                                {
                                    return Ok(None);
                                }
                                slots.push(id);
                            }
                            slots
                        };
                        let Ok(mut source) = blend.mesh(object.data) else { return Ok(None); };
                        if !source.colors.is_empty() {
                            return Ok(None);
                        }
                        if cap_geometry {
                            eval::nonmesh::polygon_caps::split(&mut source);
                        }
                        let (mesh, polygon, diagnostics, input) = if evaluated {
                            let Some(stack) = lower_isolated_stack(blend, &object, &mut source, &slots, &self.1)
                            else { return Ok(None); };
                            if !stack.evaluated {
                                if blend.object_data_users(object.data).as_slice() != [old] {
                                    return Ok(None);
                                }
                                geometry = key(last.namespace, b"ME", object.data);
                            }
                            if had_diagnostics || !stack.warnings.is_empty() {
                                diagnostic_edits.push((old, Some(geometry)));
                            }
                            let input = (stack.evaluated && eval::evaluated_geometry_cache::hash_stack(
                                blend, &object, &mut blake3::Hasher::new(),
                            )).then(|| mesh_input_hash(
                                    blend, object.data, geometry, &slots, Some(&object),
                                    &HashMap::new(), &HashMap::new(), &HashMap::new(), &HashMap::new(),
                                    material_geometry,
                                ));
                            (stack.mesh, stack.polygon, stack.warnings, input)
                        } else {
                            let Ok(mesh) = geometry::lower(&source, slots) else { return Ok(None); };
                            let polygon = preview_polygons(&source, &mesh);
                            let input = mesh_input_hash(
                                blend, object.data, geometry, &mesh.slots, None,
                                &HashMap::new(), &HashMap::new(), &HashMap::new(), &HashMap::new(),
                                material_geometry,
                            );
                            (Arc::new(mesh), polygon, Vec::new(), Some(input))
                        };
                        let safe_local_positions = !evaluated && mesh.positions.iter().flatten().copied().all(safe_local_position);
                        mesh_updates.insert(geometry, (CachedMesh {
                            input_hash: input.map_or(0, |(hash, _)| hash),
                            reusable: input.is_some_and(|(_, frame_sensitive)| !frame_sensitive),
                            mesh, safe_local_positions, warnings: diagnostics,
                        }, polygon));
                    }
                    let mut entity = Entity::new(id);
                    entity.geometry = geometry;
                    set_object_transform(&mut entity, &object);
                    let pose = matrix(entity.transform);
                    match object.ty {
                        ObjectType::Light => {
                            let Some(raw) = blend.get(object.data).filter(|raw| {
                                raw.ptr("adt") == 0 && raw.ptr("id.lib") == 0
                            }) else { return Ok(None); };
                            let Some(data) = blend.light(raw.old()) else { return Ok(None); };
                            if entity.visibility != 0 {
                                let previous = last.base_scene.lights.get(&id);
                                let mut next = light(id, &data, pose);
                                if raw.ptr("nodetree") != 0 {
                                    let Some(old_light) = previous.filter(|_| plain.light_data.get(&old) == Some(&object.data))
                                    else { return Ok(None); };
                                    next.shader = old_light.shader;
                                    next.options = old_light.options;
                                }
                                if previous != Some(&next) {
                                    extras.lights_put.push((id, next));
                                }
                            } else if last.base_scene.lights.contains_key(&id) {
                                extras.lights_remove.push(id);
                            }
                        }
                        ObjectType::Camera => {
                            let Some(raw) = blend.get(object.data).filter(|raw| {
                                raw.ptr("adt") == 0 && raw.ptr("id.lib") == 0
                            }) else { return Ok(None); };
                            let Some(data) = blend.camera(raw.old()) else { return Ok(None); };
                            if camera_focus_target(&data).is_some_and(|target| plan.dyn_xform_obs.contains(&target)) {
                                // Adding a camera with animated focus also changes the frame closure.
                                return Ok(None);
                            }
                            cameras.insert(id, (data, pose));
                            if active_camera == [0; 16] {
                                active_camera = id;
                            }
                        }
                        _ => {}
                    }
                    Some((entity, object.name))
                }
            } else {
                if plan.dyn_closure_obs.contains(&old) || previous_entity.is_some_and(|entity| {
                    entity.geometry == key(last.namespace, b"ME", old)
                        && plan.geometry_users.get(&entity.geometry).is_some_and(|&users| users > 1)
                }) {
                    return Ok(None);
                }
                if had_diagnostics {
                    return Ok(None);
                }
                membership.insert(old, 0);
                transforms.push((old, None));
                None
            };
            if let Some(old) = previous_entity {
                if old.geometry != [0; 16] {
                    *geometry.entry(old.geometry).or_default() -= 1;
                }
                if next.is_none() {
                    removes.push(id);
                    if last.base_scene.lights.contains_key(&id) {
                        extras.lights_remove.push(id);
                    }
                    if last.base_scene.cameras.contains_key(&id) {
                        // Choosing a replacement follows authored order and the scene camera pointer.
                        if active_camera == id {
                            return Ok(None);
                        }
                        extras.cameras_remove.push(id);
                    }
                }
            }
            if let Some((entity, name)) = next {
                if entity.geometry != [0; 16] {
                    *geometry.entry(entity.geometry).or_default() += 1;
                }
                puts.push((entity, name));
            }
        }
        if !focus_targets.is_empty() {
            let refs = blend.id_referrers();
            let mut data_seen = HashSet::new();
            let removed: HashSet<_> = removes.iter().copied().collect();
            for target in focus_targets {
                for reference in refs.of(target) {
                    if reference.meta.code != *b"CA\0\0" || data_seen.contains(&reference.owner) {
                        continue;
                    }
                    let Some(data) = blend.camera(reference.owner).filter(|data| camera_focus_target(data) == Some(target))
                    else { continue; };
                    data_seen.insert(reference.owner);
                    if blend.get(data.old).is_none_or(|raw| raw.ptr("adt") != 0 || raw.ptr("id.lib") != 0) {
                        return Ok(None);
                    }
                    for owner in blend.object_data_users(data.old) {
                        let id = sidecar.object_key(owner);
                        if !removed.contains(&id) && !cameras.contains_key(&id)
                            && let Some(entity) = last.base_scene.entities.get(&id)
                            && last.base_scene.cameras.contains_key(&id)
                        {
                            cameras.insert(id, (data.clone(), matrix(entity.transform)));
                        }
                    }
                }
            }
        }
        if !cameras.is_empty() {
            let mut edited_worlds = HashMap::new();
            if cameras.values().any(|(data, _)| camera_focus_target(data).is_some()) {
                edited_worlds.extend(puts.iter().map(|(e, _)| (e.id, Some(matrix(e.transform)))));
                edited_worlds.extend(removes.iter().map(|&id| (id, None)));
            }
            for (id, (data, pose)) in cameras {
                let focus = camera_focus_target(&data).and_then(|old| {
                    let id = sidecar.object_key(old);
                    edited_worlds.get(&id).copied().unwrap_or_else(|| {
                        last.base_scene.entities.get(&id).map(|e| matrix(e.transform))
                    })
                });
                let next = camera(id, &data, pose, focus)?;
                if last.base_scene.cameras.get(&id) != Some(&next) {
                    extras.cameras_put.push((id, next));
                }
            }
        }
        let mut removed_meshes = Vec::new();
        for (&id, &delta) in &geometry {
            let Some(users) = plan.geometry_users.get(&id).copied().unwrap_or(0).checked_add_signed(delta)
            else { return Ok(None) };
            if users == 0 {
                removed_meshes.push(id);
            }
        }
        let mut order_edit = None;
        if blend.evaluation() == ba_blend::scene::InstanceMode::Render
            && (!bases.is_empty() || !removes.is_empty()
                || puts.iter().any(|(entity, _)| !last.base_scene.entities.contains_key(&entity.id)))
        {
            // Replay base changes on the previous order: new bases append,
            // removed ones drop out. Other objects keep their positions.
            let Some(layer) = plain.order_layer else { return Ok(None) };
            let mut dropped: HashSet<Id> = removes.iter().copied().collect();
            let mut appended = Vec::new();
            for &(_, old, added) in bases.iter().filter(|event| event.0 == layer) {
                let id = sidecar.object_key(old);
                if added {
                    appended.push(id);
                } else {
                    appended.retain(|&other| other != id);
                    dropped.insert(id);
                }
            }
            let listed: HashSet<Id> = appended.iter().copied().collect();
            let present: HashSet<Id> = puts.iter().map(|(e, _)| e.id).collect();
            if puts.iter().any(|(e, _)| !listed.contains(&e.id)
                && (dropped.contains(&e.id) || !last.base_scene.entities.contains_key(&e.id)))
            {
                return Ok(None);
            }
            appended.retain(|id| present.contains(id)
                || (!dropped.contains(id) && (last.base_scene.entities.contains_key(id)
                    || last.base_scene.lights.contains_key(id))));
            let previous_order = plain.render_order.and_then(|id| last.base_scene.assets.0.get(&id))
                .map_or(&[][..], |bytes| bytes[12..].as_chunks::<16>().0);
            let mut bytes = Vec::with_capacity(12 + 16 * (previous_order.len() + appended.len()));
            bytes.extend_from_slice(b"BAORD001");
            bytes.extend_from_slice(&[0; 4]);
            if dropped.is_empty() {
                bytes.extend_from_slice(previous_order.as_flattened());
            } else {
                for id in previous_order.iter().filter(|id| !dropped.contains(*id)) {
                    bytes.extend_from_slice(id);
                }
            }
            bytes.extend_from_slice(appended.as_flattened());
            let Ok(count) = u32::try_from((bytes.len() - 12) / 16) else { return Ok(None); };
            bytes[8..12].copy_from_slice(&count.to_le_bytes());
            let replacement = (count != 0).then(|| finish_render_order(bytes));
            if replacement.as_ref().map(|(id, _)| *id) != plain.render_order {
                order_edit = Some(replacement);
            }
        }
        let swap = || order_edit.as_ref().map(|put| graph::OrderSwap {
            remove: plain.render_order,
            put: put.clone(),
        });
        if active_camera != last.base_scene.render.camera {
            // Multiple newly linked cameras, or an authored camera pointer,
            // require the same ordered selection as the general lower.
            if extras.cameras_put.len() != 1 || source_scene(blend).is_some_and(|scene| {
                let chosen = scene.ptr("camera");
                chosen != 0 && sidecar.object_key(chosen) != active_camera
            }) {
                return Ok(None);
            }
            let mut render = last.base_scene.render.clone();
            render.camera = active_camera;
            extras.render = Some(render);
        }
        if needs_default && !last.base_scene.materials.contains_key(&default_id) {
            extras.materials_put.push((default_id, MaterialGraph::principled([0.8; 3])));
        } else if !needs_default && (!mesh_updates.is_empty() || !removed_meshes.is_empty()) {
            // This ID has no authored datablock. Exactly the meshes using it
            // keep it in the graph; actual Material IDs stay even when unused.
            if last.base_scene.materials.contains_key(&default_id)
                && !last.meshes.iter().any(|(id, cache)| {
                    !mesh_updates.contains_key(id) && !removed_meshes.contains(id) && cache.mesh.slots.contains(&default_id)
                })
            {
                extras.materials_remove.push(default_id);
            }
        }
        let warning_update = if diagnostic_edits.is_empty() {
            None
        } else {
            let Some(update) = patch_modifier_warnings(
                blend, last.namespace, &last.warnings,
                last.modifier_diagnostics.as_ref(), &diagnostic_edits,
                |id| mesh_updates.get(&id).map(|(cache, _)| cache.warnings.as_slice()),
            ) else { return Ok(None); };
            Some(update)
        };
        let has_extras = !extras.lights_put.is_empty() || !extras.lights_remove.is_empty()
            || !extras.cameras_put.is_empty() || !extras.cameras_remove.is_empty()
            || !extras.materials_put.is_empty() || !extras.materials_remove.is_empty() || !mesh_updates.is_empty();
        let base_snapshot = if changed_materials.graphs.is_empty() {
            Arc::clone(previous)
        } else {
            Arc::new(previous.patch_materials(changed_materials.graphs.iter().map(|(&id, graph)| (id, graph.clone())).collect())?)
        };
        let snapshot = if puts.is_empty() && removes.is_empty() && order_edit.is_none() {
            base_snapshot
        } else if !has_extras && removed_meshes.is_empty()
            && let Some(next) = base_snapshot.patch_plain_entities(&puts, &removes, swap())?
        {
            Arc::new(next)
        } else {
            let mut patch = graph::SnapshotPatch {
                entities_remove: removes.clone(),
                meshes_remove: removed_meshes.clone(),
                lights_put: extras.lights_put.clone(),
                lights_remove: extras.lights_remove.clone(),
                cameras_put: extras.cameras_put.clone(),
                cameras_remove: extras.cameras_remove.clone(),
                render: extras.render.clone(),
                meshes_put: mesh_updates.iter().map(|(&id, (cache, _))| (id, (*cache.mesh).clone())).collect(),
                materials_put: extras.materials_put.clone(),
                materials_remove: extras.materials_remove.clone(),
                ..Default::default()
            };
            for (entity, name) in &puts {
                let mut entity = entity.clone();
                entity.name = if name.is_empty() { NULL } else { patch.resources.string(name)? };
                patch.entities_put.push(entity);
            }
            if let Some(replacement) = &order_edit {
                patch.assets_remove.extend(plain.render_order);
                if let Some((id, bytes)) = replacement {
                    patch.assets_put.push((*id, bytes.clone()));
                }
            }
            Arc::new(base_snapshot.patch_incremental(patch)?)
        };
        if let Some(replacement) = order_edit {
            if let Some(old) = plain.render_order.take() {
                last.base_scene.assets.0.remove(&old);
                plan.static_asset_ids.remove(&old);
            }
            if let Some((id, bytes)) = replacement {
                last.base_scene.assets.0.insert(id, bytes.into());
                plan.static_asset_ids.insert(id);
                plain.render_order = Some(id);
            }
        }
        if let Some(render) = extras.render {
            last.base_scene.render = render;
        }
        for id in extras.cameras_remove {
            last.base_scene.cameras.remove(&id);
        }
        for id in extras.lights_remove {
            last.base_scene.lights.remove(&id);
        }
        last.base_scene.cameras.extend(extras.cameras_put);
        last.base_scene.lights.extend(extras.lights_put);
        for id in extras.materials_remove {
            last.base_scene.materials.remove(&id);
        }
        last.base_scene.materials.extend(extras.materials_put);
        plain.collections.extend(added_collections);
        for id in removes {
            last.base_scene.entities.remove(&id);
        }
        for (entity, name) in puts {
            let mut entity = entity;
            entity.name = if name.is_empty() { NULL } else { last.base_scene.resources.string(&name)? };
            last.base_scene.entities.insert(entity.id, entity);
        }
        if !removed_meshes.is_empty() || !mesh_updates.is_empty() {
            let polygons = Arc::make_mut(&mut last.polygons);
            for id in removed_meshes {
                last.meshes.remove(&id);
                polygons.remove(&id);
            }
            for (id, (cache, polygon)) in mesh_updates {
                last.meshes.insert(id, cache);
                if let Some(polygon) = polygon {
                    polygons.insert(id, polygon);
                } else {
                    polygons.remove(&id);
                }
            }
        }
        if let Some((warnings, owners)) = warning_update {
            last.warnings = warnings;
            last.modifier_diagnostics = owners;
        }
        for (id, delta) in geometry {
            let users = plan.geometry_users.get(&id).copied().unwrap_or(0).checked_add_signed(delta).unwrap();
            if users == 0 {
                plan.geometry_users.remove(&id);
            } else {
                plan.geometry_users.insert(id, users);
            }
        }
        for (old, count) in membership {
            if count == 0 {
                plain.links.remove(&old);
                if let Some(members) = &mut plan.membership {
                    members.remove(&old);
                }
            } else {
                plain.links.insert(old, count);
                if let Some(members) = &mut plan.membership {
                    members.insert(old);
                }
            }
        }
        for (old, update) in transforms {
            let parent = update.as_ref().and_then(|(p, _)| *p);
            let before = plain.parents.get(&old).copied();
            if before != parent {
                if let Some(before) = before {
                    let children = plain.children.get_mut(&before).expect("indexed parent");
                    children.remove(&old);
                    if children.is_empty() {
                        plain.children.remove(&before);
                    }
                    plain.parents.remove(&old);
                }
                if let Some(parent) = parent {
                    plain.parents.insert(old, parent);
                    plain.children.entry(parent).or_default().insert(old);
                    plan.isolated_transforms.remove(&parent);
                }
            }
            if let Some(worlds) = &mut plan.static_worlds {
                if let Some((_, Some(world))) = update {
                    worlds.insert(old, world);
                } else {
                    worlds.remove(&old);
                }
            }
            let raw = blend.get(old);
            if !transforms_only {
                if let Some(light) = raw.filter(|raw| raw.int("type") == 10) {
                    plain.light_data.insert(old, light.ptr("data"));
                } else {
                    plain.light_data.remove(&old);
                }
            }
            if update.is_some() && !plain.children.contains_key(&old) && !plain.camera_targets.contains(&old)
                && raw.is_some_and(|raw| matches!(raw.int("type"), 0 | 1))
            {
                plan.isolated_transforms.insert(old);
            } else {
                plan.isolated_transforms.remove(&old);
            }
        }
        for ancestor in static_ancestors.into_values() {
            eval_plan::remember_dynamic_pose(plan, ancestor, false);
        }
        for object in animated {
            eval_plan::remember_dynamic_pose(plan, object, true);
        }
        if let Some(inputs) = updated_inputs {
            plan.cached_actions = inputs.actions;
            plan.cached_stacks = inputs.stacks;
        }
        if has_evaluated_geometry {
            plan.all_plain_meshes = false;
        }
        changed_materials.publish(last);
        last.row_geometry.take();
        last.non_scene_hash = None;
        last.authored_rev = Some(plan_rev);
        last.snapshot = Some(Arc::clone(&snapshot));
        let polygons = Arc::clone(&last.polygons);
        let warnings = last.warnings.clone();
        guard.hits += 1;
        Ok(Some((snapshot, warnings, polygons)))
    }

    pub(crate) fn lower_modifier_edits(
        &self,
        sidecar: &BlendSidecar,
        dir: &Path,
        source_stem: Option<&std::ffi::OsStr>,
        base: u64,
        plan_rev: u64,
        owners: &im::HashSet<u64>,
        applied: bool,
    ) -> Result<Option<(Arc<Snapshot>, Vec<String>, PreviewPolygonMap)>> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(last) = guard.last.as_mut().and_then(Arc::get_mut) else { return Ok(None); };
        let blend = sidecar.blend();
        if last.authored_rev != Some(base)
            || last.dir != dir
            || last.source_stem.as_deref() != source_stem
            || last.namespace != sidecar.namespace()
            || last.document_id != sidecar.document_id()
            || last.evaluation != blend.evaluation()
            || last.has_nonlocal_warnings()
            || !last.external_cache_inputs.is_empty()
            || !last.axes.is_empty()
            || last.has_staged_mesh_attributes
            || (last.frame_bits, last.subframe_bits) != frame_bits(blend)
        {
            return Ok(None);
        }
        let (Some(plan), Some(previous)) = (&mut last.plan, &last.snapshot) else {
            return Ok(None);
        };
        if applied && (!plan.can_incremental || plan.path_dependent && polygon_path_dependent(blend)) {
            return Ok(None);
        }
        let mut patch = graph::SnapshotPatch::default();
        let mut polygons = Vec::new();
        let mut binding_changes = HashMap::<Id, isize>::new();
        let mut cache_updates = Vec::new();
        let mut keep_plan = true;
        let mut animated = Vec::new();
        for &old in owners {
            let Some(object) = blend.object(old).filter(|o| o.ty == ObjectType::Mesh) else {
                return Ok(None);
            };
            let evaluated = eval::object_geometry_binding(blend, &object);
            let Some(data) = blend.get(object.data).filter(|mesh| mesh.ty() == "Mesh" && mesh.ptr("key") == 0) else {
                return Ok(None);
            };
            let caps = eval::nonmesh::polygon_caps::has_ngons(data);
            if caps && blend.object_data_users(object.data).as_slice() != [old] {
                return Ok(None);
            }
            if applied {
                if plan.geometry_targets.contains(&old)
                    || !isolated_modifier_apply(blend, &object, plan.isolated_transforms.contains(&old))
                {
                    return Ok(None);
                }
                keep_plan &= plan.isolated_transforms.contains(&old);
            }
            let Some(mut entity) = previous.entity(sidecar.object_key(old)) else { continue; };
            let evaluated_id = key(last.namespace, b"evaluated", old);
            if !applied {
                if !plan.isolated_transforms.contains(&old) || !evaluated
                    || !eval::evaluated_geometry_cache::transform_independent(blend, &object)
                    || object.material_slots.iter().any(|slot| slot.linked_to_object)
                {
                    return Ok(None);
                }
            }
            let Some(cached) = last.meshes.get(&entity.geometry) else { return Ok(None); };
            let Ok(mut mesh) = blend.mesh(object.data) else { return Ok(None); };
            if !mesh.colors.is_empty() {
                return Ok(None);
            }
            let (id, mut mesh, polygon, input, warnings) = if evaluated {
                let Some(stack) = lower_isolated_stack(blend, &object, &mut mesh, &cached.mesh.slots, &self.1)
                else { return Ok(None); };
                let id = if stack.evaluated {
                    evaluated_id
                } else {
                    if !matches!(blend.object_data_users(object.data).as_slice(), [user] if *user == old) {
                        return Ok(None);
                    }
                    key(last.namespace, b"ME", object.data)
                };
                let input = (!applied && stack.evaluated).then(|| mesh_input_hash(
                    blend, object.data, id, &stack.mesh.slots, Some(&object),
                    &HashMap::new(), &HashMap::new(), &HashMap::new(), &HashMap::new(),
                    |id| last.material_fingerprints.get(id).map(|fingerprint| &fingerprint.geometry),
                ));
                (id, Arc::unwrap_or_clone(stack.mesh), stack.polygon, input, stack.warnings)
            } else {
                let id = if object.material_slots.iter().any(|s| s.linked_to_object) {
                    override_geometry_key(last.namespace, object.data, &cached.mesh.slots)
                } else {
                    key(last.namespace, b"ME", if caps { old } else { object.data })
                };
                if caps {
                    eval::nonmesh::polygon_caps::split(&mut mesh);
                }
                let Ok(result) = geometry::lower(&mesh, cached.mesh.slots.clone()) else { return Ok(None); };
                let polygon = preview_polygons(&mesh, &result);
                (id, result, polygon, None, Vec::new())
            };
            ensure_material_uv(&mut mesh, &last.base_scene);
            let cache = CachedMesh {
                mesh: Arc::new(mesh.clone()),
                input_hash: input.map_or(0, |(hash, _)| hash),
                reusable: input.is_some_and(|(_, frame_sensitive)| !frame_sensitive),
                safe_local_positions: false,
                warnings,
            };
            cache_updates.push((old, id, cache));
            if let Some(polygon) = polygon {
                polygons.push((id, polygon));
            }
            if entity.geometry != id {
                *binding_changes.entry(entity.geometry).or_default() -= 1;
                *binding_changes.entry(id).or_default() += 1;
                entity.geometry = id;
                patch.entities_put.push(entity);
            }
            patch.meshes_put.push((id, mesh));
            if plan.dyn_xform_obs.contains(&old) {
                animated.push(object);
            }
        }
        if patch.meshes_put.is_empty() {
            return Ok(None);
        }
        let mut users = Vec::with_capacity(binding_changes.len());
        for (id, delta) in binding_changes {
            let Some(count) = plan.geometry_users.get(&id).copied().unwrap_or(0).checked_add_signed(delta)
            else { return Ok(None) };
            users.push((id, count));
        }
        patch.meshes_remove.extend(users.iter().filter_map(|&(id, count)| (count == 0).then_some(id)));
        let removed = patch.meshes_remove.clone();
        let changed = patch.entities_put.clone();
        let diagnostic_edits: Vec<_> = cache_updates.iter().filter_map(|(old, id, cache)| {
            (!cache.warnings.is_empty()
                || last.modifier_diagnostics.as_ref().is_some_and(|owners| owners.contains_key(old)))
                .then_some((*old, Some(*id)))
        }).collect();
        let warning_update = if diagnostic_edits.is_empty() {
            None
        } else {
            let Some(update) = patch_modifier_warnings(
                blend, last.namespace, &last.warnings,
                last.modifier_diagnostics.as_ref(), &diagnostic_edits,
                |id| cache_updates.iter().find_map(|(_, key, cache)| (*key == id).then_some(cache.warnings.as_slice())),
            ) else { return Ok(None); };
            Some(update)
        };
        let snapshot = Arc::new(previous.patch_incremental(patch)?);
        for (id, count) in users {
            if count == 0 {
                plan.geometry_users.remove(&id);
            } else {
                plan.geometry_users.insert(id, count);
            }
        }
        for entity in changed {
            last.base_scene.entities.insert(entity.id, entity);
        }
        let previews = Arc::make_mut(&mut last.polygons);
        for id in removed {
            previews.remove(&id);
            last.meshes.remove(&id);
        }
        for (_, id, cache) in cache_updates {
            previews.remove(&id);
            last.meshes.insert(id, cache);
        }
        previews.extend(polygons);
        if let Some((warnings, owners)) = warning_update {
            last.warnings = warnings;
            last.modifier_diagnostics = owners;
        }
        if !keep_plan {
            // The prior proof need not describe a stack that was not isolated.
            last.plan = None;
        } else {
            // An object-local stack preserves the transform and frame proofs.
            plan.all_plain_meshes = false;
            for object in animated {
                eval_plan::remember_dynamic_pose(plan, object, true);
            }
        }
        last.row_geometry.take();
        last.non_scene_hash = None;
        last.authored_rev = Some(plan_rev);
        last.snapshot = Some(Arc::clone(&snapshot));
        let polygons = Arc::clone(&last.polygons);
        let warnings = last.warnings.clone();
        guard.hits += 1;
        Ok(Some((snapshot, warnings, polygons)))
    }

    pub(crate) fn lower_material_edits(
        &self,
        sidecar: &BlendSidecar,
        dir: &Path,
        source_stem: Option<&std::ffi::OsStr>,
        base: u64,
        plan_rev: u64,
        owners: &im::HashSet<u64>,
    ) -> Result<Option<(Arc<Snapshot>, Vec<String>, PreviewPolygonMap)>> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(last) = guard.last.as_mut().and_then(Arc::get_mut) else {
            return Ok(None);
        };
        let blend = sidecar.blend();
        if last.authored_rev != Some(base)
            || last.dir != dir
            || last.source_stem.as_deref() != source_stem
            || last.namespace != sidecar.namespace()
            || last.document_id != sidecar.document_id()
            || last.evaluation != blend.evaluation()
            || last.has_nonlocal_warnings()
            || !last.external_cache_inputs.is_empty()
            || (last.frame_bits, last.subframe_bits) != frame_bits(blend)
        {
            return Ok(None);
        }
        let Some(previous) = &last.snapshot else { return Ok(None); };
        let Some(edits) = MaterialEdits::prepare(last, blend, dir, owners)? else { return Ok(None); };
        let snapshot = if edits.graphs.is_empty() {
            Arc::clone(previous)
        } else {
            Arc::new(previous.patch_materials(edits.graphs.iter().map(|(&id, graph)| (id, graph.clone())).collect())?)
        };
        edits.publish(last);
        last.authored_rev = Some(plan_rev);
        last.snapshot = Some(Arc::clone(&snapshot));
        let polygons = Arc::clone(&last.polygons);
        let warnings = last.warnings.clone();
        #[cfg(test)]
        EVAL_COUNTS.with(|counts| counts.borrow_mut().material_patches += 1);
        guard.hits += 1;
        Ok(Some((snapshot, warnings, polygons)))
    }
    pub(crate) fn adt_owners_for_rev(&self, authored_rev: u64) -> Option<Vec<([u8; 2], u64)>> {
        let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let last = guard.last.as_ref()?;
        if last.authored_rev == Some(authored_rev) {
            return last.plan.as_ref().map(|p| p.adt_owners.clone());
        }
        None
    }
    /// Sample only the transform dependency closure when the rest of the
    /// snapshot is invariant. Never build/patch a render snapshot per frame.
    pub(crate) fn export_transforms(
        &self,
        blend: &Blend<'_>,
        authored_rev: u64,
        frames: std::ops::RangeInclusive<i32>,
    ) -> Option<(Vec<HashMap<Id, graph::Affine>>, Vec<String>)> {
        let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let cached = guard.last.as_ref().filter(|last| last.authored_rev == Some(authored_rev))?;
        let plan = cached.plan.as_ref()?;
        if !plan.can_incremental || plan.dyn_has_constraints_or_rigs
            || !plan.dyn_geom_obs.is_empty() || !plan.adt_owners.is_empty()
            || !plan.dyn_materials.is_empty() || plan.world_dynamic || !cached.warnings.is_empty()
            || rigid::has_world(source_scene(blend))
        {
            return None;
        }
        let base: HashMap<_, _> = cached.base_scene.entities.values()
            .map(|entity| (entity.id, entity.transform)).collect();
        let key = |old| key(cached.namespace, b"OB", old);
        let actions = (plan.cached_actions.as_slice(), plan.cached_stacks.as_ref());
        let mut authored = Vec::with_capacity(plan.dyn_base_objects.len());
        for (object, _) in &plan.dyn_base_objects {
            if blend.get(object.old)?.ptr("constraints.first") != 0 {
                return None;
            }
            // The dependency plan can carry last frame's object matrices.
            // Start every sample from authored space, including static children.
            authored.push(blend.object(object.old)?);
        }
        let mut objects = Vec::with_capacity(authored.len());
        let mut samples = Vec::new();
        let mut warnings = Vec::new();
        for (i, frame) in frames.enumerate() {
            let mut transforms = base.clone();
            if i == 0 && cached.frame_bits == (frame as f32).to_bits() && cached.subframe_bits == 0 {
                // frame_set at the current time keeps the current evaluated pose.
                samples.push(transforms);
                continue;
            }
            objects.clear();
            objects.extend(authored.iter().cloned());
            animation::sample_with_actions(blend, &mut objects, frame as f32, &mut warnings, Some(actions));
            for object in &objects {
                if let Some(transform) = transforms.get_mut(&key(object.old)) {
                    *transform = world_transform(object);
                    if matrix(*transform).determinant() == 0. {
                        *transform = graph::IDENTITY;
                        for i in 0..3 {
                            transform[i * 4 + 3] = object.matrix_world[3][i];
                        }
                    }
                }
            }
            samples.push(transforms);
        }
        Some((samples, warnings))
    }

    pub(crate) fn actions_for_rev(
        &self,
        authored_rev: u64,
    ) -> Option<(
        Arc<Vec<ba_blend::rig::Action>>,
        Arc<ba_anim::fmodifier::Stacks>,
    )> {
        let guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let last = guard.last.as_ref()?;
        if last.authored_rev == Some(authored_rev) {
            return last
                .plan
                .as_ref()
                .map(|p| (Arc::clone(&p.cached_actions), Arc::clone(&p.cached_stacks)));
        }
        None
    }
    pub(crate) fn actions(&self, blend: &Blend<'_>) -> eval_plan::ActionInputs {
        self.8.read(blend)
    }
}

#[derive(Default)]
struct EvalCacheInner {
    hits: u64,
    misses: u64,
    last: Option<Arc<CachedLower>>,
    owner_hashes: eval_plan::OwnerHashes,
}

pub(crate) fn profile_geometry_frames() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("BAKU_PROFILE_GEONODES_FRAME").is_some())
}

pub(crate) use ba_blend::mesh::safe_local_position;

pub(crate) struct TopologyBasis(Arc<CachedLower>);

impl TopologyBasis {
    pub(crate) fn bounded_positions(&self, mesh: u64) -> bool {
        self.0.meshes.get(&key(self.0.namespace, b"ME", mesh))
            .is_some_and(|cached| cached.safe_local_positions)
    }
}

/// Find cage evaluations affected by one mesh rewrite, not by unrelated
/// features in the scene. Unknown consumers retain command-boundary validation
/// through the full bridge.
pub(crate) fn topology_dependencies(
    blend: &Blend<'_>, referrers: &ba_blend::codec::IdReferrers<'_, '_>, mesh: ba_blend::Value<'_>,
    typed: bool, cages: &mut Vec<u64>,
) -> bool {
    let old = mesh.old();
    let schema = |block: ba_blend::codec::PointerBlock| {
        blend.dna().structure(block.meta.sdna).map(|s| s.name.as_str())
    };
    let driver_target = |ty| matches!(ty, "DriverVar" | "DriverTarget" | "FCurve");
    let mut users = blend.object_data_users(old);
    let direct = users.len();
    for block in referrers.of(old) {
        if block.owner == old || (block.meta.code == *b"OB\0\0"
            && blend.get(block.owner).is_some_and(|object| object.ptr("data") == old))
            || (block.owner == mesh.ptr("key") && schema(block) == Some("Key"))
        {
            continue;
        }
        if schema(block).is_some_and(driver_target) {
            users.push(block.owner);
        } else {
            return false;
        }
    }
    let mut seen = HashSet::new();
    let mut collections = Vec::new();
    let mut seen_collections = HashSet::new();
    let mut at = 0;
    while at < users.len() {
        let object = users[at];
        let is_direct = at < direct;
        at += 1;
        if !seen.insert(object) {
            continue;
        }
        let Some(raw) = blend.get(object).filter(|v| v.ty() == "Object" && matches!(v.int("type"), 0 | 1)) else {
            return false;
        };
        let Some(decoded) = blend.object(object) else { return false };
        if raw.ptr("particlesystem.first") != 0
            || decoded.modifiers.iter().any(|m| matches!(m.kind.as_str(), "NODES" | "PARTICLE_SYSTEM"))
        {
            return false;
        }
        // An armature only moves vertices; bounded inputs under an already
        // validated pose stay finite, so it needs no cage of its own.
        let active = decoded.modifiers.iter().any(|modifier| modifier.kind != "ARMATURE"
            && eval::modifier_visible(blend, modifier));
        if !is_direct || !typed || active || mesh.ptr("key") != 0 || mesh.ptr("adt") != 0 || raw.ptr("adt") != 0 {
            cages.push(object);
        }
        for block in referrers.of(object) {
            if block.owner == object {
                continue;
            }
            match schema(block) {
                Some("Base") => {}
                Some("CollectionObject") => {
                    if let Some(owner) = blend.get(block.owner) {
                        match owner.ty() {
                            "Collection" => collections.push(owner.old()),
                            "Scene" => collections.extend(Some(owner.ptr("master_collection")).filter(|&old| old != 0)),
                            _ => return false,
                        }
                    }
                }
                Some("Object") if blend.get(block.owner).is_some_and(|child| child.ptr("parent") == object) => {
                    if blend.get(block.owner).is_some_and(|child| matches!(child.int("partype") & 15, 5 | 6)) {
                        users.push(block.owner);
                    }
                }
                Some(ty) if (ty.ends_with("ModifierData") && ty != "NodesModifierData")
                    || ty.contains("Constraint") || driver_target(ty) =>
                {
                    users.push(block.owner);
                }
                _ => return false,
            }
        }
        while let Some(collection) = collections.pop() {
            if !seen_collections.insert(collection) {
                continue;
            }
            for block in referrers.of(collection) {
                if block.owner == collection {
                    continue;
                }
                match schema(block) {
                    Some("CollectionChild") if blend.get(block.owner).is_some_and(|owner| owner.ty() == "Collection") => {
                        collections.push(block.owner);
                    }
                    Some("CollectionChild") if blend.get(block.owner).is_some_and(|owner| owner.ty() == "Scene") => {}
                    Some("LayerCollection" | "Scene") => {}
                    Some(ty) if ty.ends_with("ModifierData") && ty != "NodesModifierData" => users.push(block.owner),
                    _ => return false,
                }
            }
        }
    }
    true
}

/// Lower an edited surface only when it does not need scene geometry,
/// object transforms or resources to establish its validity.
fn isolated_material_graph(
    blend: &Blend<'_>, raw: ba_blend::Value<'_>, temp: &mut Scene, dir: &Path,
    worlds: Option<&HashMap<u64, Mat4>>,
) -> Result<Option<MaterialGraph>> {
    if raw.ty() != "Material" || id_or_tree_has_adt(raw) {
        return Ok(None);
    }
    let material = ba_blend::material::Material::from_value(raw);
    if material.node_tree().is_some_and(|tree| tree.nodes.iter().any(|node| {
        node.tex_coord().is_some() || node.idname == "ShaderNodeGroup"
    })) {
        return Ok(None);
    }
    let mut warnings = Vec::new();
    let graph = surface::material_graph_with_context(
        blend, &material, temp, dir, worlds, true, &mut warnings,
    ).with_context(|| format!("material {}", material.name))?;
    Ok((warnings.is_empty() && temp.assets.0.is_empty() && isolated_surface(&graph)).then_some(graph))
}

pub(crate) fn validate_cold_materials(blend: &Blend<'_>, path: &Path, owners: impl Iterator<Item = u64>) -> bool {
    let mut owners = owners.peekable();
    if owners.peek().is_none() {
        return true;
    }
    let external = CacheInputCapture::begin(true);
    let (frame, subframe) = scene_frame(blend);
    let mut temp = Scene { frame, subframe, ..Scene::default() };
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    owners.all(|owner| blend.get(owner).is_some_and(|raw| {
        isolated_material_graph(blend, raw, &mut temp, dir, None)
            .is_ok_and(|graph| graph.is_some_and(|graph| temp.resources.material(&graph).is_ok()))
    })) && external.finish().is_empty()
}

/// Prepare both local journals before publishing either graph.
#[derive(Default)]
struct MaterialEdits {
    graphs: HashMap<Id, MaterialGraph>,
    fingerprints: HashMap<Id, MaterialFingerprint>,
    unalias: HashSet<Id>,
    aliases: Vec<Id>,
}

impl MaterialEdits {
    fn prepare(last: &CachedLower, blend: &Blend<'_>, dir: &Path, owners: &im::HashSet<u64>) -> Result<Option<Self>> {
        let Some(plan) = last.plan.as_ref().filter(|plan| plan.isolated_materials && !plan.path_dependent)
        else { return Ok(None); };
        let external = CacheInputCapture::begin(true);
        let mut temp = Scene {
            frame: last.base_scene.frame,
            subframe: last.base_scene.subframe,
            ..Scene::default()
        };
        let mut edits = Self { fingerprints: HashMap::with_capacity(owners.len()), ..Default::default() };
        for &owner in owners {
            let id = key(last.namespace, b"MA", owner);
            let old = last.base_scene.materials.get(&id);
            if last.axes.contains_key(&id) || old.is_some_and(|old| !isolated_surface(old)) {
                return Ok(None);
            }
            let Some(raw) = blend.get(owner) else { return Ok(None); };
            let Some(graph) = isolated_material_graph(blend, raw, &mut temp, dir, plan.static_worlds.as_ref())?
            else { return Ok(None); };
            if Some(&graph) != old {
                edits.graphs.insert(id, graph);
            }
            let authored = material_fingerprint(blend, owner);
            edits.fingerprints.insert(id, MaterialFingerprint {
                authored,
                geometry: last.material_fingerprints.get(&id).map_or(authored, |previous| previous.geometry),
            });
            if blend.is_default_material(owner) {
                if !last.canonical_materials.contains(&id) {
                    edits.aliases.push(id);
                }
            } else if !last.canonical_materials.is_empty() {
                edits.unalias.insert(id);
            }
        }
        if !external.finish().is_empty() {
            return Ok(None);
        }
        Ok(Some(edits))
    }

    fn publish(self, last: &mut CachedLower) {
        if self.fingerprints.is_empty() {
            return;
        }
        last.base_scene.materials.extend(self.graphs);
        last.material_fingerprints.extend(self.fingerprints);
        if !self.unalias.is_empty() {
            last.canonical_materials.retain(|id| !self.unalias.contains(id));
        }
        last.canonical_materials.extend(self.aliases);
        last.materials_hash = None;
        last.non_scene_hash = None;
    }
}

#[derive(Clone)]
struct CachedMesh {
    input_hash: u64,
    mesh: Arc<graph::Mesh>,
    reusable: bool,
    safe_local_positions: bool,
    warnings: Vec<String>,
}

fn cache_meshes(
    meshes: BTreeMap<Id, graph::Mesh>,
    shared_meshes: &HashMap<Id, Id>,
    meta: &HashMap<Id, (u64, bool)>,
    mut warnings: HashMap<Id, Vec<String>>,
) -> HashMap<Id, CachedMesh> {
    let mut shared = HashMap::new();
    meshes.into_iter().map(|(id, mesh)| {
        let (input_hash, reusable) = meta.get(&id).copied().unwrap_or((0, false));
        let prepare = || {
            let safe = mesh.positions.iter().flatten().copied().all(safe_local_position);
            (Arc::new(mesh), safe)
        };
        let (mesh, safe_local_positions) = if let Some(group) = shared_meshes.get(&id) {
            shared.entry(*group).or_insert_with(prepare).clone()
        } else {
            prepare()
        };
        (id, CachedMesh { input_hash, mesh, reusable, safe_local_positions, warnings: warnings.remove(&id).unwrap_or_default() })
    }).collect()
}


#[derive(Clone)]
struct RowGeometry {
    objects: HashSet<u64>,
    derived: HashMap<u64, Vec<u64>>,
}

#[derive(Clone)]
struct CachedLower {
    authored_rev: Option<u64>,
    non_scene_hash: Option<[u8; 32]>,
    geometry_assets_hash: [u8; 32],
    materials_hash: Option<[u8; 32]>,
    world_hash: [u8; 32],
    scene_struct_hash: [u8; 32],
    dir: std::path::PathBuf,
    source_stem: Option<std::ffi::OsString>,
    namespace: Id,
    document_id: Id,
    frame_bits: u32,
    subframe_bits: u32,
    evaluation: ba_blend::scene::InstanceMode,
    /// Scene metadata with `meshes` empty; `meshes` is the sole decoded copy.
    base_scene: Scene,
    snapshot: Option<Arc<Snapshot>>,
    plan: Option<eval_plan::DependencyPlan>,
    skins_hash: [u8; 32],
    worlds_hash: [u8; 32],
    pose_hashes_valid: bool,
    has_time_mods: bool,
    has_staged_mesh_attributes: bool,
    external_cache_inputs: ExternalCacheInputs,
    meshes: HashMap<Id, CachedMesh>,
    material_fingerprints: HashMap<Id, MaterialFingerprint>,
    /// Preserve these sidecars whenever their evaluated mesh binding is reused.
    evaluated_volumes: HashMap<Id,surface::volume_grid::CachedVolumes>,
    evaluated_hair: HashMap<Id,Arc<surface::shader_hair::EvaluatedHair>>,
    polygons: PreviewPolygonMap,
    cages: HashMap<Id, Arc<ParentCage>>,
    axes: HashMap<Id, usize>,
    world_warnings: Vec<String>,
    material_warnings: Vec<String>,
    canonical_materials: Vec<Id>,
    warnings: Vec<String>,
    // Present only when each warning came from a transform-independent stack.
    modifier_diagnostics: Option<HashMap<u64, Vec<String>>>,
    row_geometry: std::sync::OnceLock<Option<RowGeometry>>,
}

impl CachedLower {
    fn has_nonlocal_warnings(&self) -> bool {
        !self.warnings.is_empty() && self.modifier_diagnostics.is_none()
    }

    fn row_geometry(&self, file: &Blend<'_>) -> Option<&RowGeometry> {
        self.row_geometry.get_or_init(|| {
            self.plan.as_ref().filter(|plan| plan.can_validate_mesh_rows)?;
            if polygon_path_dependent(file) {
                return None;
            }
            let mut result = RowGeometry { objects: HashSet::new(), derived: HashMap::new() };
            for obj in file.objects() {
                let raw = file.get(obj.old)?;
                // Vertex parents and external geometry consumers cannot be
                // certified by validating just the edited object's cage.
                if matches!(raw.int("partype") & 15, 5 | 6)
                    || obj.modifiers.iter().any(|m| !eval::evaluated_geometry_cache::row_modifier(file, m, true))
                {
                    return None;
                }
                if obj.ty == ObjectType::Mesh && let Some(mesh) = raw.follow("data") {
                    result.objects.insert(obj.old);
                    if mesh.ptr("key") != 0 || obj.modifiers.iter().any(|m| m.show_render) {
                        if self.has_staged_mesh_attributes && obj.modifiers.iter().any(|m| {
                            m.show_render && matches!(m.kind.as_str(), "ARRAY" | "MIRROR" | "SOLIDIFY" | "WELD" | "SUBSURF")
                        }) {
                            return None;
                        }
                        result.derived.entry(mesh.old()).or_default().push(obj.old);
                    }
                }
            }
            Some(result)
        }).as_ref()
    }
    #[allow(clippy::too_many_arguments)]
    fn from_lowered(
        lowered: LoweredScene,
        authored_rev: Option<u64>,
        snapshot: Option<Arc<Snapshot>>,
        non_scene_hash: [u8; 32],
        geometry_assets_hash: [u8; 32],
        materials_hash: [u8; 32],
        world_hash: [u8; 32],
        scene_struct_hash: [u8; 32],
        dir: &Path,
        source_stem: Option<&std::ffi::OsStr>,
        namespace: Id,
        document_id: Id,
        frame_bits: u32,
        subframe_bits: u32,
        evaluation: ba_blend::scene::InstanceMode,
    ) -> Self {
        let LoweredScene {
            mut scene,
            skins_hash,
            worlds_hash,
            has_time_mods,
            external_cache_inputs,
            mesh_meta,
            material_fingerprints,
            evaluated_volumes,
            evaluated_hair,
            mesh_warnings,
            shared_meshes,
            world_warnings,
            material_warnings,
            canonical_materials,
            mut polygons,
            cage_updates,
            axes,
            plan,
            reused_mesh_ids: _,
            warnings,
            modifier_diagnostics,
        } = lowered;
        let meshes = cache_meshes(
            std::mem::take(&mut scene.meshes), &shared_meshes, &mesh_meta, mesh_warnings,
        );
        let mut cages: HashMap<Id, Arc<ParentCage>> = cage_updates
            .into_iter()
            .filter_map(|(id, cage)| cage.map(|cage| (id, cage)))
            .collect();
        cages.retain(|id, _| meshes.contains_key(id));
        polygons.retain(|id, _| meshes.contains_key(id));
        let has_staged_mesh_attributes = scene.assets.0.values().any(|bytes| bytes.starts_with(b"BAATTR02"));
        Self {
            authored_rev,
            non_scene_hash: Some(non_scene_hash),
            geometry_assets_hash,
            materials_hash: Some(materials_hash),
            world_hash,
            scene_struct_hash,
            dir: dir.to_path_buf(),
            source_stem: source_stem.map(std::ffi::OsStr::to_os_string),
            namespace,
            document_id,
            frame_bits,
            subframe_bits,
            evaluation,
            base_scene: scene,
            snapshot,
            plan,
            skins_hash,
            worlds_hash,
            pose_hashes_valid: true,
            has_time_mods,
            has_staged_mesh_attributes,
            external_cache_inputs,
            meshes,
            material_fingerprints,
            evaluated_volumes,
            evaluated_hair,
            polygons: Arc::new(polygons),
            cages,
            axes: axes.unwrap_or_default(),
            world_warnings,
            material_warnings,
            canonical_materials,
            warnings,
            modifier_diagnostics,
            row_geometry: Default::default(),
        }
    }

    fn build_snapshot(
        &self,
        mut scene: Scene,
        prev: Option<&Snapshot>,
        should_reuse: impl Fn(&Id) -> bool,
    ) -> Result<Arc<Snapshot>> {
        stage_canonical_materials(&mut scene, &self.canonical_materials)?;
        let mut reused = BTreeMap::new();
        let mut shared = HashMap::new();
        let previous = prev.and_then(|p| p.directory_hashes(p.root_record().geometry).ok());
        for (&id, mesh) in &self.meshes {
            if should_reuse(&id)
                && let Some(&hash) = previous.as_ref().and_then(|d| d.get(&id))
            {
                reused.insert(id, hash);
            } else if let Some(&hash) = shared.get(&Arc::as_ptr(&mesh.mesh)) {
                scene.resources.assign_mesh(id, hash);
            } else if Arc::strong_count(&mesh.mesh) != 1 {
                let hash = scene.resources.stage_mesh(id, (*mesh.mesh).clone())?;
                shared.insert(Arc::as_ptr(&mesh.mesh), hash);
            } else {
                scene.meshes.insert(id, (*mesh.mesh).clone());
            }
        }
        if !reused.is_empty() && let Some(prev) = prev {
            return Ok(Arc::new(scene.build_incremental(
                prev, &reused, &BTreeMap::new(), &BTreeMap::new(),
            )?));
        }
        Ok(Arc::new(scene.build()?))
    }
}

struct CachedReuse<'a> {
    previous: Option<&'a Snapshot>,
    meshes: &'a HashMap<Id, CachedMesh>,
    material_fingerprints: &'a HashMap<Id, MaterialFingerprint>,
    /// Restore the volume sidecar together with its reused mesh binding.
    evaluated_volumes: &'a HashMap<Id,surface::volume_grid::CachedVolumes>,
    evaluated_hair: &'a HashMap<Id,Arc<surface::shader_hair::EvaluatedHair>>,
    polygons: &'a im::HashMap<Id, Arc<PreviewPolygons>>,
    cages: &'a HashMap<Id, Arc<ParentCage>>,
    axes: &'a HashMap<Id, usize>,
    world_warnings: &'a [String],
    material_warnings: &'a [String],
    canonical_material: Option<&'a MaterialGraph>,
}

struct LoweredScene {
    scene: Scene,
    skins_hash: [u8; 32],
    worlds_hash: [u8; 32],
    has_time_mods: bool,
    external_cache_inputs: ExternalCacheInputs,
    mesh_meta: HashMap<Id, (u64, bool)>,
    material_fingerprints: HashMap<Id, MaterialFingerprint>,
    evaluated_volumes: HashMap<Id,surface::volume_grid::CachedVolumes>,
    evaluated_hair: HashMap<Id,Arc<surface::shader_hair::EvaluatedHair>>,
    mesh_warnings: HashMap<Id, Vec<String>>,
    shared_meshes: HashMap<Id, Id>,
    world_warnings: Vec<String>,
    material_warnings: Vec<String>,
    canonical_materials: Vec<Id>,
    polygons: im::HashMap<Id, Arc<PreviewPolygons>>,
    cage_updates: Vec<(Id, Option<Arc<ParentCage>>)>,
    axes: Option<HashMap<Id, usize>>,
    plan: Option<eval_plan::DependencyPlan>,
    reused_mesh_ids: HashSet<Id>,
    warnings: Vec<String>,
    modifier_diagnostics: Option<HashMap<u64, Vec<String>>>,
}

/// Assets rebuilt by `refresh_scene` (`surface::settings` + `apply_light_settings`)
/// plus motion blur (`BAMOT001`). Geometry-staged assets (`BAATTR*`, `BAHAIR*`,
/// `BACNR001`, `BALINK01`, `BALUV001`, `BAVDB002`) are NOT rebuilt by
/// `refresh_scene` and must survive frame/render-setting refreshes intact.
fn is_refresh_settings_asset(data: &[u8]) -> bool {
    [
        b"BALIT001" as &[u8],
        b"BALIT002",
        b"BACYC001",
        b"BAMOT001",
        b"BACAM001",
        b"BAVIEW01",
    ]
    .into_iter()
    .any(|magic| data.starts_with(magic))
}

fn is_settings_asset(data: &[u8]) -> bool {
    is_refresh_settings_asset(data)
        || [
            b"BAHAIR01" as &[u8],
            b"BAHAIR02",
            b"BAHAIR03",
            b"BACNR001",
            b"BALINK01",
            b"BALUV001",
            b"BAATTR01",
            b"BAATTR02",
            b"BAVDB002",
        ]
        .into_iter()
        .any(|magic| data.starts_with(magic))
}

fn is_material_asset(data: &[u8]) -> bool {
    [
        b"BASKY001",
        b"BACL0001",
        b"BACL0002",
        b"BACRV001",
        b"BAOSL001",
    ]
    .into_iter()
    .any(|magic| data.starts_with(magic))
}

fn is_rebuilt_asset(data: &[u8]) -> bool {
    is_settings_asset(data)
        || is_material_asset(data)
        || data.starts_with(b"BAPHAR01")
        || data.starts_with(b"BAPCLD01")
        || data.starts_with(b"BAPCLD02")
        || data.starts_with(b"BAINST01")
        || data.starts_with(b"BAORD001")
}

fn render_fps(render: ba_blend::Value<'_>) -> [u32; 2] {
    let rate = render.int("frs_sec");
    if rate > 0 {
        [rate as u32 * 1000, (render.float("frs_sec_base") * 1000.).max(1.) as u32]
    } else {
        [24, 1]
    }
}

pub(crate) fn source_scene<'a>(blend: &'a Blend<'_>) -> Option<ba_blend::Value<'a>> {
    blend
        .ids("GLOB")
        .next()
        .and_then(|v| v.follow("curscene"))
        .filter(|v| v.ty() == "Scene")
        .or_else(|| blend.ids("SC").next())
}

fn hash_block(hasher: &mut blake3::Hasher, block: ba_blend::BlockMeta, payload: &[u8]) {
    hasher.update(&block.code);
    hasher.update(&block.old.to_le_bytes());
    hasher.update(&(block.sdna as u64).to_le_bytes());
    hasher.update(&(block.count as u64).to_le_bytes());
    hash_bytes(hasher, payload);
}

/// Same digest as `update`. Long runs are split across the worker pool.
fn hash_bytes(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    if bytes.len() >= 1 << 20 {
        hasher.update_rayon(bytes);
    } else {
        hasher.update(bytes);
    }
}

const CHANNEL_PATCHABLE: [&[u8; 4]; 6] = [
    b"OB\0\0", b"CA\0\0", b"LA\0\0", b"MA\0\0", b"WO\0\0", b"NT\0\0",
];

fn world_is_animated(blend: &Blend<'_>) -> bool {
    ["WO", "NT"]
        .into_iter()
        .any(|code| blend.ids(code).any(id_or_tree_has_adt))
}

fn apply_light_settings(
    blend: &Blend<'_>,
    scene: &mut Scene,
    object_id: &impl Fn(u64) -> Id,
) {
    scene.assets.0.retain(|_, data| {
        !data.starts_with(b"BALIT001") && !data.starts_with(b"BALIT002")
    });
    surface::light_settings::sync_with_ids(blend, scene, object_id);
}

fn collect_idprop(value: ba_blend::Value<'_>, out: &mut HashSet<u64>) {
    if !out.insert(value.old()) {
        return;
    }
    for child in value.list("data.group") {
        collect_idprop(child, out);
    }
    for field in ["data.pointer", "data.array"] {
        let old = value.ptr(field);
        if old != 0 {
            out.insert(old);
        }
    }
}

fn excluded_scene_data(scene: ba_blend::Value<'_>) -> HashSet<u64> {
    let mut out = HashSet::new();
    for field in ["id.system_properties", "id.properties"] {
        let Some(root) = scene.follow(field) else {
            continue;
        };
        if root.ty() != "IDProperty" || root.int("type") != 6 {
            continue;
        }
        for item in root.list("data.group") {
            if item.ty() == "IDProperty"
                && matches!(item.string("name"), "cycles" | "cycles_curves")
            {
                collect_idprop(item, &mut out);
            }
        }
    }
    out
}



fn scene_frame(blend: &Blend<'_>) -> (i32, f32) {
    let Some(scene) = source_scene(blend) else {
        return (1, 0.);
    };
    let frame = scene
        .field("r")
        .map_or(1, |render| render.int("cfra") as i32);
    (frame, scene.float("r.subframe"))
}

fn frame_bits(blend: &Blend<'_>) -> (u32, u32) {
    let (frame, subframe) = scene_frame(blend);
    let frame_bits = (frame as f32).to_bits();
    let subframe_bits = if subframe == 0.0 {
        0
    } else {
        subframe.to_bits()
    };
    (frame_bits, subframe_bits)
}

fn time_modifier(kind: &str) -> bool {
    matches!(
        kind,
        "CLOTH"
            | "SOFT_BODY"
            | "SOFTBODY"
            | "FLUID"
            | "FLUID_SIM"
            | "DYNAMIC_PAINT"
            | "PARTICLE_SYSTEM"
            | "MESH_CACHE"
            | "MESH_SEQUENCE_CACHE"
            | "NODES"
            | "DISPLACE"
            | "OCEAN"
            | "WAVE"
            | "BUILD"
            | "EXPLODE"
            | "GP_TIME"
            | "GP_NOISE"
    )
}

fn scene_has_time_mods(
    blend: &Blend<'_>,
    objects: &[ba_blend::scene::Object],
    linked_nonempty: bool,
) -> bool {
    if linked_nonempty {
        return true;
    }
    if let Some(scene) = source_scene(blend)
        && scene
            .field("r")
            .is_some_and(|render| render.int("mode") & (1 << 14) != 0)
    {
        return true;
    }
    if objects
        .iter()
        .any(|object| object.modifiers.iter().any(|m| time_modifier(&m.kind)))
    {
        return true;
    }
    if scene_has_animated_shaders(blend) || image::has_movies(blend) {
        return true;
    }
    if blend.ids("VO").any(|vol| vol.int("is_sequence") != 0) {
        return true;
    }
    if blend.ids("GP").next().is_some() {
        return true;
    }
    blend.ids("ME").any(|mesh| {
        mesh.ptr("key") != 0 && mesh.follow("key").is_some_and(|keys| keys.ptr("adt") != 0)
    })
}

fn id_or_tree_has_adt(id: ba_blend::Value<'_>) -> bool {
    id.ptr("adt") != 0
        || id.follow("nodetree")
            .is_some_and(|tree| tree.ty() == "bNodeTree" && tree.ptr("adt") != 0)
}

fn scene_has_animated_shaders(blend: &Blend<'_>) -> bool {
    ["MA", "WO", "LA", "NT", "CA"]
        .into_iter()
        .any(|code| blend.ids(code).any(id_or_tree_has_adt))
}

fn hash_mat4(hasher: &mut blake3::Hasher, matrix: Mat4) {
    for value in matrix.to_cols_array() {
        hasher.update(&value.to_bits().to_le_bytes());
    }
}

fn hash_affine(hasher: &mut blake3::Hasher, affine: graph::Affine) {
    for value in affine {
        hasher.update(&value.to_bits().to_le_bytes());
    }
}

fn hash_pose(hasher: &mut blake3::Hasher, pose: &rigs::Pose) {
    hash_mat4(hasher, pose.world);
    let mut bones: Vec<_> = pose.bones.iter().collect();
    bones.sort_unstable_by(|a, b| a.0.cmp(b.0));
    hasher.update(&(bones.len() as u64).to_le_bytes());
    for (name, value) in bones {
        let (matrix, length) = *value;
        hasher.update(&(name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hash_mat4(hasher, matrix);
        hasher.update(&length.to_bits().to_le_bytes());
    }
}

fn hash_worlds(
    worlds: &HashMap<u64, Mat4>,
    entities: &BTreeMap<Id, Entity>,
    objects: &[ba_blend::scene::Object],
    namespace: Id,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    let mut keys: Vec<_> = worlds.keys().copied().collect();
    keys.sort_unstable();
    hasher.update(&(keys.len() as u64).to_le_bytes());
    for old in keys {
        hasher.update(&old.to_le_bytes());
        hash_mat4(&mut hasher, worlds[&old]);
        if let Some(ent) = entities.get(&key(namespace, b"OB", old)) {
            hasher.update(&ent.visibility.to_le_bytes());
            hasher.update(&ent.flags.to_le_bytes());
        }
    }
    let mut raw: Vec<_> = objects
        .iter()
        .map(|o| (o.old, world_transform(o)))
        .collect();
    raw.sort_unstable_by_key(|(old, _)| *old);
    for (old, tf) in raw {
        hasher.update(&old.to_le_bytes());
        hash_affine(&mut hasher, tf);
    }
    *hasher.finalize().as_bytes()
}

fn hash_skins(skins: &HashMap<u64, graph::MeshArray<[f32; 3]>>, poses: &HashMap<u64, rigs::Pose>) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    let mut keys: Vec<_> = skins.keys().copied().collect();
    keys.sort_unstable();
    hasher.update(&(keys.len() as u64).to_le_bytes());
    for key in keys {
        hasher.update(&key.to_le_bytes());
        let points = &skins[&key];
        hasher.update(&(points.len() as u64).to_le_bytes());
        hash_bytes(&mut hasher, bytemuck::cast_slice(points.as_slice()));
    }
    let mut keys: Vec<_> = poses.keys().copied().collect();
    keys.sort_unstable();
    hasher.update(&(keys.len() as u64).to_le_bytes());
    for key in keys {
        hasher.update(&key.to_le_bytes());
        hash_pose(&mut hasher, &poses[&key]);
    }
    *hasher.finalize().as_bytes()
}

fn mesh_key_animated(blend: &Blend<'_>, mesh_old: u64) -> bool {
    blend
        .get(mesh_old)
        .filter(|value| value.ty() == "Mesh")
        .and_then(|value| value.follow("key"))
        .is_some_and(|keys| keys.ptr("adt") != 0)
}

fn object_mesh_data_old(blend: &Blend<'_>, object: &ba_blend::scene::Object) -> u64 {
    blend
        .get(object.old)
        .map(|value| value.ptr("data"))
        .unwrap_or(object.data)
}

fn modifier_targets(blend: &Blend<'_>, object: &ba_blend::scene::Object) -> Vec<u64> {
    const FIELDS: [&str; 20] = [
        "object",
        "target",
        "auxTarget",
        "mirror_ob",
        "offset_ob",
        "curve_ob",
        "object_from",
        "object_to",
        "map",
        "texture",
        "tar",
        "origin_ob",
        "ob_axis",
        "object_src",
        "object_dst",
        "map_object",
        "proximity_ob_target",
        "mask_tex_map_obj",
        "mask_texture",
        "ob_source",
    ];
    let mut targets = Vec::new();
    for modifier in &object.modifiers {
        if let Some(target) = modifier.target {
            targets.push(target);
        }
        let Some(raw) = modifier.value(blend) else {
            continue;
        };
        for field in FIELDS {
            let target = raw.ptr(field);
            if target != 0 {
                targets.push(target);
            }
        }
        if let Some(projectors) = raw.field("projectors") {
            targets.extend((0..10).filter_map(|i| Some(projectors.at(i)?.ptr(""))).filter(|p| *p != 0));
        }
        if modifier.kind == "NODES" {
            eval::nodes_mesh::dependency_ids(blend, raw, &mut targets);
        }
    }
    targets.sort_unstable();
    targets.dedup();
    targets
}

fn dep_time_dep(
    blend: &Blend<'_>,
    old: u64,
    objects: &HashMap<u64, &ba_blend::scene::Object>,
    visited: &mut HashSet<u64>,
) -> bool {
    if !visited.insert(old) {
        return false;
    }
    let Some(object) = objects.get(&old) else {
        return false;
    };
    if object.modifiers.iter().any(|m| time_modifier(&m.kind)) {
        return true;
    }
    if mesh_key_animated(blend, object_mesh_data_old(blend, object)) {
        return true;
    }
    modifier_targets(blend, object)
        .into_iter()
        .any(|target| dep_time_dep(blend, target, objects, visited))
}

#[allow(clippy::too_many_arguments)]
fn dep_state_hash(
    blend: &Blend<'_>,
    old: u64,
    objects: &HashMap<u64, &ba_blend::scene::Object>,
    worlds: &HashMap<u64, Mat4>,
    skins: &HashMap<u64, graph::MeshArray<[f32; 3]>>,
    poses: &HashMap<u64, rigs::Pose>,
    visited: &mut HashSet<u64>,
    authored: &mut HashSet<u64>,
    hasher: &mut blake3::Hasher,
) {
    if !visited.insert(old) {
        return;
    }
    hasher.update(&old.to_le_bytes());
    hash_id_and_owned_data(hasher, blend, old, authored);
    let Some(object) = objects.get(&old) else {
        return;
    };
    hash_id_and_owned_data(hasher, blend, object.data, authored);
    if let Some(world) = worlds.get(&old) {
        hash_mat4(hasher, *world);
    } else {
        hash_affine(hasher, world_transform(object));
    }
    if let Some(skin) = skins.get(&old) {
        hasher.update(&(skin.len() as u64).to_le_bytes());
        hash_bytes(hasher, bytemuck::cast_slice(skin.as_slice()));
    } else {
        hasher.update(&0u64.to_le_bytes());
    }
    if let Some(pose) = poses.get(&old) {
        hash_pose(hasher, pose);
    } else {
        hasher.update(&0u64.to_le_bytes());
    }
    for target in modifier_targets(blend, object) {
        dep_state_hash(
            blend, target, objects, worlds, skins, poses, visited, authored, hasher,
        );
    }
}

/// Include the revision of the owner and its scoped DATA; follow ID edges
/// whose contents are not covered by that revision.
fn hash_id_and_owned_data(
    hasher: &mut blake3::Hasher,
    blend: &Blend<'_>,
    id_old: u64,
    seen: &mut HashSet<u64>,
) {
    if id_old == 0 || !seen.insert(id_old) {
        return;
    }
    hasher.update(&id_old.to_le_bytes());
    let Some(revision) = blend.id_revision(id_old) else {
        return;
    };
    hasher.update(&revision.to_le_bytes());
    if blend.is_default_material(id_old) {
        // The embedded tree has no referenced IDs or external inputs.
        return;
    }
    let Some(id) = blend.get(id_old) else { return; };
    for field in ["key", "nodetree", "ima", "ipo"] {
        hash_id_and_owned_data(hasher, blend, id.ptr(field), seen);
    }
    let tree = if id.ty() == "bNodeTree" { Some(id) } else { id.follow("nodetree") };
    if let Some(tree) = tree.filter(|v| v.ty() == "bNodeTree") {
        for node in tree.list("nodes") {
            hash_id_and_owned_data(hasher, blend, node.ptr("id"), seen);
        }
    }
    if id.ty() == "Object" {
        for modifier in id.list("modifiers") {
            hash_id_and_owned_data(hasher, blend, modifier.ptr("node_group"), seen);
        }
    }
}

#[derive(Clone)]
struct MaterialFingerprint {
    authored: [u8; 32],
    // A certified surface-only edit keeps the mesh inputs unchanged. Keep
    // that geometry stamp only while the authored dependency digest matches.
    geometry: [u8; 32],
}

fn material_fingerprint(blend: &Blend<'_>, old: u64) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hash_id_and_owned_data(&mut hasher, blend, old, &mut HashSet::new());
    *hasher.finalize().as_bytes()
}

fn material_fingerprints(
    blend: &Blend<'_>,
    namespace: Id,
    previous: Option<&HashMap<Id, MaterialFingerprint>>,
) -> HashMap<Id, MaterialFingerprint> {
    blend.ids("MA").map(|material| {
        let id = key(namespace, b"MA", material.old());
        let authored = material_fingerprint(blend, material.old());
        let geometry = previous.and_then(|p| p.get(&id))
            .filter(|stamp| stamp.authored == authored)
            .map_or(authored, |stamp| stamp.geometry);
        (id, MaterialFingerprint { authored, geometry })
    }).collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn simplify_subdiv_cap(blend: &Blend<'_>) -> Option<u32> {
    let scene = source_scene(blend)?;
    if scene.int("r.mode") & (1 << 24) == 0 {
        return None;
    }
    let field = if blend.evaluation() == ba_blend::scene::InstanceMode::Render {
        "r.simplify_subsurf_render"
    } else {
        "r.simplify_subsurf"
    };
    let cap = scene.field(field).map_or(0, |v| v.int("")).max(0);
    Some(cap.min(i64::from(u32::MAX)) as u32)
}

#[allow(clippy::too_many_arguments)]
fn mesh_input_hash<'m>(
    blend: &Blend<'_>,
    mesh_old: u64,
    id: Id,
    slots: &[Id],
    owner: Option<&ba_blend::scene::Object>,
    objects: &HashMap<u64, &ba_blend::scene::Object>,
    worlds: &HashMap<u64, Mat4>,
    skins: &HashMap<u64, graph::MeshArray<[f32; 3]>>,
    poses: &HashMap<u64, rigs::Pose>,
    material_geometry: impl Fn(&Id) -> Option<&'m [u8; 32]>,
) -> (u64, bool) {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&id);
    if let Some(cap) = simplify_subdiv_cap(blend) {
        hasher.update(&[1u8]);
        hasher.update(&cap.to_le_bytes());
    } else {
        hasher.update(&[0u8]);
    }
    hasher.update(&mesh_old.to_le_bytes());
    for slot in slots {
        hasher.update(slot);
        if let Some(fingerprint) = material_geometry(slot) {
            hasher.update(fingerprint);
        } else {
            hasher.update(&[0u8; 32]);
        }
    }
    let mut seen = HashSet::new();
    hash_id_and_owned_data(&mut hasher, blend, mesh_old, &mut seen);
    let mut frame_sensitive = mesh_key_animated(blend, mesh_old);
    if let Some(owner) = owner {
        eval::evaluated_geometry_cache::hash_active_shape(blend, owner, &mut hasher);
        let direct_stack = !skins.contains_key(&owner.old)
            && eval::evaluated_geometry_cache::hash_stack(blend, owner, &mut hasher);
        if !direct_stack {
            let mut visited = HashSet::new();
            dep_state_hash(
                blend,
                owner.old,
                objects,
                worlds,
                skins,
                poses,
                &mut visited,
                &mut seen,
                &mut hasher,
            );
        }
        // Ordinary visibility changes do not alter an object's own modifier
        // inputs; fully disabled objects still use the authored cage.
        hasher.update(&[u8::from(owner.hide_viewport && owner.hide_render)]);
        // Per-object diagnostics are reused alongside the mesh.
        hasher.update(&(owner.name.len() as u64).to_le_bytes());
        hasher.update(owner.name.as_bytes());
        hasher.update(&owner.duplicator_visibility_flag.to_le_bytes());
        hasher.update(&owner.transflag.to_le_bytes());
        frame_sensitive |= dep_time_dep(blend, owner.old, objects, &mut HashSet::new());
    }
    let digest = hasher.finalize();
    let hash = u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap());
    (hash, frame_sensitive)
}

struct LoweredMaterials {
    authored: Vec<ba_blend::material::Material>,
    axes: HashMap<Id, usize>,
    warnings: Vec<String>,
    canonical: Vec<Id>,
}

fn stage_canonical_materials(scene: &mut Scene, ids: &[Id]) -> Result<()> {
    if ids.len() >= 2 && let Some(graph) = scene.materials.get(&ids[0]) {
        scene.resources.stage_material_aliases(ids, graph)?;
        for id in ids {
            scene.materials.remove(id);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn lower_materials(
    blend: &Blend<'_>,
    scene: &mut Scene,
    dir: &Path,
    worlds: &HashMap<u64, Mat4>,
    objects: &[Object],
    frame: f32,
    key: &impl Fn(&[u8], u64) -> Id,
    reuse: Option<&CachedReuse<'_>>,
    preserve_materials: bool,
) -> Result<LoweredMaterials> {
    use ba_blend::material::Material;
    let mut authored = Vec::new();
    let mut axes = HashMap::new();
    let mut warnings = Vec::new();
    let mut defaults = Vec::new();
    if let Some(cached) = reuse.filter(|_| preserve_materials) {
        for raw in blend.ids("MA") {
            if blend.is_default_material(raw.old()) {
                defaults.push(key(b"MA", raw.old()));
            } else {
                authored.push(Material::from_value(raw));
            }
        }
        axes.clone_from(cached.axes);
        warnings.extend_from_slice(cached.material_warnings);
        return Ok(LoweredMaterials { authored, axes, warnings, canonical: defaults });
    }
    let mut default_graph: Option<graph::MaterialGraph> = None;
    for raw in blend.ids("MA") {
        let id = key(b"MA", raw.old());
        let canonical = blend.is_default_material(raw.old());
        if canonical {
            defaults.push(id);
            // These are the writer's unchanged default node trees. Their
            // graph contains no scene, object or external resource references.
            if let Some(graph) = default_graph.as_ref().or(reuse.and_then(|cached| cached.canonical_material)) {
                scene.materials.insert(id, graph.clone());
                continue;
            }
        }
        let material = Material::from_value(raw);
        let sampled;
        let evaluated = if id_or_tree_has_adt(raw) {
            let mut value = material.clone();
            animation::sample_material(blend, raw, frame, &mut value);
            sampled = value;
            &sampled
        } else {
            &material
        };
        let mut graph = surface::material_with_context(
            blend, evaluated, scene, dir, Some(worlds), true, &mut warnings,
        ).with_context(|| format!("material {}", material.name))?;
        if let Some(axis) = generated::lower(evaluated, &mut graph, scene, objects)? {
            axes.insert(id, axis);
        }
        if canonical {
            default_graph = Some(graph.clone());
        } else {
            authored.push(material);
        }
        scene.materials.insert(id, graph);
    }
    Ok(LoweredMaterials { authored, axes, warnings, canonical: defaults })
}

/// A plain mesh can be lowered once per retained source and effective slot
/// table. Evaluated owners (modifiers, skinning and vertex parents) must stay
/// on the normal pipeline; vertex colors also stage per-scene attributes.
#[derive(Default)]
struct CopiedMeshes {
    geometry: HashMap<((u64, u64), Vec<Id>), (Id, Option<Arc<PreviewPolygons>>)>,
    decoded: HashMap<(u64, u64), ba_blend::mesh::Mesh>,
    shared: HashMap<Id, Id>,
}

type AuthoredGeometry = (graph::Mesh, Option<Arc<PreviewPolygons>>);

#[derive(Default)]
struct AuthoredStreams(std::sync::Mutex<AuthoredStreamEntries>);

#[derive(Default)]
struct AuthoredStreamEntries {
    entries: HashMap<[u8; 32], AuthoredGeometry>,
    bytes: usize,
}

#[test]
fn authored_streams_share_rows_without_sharing_material_bindings() -> Result<()> {
    let cache = AuthoredStreams::default();
    let mesh = ba_blend::mesh::Mesh {
        positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]].into(),
        face_offsets: vec![0, 3].into(),
        corner_verts: vec![0, 1, 2].into(),
        ..Default::default()
    };
    let (a, polygons_a) = cache.lower(&mesh, vec![[1; 16]])?;
    let (b, polygons_b) = cache.lower(&mesh, vec![[2; 16]])?;
    assert!(a.indices.is_shared_with(&b.indices));
    assert!(a.normals.is_shared_with(&b.normals));
    assert!(Arc::ptr_eq(&polygons_a.unwrap(), &polygons_b.unwrap()));
    assert_eq!(b.slots, [[2; 16]]);

    let moved = Arc::new(mesh).with_replaced_positions(vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 1.]], false);
    let (updated, _) = cache.lower(&moved, vec![[1; 16]])?;
    let cold = geometry::lower(&moved, vec![[1; 16]])?;
    assert_eq!(updated.normals, cold.normals);
    assert_ne!(updated.normals, a.normals);
    Ok(())
}

impl AuthoredStreams {
    const MAX_BYTES: usize = 32 << 20;

    fn polygon_bytes(mesh: &ba_blend::mesh::Mesh) -> usize {
        if mesh.face_offsets.len() < 2 {
            return 0;
        }
        size_of_val(mesh.face_offsets.as_slice()) + size_of_val(mesh.corner_verts.as_slice())
            + size_of_val(mesh.sharp_face.as_slice()) + size_of_val(mesh.material_indices.as_slice())
    }

    fn can_cache(mesh: &ba_blend::mesh::Mesh) -> bool {
        // Lowering reserves space for the full tessellation even if some
        // triangles with repeated vertices are later omitted.
        let triangles = mesh.corner_verts.len().saturating_sub(2 * mesh.face_count());
        size_of_val(mesh.positions.as_slice()) + Self::polygon_bytes(mesh)
            + triangles * size_of::<[u32; 3]>() <= Self::MAX_BYTES
    }

    fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = AuthoredStreamEntries::default();
    }

    /// This caches only conversion of validated typed mesh columns. Material
    /// attributes and other scene resources are attached afterwards, so these
    /// streams are also reusable across confined render calls.
    fn lower(&self, mesh: &ba_blend::mesh::Mesh, slots: Vec<Id>) -> Result<AuthoredGeometry> {
        if !mesh.colors.is_empty() || !Self::can_cache(mesh) {
            return Ok((geometry::lower(mesh, slots)?, None));
        }
        let key = eval::evaluated_geometry_cache::authored_key(mesh, slots.len());
        if let Some((mut output, polygon)) = self.0.lock().unwrap_or_else(|e| e.into_inner()).entries.get(&key).cloned() {
            output.slots = slots;
            return Ok((output, polygon));
        }
        let output = geometry::lower(mesh, slots)?;
        let bytes = eval::evaluated_geometry_cache::render_bytes(&output) + Self::polygon_bytes(mesh)
            + size_of::<([u8; 32], graph::Mesh, PreviewPolygons)>();
        let polygon = preview_polygons(mesh, &output);
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if bytes <= Self::MAX_BYTES - cache.bytes && !cache.entries.contains_key(&key) {
            cache.bytes += bytes;
            cache.entries.insert(key, (output.clone(), polygon.clone()));
        }
        Ok((output, polygon))
    }
}

impl CopiedMeshes {
    #[allow(clippy::too_many_arguments)]
    fn lower(
        &mut self,
        blend: &Blend<'_>,
        old: u64,
        id: Id,
        slots: &[Id],
        scene: &mut Scene,
        axes: &HashMap<Id, usize>,
        polygons: &mut im::HashMap<Id, Arc<PreviewPolygons>>,
    ) -> Result<bool> {
        let Some(origin) = blend.mesh_origin(old) else { return Ok(false) };
        let key = (origin, slots.to_vec());
        if let Some((master, polygon)) = self.geometry.get(&key) {
            let mesh = scene.meshes[master].clone();
            scene.meshes.insert(id, mesh);
            if let Some(polygon) = polygon {
                polygons.insert(id, Arc::clone(polygon));
            }
            self.shared.insert(id, *master);
            return Ok(true);
        }
        let mesh = match self.decoded.entry(origin) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(blend.mesh_for_render(old).with_context(|| format!("mesh {old}"))?)
            }
        };
        if !mesh.colors.is_empty() {
            return Ok(false);
        }
        let mut lowered = geometry::lower(mesh, key.1.clone())
            .with_context(|| format!("mesh {}", mesh.name))?;
        ensure_material_uv(&mut lowered, scene);
        generated::project(&mut lowered, axes);
        let polygon = preview_polygons(mesh, &lowered);
        if let Some(polygon) = &polygon {
            polygons.insert(id, Arc::clone(polygon));
        }
        self.geometry.insert(key, (id, polygon));
        self.shared.insert(id, id);
        scene.meshes.insert(id, lowered);
        Ok(true)
    }
}

fn isolated_surface(material: &MaterialGraph) -> bool {
    !material.links.iter().any(|link| {
        link.out == "UV" || (link.dst == 0 && link.inlet != "surface")
    }) && !material.nodes.values().any(|node| {
        matches!(node.ty, "attribute" | "object_info" | "image_texture" | "normal_map")
            || node.params.values().any(|value| matches!(
                value, graph::shader::Value::Asset(_) | graph::shader::Value::Array(_)
            ))
    })
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct EvalCounts {
    pub full_lowers: usize,
    pub mesh_lowers: usize,
    pub mesh_count_validations: usize,
    pub material_patches: usize,
}

#[cfg(test)]
thread_local! {
    pub(crate) static EVAL_COUNTS: std::cell::RefCell<EvalCounts> = Default::default();
}

fn isolated_modifier_apply(blend: &Blend<'_>, object: &Object, isolated_pose: bool) -> bool {
    let old = object.old;
    let Some(raw) = blend.get(old) else { return false };
    let Some(mesh) = blend.get(object.data) else { return false };
    if raw.ptr("constraints.first") != 0 || raw.ptr("adt") != 0 && !isolated_pose
        || mesh.ptr("adt") != 0 || mesh.ptr("id.lib") != 0
        || !eval::evaluated_geometry_cache::transform_independent(blend, object)
    {
        return false;
    }
    // Only collection/view-layer membership may refer to the object and
    // only its own Object record may refer to the mesh. Constraint targets,
    // driver variables and vertex parents are real dependency edges.
    let ty = |block: ba_blend::codec::PointerBlock| {
        blend.dna().structure(block.meta.sdna).map(|s| s.name.as_str())
    };
    let referrers = blend.id_referrers();
    referrers.of(old).into_iter().all(|block| {
        block.owner == old || matches!(ty(block), Some("Base" | "CollectionObject"))
    }) && referrers.of(object.data).into_iter().all(|block| {
        block.owner == object.data || block.owner == old && block.meta.code == *b"OB\0\0"
    })
}

fn sample_statically_parented(
    blend: &Blend<'_>,
    object: &mut Object,
    frame: f32,
    ancestors: &mut HashMap<u64, Object>,
    warnings: &mut Vec<String>,
    inputs: (&[ba_blend::rig::Action], &ba_anim::fmodifier::Stacks),
) -> bool {
    let parent_world = if let Some(parent) = object.parent {
        let Some(world) = blend.object_world(parent) else { return false; };
        // The frame sampler reaches an animated child from its authored root.
        let mut next = Some(parent);
        while let Some(parent) = next {
            if ancestors.contains_key(&parent) {
                break;
            }
            let Some(ancestor) = blend.object(parent) else { return false; };
            next = ancestor.parent;
            ancestors.insert(parent, ancestor);
        }
        Mat4::from_cols_array_2d(&world)
    } else {
        Mat4::IDENTITY
    };
    animation::sample_object(blend, object, parent_world, frame, warnings, None, inputs);
    warnings.is_empty()
}

fn patch_modifier_warnings<'a>(
    blend: &Blend<'_>,
    namespace: Id,
    warnings: &[String],
    owners: Option<&'a HashMap<u64, Vec<String>>>,
    edits: &[(u64, Option<Id>)],
    updated: impl Fn(Id) -> Option<&'a [String]>,
) -> Option<(Vec<String>, Option<HashMap<u64, Vec<String>>>)> {
    let sort_authored = |rows: &mut [(u64, &[String])]| {
        if rows.len() < 2 {
            return Some(());
        }
        let mut has_order = true;
        rows.sort_by_cached_key(|&(owner, _)| {
            let position = blend.get(owner).and_then(|raw| blend.get(raw.ptr("data")))
                .map(|mesh| (mesh.block_start(), key(namespace, b"evaluated", owner)));
            has_order &= position.is_some();
            position
        });
        has_order.then_some(())
    };
    let mut rows: Vec<_> = owners.into_iter().flatten()
        .map(|(&owner, diagnostics)| (owner, diagnostics.as_slice())).collect();
    sort_authored(&mut rows)?;
    let mut seen = HashSet::new();
    if rows.iter().flat_map(|row| row.1).filter(|warning| seen.insert(warning.as_str())).ne(warnings) {
        return None;
    }

    rows.retain(|row| !edits.iter().any(|(owner, _)| *owner == row.0));
    for &(owner, binding) in edits {
        let Some(binding) = binding else { continue };
        let diagnostics = updated(binding)?;
        if !diagnostics.is_empty() {
            rows.push((owner, diagnostics));
        }
    }
    sort_authored(&mut rows)?;
    let mut owners = HashMap::new();
    let mut warnings = Vec::new();
    for (owner, diagnostics) in rows {
        owners.insert(owner, diagnostics.to_vec());
        warnings.extend_from_slice(diagnostics);
    }
    Some((unique_warnings(warnings), (!owners.is_empty()).then_some(owners)))
}

struct IsolatedStack {
    mesh: Arc<graph::Mesh>,
    polygon: Option<Arc<PreviewPolygons>>,
    warnings: Vec<String>,
    evaluated: bool,
}

fn lower_isolated_stack(
    blend: &Blend<'_>,
    object: &Object,
    source: &mut ba_blend::mesh::Mesh,
    slots: &[Id],
    cache: &eval::evaluated_geometry_cache::GeometryCache,
) -> Option<IsolatedStack> {
    if source_scene(blend).is_some_and(|scene| scene.string("r.engine") == "CYCLES")
        && eval::adaptive_subdivision_modifier(blend, object).is_some()
    {
        return None;
    }
    let worlds = HashMap::new();
    let skins = HashMap::new();
    let poses = HashMap::new();
    let nodes = eval::NodesContext::new(std::slice::from_ref(object), &skins, &worlds, &poses)
        .with_geometry_cache(Some(cache));
    let mut warnings = Vec::new();
    let mut cage = None;
    let mut remaining = usize::MAX;
    let failure_key = eval::evaluated_geometry_cache::content_key(blend, source, object, slots).map(|key| {
        eval::evaluated_geometry_cache::diagnostic_content_key(key, object, source, remaining)
    });
    let result = if let Some(remembered) = failure_key.and_then(|key| cache.isolated_failure(object.old, key)) {
        warnings.extend_from_slice(&remembered);
        None
    } else {
        match eval::lower_in_with_cage_warnings(
            blend, source, object, slots, None, &mut remaining,
            &nodes, Some(&mut cage), &mut warnings,
        ) {
            Ok(mesh) => Some(mesh),
            Err(error) => {
                warnings.push(format!("Object '{}': modifier stack failed: {error:#}", object.name));
                if let Some(key) = failure_key {
                    cache.remember_isolated_failure(object.old, key, &warnings);
                }
                None
            }
        }
    };
    let Some(result) = result else {
        let mesh = Arc::new(geometry::lower(source, slots.to_vec()).ok()?);
        let polygon = preview_polygons(source, &mesh);
        return Some(IsolatedStack { mesh, polygon, warnings, evaluated: false });
    };
    if !result.attrs.is_empty()
        || (result.indices.is_empty() && blend.evaluation() == ba_blend::scene::InstanceMode::Render)
    {
        return None;
    }
    let polygon = cage.as_deref().and_then(|cage| preview_polygons(cage, &result));
    Some(IsolatedStack { mesh: result, polygon, warnings, evaluated: true })
}

fn ensure_material_uv(mesh: &mut graph::Mesh, scene: &Scene) {
    // Cycles reads absent UV attributes as zero. The standalone worker
    // requires an explicit stream for every textured slot.
    if mesh.uv.is_empty() && mesh.slots.iter().any(|slot| {
        let material = &scene.materials[slot];
        material.nodes.values().any(|n| matches!(n.ty, "image_texture" | "normal_map"))
            || material.links.iter().any(|link| link.out == "UV")
    }) {
        mesh.uv = vec![[0.; 2]; mesh.indices.len() * 3].into();
    }
}

fn preview_polygons(mesh: &ba_blend::mesh::Mesh, lowered: &graph::Mesh) -> Option<Arc<PreviewPolygons>> {
    (mesh.positions.len() == lowered.positions.len() && mesh.face_offsets.len() >= 2)
        .then(|| Arc::new(PreviewPolygons::from_mesh(mesh, mesh.positions.len())))
}

fn tree_has_object_tex_coord(tree: &ba_blend::material::NodeTree) -> bool {
    tree.nodes_of("ShaderNodeTexCoord").any(|coord| {
        coord.custom1 == 0
            && (coord.id != 0
                || coord.tex_coord().is_some_and(|c| {
                    !c.from_instancer
                        && c.object_name
                            .as_deref()
                            .is_some_and(|name| !name.is_empty())
                }))
    })
}

pub(crate) fn materials_frame_stable(blend: &Blend<'_>) -> bool {
    if blend.ids("VO").next().is_some() || image::has_movies(blend) {
        return false;
    }
    if ["MA", "NT"]
        .into_iter()
        .any(|code| blend.ids(code).any(id_or_tree_has_adt))
    {
        return false;
    }
    for material in blend.ids("MA").filter(|v| !blend.is_default_material(v.old())) {
        if material.follow("nodetree")
            .filter(|tree| tree.ty() == "bNodeTree")
            .map(ba_blend::material::NodeTree::from_value)
            .as_ref()
            .is_some_and(tree_has_object_tex_coord)
        {
            return false;
        }
    }
    for group_val in blend.ids("NT").filter(|v| v.ty() == "bNodeTree") {
        let group_tree = ba_blend::material::NodeTree::from_value(group_val);
        if tree_has_object_tex_coord(&group_tree) {
            return false;
        }
    }
    true
}

/// Validate the new sample without constructing entities for unanimated IDs.
pub(crate) fn validate_cold_animation(
    blend: &Blend<'_>, animated: &HashSet<u64>,
) -> bool {
    if animated.is_empty() {
        return true;
    }
    if blend.objects_with_any_pointer(["parent"]).any(|raw| animated.contains(&raw.ptr("parent"))) {
        return false;
    }
    let input = eval_plan::ActionInputs::read(blend);
    let (frame, subframe) = scene_frame(blend);
    let mut ancestors = HashMap::new();
    let mut warnings = Vec::new();
    animated.iter().all(|&old| {
        let Some(raw) = blend.get(old) else { return false; };
        let Some(adt) = raw.follow("adt") else { return false; };
        let Some(action) = input.actions.iter().find(|action| action.old == adt.ptr("action")) else { return false; };
        // A transform action can leave all authored geometry unchanged.
        // Unrecognized channels, NLA and linked actions need the regular sampler.
        if adt.ptr("nla_tracks.first") != 0 || action.all_fcurves().any(|curve| {
            !crate::dom::eval::is_transform_animation_path(&curve.rna_path)
        }) {
            return false;
        }
        let Some(mut object) = blend.object(old) else { return false; };
        if !matches!(raw.int("type"), 0 | 1) || !object.modifiers.is_empty()
            || !sample_statically_parented(blend, &mut object, frame as f32 + subframe, &mut ancestors,
                &mut warnings, (input.actions.as_slice(), input.stacks.as_ref()))
        {
            return false;
        }
        let world = Mat4::from_cols_array_2d(&object.matrix_world);
        let det = world.determinant();
        world.is_finite() && det.is_finite() && det != 0.
    })
}

pub(crate) fn cold_stack_independent(blend: &Blend<'_>, old: u64) -> bool {
    blend.object(old).is_some_and(|object| {
        object.modifiers.iter().all(|modifier| eval::evaluated_geometry_cache::independent(blend, modifier))
    })
}

pub(crate) fn validate_cold_stack(blend: &Blend<'_>, old: u64, cache: &EvalCache) -> bool {
    let Some(object) = blend.object(old).filter(|object| object.object_type == 1) else { return false; };
    let Ok(source) = cache.authored_cage(blend, object.data) else { return false; };
    let mut source = (*source).clone();
    let slots: Vec<_> = object.material_slots.iter().map(|slot| u128::from(slot.material).to_le_bytes()).collect();
    lower_isolated_stack(blend, &object, &mut source, &slots, &cache.1)
        .is_some_and(|stack| stack.warnings.is_empty())
}

fn scene_pose(
    blend: &Blend<'_>,
    dir: &Path,
    namespace: Id,
    frame: f32,
) -> ([u8; 32], [u8; 32], bool) {
    let key = |address| key(namespace, b"OB", address);
    let (probe, objects, rigs::Sample { skins, poses, linked, cache_meshes, cache_warnings, .. }, warnings) =
        animation::posed_scene(blend, dir, frame, key, None);
    let worlds: HashMap<u64, Mat4> = objects
        .iter()
        .filter_map(|object| {
            probe
                .entities
                .get(&key(object.old))
                .map(|entity| (object.old, matrix(entity.transform)))
        })
        .collect();
    (
        hash_worlds(&worlds, &probe.entities, &objects, namespace),
        hash_skins(&skins, &poses),
        !linked.is_empty() || !cache_meshes.is_empty() || !warnings.is_empty() || !cache_warnings.is_empty(),
    )
}

#[allow(clippy::too_many_arguments)]
fn refresh_scene(
    blend: &Blend<'_>,
    base: &Scene,
    dir: &Path,
    namespace: Id,
    document_id: Id,
    frame_changed: bool,
) -> Result<Scene> {
    let mut scene = base.clone();
    let previous_fps = scene.fps;
    scene.document_id = document_id;
    scene.provenance = format!("ba-blend {}", blend.header().version);
    scene.color.ocio_digest = NULL;
    scene.color.linear_space = scene.resources.string("scene_linear")?;
    scene.color.display = scene.resources.string("sRGB")?;
    scene.color.view = scene.resources.string("AgX")?;
    scene.color.look = NULL;
    scene.color.exposure = 0.;
    scene.color.gamma = 1.;
    scene.render.width = 1920;
    scene.render.height = 1080;
    scene.render.samples = 1;
    scene.render.seed = 0;
    scene.render.shutter = [0., 0.];
    scene.frame = 1;
    scene.subframe = 0.;
    scene.fps = [24, 1];
    let previous_camera = scene.render.camera;
    scene.render.camera = [0; 16];
    let source = source_scene(blend);
    if let Some(scene_value) = source {
        scene.scene_id = key(namespace, b"SC", scene_value.old());
        if let Some(render) = scene_value.field("r") {
            scene.frame = render.int("cfra") as i32;
            let size = render.int("size").max(1);
            let dimension =
                |name| (render.int(name) * size / 100).clamp(1, i64::from(u32::MAX)) as u32;
            scene.render.width = dimension("xsch");
            scene.render.height = dimension("ysch");
            scene.fps = render_fps(render);
        }
        scene.subframe = scene_value.float("r.subframe");
        let active = render_camera_old(blend, scene_value,
            (scene_value.int("r.views_format") == 1 && crate::dom::render::active_render_view(source).is_some())
                .then(|| members(scene_value)).flatten().as_ref());
        if active != 0 {
            let candidate = key(namespace, b"OB", active);
            if scene.cameras.contains_key(&candidate) {
                scene.render.camera = candidate;
            }
        }
    }
    if scene.render.camera == [0; 16] && scene.cameras.contains_key(&previous_camera) {
        scene.render.camera = previous_camera;
    }
    let rebuild_motion = frame_changed || scene.fps != previous_fps;
    scene.assets.0.retain(|_, data| {
        if is_refresh_settings_asset(data.as_slice()) {
            !rebuild_motion && data.starts_with(b"BAMOT001")
        } else {
            true
        }
    });
    surface::settings(blend, &mut scene, dir, None)?;
    apply_light_settings(blend, &mut scene, &|old| key(namespace, b"OB", old));
    Ok(scene)
}

fn object_color_property(value: Option<ba_blend::Value<'_>>) -> Option<[f32; 4]> {
    let value = value?;
    let field = value.field("color").or_else(|| value.field("col"))?;
    if field.bytes().len() != 16 {
        return None;
    }
    let color = field.floats::<4>("");
    color.iter().all(|v| v.is_finite()).then_some(color)
}

fn scalar_rgba(value: f32) -> Option<[f32; 4]> {
    value.is_finite().then_some([value, value, value, 1.0])
}

fn idprop_rgba(prop: ba_blend::Value<'_>, endian: ba_blend::Endian) -> Option<[f32; 4]> {
    let kind = prop.int("type");
    let scalar = |value: f32| scalar_rgba(value);
    match kind {
        1 => scalar(prop.int("data.val") as f32),
        2 => {
            let bytes: [u8; 4] = prop.field("data.val")?.bytes().get(..4)?.try_into().ok()?;
            scalar(endian.f32(bytes))
        }
        8 => {
            let first = prop.field("data.val")?.bytes();
            let second = prop.field("data.val2")?.bytes();
            let bytes: [u8; 8] = [first, second].concat().get(..8)?.try_into().ok()?;
            scalar(f64::from_bits(endian.u64(bytes)) as f32)
        }
        10 => scalar(if prop.int("data.val") != 0 { 1.0 } else { 0.0 }),
        5 => {
            let subtype = prop.int("subtype");
            let len = usize::try_from(prop.int("len")).ok()?;
            if len == 0 {
                return None;
            }
            let bytes = prop.data("data.pointer")?;
            let width = match subtype {
                1 | 2 => 4usize,
                8 => 8usize,
                10 => 1usize,
                _ => return None,
            };
            let needed = len.checked_mul(width)?;
            let slice = bytes.get(..needed)?;
            let sample = |raw: &[u8]| -> Option<f32> {
                match subtype {
                    1 => Some(endian.u32(raw.try_into().ok()?) as i32 as f32),
                    2 => Some(endian.f32(raw.try_into().ok()?)),
                    8 => Some(f64::from_bits(endian.u64(raw.try_into().ok()?)) as f32),
                    10 => Some(if raw.first().copied().unwrap_or(0) != 0 {
                        1.0
                    } else {
                        0.0
                    }),
                    _ => None,
                }
            };
            if len == 1 {
                return scalar(sample(slice)?);
            }
            let mut rgba = [0.0, 0.0, 0.0, 1.0];
            let count = len.min(4);
            for (i, slot) in rgba.iter_mut().enumerate().take(count) {
                let raw = slice.get(i * width..(i + 1) * width)?;
                let value = sample(raw)?;
                if !value.is_finite() {
                    return None;
                }
                *slot = value;
            }
            Some(rgba)
        }
        _ => None,
    }
}

fn idprop_lookup(id: ba_blend::Value<'_>, name: &str) -> Option<[f32; 4]> {
    let endian = id.header().endian;
    for field in ["id.system_properties", "id.properties"] {
        let Some(root) = id.follow(field) else {
            continue;
        };
        if root.ty() != "IDProperty" || root.int("type") != 6 {
            continue;
        }
        for item in root.list("data.group") {
            if item.ty() == "IDProperty"
                && item.string("name") == name
                && let Some(value) = idprop_rgba(item, endian)
            {
                return Some(value);
            }
        }
    }
    None
}

fn object_property_rgba(id: ba_blend::Value<'_>, name: &str) -> Option<[f32; 4]> {
    if id.ty() == "Object" {
        match name {
            "color" => {
                if let Some(color) = object_color_property(Some(id)) {
                    return Some(color);
                }
            }
            "pass_index" | "index" => {
                if let Some(field) = id.field("index").or_else(|| id.field("pass_index")) {
                    return scalar_rgba(field.int("") as f32);
                }
            }
            "location" => {
                if let Some(field) = id.field("loc").or_else(|| id.field("location")) {
                    let [x, y, z] = field.floats::<3>("");
                    if [x, y, z].iter().all(|v| v.is_finite()) {
                        return Some([x, y, z, 1.0]);
                    }
                    return None;
                }
            }
            "scale" => {
                if let Some(field) = id.field("scale").or_else(|| id.field("size")) {
                    let [x, y, z] = field.floats::<3>("");
                    if [x, y, z].iter().all(|v| v.is_finite()) {
                        return Some([x, y, z, 1.0]);
                    }
                    return None;
                }
            }
            _ => {}
        }
    }
    idprop_lookup(id, name)
}

fn property_from_objects(blend: &Blend<'_>, candidates: &[u64], name: &str) -> Option<[f32; 4]> {
    for &old in candidates {
        let Some(value) = blend.get(old) else {
            continue;
        };
        if let Some(rgba) = object_property_rgba(value, name) {
            return Some(rgba);
        }
    }
    None
}

fn decode_entity_attributes(scene: &Scene, hash: graph::H) -> Result<Vec<graph::Attribute>> {
    if hash == NULL {
        return Ok(Vec::new());
    }
    let bytes = scene
        .resources
        .bytes(hash)
        .context("missing entity attributes")?;
    ensure!(
        bytes.len().is_multiple_of(80),
        "entity attribute table length mismatch"
    );
    let mut attrs = Vec::with_capacity(bytes.len() / 80);
    for row in bytes.as_chunks::<80>().0 {
        attrs.push(graph::Attribute {
            name: row[0..32].try_into().expect("32 bytes"),
            domain: u16::from_le_bytes(row[32..34].try_into().expect("two bytes")),
            format: u16::from_le_bytes(row[34..36].try_into().expect("two bytes")),
            semantic: u16::from_le_bytes(row[36..38].try_into().expect("two bytes")),
            flags: u16::from_le_bytes(row[38..40].try_into().expect("two bytes")),
            count: u64::from_le_bytes(row[40..48].try_into().expect("eight bytes")),
            data: row[48..80].try_into().expect("32 bytes"),
        });
    }
    Ok(attrs)
}

fn attach_object_attributes(
    blend: &Blend<'_>,
    scene: &mut Scene,
    objects: &[ba_blend::scene::Object],
    namespace: Id,
    dupli_order: &HashMap<u64, Vec<Id>>,
) -> Result<()> {
    let mut wanted_object = BTreeSet::new();
    let mut wanted_instancer = BTreeSet::new();
    for material in scene.materials.values() {
        for node in material.nodes.values() {
            if node.ty != "attribute" {
                continue;
            }
            let Some(ba_scene_graph::shader::Value::Str(name)) = node.params.get("attribute")
            else {
                continue;
            };
            if let Some(prop) = name.strip_prefix(".cycles.obj.")
                && !prop.is_empty()
            {
                wanted_object.insert(name.clone());
            } else if let Some(prop) = name.strip_prefix(".cycles.inst.")
                && !prop.is_empty()
            {
                wanted_instancer.insert(name.clone());
            }
        }
    }
    if wanted_object.is_empty() && wanted_instancer.is_empty() {
        return Ok(());
    }
    let key = |domain: &[u8], old| key(namespace, domain, old);
    let mut base_object = HashMap::new();
    let mut by_name: HashMap<String, Vec<u64>> = HashMap::new();
    for o in objects {
        if !o.name.is_empty() {
            by_name.entry(o.name.clone()).or_default().push(o.old);
        }
        let entity = key(b"OB", o.old);
        if scene.entities.contains_key(&entity) {
            base_object.insert(entity, o.old);
        }
    }
    let mut instancer_of = HashMap::new();
    for (&instancer, ids) in dupli_order {
        for &id in ids {
            instancer_of.insert(id, instancer);
        }
    }
    let entity_ids: Vec<Id> = scene.entities.keys().copied().collect();
    for entity_id in entity_ids {
        let entity = scene
            .entities
            .get(&entity_id)
            .context("missing entity being attributed")?
            .clone();
        let is_instance = instancer_of.contains_key(&entity_id);
        let base = base_object.get(&entity_id).copied();
        let member = if let Some(base) = base {
            Some(base)
        } else if entity.name != NULL {
            let bytes = scene
                .resources
                .bytes(entity.name)
                .context("missing entity name")?;
            let name = crate::scene::decode_string(bytes, "entity name")?;
            by_name.get(&name).and_then(|candidates| {
                candidates
                    .iter()
                    .copied()
                    .find(|old| {
                        scene
                            .entities
                            .get(&key(b"OB", *old))
                            .is_some_and(|base| base.geometry == entity.geometry)
                    })
                    .or_else(|| candidates.first().copied())
            })
        } else {
            None
        };
        if base.is_none() && !is_instance {
            continue;
        }
        if !is_instance && entity.geometry == [0; 16] {
            let is_mesh = member
                .and_then(|old| blend.get(old))
                .is_some_and(|value| value.ty() == "Object" && value.int("type") == 1);
            if !is_mesh {
                continue;
            }
        }
        let instancer = instancer_of.get(&entity_id).copied().or(member);
        let member_data = member
            .and_then(|old| blend.get(old))
            .map(|value| value.ptr("data"))
            .filter(|&old| old != 0);
        let mut attrs = decode_entity_attributes(scene, entity.attrs)?;
        let mut changed = false;
        for wanted in &wanted_object {
            let Some(prop) = wanted.strip_prefix(".cycles.obj.") else {
                continue;
            };
            let mut candidates = Vec::new();
            if let Some(member) = member {
                candidates.push(member);
                if let Some(data) = member_data {
                    candidates.push(data);
                }
            }
            let Some(rgba) = property_from_objects(blend, &candidates, prop) else {
                continue;
            };
            let label = scene.resources.string(wanted)?;
            attrs.retain(|attr| attr.name != label);
            let data = scene.resources.raw(
                8,
                rgba.into_iter().flat_map(geometry::color_bytes).collect(),
            )?;
            attrs.push(graph::Attribute {
                name: label,
                domain: 9,
                format: 8,
                semantic: 0,
                flags: 0,
                count: 1,
                data,
            });
            changed = true;
        }
        for wanted in &wanted_instancer {
            let Some(prop) = wanted.strip_prefix(".cycles.inst.") else {
                continue;
            };
            let parent = instancer
                .and_then(|old| blend.get(old))
                .map(|value| value.ptr("parent"))
                .filter(|&old| old != 0);
            let mut objects_chain = Vec::new();
            let mut data_chain = Vec::new();
            for candidate in [instancer, parent, member].into_iter().flatten() {
                if !objects_chain.contains(&candidate) {
                    objects_chain.push(candidate);
                }
                if let Some(data) = blend
                    .get(candidate)
                    .map(|value| value.ptr("data"))
                    .filter(|&old| old != 0)
                    && !data_chain.contains(&data)
                {
                    data_chain.push(data);
                }
            }
            let mut candidates = objects_chain;
            for data in data_chain {
                if !candidates.contains(&data) {
                    candidates.push(data);
                }
            }
            let Some(rgba) = property_from_objects(blend, &candidates, prop) else {
                continue;
            };
            let label = scene.resources.string(wanted)?;
            attrs.retain(|attr| attr.name != label);
            let data = scene.resources.raw(
                8,
                rgba.into_iter().flat_map(geometry::color_bytes).collect(),
            )?;
            attrs.push(graph::Attribute {
                name: label,
                domain: 9,
                format: 8,
                semantic: 0,
                flags: 0,
                count: 1,
                data,
            });
            changed = true;
        }
        if changed {
            let attrs = scene.resources.attributes(&mut attrs)?;
            if let Some(entity) = scene.entities.get_mut(&entity_id) {
                entity.attrs = attrs;
            }
        }
    }
    Ok(())
}

/// Whether relocating an already validated scene can change its evaluated data.
/// Unknown modifier/constraint sources are conservative: their input may be on
/// disk even when the file has no separate CacheFile or Image datablock.
pub(crate) fn path_dependent(blend: &Blend<'_>) -> bool {
    blend.ids("LI").next().is_some() || path_dependent_assets(blend)
}

/// Polygon queries only need the sampled cage. These local modifiers do not
/// make its frame depend on disk when all their input IDs are local.
pub(crate) fn polygon_path_dependent(blend: &Blend<'_>) -> bool {
    blend.ids("LI").next().is_some() || path_dependent_impl(blend, PathUse::Polygon)
}

pub(crate) fn path_dependent_assets(blend: &Blend<'_>) -> bool {
    path_dependent_impl(blend, PathUse::Evaluation)
}

/// A save-as need not evaluate local rigs and packed still textures again.
/// Whether changing the document location changes an input to scene evaluation.
pub(crate) fn relocation_path_dependent(
    blend: &Blend<'_>, old: &Path, new: &Path, read_external: bool,
) -> bool {
    fn directory(path: &Path) -> &Path {
        path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
    }
    let (from, to) = (directory(old), directory(new));
    let roots = (from != to).then(|| (from.canonicalize().ok(), to.canonicalize().ok()));
    let moved = roots.as_ref().is_some_and(|(from, to)| from.is_none() || from != to);
    let renamed = old.file_stem() != new.file_stem();
    if !moved && !renamed {
        return false;
    }
    let path_moves = |raw: &str| {
        if !moved || raw.is_empty() || raw == ".Bfont" {
            return false;
        }
        let normalized = raw.contains('\\').then(|| raw.replace('\\', "/"));
        let raw = normalized.as_deref().unwrap_or(raw);
        let relative = Path::new(raw.strip_prefix("//").unwrap_or(raw));
        if relative.is_absolute() {
            return false;
        }
        let (from, to) = (from.join(relative), to.join(relative));
        from != to && !from.canonicalize().ok().zip(to.canonicalize().ok())
            .is_some_and(|(from, to)| from == to)
    };
    let point_cache_moves = |cache: ba_blend::Value<'_>| {
        let flags = cache.int("flag");
        const DISK: i64 = 1 << 6;
        const EXTERNAL: i64 = 1 << 9;
        if flags & EXTERNAL != 0 {
            path_moves(cache.string("path"))
        } else {
            flags & DISK != 0 && (moved || renamed)
        }
    };

    if moved && (blend.libraries().any(|lib| {
        lib.archive_parent == 0 && lib.packed.is_none() && path_moves(&lib.path)
    }) || blend.images().any(|img| {
        let record = || blend.get(img.old);
        if img.flag & (1 << 14) != 0
            && record().is_some_and(|record| record.int("views_format") != 1
                && record.list("views").enumerate().any(|(index, view)| {
                    path_moves(view.string("filepath"))
                        && !img.packed_files.iter().any(|p| p.view as usize == index && p.bytes(blend).is_some())
                }))
        {
            return true;
        }
        if !path_moves(&img.path) {
            return false;
        }
        match img.source {
            3 => true,
            4 | 5 => false,
            6 => (img.path.contains("<UDIM>") || img.path.contains("<UVTILE>"))
                && record().is_some_and(|record| record.list("tiles").any(|tile| {
                    !img.packed_files.iter().any(|p| p.view == 0 && i64::from(p.tile_number) == tile.int("tile_number"))
                })),
            _ => img.packed_bytes(blend).is_none(),
        }
    }) || ["VO", "VF", "SO", "CF", "MC"].into_iter().flat_map(|code| blend.ids(code)).any(|id| {
        id.ptr("packedfile") == 0
            && path_moves(if id.field("filepath").is_some() { id.string("filepath") } else { id.string("name") })
    }) || ["MA", "WO", "LA"].into_iter().flat_map(|code| blend.ids(code))
        .filter_map(|owner| owner.follow("nodetree"))
        .flat_map(|tree| tree.list("nodes"))
        .any(|node| {
            let ty = node.string("idname");
            if !matches!(ty, "ShaderNodeTexIES" | "ShaderNodeScript") {
                return false;
            }
            let Some(storage) = node.follow("storage").filter(|storage| storage.int("mode") == 1) else {
                return false;
            };
            let raw = storage.string("filepath");
            if ty == "ShaderNodeScript" || raw.starts_with("//") {
                return path_moves(raw);
            }
            // Unmarked IES paths resolve from the process, but must still
            // remain beneath the current document folder.
            let Some((from, to)) = &roots else { return false; };
            Path::new(raw).canonicalize().ok().filter(|path| path.is_file()).is_some_and(|path| {
                from.as_ref().is_some_and(|root| path.starts_with(root))
                    != to.as_ref().is_some_and(|root| path.starts_with(root))
            })
        }))
    {
        return true;
    }

    if source_scene(blend)
        .and_then(|scene| scene.follow("rigidbody_world"))
        .and_then(|world| world.follow("shared").and_then(|shared| shared.follow("pointcache"))
            .or_else(|| world.follow("pointcache")))
        .is_some_and(point_cache_moves)
    {
        return true;
    }

    // Modifier caches and particle systems have no Main index of their own.
    // General geometry-node programs can generate a filepath at runtime, so
    // preserve the external-read guard even when they store no literal path.
    if moved && blend.ids("PA").next().is_some() && blend.ids("OB").any(|object| {
        object.list("particlesystem").any(|system| system.follow("pointcache")
            .or_else(|| system.list("ptcaches").next()).is_some_and(point_cache_moves))
    }) {
        return true;
    }
    let dynamic_paths = moved && read_external && blend.ids("NT").any(|tree| {
        tree.list("nodes").any(|node| node.string("idname").starts_with("GeometryNodeImport"))
    });
    let disk_bake_moves = |modifier: ba_blend::Value<'_>| {
        moved && modifier.array("bakes").take(modifier.int("bakes_num").clamp(0, 100_000) as usize)
            .any(|bake| {
                let target = bake.int("bake_target");
                if !(target == 2 || target == 0 && modifier.int("bake_target") == 2)
                    || bake.follow("packed").is_some_and(|packed| packed.int("meta_files_num") > 0)
                {
                    return false;
                }
                simzone_disk_dir(modifier, bake, from).zip(simzone_disk_dir(modifier, bake, to))
                    .is_some_and(|(from, to)| from != to
                        && !from.canonicalize().ok().zip(to.canonicalize().ok())
                            .is_some_and(|(from, to)| from == to))
            })
    };
    blend.objects_with_modifiers().any(|object| {
        object.list("modifiers").any(|modifier| {
            let cache = modifier.follow("point_cache")
                .or_else(|| modifier.list("ptcaches").next())
                .or_else(|| modifier.follow("pointcache"));
            cache.is_some_and(point_cache_moves)
                || path_moves(modifier.string("filepath"))
                || path_moves(modifier.string("cachepath"))
                || modifier.follow("domain").is_some_and(|domain| path_moves(domain.string("cache_directory")))
                || modifier.ty() == "NodesModifierData" && (dynamic_paths || disk_bake_moves(modifier))
        }) || object.follow("soft").and_then(|soft| {
            soft.follow("pointcache").or_else(|| soft.list("ptcaches").next())
                .or_else(|| soft.follow("shared").and_then(|shared| shared.follow("pointcache")
                    .or_else(|| shared.list("ptcaches").next())))
        }).is_some_and(point_cache_moves)
    })
}

#[derive(Clone, Copy)]
enum PathUse {
    Evaluation,
    Polygon,
}

fn path_dependent_impl(blend: &Blend<'_>, purpose: PathUse) -> bool {
    if ["VO", "VF", "SO", "CF", "MC", "NT"].into_iter().any(|code| blend.ids(code).next().is_some())
        || match purpose {
            PathUse::Evaluation => blend.ids("IM").next().is_some(),
            // Render Result and Viewer Node are memory-only images. These
            // datablocks do not invalidate the evaluated polygon snapshot.
            PathUse::Polygon => blend.ids("IM").any(|image| {
                image.int("source") != 5 || !image.string("filepath").is_empty()
            }),
        }
        || rigid::has_world(source_scene(blend))
        || blend.ids("OB").any(|object| {
            object.ptr("constraints.first") != 0 || object.list("modifiers").any(|modifier| {
                match modifier.ty() {
                    "SubsurfModifierData" | "BevelModifierData" | "DecimateModifierData" | "EdgeSplitModifierData"
                    | "MirrorModifierData" | "SmoothModifierData" | "SolidifyModifierData" | "TriangulateModifierData"
                    | "WeightedNormalModifierData" => false,
                    "ArmatureModifierData" if !matches!(purpose, PathUse::Evaluation) => false,
                    "ArrayModifierData" | "DisplaceModifierData" | "WeldModifierData"
                        if matches!(purpose, PathUse::Polygon) => false,
                    _ => true,
                }
            })
        })
    {
        return true;
    }
    ["MA", "WO", "LA"].into_iter().flat_map(|code| blend.ids(code))
        .filter_map(|owner| owner.follow("nodetree"))
        .any(|tree| tree.list("nodes").any(|node| matches!(node.string("idname"), "ShaderNodeTexIES" | "ShaderNodeScript")))
}

fn lower(blend: &Blend<'_>, document_id: Id, namespace: Id, dir: &Path) -> Result<Scene> {
    Ok(lower_impl(blend, document_id, namespace, dir, None, None, None, false, false, None, None, None)?.scene)
}

pub(crate) type VertexGroups = (Vec<String>, Vec<Vec<(u32, f32)>>);
type GroupCapture<'a> = (&'a HashSet<u64>, &'a mut HashMap<Id, VertexGroups>);

/// The export-only evaluation can retain the final vertex-group domain for
/// selected meshes. Normal render and snapshot evaluation never retain it.
pub(crate) fn lower_for_export(
    blend: &Blend<'_>,
    dir: &Path,
    namespace: Id,
    document_id: Id,
    objects: &HashSet<u64>,
) -> Result<(Scene, HashMap<Id, VertexGroups>, Vec<String>)> {
    let mut weights = HashMap::new();
    let lowered = lower_impl(
        blend, document_id, namespace, dir, None, None, None, false, false,
        Some((objects, &mut weights)), None, None,
    )?;
    Ok((lowered.scene, weights, lowered.warnings))
}

/// Validate the geometry part of a frame seek without constructing triangles
/// or derived normals. Unknown stacks, fan/shape topology, instancing and
/// geometry consumers still use the ordinary lowering and its diagnostics.
pub(crate) fn validate_frame_skin_geometry(
    blend: &Blend<'_>, path: &Path, revision: u64, cache: &EvalCache,
) -> bool {
    if ["LI", "VO", "VF", "SO", "CF", "MC", "PA"].iter().any(|code| blend.ids(code).next().is_some())
        || rigid::has_world(source_scene(blend))
    {
        return false;
    }
    let mut skins = Vec::new();
    for object in blend.objects_with_modifiers() {
        let mut modifiers = object.list("modifiers");
        let Some(modifier) = modifiers.next() else { return false };
        let Some(mesh) = object.follow("data").filter(|mesh| mesh.ty() == "Mesh") else { return false };
        if object.int("type") != 1 || modifiers.next().is_some() || modifier.ty() != "ArmatureModifierData"
            || modifier.int("modifier.mode") & ((1 << 31) | 3) != 3
            || !modifier.follow("object").is_some_and(|arm| arm.int("type") == 25)
            || object.int("visibility_flag") & 5 == 5 || object.int("restrictflag") & 5 == 5
        {
            return false;
        }
        let count = |modern, legacy| mesh.field(modern).or_else(|| mesh.field(legacy)).map(|v| v.int(""));
        let (Some(vertices), Some(faces), Some(corners)) = (
            count("verts_num", "totvert"),
            count("faces_num", "totpoly"),
            count("corners_num", "totloop"),
        ) else { return false };
        // With valid offsets and exactly three corners per face, the skin
        // cannot affect ear clipping. It only replaces point coordinates.
        if vertices <= 0 || faces <= 0 || faces.checked_mul(3) != Some(corners) {
            return false;
        }
        skins.push((object.old(), vertices as usize));
    }
    if skins.is_empty() || blend.ids("OB").any(|object| {
        !matches!(object.int("type"), 0 | 1 | 10 | 11 | 25)
            || object.ptr("constraints.first") != 0
            || object.ptr("instance_collection") != 0
            || object.int("transflag") as i16 & eval::nonmesh::collection_geometry::OB_DUPLI != 0
            || object.ptr("particlesystem.first") != 0
            || object.int("partype") & 15 != 0
            || object.follow("pose").is_some_and(|pose|
                pose.list("chanbase").any(|channel| channel.ptr("constraints.first") != 0))
    }) || !cache.plain_render_cages_valid(blend) {
        return false;
    }
    let mut objects: Vec<_> = blend.objects().collect();
    let (frame, subframe) = scene_frame(blend);
    let frame = frame as f32 + subframe;
    let mut warnings = Vec::new();
    let actions = cache.actions(blend);
    animation::sample_with_actions(
        blend, &mut objects, frame, &mut warnings, Some((actions.actions.as_slice(), actions.stacks.as_ref())),
    );
    if !warnings.is_empty() {
        return false;
    }
    let dir = path.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let sample = rigs::evaluate_with_programs(blend, dir, path.file_stem(), &objects, frame, Some((revision, &cache.3)));
    sample.cache_warnings.is_empty() && skins.iter().all(|(old, vertices)| {
        sample.skins.get(old).is_some_and(|points| points.len() == *vertices
            && points.iter().flatten().copied().all(ba_blend::mesh::safe_local_position))
    })
}

#[allow(clippy::too_many_arguments)]
fn lower_impl(
    blend: &Blend<'_>,
    document_id: Id,
    namespace: Id,
    dir: &Path,
    source_stem: Option<&std::ffi::OsStr>,
    reuse: Option<&CachedReuse<'_>>,
    seed: Option<Scene>,
    preserve_materials: bool,
    collect_cache: bool,
    mut capture_groups: Option<GroupCapture<'_>>,
    cache: Option<(&EvalCache, Option<u64>)>,
    previous_pose: Option<&Snapshot>,
) -> Result<LoweredScene> {
    let _meshes = blend.share_meshes_with(cache.map(|(cache, _)| &cache.7));
    let rigid_playback = cache.and_then(|(cache, revision)| revision.map(|rev| (&cache.5, rev)));
    let physics_programs = cache.and_then(|(cache, revision)|
        revision.map(|rev| (rev, cache.3.physics(blend.evaluation()))));
    let owned_streams = cache.is_none().then(AuthoredStreams::default);
    let authored_streams = cache.map(|(cache, _)| &cache.9).or(owned_streams.as_ref()).unwrap();
    let cache = cache.filter(|_| !external_reads_confined());
    let geometry_cache = cache.map(|(cache, _)| &cache.1);
    #[cfg(test)]
    EVAL_COUNTS.with(|counts| counts.borrow_mut().full_lowers += 1);
    let key = |domain: &[u8], address| key(namespace, domain, address);
    let seeded = seed.is_some();
    let external_cache_inputs = CacheInputCapture::begin(collect_cache);
    let mut warnings = Vec::new();
    let mut modifier_diagnostics = HashMap::new();
    let mut modifier_warning_count = 0;
    let mut mesh_warnings = HashMap::new();
    let mut scene = match seed {
        Some(mut scene) => {
            scene.document_id = document_id;
            scene.provenance = format!("ba-blend {}", blend.header().version);
            scene.entities.clear();
            scene.meshes.clear();
            scene.cameras.clear();
            scene.lights.clear();
            scene.color.ocio_digest = NULL;
            scene.color.linear_space = scene.resources.string("scene_linear")?;
            scene.color.display = scene.resources.string("sRGB")?;
            scene.color.view = scene.resources.string("AgX")?;
            scene.color.look = NULL;
            scene.color.exposure = 0.;
            scene.color.gamma = 1.;
            scene.render.width = 1920;
            scene.render.height = 1080;
            scene.render.samples = 1;
            scene.render.seed = 0;
            scene.render.shutter = [0., 0.];
            scene.render.camera = [0; 16];
            scene.frame = 1;
            scene.subframe = 0.;
            scene.fps = [24, 1];
            scene.assets.0.retain(|_, data| {
                let data = data.as_slice();
                !is_rebuilt_asset(data) || (preserve_materials && is_material_asset(data))
            });
            scene
        }
        None => {
            let mut scene = Scene {
                document_id,
                provenance: format!("ba-blend {}", blend.header().version),
                ..Scene::default()
            };
            scene.color.view = scene.resources.string("AgX")?;
            scene
        }
    };
    if !preserve_materials {
        scene.materials.clear();
    }
    let source = source_scene(blend);
    let membership = source.and_then(members);
    let cycles_scene = source.filter(|sc| sc.string("r.engine") == "CYCLES");
    let dicing_camera = cycles_scene.map_or(0, adaptive_subd::camera);
    let mut active = 0;
    let mut world = 0;
    if let Some(sc) = source {
        scene.scene_id = key(b"SC", sc.old());
        active = render_camera_old(blend, sc, membership.as_ref());
        world = sc.ptr("world");
        if let Some(r) = sc.field("r") {
            scene.frame = r.int("cfra") as i32;
            let size = r.int("size").max(1);
            let dim = |k| (r.int(k) * size / 100).clamp(1, i64::from(u32::MAX)) as u32;
            scene.render.width = dim("xsch");
            scene.render.height = dim("ysch");
            scene.fps = render_fps(r);
        }
    }
    scene.subframe = source.map_or(0., |sc| sc.float("r.subframe"));
    let frame = scene.frame as f32 + scene.subframe;
    let world_animated = world_is_animated(blend);
    let object_count = blend.id_count("OB");
    let mut objects = Vec::with_capacity(object_count);
    objects.extend(blend.objects());
    let action_inputs = collect_cache.then(|| cache.map_or_else(
        || eval_plan::ActionInputs::read(blend), |(cache, _)| cache.8.read(blend),
    ));
    let actions = action_inputs.as_ref().map(|inputs| (inputs.actions.as_slice(), inputs.stacks.as_ref()));
    let influences = animation::sample_with_actions(blend, &mut objects, frame, &mut warnings, actions);
    eval::boolean::bind_linked_materials(blend,dir,&mut objects);
    let rigs::Sample {
        skins,
        poses,
        linked,
        cache_meshes,
        cache_warnings,
        ..
    } = rigs::evaluate_with_programs(blend, dir, source_stem, &objects, frame,
        cache.and_then(|(cache, revision)| revision.map(|rev| (rev, &cache.3))));
    warnings.extend(cache_warnings);
    // Resolve instance bindings first. Decode one source mesh at a time,
    // sharing its polygon buffers across all object material overrides.
    let mut bindings = HashMap::<u64, BTreeMap<Id, Vec<Id>>>::new();
    let cameras: HashMap<_, _> = blend.cameras().map(|c| (c.old, c)).collect();
    let lights: HashMap<_, _> = blend.lights().map(|l| (l.old, l)).collect();
    let mut camera_objects = Vec::new();
    let mut light_objects = Vec::new();
    let mut evaluated = HashMap::new();
    let mut entities = Vec::with_capacity(membership.as_ref().map_or(objects.len(), |ids| ids.len().min(objects.len())));
    let instancer_flag = if blend.evaluation() == ba_blend::scene::InstanceMode::Render { 1 << 1 } else { 1 };
    let slot_id = |material| key(b"MA", material);
    let default_slot = slot_id(0);
    for o in &objects {
        if o.old != dicing_camera && membership.as_ref().is_some_and(|ids| !ids.contains(&o.old)) {
            continue;
        }
        let id = key(b"OB", o.old);
        let mut entity = Entity::new(id);
        if !o.name.is_empty() {
            entity.name = scene.resources.string(&o.name)?;
        }
        // BSG1 transforms are evaluated world matrices; parenting remains in
        // the authoring sidecar.
        set_object_transform(&mut entity, o);
        // BKE_object_visibility: Show Instancer off hides the emitter self,
        // not the evaluated mesh it contributes to object queries.
        if o.modifiers.iter().any(|m| m.kind == "PARTICLE_SYSTEM")
            && o.duplicator_visibility_flag & instancer_flag == 0
        {
            entity.visibility = 0;
        }
        let mesh_ty = (o.ty == ObjectType::Mesh).then(|| {
            if linked.contains_key(&o.data) { Some("Mesh") } else { blend.get(o.data).map(|v| v.ty()) }
        }).flatten();
        match o.ty {
            ObjectType::Mesh if mesh_ty == Some("Mesh") => {
                let (single, many) = match o.material_slots.as_slice() {
                    [] => (Some(default_slot), &[][..]),
                    [slot] => (Some(slot_id(slot.material)), &[][..]),
                    slots => (None, slots),
                };
                let materials = || single.into_iter().chain(many.iter().map(|slot| slot_id(slot.material)));
                for slot in materials() {
                    scene
                        .materials
                        .entry(slot)
                        .or_insert_with(|| MaterialGraph::principled([0.8; 3]));
                }
                // Object-linked slots can differ for users of the same mesh.
                let mut override_slots = None;
                entity.geometry = if eval::object_geometry_binding(blend, o) {
                    let id = key(b"evaluated", o.old);
                    evaluated.insert(id, o);
                    id
                } else if o.material_slots.iter().any(|s| s.linked_to_object) {
                    let slots: Vec<_> = materials().collect();
                    let geometry = override_geometry_key(namespace, o.data, &slots);
                    override_slots = Some(slots);
                    geometry
                } else {
                    key(b"ME", o.data)
                };
                bindings.entry(o.data).or_default().entry(entity.geometry)
                    .or_insert_with(|| override_slots.unwrap_or_else(|| materials().collect()));
            }
            ObjectType::Camera if cameras.contains_key(&o.data) => {
                camera_objects.push((id, &cameras[&o.data]));
                if o.old == active || (scene.render.camera == [0; 16]
                    && membership.as_ref().is_none_or(|ids| ids.contains(&o.old)))
                {
                    scene.render.camera = id;
                }
            }
            ObjectType::Mesh if mesh_ty == Some("Curves") => {
                // `nonmesh::collect` omits empty or zero-radius Curves; surface
                // malformed or overflowing Curves data-blocks loudly instead of
                // dropping the object silently.
                ba_blend::strands::try_render_proxy(blend, o.data)
                    .with_context(|| format!("Object '{}': invalid Curves data", o.name))?;
            }
            ObjectType::Light if entity.visibility != 0 && lights.contains_key(&o.data) => {
                light_objects.push((id, &lights[&o.data]));
            }
            ObjectType::PointCloud => {
                if let Some(geometry) = pointcloud_instances::prepare_instance_cloud(
                    blend,
                    namespace,
                    &mut scene,
                    &objects,
                    membership.as_ref(),
                    &mut bindings,
                    o,
                ) {
                    entity.geometry = geometry;
                }
            }
            ObjectType::GreasePencil if o.data != 0 => {
                crate::dom::render::grease_pencil_warnings(blend, o, frame.floor() as i32, &mut warnings);
            }
            ObjectType::Surface | ObjectType::GreasePencilLegacy
                if o.data != 0 =>
            {
                warnings.push(format!("Object '{}': unsupported object type {}", o.name, o.ty.as_str()));
            }
            _ => {}
        }
        entities.push((id, entity));
    }
    scene.entities = entities.into_iter().collect();
    let unposed = solve_worlds(
        blend, dir, source_stem, &mut scene, &objects, &poses, &influences,
        &|old| key(b"OB", old), &mut warnings,
        previous_pose.or_else(|| reuse.and_then(|reuse| reuse.previous)), rigid_playback,
    );
    let worlds: HashMap<u64, Mat4> = objects
        .iter()
        .filter_map(|o| {
            scene
                .entities
                .get(&key(b"OB", o.old))
                .map(|e| (o.old, matrix(e.transform)))
        })
        .collect();
    let mut world_warnings = Vec::new();
    if !seeded || world_animated || !preserve_materials {
        if let Some(w) = blend.worlds().find(|w| w.old == world || source.is_none()) {
            background(blend, &w, frame, &mut scene, dir, &mut world_warnings)?;
        }
    } else if let Some(cached) = reuse {
        world_warnings.extend_from_slice(cached.world_warnings);
    }
    warnings.extend_from_slice(&world_warnings);
    for (id, c) in camera_objects {
        let focus = camera_focus_target(c)
            .and_then(|old| scene.entities.get(&key(b"OB", old)))
            .map(|e| matrix(e.transform));
        let mut pose = matrix(scene.entities[&id].transform);
        let mut shift = 0.;
        if id == scene.render.camera
            && source.is_some_and(|sc| sc.int("r.views_format") == 0)
            && let Some(view) = crate::dom::render::active_render_view(source)
            && let Some(data) = blend.get(c.old)
            && !spherical_stereo(data)
        {
            (pose, shift) = stereo_camera_pose(data, pose, view == "left");
            let cols = pose.to_cols_array_2d();
            if let Some(entity) = scene.entities.get_mut(&id) {
                entity.transform = std::array::from_fn(|i| cols[i % 4][i / 4]);
            }
        }
        let mut lowered = camera(id, c, pose, focus)?;
        lowered.shift_x += shift;
        scene.cameras.insert(id, lowered);
    }
    for (id, l_data) in light_objects {
        let pose = matrix(scene.entities[&id].transform);
        let l = lower_light_with_context(blend, id, l_data, pose, &mut scene, dir, &mut warnings)?;
        scene.lights.insert(id, l);
    }
    let vertex_parents = vertex_parent_objects(blend, &objects);
    let nodes_context = eval::NodesContext::new(&objects, &skins, &worlds, &poses)
        .with_vertex_parents(&vertex_parents)
        .with_cache_meshes(&cache_meshes)
        .with_simzone_dir(dir)
        .with_point_cache_stem(source_stem)
        .with_paint(frame, physics_programs);
    let recompute_axes = reuse.is_none() || !preserve_materials;
    let LoweredMaterials {
        authored: authored_materials, axes, warnings: material_warnings, canonical: canonical_materials,
    } = lower_materials(
        blend, &mut scene, dir, &worlds, &objects, frame, &key, reuse, preserve_materials,
    )?;
    warnings.extend_from_slice(&material_warnings);
    surface::settings(blend, &mut scene, dir, Some(&cache_meshes))?;
    surface::shader_hair::stage_with_proxies(blend, &mut scene, &linked)?;
    apply_light_settings(blend, &mut scene, &|old| key(b"OB", old));
    let mut materials = std::mem::take(&mut scene.materials);
    let decoded = surface::shader_attributes::stage_evaluated(
        blend,
        &mut materials,
        &authored_materials,
        &objects,
        membership.as_ref(),
        &skins,
        &nodes_context,
        &|domain, old| key(domain, old),
        &mut scene,
    );
    scene.materials = materials;
    // Shader staging can select a different UV layer or attach temporary
    // attributes without changing the authored mesh ID's revision.
    let nodes_context = nodes_context.with_geometry_cache(geometry_cache);
    for o in &objects {
        if o.ty != ObjectType::Mesh || membership.as_ref().is_some_and(|ids| !ids.contains(&o.old))
        {
            continue;
        }
        let slots: Vec<Id> = if o.material_slots.is_empty() {
            vec![key(b"MA", 0)]
        } else {
            o.material_slots
                .iter()
                .map(|slot| key(b"MA", slot.material))
                .collect()
        };
        let uses_object_info = slots.iter().any(|id| {
            scene
                .materials
                .get(id)
                .is_some_and(|m| m.nodes.values().any(|node| node.ty == "object_info"))
        });
        if uses_object_info
            && let Some(color) = object_color_property(blend.get(o.old))
            && color != [1.; 4]
            && color.iter().all(|v| v.is_finite())
        {
            let name = scene.resources.string("color")?;
            let data = scene.resources.raw(
                8,
                color.into_iter().flat_map(geometry::color_bytes).collect(),
            )?;
            let attrs = scene.resources.attributes(&mut [graph::Attribute {
                name,
                domain: 9,
                format: 8,
                semantic: 0,
                flags: 0,
                count: 1,
                data,
            }])?;
            if let Some(entity) = scene.entities.get_mut(&key(b"OB", o.old)) {
                entity.attrs = attrs;
            }
        }
    }
    let (worlds_hash, skins_hash, has_time_mods) = if collect_cache || reuse.is_some() {
        (
            hash_worlds(&worlds, &scene.entities, &objects, namespace),
            hash_skins(&skins, &poses),
            rigid::has_world(source) || scene_has_time_mods(blend, &objects, !linked.is_empty()),
        )
    } else {
        ([0; 32], [0; 32], false)
    };
    let object_index: HashMap<u64, &ba_blend::scene::Object> =
        objects.iter().map(|o| (o.old, o)).collect();
    if let Some(cache) = geometry_cache {
        cache.retain_owners(|old| object_index.contains_key(&old));
    }
    let mut eval_cages = HashMap::<u64, Arc<ParentCage>>::new();
    let mut reused_cages = HashMap::new();
    let mut hair_cages = HashMap::new();
    let mut remaining = usize::MAX;
    let mut mesh_meta: HashMap<Id, (u64, bool)> = HashMap::new();
    let mut evaluated_volumes = HashMap::new();
    let volume_frame = (scene.frame,scene.subframe.to_bits());
    let mut evaluated_hair = HashMap::new();
    let mut polygons = im::HashMap::new();
    let mut preview_topology = PreviewTopology::default();
    let mut cage_updates = Vec::new();
    let material_fps = if collect_cache || reuse.is_some() {
        material_fingerprints(blend, namespace, reuse.map(|cache| cache.material_fingerprints))
    } else {
        HashMap::new()
    };
    let mut used_meshes = HashSet::new();
    let mut reused_mesh_ids = HashSet::new();
    let linked_meshes: Vec<_> = linked.into_values().collect();
    // Later evaluations reuse most meshes. Only the first one reads them all.
    let mut decode_ahead = decode_ahead::DecodeAhead::new(blend, cache.map(|(cache, _)| cache), authored_streams, decoded,
        blend.ids("ME").filter(|_| reuse.is_none()).filter_map(|raw| {
            use decode_ahead::Need;
            let old = raw.old();
            let Some(users) = bindings.get(&old) else { return Some((old, Need::Check)) };
            let owner = |id: &Id| evaluated.get(id).copied();
            // These have their own copies and workers below.
            if blend.mesh_origin(old).is_some()
                || (users.len() == 1 && users.keys().filter_map(owner).any(is_local_subdivision))
            {
                return None;
            }
            Some((old, if raw.ptr("key") != 0 {
                Need::Cage
            } else if users.keys().any(|id| owner(id).is_some()) {
                Need::Full
            } else if users.len() == 1 {
                Need::Render(users.values().next().unwrap().clone())
            } else {
                Need::Bindings
            }))
        }));
    let mut mesh_sources = blend
        .ids("ME")
        .map(|id| (id.old(), None))
        .chain(linked_meshes.into_iter().map(|mesh| (mesh.old, Some(mesh))));
    // NODES must use the serial context that stages volume and Curves outputs.
    // Prepare independent mesh bindings in a bounded window and commit in
    // authored order so warning order and the scene-wide budget are unchanged.
    let workers = if evaluated.values().any(|owner| is_local_subdivision(owner)) {
        subdivision_workers()
    } else {
        None
    };
    let input = |mesh_old, binding_id, slots: &[Id], owner| {
        if collect_cache || reuse.is_some() {
            mesh_input_hash(
                blend, mesh_old, binding_id, slots, owner,
                &object_index, &worlds, &skins, &poses,
                |id| material_fps.get(id).map(|fingerprint| &fingerprint.geometry),
            )
        } else {
            (0, false)
        }
    };
    let cached_volume = |id: &Id, hash| {
        reuse.and_then(|cached| cached.evaluated_volumes.get(id))
            .filter(|volume| volume.reusable && volume.input_hash == hash && volume.frame == volume_frame)
    };
    let unchanged = |id: &Id, hash, sensitive: bool| {
        let cached = reuse?;
        let mesh = cached.meshes.get(id)?;
        let reusable = if cached.evaluated_volumes.contains_key(id) {
            cached_volume(id, hash).is_some()
        } else {
            !sensitive && mesh.reusable
        };
        (reusable && mesh.input_hash == hash
            && !evaluated.get(id).is_some_and(|owner| {
                let adaptive = cycles_scene.is_some()
                    && eval::adaptive_subdivision_modifier(blend, owner).is_some();
                adaptive != (mesh.mesh.author_topology != graph::NULL)
            })
            && !evaluated.get(id).is_some_and(|owner| {
                vertex_parents.contains(&owner.old) && !cached.cages.contains_key(id)
            }))
        .then_some(mesh)
    };
    let batch_size = workers.map_or(1, |pool| 2 * pool.current_num_threads());
    let mut batch = Vec::new().into_iter();
    let sources = std::iter::from_fn(|| {
        let mut next = || mesh_sources.next().map(|(old, mesh)| (old, mesh, bindings.remove(&old), None));
        let Some(workers) = workers else {
            return next();
        };
        if let Some(item) = batch.next() {
            return Some(item);
        }
        let mut window: Vec<_> = std::iter::from_fn(next).take(batch_size).collect();
        let mut subdivide = window.iter_mut().filter_map(|(old, linked, users, prepared)| {
            let (id, slots) = users.as_ref().filter(|users| users.len() == 1)?.first_key_value()?;
            let &owner = evaluated.get(id)?;
            if linked.is_some() || skins.contains_key(&owner.old)
                || !is_local_subdivision(owner)
                || !blend.get(*old).is_some_and(|raw| raw.ptr("key") == 0 && raw.ptr("id.lib") == 0)
            {
                return None;
            }
            let stamp = input(*old, *id, slots, Some(owner));
            let (_, result) = prepared.insert((stamp, None));
            unchanged(id, stamp.0, stamp.1).is_none().then_some((*old, owner, slots, result))
        });
        let prepare = |(old, owner, slots, result): (u64, &Object, &Vec<Id>, &mut Option<_>)| {
            let work = (|| {
                let mut mesh = blend.mesh(old).with_context(|| format!("mesh {old}"))?;
                let nodes = eval::NodesContext::new(&objects, &skins, &worlds, &poses)
                    .with_vertex_parents(&vertex_parents)
                    .with_simzone_dir(dir)
                    .with_point_cache_stem(source_stem)
                    .with_cache_meshes(&cache_meshes)
                    .with_paint(frame, physics_programs)
                    .with_geometry_cache(geometry_cache);
                let mut budget = usize::MAX;
                let mut cage = None;
                let mut warnings = Vec::new();
                let result = eval::lower_in_with_cage_warnings(
                    blend, &mut mesh, owner, slots, None, &mut budget,
                    &nodes, Some(&mut cage), &mut warnings,
                );
                Ok::<_, anyhow::Error>((mesh, result, cage, warnings, usize::MAX - budget))
            })();
            *result = Some(work);
        };
        if let Some(first) = subdivide.next() {
            if let Some(second) = subdivide.next() {
                let prepare = &prepare;
                workers.in_place_scope(|scope| {
                    for job in std::iter::once(second).chain(subdivide) {
                        scope.spawn(move |_| prepare(job));
                    }
                    prepare(first);
                });
            } else {
                prepare(first);
            }
        }
        batch = window.into_iter();
        batch.next()
    });
    let mut copied_meshes = CopiedMeshes::default();
    for (mesh_old, predecoded, users, prepared) in sources {
        let Some(users) = users else {
            if predecoded.is_none() && reuse.is_none() && decode_ahead.take(mesh_old).is_none() {
                blend
                    .mesh(mesh_old)
                    .with_context(|| format!("mesh {mesh_old}"))?;
            }
            continue;
        };
        let mut pending = Vec::new();
        for (id, slots) in users {
            let slots: Vec<Id> = slots;
            let binding_id = id;
            let owner = evaluated.get(&binding_id).copied();
            let (input_hash, frame_sensitive) = prepared.as_ref().map_or_else(
                || input(mesh_old, binding_id, &slots, owner),
                |(stamp, _)| *stamp,
            );
            let volume = cached_volume(&binding_id, input_hash);
            if let Some(volume) = volume.filter(|volume| volume.volume_only) {
                if let Some(entity) = scene.entities.get_mut(&key(b"OB", volume.owner)) {
                    entity.geometry = [0; 16];
                    entity.visibility = 0;
                }
                evaluated_volumes.insert(binding_id, volume.clone());
                if let Some(hair) = reuse.and_then(|cached| cached.evaluated_hair.get(&binding_id)) {
                    evaluated_hair.insert(binding_id, Arc::clone(hair));
                }
                continue;
            }
            if let Some(cached) = reuse
                && let Some(cached_mesh) = unchanged(&binding_id, input_hash, frame_sensitive)
            {
                if let Some(owner) = owner
                    && vertex_parents.contains(&owner.old)
                    && let Some(cage) = cached.cages.get(&binding_id)
                {
                    reused_cages.insert(owner.old, cage.as_ref());
                }
                scene
                    .meshes
                    .entry(binding_id)
                    .or_insert_with(|| (*cached_mesh.mesh).clone());
                if let Some(poly) = cached.polygons.get(&binding_id) {
                    polygons.insert(binding_id, Arc::clone(poly));
                }
                warnings.extend_from_slice(&cached_mesh.warnings);
                if !cached_mesh.warnings.is_empty()
                    && let Some(object) = evaluated.get(&id)
                    && eval::evaluated_geometry_cache::transform_independent(blend, object)
                {
                    modifier_diagnostics.insert(object.old, cached_mesh.warnings.clone());
                    modifier_warning_count += cached_mesh.warnings.len();
                }
                if collect_cache {
                    mesh_meta.insert(binding_id, (input_hash, true));
                    if !cached_mesh.warnings.is_empty() {
                        mesh_warnings.insert(binding_id, cached_mesh.warnings.clone());
                    }
                }
                used_meshes.insert(binding_id);
                reused_mesh_ids.insert(binding_id);
                if let Some(volume) = volume {
                    evaluated_volumes.insert(binding_id, volume.clone());
                }
                if let Some(hair) = cached.evaluated_hair.get(&binding_id) {
                    evaluated_hair.insert(binding_id, Arc::clone(hair));
                }
                continue;
            }
            pending.push((id, slots, owner, input_hash, frame_sensitive));
        }
        if predecoded.is_none() && prepared.is_none() && pending.iter().all(|row| row.2.is_none()) {
            let mut result = Ok(());
            pending.retain(|(id, slots, _, hash, frame_sensitive)| {
                if result.is_err() {
                    return true;
                }
                match copied_meshes.lower(blend, mesh_old, *id, slots, &mut scene, &axes, &mut polygons) {
                    Ok(true) => {
                        if collect_cache {
                            mesh_meta.insert(*id, (*hash, !frame_sensitive));
                        }
                        used_meshes.insert(*id);
                        false
                    }
                    Ok(false) => true,
                    Err(error) => {
                        result = Err(error);
                        true
                    }
                }
            });
            result?;
        }
        if pending.is_empty() {
            continue;
        }
        #[cfg(test)]
        EVAL_COUNTS.with(|counts| counts.borrow_mut().mesh_lowers += 1);
        let mut lowered_ahead = None;
        let (mut mesh, mut prepared) = if let Some((_, Some(work))) = prepared {
            let (mesh, result, cage, warnings, cost) = work?;
            (mesh, Some((result, cage, warnings, cost)))
        } else if predecoded.is_none() && let Some(ready) = decode_ahead.take(mesh_old) {
            lowered_ahead = ready.lowered;
            (Arc::unwrap_or_clone(ready.mesh), None)
        } else {
            (match predecoded {
                Some(mesh) => mesh,
                None => {
                    let context = || format!("mesh {mesh_old}");
                    if let Some(cache) = cache.filter(|_| {
                        blend.get(mesh_old).is_some_and(|v| v.ptr("key") != 0)
                    }) {
                        Arc::unwrap_or_clone(cache.0.authored_cage(blend, mesh_old).with_context(context)?)
                    } else if pending.iter().all(|row| row.2.is_none()) {
                        blend.mesh_for_render(mesh_old).with_context(context)?
                    } else {
                        blend.mesh(mesh_old).with_context(context)?
                    }
                }
            }, None)
        };
        let mut shape_keys = None;
        if blend.get(mesh.old).is_some_and(|v| v.ptr("key") != 0)
            && pending.iter().any(|(_, _, owner, _, _)| !owner.is_some_and(|o| skins.contains_key(&o.old)))
        {
            let has_locked = pending.iter().any(|(_, _, owner, _, _)| {
                owner.is_some_and(|o| !skins.contains_key(&o.old) && shapes::locked_key(blend, o.old).is_some())
            });
            let blended = if has_locked {
                None
            } else {
                cache.and_then(|cache| cache.0.2.shape_positions(blend, &mesh, None, frame, &mut warnings))
            };
            let positions = if let Some(blended) = blended {
                Some(blended)
            } else {
                match shapes::mesh_keys(blend, &mesh) {
                    Ok(keys) => shape_keys = keys,
                    Err(error) => warnings.push(format!("Mesh '{}': shape keys failed: {error}", mesh.name)),
                }
                shape_keys.as_ref().filter(|_| pending.iter().any(|(_, _, owner, _, _)| {
                    !owner.is_some_and(|o| skins.contains_key(&o.old) || shapes::locked_key(blend, o.old).is_some())
                })).map(|keys| shapes::positions_with_keys(blend, keys, &mesh, frame, &mut warnings))
            };
            if let Some(positions) = positions {
                match positions {
                    Ok(positions) => {
                        mesh.positions = positions.into();
                        mesh.normals.clear();
                        if mesh.custom_normals.is_some() {
                            blend.refresh_deformed_custom_normals(&mut mesh)?;
                        }
                    }
                    Err(error) => {
                        warnings.push(format!("Mesh '{}': shape keys failed: {error}", mesh.name))
                    }
                }
            }
        }
        let mut pending = pending.into_iter();
        while let Some((mut id, slots, owner, input_hash, frame_sensitive)) = pending.next() {
            let locked = owner
                .filter(|o| !skins.contains_key(&o.old))
                .and_then(|o| shapes::locked_key(blend, o.old))
                .and_then(|i| shapes::locked_positions(shape_keys.as_ref()?, i, &mesh))
                .map(std::borrow::Cow::into_owned);
            let has_snapshot = locked.is_some();
            let mut cage_input = eval::MeshPositions::new(&mut mesh, locked);
            let mesh = cage_input.mesh();
            let source_vertices = mesh.positions.len();
            let binding_id = id;
            let mut eval_cage = None;
            let mut cacheable = true;
            let mut lowered_result = None;
            let mut subdivision = None;
            let first_warning = warnings.len();
            if let Some(owner_object) = evaluated.get(&id) {
                if cycles_scene.is_some() && eval::adaptive_subdivision_modifier(blend, owner_object).is_some() {
                    // The triangulated mesh is still used by baking, non-Cycles
                    // renderers, and CPU picking. Cycles renders this cage.
                    let mut cage_budget = remaining;
                    subdivision = eval::adaptive_subdivision_cage(
                        blend, mesh, owner_object, &slots, skins.get(&owner_object.old).cloned(),
                        &mut cage_budget, &nodes_context,
                    ).with_context(|| format!("Object '{}': adaptive subdivision cage", owner_object.name))?;
                }
                let result = if let Some((result, cage, diagnostics, cost)) = prepared.take()
                    && let Some(budget) = remaining.checked_sub(cost)
                {
                    remaining = budget;
                    eval_cage = cage;
                    warnings.extend(diagnostics);
                    result
                } else {
                    eval::lower_in_with_cage_warnings(
                        blend,
                        mesh,
                        owner_object,
                        &slots,
                        skins.get(&owner_object.old).cloned(),
                        &mut remaining,
                        &nodes_context,
                        Some(&mut eval_cage),
                        &mut warnings,
                    )
                };
                match result {
                    Ok(mut result) => {
                        // Point components are staged separately below; a reused
                        // mesh binding alone cannot restore that component.
                        let points = nodes_context.point_outputs.borrow();
                        let points = points.get(&owner_object.old);
                        cacheable &= points.is_none();
                        if let Some(hair) = nodes_context.curve_outputs.borrow_mut().remove(&owner_object.old) {
                            if let Some(material) = hair.material {
                                let material = key(b"MA", material);
                                if scene.materials.contains_key(&material) {
                                    Arc::make_mut(&mut result).slots = vec![material];
                                }
                            }
                            evaluated_hair.insert(binding_id, Arc::new(hair));
                        }
                        if vertex_parents.contains(&owner_object.old)
                            && let Some(cage) = &eval_cage
                        {
                            eval_cages.insert(owner_object.old, Arc::new(ParentCage::new(cage)));
                        }
                        let volume_only = result.indices.is_empty()
                            && blend.evaluation() == ba_blend::scene::InstanceMode::Render
                            && !owner_object.modifiers.iter().any(|m|m.kind=="PARTICLE_SYSTEM");
                        if let Some(rows) = nodes_context.volume_outputs.borrow_mut().remove(&owner_object.old) {
                            evaluated_volumes.insert(binding_id,surface::volume_grid::CachedVolumes {
                                owner:owner_object.old,input_hash,frame:volume_frame,volume_only,
                                reusable:cacheable && warnings.len()==first_warning,
                                rows:rows.into(),
                            });
                        }
                        if result.indices.is_empty()
                            && blend.evaluation() == ba_blend::scene::InstanceMode::Render
                        {
                            let particles = owner_object
                                .modifiers
                                .iter()
                                .any(|m| m.kind == "PARTICLE_SYSTEM");
                            if let Some(ent) = scene.entities.get_mut(&key(b"OB", owner_object.old))
                            {
                                // A Gaussian sidecar uses this object's transform and ray mask.
                                if points.is_none_or(|points| points.splat.is_none()) {
                                    ent.visibility = 0;
                                }
                                if !particles {
                                    ent.geometry = [0; 16];
                                }
                            }
                            if !particles {
                                continue;
                            }
                        }
                        lowered_result = Some(result);
                    }
                    Err(error) => warnings.push(format!(
                        "Object '{}': modifier stack failed: {error:#}",
                        owner_object.name
                    )),
                }
                if warnings.len() != first_warning
                    && eval::evaluated_geometry_cache::transform_independent(blend, owner_object)
                {
                    modifier_diagnostics.insert(owner_object.old, warnings[first_warning..].to_vec());
                    modifier_warning_count += warnings.len() - first_warning;
                }
            }
            let mut authored_polygon = None;
            let mut lowered = if let Some(result) = lowered_result {
                Arc::unwrap_or_clone(result)
            } else {
                // Reuse the original geometry when an unsupported stack
                // cannot produce a complete result for this instance.
                if !has_snapshot
                    && let Some(owner_object) = evaluated.get(&id)
                    && !owner_object
                        .material_slots
                        .iter()
                        .any(|s| s.linked_to_object)
                {
                    id = key(b"ME", mesh.old);
                    cacheable = false;
                    scene
                        .entities
                        .get_mut(&key(b"OB", owner_object.old))
                        .context("missing mesh user")?
                        .geometry = id;
                }
                if used_meshes.contains(&id) {
                    continue;
                }
                let lowered = if mesh.colors.is_empty()
                    && let Some((mut output, polygon)) = lowered_ahead.take()
                {
                    output.slots = slots;
                    Ok((output, polygon))
                } else if pending.len() == 0 && mesh.colors.is_empty()
                    && !AuthoredStreams::can_cache(mesh)
                {
                    geometry::lower_moving_positions(mesh, slots).map(|output| (output, None))
                } else {
                    authored_streams.lower(mesh, slots)
                };
                let (output, polygon) = lowered.with_context(|| format!("mesh {}", mesh.name))?;
                authored_polygon = polygon;
                output
            };
            if let Some((cage, modifier)) = subdivision {
                let settings = blend.get(modifier).context("missing adaptive subdivision modifier")?;
                lowered.author_topology = adaptive_subd::stage_cage(
                    blend, &mut scene, &cage, settings, &lowered.slots,
                )?;
            }
            ensure_material_uv(&mut lowered, &scene);
            if let Some((objects, weights)) = &mut capture_groups
                && let Some(owner) = owner
                && objects.contains(&owner.old)
                && let Some(cage) = eval_cage.as_mut()
                && cage.positions == lowered.positions
                && cage.weights.len() == lowered.positions.len()
            {
                let cage = Arc::make_mut(cage);
                weights.insert(
                    key(b"OB", owner.old),
                    (std::mem::take(&mut cage.vertex_groups), cage.weights.to_rows()),
                );
            }
            generated::project(&mut lowered, &axes);
            let color_source = eval_cage.as_deref().unwrap_or(&mesh);
            let vertices = eval_cage.as_ref().map_or(source_vertices, |cage| cage.positions.len());
            geometry::island_attribute(&color_source.edges, vertices, &mut lowered, &scene.materials, &mut scene.resources)?;
            if !color_source.colors.is_empty() {
                let default_color = blend.get(mesh.old).and_then(|raw| {
                    let render = raw.string("default_color_attribute");
                    if !render.is_empty() {
                        return Some(render);
                    }
                    let active = raw.string("active_color_attribute");
                    (!active.is_empty()).then_some(active)
                });
                geometry::colors_with_default(
                    color_source,
                    default_color,
                    geometry::workbench_active_color(blend.get(mesh.old)),
                    &mut lowered,
                    &scene.materials,
                    &mut scene.resources,
                )?;
            }
            if collect_cache {
                let (hash, reusable) = if id == binding_id {
                    (input_hash, cacheable && !frame_sensitive)
                } else {
                    (0, false)
                };
                mesh_meta.insert(id, (hash, reusable));
                if reusable && warnings.len() != first_warning {
                    mesh_warnings.insert(id, warnings[first_warning..].to_vec());
                }
                if reusable && owner.is_some() {
                    let positions = owner.and_then(|owner| eval_cages.get(&owner.old)).cloned();
                    cage_updates.push((binding_id, positions));
                }
            }
            eval::particle_hair::retain_emitter_cage(
                blend, owner, eval_cage.clone(), warnings.len() == first_warning, &mut hair_cages,
            );
            let polygon = if let Some(cage) = eval_cage {
                (cage.positions.len() == lowered.positions.len() && cage.face_offsets.len() >= 2)
                    .then(|| preview_topology.lower(&cage))
            } else {
                authored_polygon.or_else(|| {
                    (source_vertices == lowered.positions.len() && mesh.face_offsets.len() >= 2)
                        .then(|| Arc::new(PreviewPolygons::from_mesh(mesh, source_vertices)))
                })
            };
            if let Some(polygon) = polygon {
                polygons.insert(id, polygon);
            }
            scene.meshes.insert(id, lowered);
            used_meshes.insert(id);
        }
    }
    ensure!(bindings.is_empty(), "unresolved mesh bindings");
    scene.meshes.retain(|id, _| used_meshes.contains(id));
    scene.render.options = graph::NULL;
    if let Some(source) = cycles_scene
        && scene.meshes.values().any(|mesh| mesh.author_topology != graph::NULL)
    {
        let id = key(b"OB", dicing_camera);
        let camera = if scene.cameras.contains_key(&id) { id } else { [0; 16] };
        adaptive_subd::stage_settings(
            &mut scene, source, camera, blend.evaluation() == ba_blend::scene::InstanceMode::Viewport,
        )?;
    }
    let mut base_parent_points = HashMap::new();
    for o in &objects {
        let Some(raw) = blend.get(o.old) else {
            continue;
        };
        let partype = raw.int("partype") & 15;
        if !matches!(partype, 5 | 6) {
            continue;
        }
        let parent = raw.ptr("parent");
        let cage = eval_cages.get(&parent).map(Arc::as_ref)
            .or_else(|| reused_cages.get(&parent).copied());
        let source = cage.map(|cage| cage.points.as_slice())
            .or_else(|| skins.get(&parent).map(graph::MeshArray::as_slice))
            .or_else(|| {
                let points = base_parent_points.entry(parent).or_insert_with(|| {
                    let object = blend.get(parent)?;
                    if object.int("type") == 1 {
                        blend.mesh(object.ptr("data")).ok().map(|mesh| mesh.positions)
                    } else {
                        nonmesh_vertex_parent_points(object).map(Into::into)
                    }
                });
                points.as_deref()
            });
        let Some(verts) = source else { continue };
        let Some(&par_world) = worlds.get(&parent) else {
            continue;
        };
        if let Some(solved) = vertex_parent_world(blend, raw, frame, par_world, cage, verts)
            && let Some(ent) = scene.entities.get_mut(&key(b"OB", o.old))
        {
            let cols = solved.to_cols_array_2d();
            ent.transform = std::array::from_fn(|i| cols[i % 4][i / 4]);
        }
    }
    surface::volume_grid::stage_cached(&mut scene,blend,&object_index,&evaluated_volumes,&key)?;
    if blend.evaluation() == ba_blend::scene::InstanceMode::Render {
        let mut evaluated_points = nodes_context.point_outputs.borrow_mut();
        for object in &objects {
            let id = key(b"OB", object.old);
            let Some(entity) = scene.entities.get(&id) else { continue; };
            let Some(points) = evaluated_points.remove(&object.old) else { continue; };
            let visibility = 0x80 | visibility(object) as u8;
            if visibility == 0x80 || points.positions.is_empty() { continue; }
            if let Some(attrs) = points.splat {
                let material = points.material.filter(|&old| old != 0)
                    .map_or([0; 16], |old| key(b"MA", old));
                pointcloud_instances::stage_splat(&mut scene, id, material, &points.positions, &attrs);
                continue;
            }
            let material = points.material.map(|old| key(b"MA", old))
                .filter(|id| scene.materials.contains_key(id))
                .or_else(|| scene.meshes.get(&entity.geometry)?.slots.first().copied())
                .unwrap_or_else(|| {
                    let id = key(b"MA", 0);
                    scene.materials.entry(id).or_insert_with(|| MaterialGraph::principled([0.8; 3]));
                    id
                });
            eval::particle_points::stage_cloud(
                &mut scene, id, material, visibility, false, points.positions.len(),
                points.positions.into_iter().zip(points.radii),
                points.velocity.map(Vec::into_iter),
            )?;
        }
    }
    let mut dupli_order: HashMap<u64, Vec<Id>> = HashMap::new();
    eval::particle_instances(
        blend,
        dir,
        &mut scene,
        &key,
        &objects,
        &mut remaining,
        &mut dupli_order,
        &nodes_context,
        &mut warnings,
    )?;
    eval::nonmesh::render_instances_ordered(
        blend,
        dir,
        &mut scene,
        namespace,
        |old| !unposed.contains(&old),
        &mut dupli_order,
    )?;
    eval::particle_hair::stage(
        blend,
        &mut scene,
        &objects,
        namespace,
        frame,
        &mut remaining,
        &nodes_context,
        &hair_cages,
        &mut warnings,
    )?;
    pointcloud_instances::stage(blend, namespace, &mut scene, &objects)?;
    attach_object_attributes(blend, &mut scene, &objects, namespace, &dupli_order)?;
    surface::shader_hair::stage_attributes(blend,&mut scene,&objects,&|old|key(b"OB",old),&evaluated_hair)?;
    if blend.evaluation() == ba_blend::scene::InstanceMode::Render {
        let (_, mut base_order) = render_base_order(source);
        let mut seen_ob = std::collections::HashSet::new();
        let base_order_set: HashSet<u64> = base_order.iter().copied().collect();
        for o in &objects {
            if !base_order_set.contains(&o.old) {
                base_order.push(o.old);
            }
        }
        let mut ordered_ids = Vec::new();
        let mut seen_id = std::collections::HashSet::new();
        for ob_old in base_order {
            if !seen_ob.insert(ob_old) {
                continue;
            }
            let ob_id = key(b"OB", ob_old);
            if (scene.entities.contains_key(&ob_id) || scene.lights.contains_key(&ob_id))
                && seen_id.insert(ob_id)
            {
                ordered_ids.push(ob_id);
            }
            if let Some(duplis) = dupli_order.remove(&ob_old) {
                for did in duplis {
                    if seen_id.insert(did) {
                        ordered_ids.push(did);
                    }
                }
            }
        }
        if let Some((id, bytes)) = render_order_asset(&ordered_ids) {
            scene.assets.0.entry(id).or_insert(bytes.into());
        }
    }
    polygons.retain(|id, _| used_meshes.contains(id));
    let plan = action_inputs.map(|inputs| eval_plan::DependencyPlan::analyze(
        blend, &objects, &worlds, &scene, &authored_materials, membership, namespace, inputs,
    ));
    Ok(LoweredScene {
        scene,
        skins_hash,
        worlds_hash,
        has_time_mods,
        external_cache_inputs: external_cache_inputs.finish(),
        mesh_meta,
        material_fingerprints: material_fps,
        evaluated_volumes,
        evaluated_hair,
        mesh_warnings,
        shared_meshes: copied_meshes.shared,
        world_warnings,
        material_warnings,
        canonical_materials,
        polygons,
        cage_updates,
        axes: recompute_axes.then_some(axes),
        plan,
        reused_mesh_ids,
        modifier_diagnostics: (modifier_warning_count != 0 && modifier_warning_count == warnings.len())
            .then_some(modifier_diagnostics),
        warnings: unique_warnings(warnings),
    })
}

fn unique_warnings(mut warnings: Vec<String>) -> Vec<String> {
    let mut next = 0;
    while next < warnings.len() {
        if warnings[..next].contains(&warnings[next]) {
            warnings.remove(next);
        } else {
            next += 1;
        }
    }
    warnings
}

fn lower_cached_snapshot(
    blend: &Blend<'_>,
    document_id: Id,
    namespace: Id,
    dir: &Path,
    source_stem: Option<&std::ffi::OsStr>,
    cache: Option<&EvalCache>,
    authored_rev: Option<u64>,
    authored_inputs: bool,
    previous_pose: Option<&Snapshot>,
) -> Result<(Arc<Snapshot>, Vec<String>, PreviewPolygonMap)> {
    let confined = external_reads_confined();
    let Some(runtime) = cache.filter(|_| !confined) else {
        // Resolve external reads in this scope; the physics histories check their
        // own inputs against it. Previous matrices may still break pose cycles.
        let mut lowered = lower_impl(blend, document_id, namespace, dir, source_stem, None, None, false, false,
            None, cache.map(|c| (c, authored_rev.filter(|_| authored_inputs))), previous_pose)?;
        stage_canonical_materials(&mut lowered.scene, &lowered.canonical_materials)?;
        let snapshot = lowered.scene.build()?;
        // The Cycles OSL runtime can open includes and texture paths in the
        // worker. Only scripts lowered to the native data-only graph are safe.
        anyhow::ensure!(!confined || !snapshot.slabs().any(|s| s.bytes().starts_with(osl::BAOSL_MAGIC)),
            "the Cycles OSL runtime cannot resolve inputs through the script file jail");
        return Ok((Arc::new(snapshot), lowered.warnings, Arc::new(lowered.polygons)));
    };
    let cache = runtime;
    let evaluation = blend.evaluation();
    let (frame_bits, subframe_bits) = frame_bits(blend);
    let revision = authored_rev.filter(|_| authored_inputs);
    let mut guard = cache.0.lock().unwrap_or_else(|error| error.into_inner());

    // Ultra-fast incremental frame-only path when `authored_rev` matches:
    // zero full-file hashing, zero static-object decoding, zero static-mesh cloning/hashing.
    if authored_rev.is_some()
        && crate::dom::render::active_render_view(source_scene(blend)).is_none()
        && let Some(cached) = guard.last.as_mut().and_then(Arc::get_mut)
        && cached.authored_rev == authored_rev
        && cached.dir.as_path() == dir
        && cached.source_stem.as_deref() == source_stem
        && cached.namespace == namespace
        && cached.document_id == document_id
        && cached.evaluation == evaluation
        && cached.external_cache_inputs.unchanged()
    {
        let same_frame = cached.frame_bits == frame_bits && cached.subframe_bits == subframe_bits;
        if same_frame
            && let Some(snap) = cached.snapshot.as_ref()
            && eval_plan::camera_and_cycles_unchanged(blend, namespace, cached)
        {
            let snap = Arc::clone(snap);
            let warnings = cached.warnings.clone();
            let polygons = Arc::clone(&cached.polygons);
            guard.hits += 1;
            return Ok((snap, warnings, polygons));
        }
        let external_cache_inputs = CacheInputCapture::begin(true);
        let programs = authored_rev.filter(|_| authored_inputs).map(|rev| (rev, &cache.3));
        if let Some((snap, warnings, polygons)) =
            eval_plan::lower_frame_incremental(blend, dir, namespace, document_id, cached, &cache.1, programs, None)?
        {
            if !same_frame {
                cached.external_cache_inputs = external_cache_inputs.finish();
            }
            guard.hits += 1;
            return Ok((snap, warnings, polygons));
        }
    }

    let hash_phase = crate::dom::modal_phase("authored-hashes");
    let hashes = eval_plan::BlendHashes::compute(blend, &mut guard.owner_hashes);
    drop(hash_phase);
    let non_scene = hashes.non_scene;
    let geometry_assets = hashes.geometry_assets;
    let materials = hashes.materials;
    let world = hashes.world;
    let world_animated = world_is_animated(blend);
    let scene_struct = hashes.scene_struct;

    let identity_matches = |last: &CachedLower| {
        last.scene_struct_hash == scene_struct
            && last.dir.as_path() == dir
            && last.source_stem.as_deref() == source_stem
            && last.namespace == namespace
            && last.document_id == document_id
            && last.evaluation == evaluation
    };
    let same_inputs = guard.last.as_ref().is_some_and(|last| last.external_cache_inputs.unchanged());
    let exact = same_inputs && guard
        .last
        .as_ref()
        .is_some_and(|last| identity_matches(last) && last.non_scene_hash == Some(non_scene));
    let reusable = !exact && same_inputs
        && guard.last.as_ref().is_some_and(|last| {
            identity_matches(last)
                && last.geometry_assets_hash == geometry_assets
                && (last.world_hash == world || world_animated)
        });
    if !exact && !reusable {
        let previous = guard.last.clone();
        let prev_snapshot = previous.as_ref().and_then(|p| p.snapshot.clone());
        let lowered = match previous.as_deref() {
            Some(last)
                if same_inputs && last.namespace == namespace
                    && last.document_id == document_id
                    && last.dir.as_path() == dir
                    && last.evaluation == evaluation =>
            {
                let reuse = CachedReuse {
                    previous: prev_snapshot.as_deref(),
                    meshes: &last.meshes,
                    material_fingerprints: &last.material_fingerprints,
                    evaluated_volumes: &last.evaluated_volumes,
                    evaluated_hair: &last.evaluated_hair,
                    polygons: &last.polygons,
                    cages: &last.cages,
                    axes: &last.axes,
                    world_warnings: &last.world_warnings,
                    material_warnings: &last.material_warnings,
                    canonical_material: last.canonical_materials.first()
                        .and_then(|id| last.base_scene.materials.get(id)),
                };
                lower_impl(
                    blend,
                    document_id,
                    namespace,
                    dir,
                    source_stem,
                    Some(&reuse),
                    None,
                    false,
                    true,
                    None,
                    Some((cache, revision)),
                    previous_pose,
                )?
            }
            _ => lower_impl(blend, document_id, namespace, dir, source_stem, None, None, false, true, None, Some((cache, revision)), previous_pose)?,
        };
        drop(previous);
        guard.last = None;
        let reused_mesh_ids = lowered.reused_mesh_ids.clone();
        let cached = CachedLower::from_lowered(
            lowered,
            authored_rev,
            None,
            non_scene,
            geometry_assets,
            materials,
            world,
            scene_struct,
            dir,
            source_stem,
            namespace,
            document_id,
            frame_bits,
            subframe_bits,
            evaluation,
        );
        let warnings = cached.warnings.clone();
        let polygons = Arc::clone(&cached.polygons);
        let snap = cached.build_snapshot(
            cached.base_scene.clone(),
            prev_snapshot.as_deref().filter(|_| !reused_mesh_ids.is_empty()),
            |id| reused_mesh_ids.contains(id),
        )?;
        let mut cached = cached;
        cached.snapshot = Some(Arc::clone(&snap));
        guard.last = Some(Arc::new(cached));
        guard.misses += 1;
        return Ok((snap, warnings, polygons));
    }
    if exact {
        let last = Arc::clone(guard.last.as_ref().unwrap());
        let prev_snap = last.snapshot.clone();
        if last.frame_bits == frame_bits && last.subframe_bits == subframe_bits {
            let refreshed = refresh_scene(
                blend,
                &last.base_scene,
                dir,
                namespace,
                document_id,
                false,
            )?;
            let warnings = last.warnings.clone();
            let polygons = Arc::clone(&last.polygons);
            let snap = last.build_snapshot(refreshed, prev_snap.as_deref(), |_| true)?;
            drop(last);
            if let Some(cached) = guard.last.as_mut().and_then(Arc::get_mut) {
                cached.authored_rev = authored_rev;
                cached.snapshot = Some(Arc::clone(&snap));
            }
            guard.hits += 1;
            return Ok((snap, warnings, polygons));
        }
        if !last.has_time_mods && last.pose_hashes_valid && last.warnings.is_empty() {
            let (frame, subframe) = scene_frame(blend);
            let (worlds_hash, skins_hash, linked) =
                scene_pose(blend, dir, namespace, frame as f32 + subframe);
            if worlds_hash == last.worlds_hash && skins_hash == last.skins_hash && !linked {
                let refreshed = refresh_scene(
                    blend,
                    &last.base_scene,
                    dir,
                    namespace,
                    document_id,
                    true,
                )?;
                let warnings = last.warnings.clone();
                let polygons = Arc::clone(&last.polygons);
                let snap = last.build_snapshot(refreshed.clone(), prev_snap.as_deref(), |_| true)?;
                drop(last);
                if let Some(cached) = guard.last.as_mut().and_then(Arc::get_mut) {
                    cached.authored_rev = authored_rev;
                    cached.snapshot = Some(Arc::clone(&snap));
                    cached.frame_bits = frame_bits;
                    cached.subframe_bits = subframe_bits;
                    cached.base_scene.document_id = refreshed.document_id;
                    cached.base_scene.scene_id = refreshed.scene_id;
                    cached.base_scene.frame = refreshed.frame;
                    cached.base_scene.subframe = refreshed.subframe;
                    cached.base_scene.fps = refreshed.fps;
                    cached.base_scene.render = refreshed.render.clone();
                    cached.base_scene.color = refreshed.color.clone();
                    cached.base_scene.provenance = refreshed.provenance.clone();
                    cached
                        .base_scene
                        .assets
                        .0
                        .retain(|_, data| !is_refresh_settings_asset(data));
                    for (id, data) in &refreshed.assets.0 {
                        if is_refresh_settings_asset(data.as_slice()) {
                            cached.base_scene.assets.0.insert(*id, data.clone());
                        }
                    }
                }
                guard.hits += 1;
                return Ok((snap, warnings, polygons));
            }
        }
        drop(last);
    }
    let lower_phase = crate::dom::modal_phase("lower-scene");
    let preserve_materials = materials_frame_stable(blend)
        && guard
            .last
            .as_ref()
            .is_some_and(|last| last.materials_hash == Some(materials));
    let prev_snapshot = guard.last.as_ref().and_then(|l| l.snapshot.clone());
    let result = {
        let cached = guard
            .last
            .as_mut()
            .and_then(Arc::get_mut)
            .expect("unique cache entry");
        let seed = std::mem::take(&mut cached.base_scene);
        let reuse = CachedReuse {
            previous: prev_snapshot.as_deref(),
            meshes: &cached.meshes,
            material_fingerprints: &cached.material_fingerprints,
            evaluated_volumes: &cached.evaluated_volumes,
            evaluated_hair: &cached.evaluated_hair,
            polygons: &cached.polygons,
            cages: &cached.cages,
            axes: &cached.axes,
            world_warnings: &cached.world_warnings,
            material_warnings: &cached.material_warnings,
            canonical_material: None,
        };
        lower_impl(
            blend,
            document_id,
            namespace,
            dir,
            source_stem,
            Some(&reuse),
            Some(seed),
            preserve_materials,
            true,
            None,
            Some((cache, revision)),
            previous_pose,
        )
    };
    drop(lower_phase);
    let mut lowered = match result {
        Ok(lowered) => lowered,
        Err(error) => {
            guard.last = None;
            return Err(error);
        }
    };
    let warnings = std::mem::take(&mut lowered.warnings);
    let reused_mesh_ids = std::mem::take(&mut lowered.reused_mesh_ids);
    let cached = guard
        .last
        .as_mut()
        .and_then(Arc::get_mut)
        .expect("unique cache entry");
    cached.meshes = cache_meshes(
        std::mem::take(&mut lowered.scene.meshes), &lowered.shared_meshes,
        &lowered.mesh_meta, std::mem::take(&mut lowered.mesh_warnings),
    );
    cached.material_fingerprints = lowered.material_fingerprints;
    cached.evaluated_volumes = lowered.evaluated_volumes;
    cached.evaluated_hair = lowered.evaluated_hair;
    cached.base_scene = lowered.scene;
    cached.base_scene.meshes.clear();
    cached.authored_rev = authored_rev;
    cached.plan = lowered.plan;
    cached.non_scene_hash = Some(non_scene);
    cached.geometry_assets_hash = geometry_assets;
    cached.materials_hash = Some(materials);
    cached.world_hash = world;
    cached.scene_struct_hash = scene_struct;
    cached.frame_bits = frame_bits;
    cached.subframe_bits = subframe_bits;
    cached.skins_hash = lowered.skins_hash;
    cached.worlds_hash = lowered.worlds_hash;
    cached.pose_hashes_valid = true;
    cached.has_time_mods = lowered.has_time_mods;
    cached.external_cache_inputs = lowered.external_cache_inputs;
    cached.warnings = warnings.clone();
    cached.modifier_diagnostics = lowered.modifier_diagnostics;
    cached.world_warnings = lowered.world_warnings;
    cached.material_warnings = lowered.material_warnings;
    cached.canonical_materials = lowered.canonical_materials;
    for (id, cage) in lowered.cage_updates {
        match cage {
            Some(cage) => {
                cached.cages.insert(id, cage);
            }
            None => {
                cached.cages.remove(&id);
            }
        }
    }
    cached.cages.retain(|id, _| cached.meshes.contains_key(id));
    lowered.polygons.retain(|id, _| cached.meshes.contains_key(id));
    cached.polygons = Arc::new(lowered.polygons);
    if let Some(axes) = lowered.axes {
        cached.axes = axes;
    }
    let _phase = crate::dom::modal_phase("snapshot");
    let snap = cached.build_snapshot(
        cached.base_scene.clone(),
        prev_snapshot.as_deref().filter(|_| !reused_mesh_ids.is_empty()),
        |id| reused_mesh_ids.contains(id),
    )?;
    cached.snapshot = Some(Arc::clone(&snap));
    let polygons = Arc::clone(&cached.polygons);
    guard.hits += 1;
    Ok((snap, warnings, polygons))
}

pub fn lower_existing_blend_cached(
    blend: &Blend<'_>,
    dir: &Path,
    namespace: Id,
    document_id: Id,
    cache: Option<&EvalCache>,
) -> Result<(Arc<Snapshot>, Vec<String>)> {
    let (snap, warnings, _polygons) =
        lower_cached_snapshot(blend, document_id, namespace, dir, None, cache, None, false, None)?;
    Ok((snap, warnings))
}

pub(crate) fn lower_existing_blend_cached_with_polygons_rev(
    blend: &Blend<'_>,
    dir: &Path,
    source_stem: Option<&std::ffi::OsStr>,
    namespace: Id,
    document_id: Id,
    cache: Option<&EvalCache>,
    authored_rev: Option<u64>,
    previous_pose: Option<&Snapshot>,
) -> Result<(Arc<Snapshot>, Vec<String>, PreviewPolygonMap)> {
    lower_cached_snapshot(blend, document_id, namespace, dir, source_stem, cache, authored_rev, true, previous_pose)
}

#[allow(dead_code)]
pub(crate) fn lower_existing_blend_cached_with_polygons(
    blend: &Blend<'_>,
    dir: &Path,
    namespace: Id,
    document_id: Id,
    cache: Option<&EvalCache>,
) -> Result<(Arc<Snapshot>, Vec<String>, PreviewPolygonMap)> {
    lower_cached_snapshot(blend, document_id, namespace, dir, None, cache, None, false, None)
}

pub fn load_blend_bytes_cached(
    bytes: &[u8],
    dir: &Path,
    namespace: Option<Id>,
    document_id: Option<Id>,
    cache: Option<&EvalCache>,
) -> Result<LoadedBlend> {
    let blend = Blend::from_reader(bytes, usize::MAX)?;
    load_blend_cached_rev(blend, dir, None, namespace, document_id, cache, None, true)
}

pub(crate) fn load_blend_cached_rev(
    blend: Blend<'static>,
    dir: &Path,
    source_stem: Option<&std::ffi::OsStr>,
    namespace: Option<Id>,
    document_id: Option<Id>,
    cache: Option<&EvalCache>,
    authored_rev: Option<u64>,
    authored_inputs: bool,
) -> Result<LoadedBlend> {
    let (namespace, document_id) = derive_identity(&blend, namespace, document_id);
    let (original, warnings, polygons) = lower_cached_snapshot(
        &blend, document_id, namespace, dir, source_stem, cache, authored_rev, authored_inputs, None,
    )?;
    let revision = original.revision();
    Ok(LoadedBlend {
        revision,
        sidecar: BlendSidecar {
            blend: Arc::new(blend),
            identity: BlendIdentity::Ready(namespace, document_id),
            original,
            warnings,
            polygons,
        },
    })
}

/// Pass `None` to construct a fresh 5.3 file. Edits to a supplied sidecar
/// are staged on a copy and installed by rename only after encoding succeeds.
pub fn save_store_to_blend<'a>(
    store: &impl BlendStore,
    revision: u64,
    sidecar: impl Into<Option<&'a BlendSidecar>>,
    out_path: impl AsRef<Path>,
) -> Result<()> {
    let snapshot = store.snapshot(revision).context("unknown revision")?;
    let bytes = if let Some(original) = sidecar.into() {
        patch(&snapshot, original)?
    } else {
        fresh(&snapshot)?
    };
    let path = out_path.as_ref();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&bytes)?;
    tmp.persist(path)?;
    Ok(())
}

pub(crate) fn nonmesh_vertex_parent_points(ob: ba_blend::Value<'_>) -> Option<Vec<[f32; 3]>> {
    let mut points = Vec::new();
    visit_nonmesh_parent_points(ob, |point, bezier| {
        points.push(if bezier {
            let v = point.floats::<9>("vec");
            [v[3],v[4],v[5]]
        } else {
            point.floats::<3>("vec")
        });
    })?;
    Some(points)
}

pub(crate) fn visit_nonmesh_parent_points(
    ob: ba_blend::Value<'_>, mut visit: impl FnMut(ba_blend::Value<'_>, bool),
) -> Option<()> {
    let data = ob.follow("data")?;
    match ob.int("type") {
        2 | 3 => {
            let nurbs = data.follow("editnurb").map(|edit| (edit, "nurbs")).unwrap_or((data, "nurb"));
            for spline in nurbs.0.list(nurbs.1) {
                let bezier = spline.ptr("bezt") != 0;
                let count = spline.int("pntsu") * if bezier { 1 } else { spline.int("pntsv") };
                let field = if bezier { "bezt" } else { "bp" };
                for point in spline.array(field).take(count as usize) { visit(point, bezier); }
            }
        }
        22 => {
            let lattice = data.follow("editlatt").and_then(|edit| edit.follow("latt")).unwrap_or(data);
            let count = lattice.int("pntsu")*lattice.int("pntsv")*lattice.int("pntsw");
            for point in lattice.array("def").take(count as usize) { visit(point, false); }
        }
        _ => return None,
    }
    Some(())
}

fn vertex_parent_objects(blend: &Blend<'_>, objects: &[Object]) -> HashSet<u64> {
    objects.iter().filter_map(|object| {
        let raw = blend.get(object.old)?;
        matches!(raw.int("partype") & 15, 5 | 6).then(|| raw.ptr("parent")).filter(|&old| old != 0)
    }).collect()
}

struct ParentCage {
    points: ba_blend::mesh::MeshColumn<[f32; 3]>,
    original: Option<HashMap<usize, Vec3>>,
}

impl ParentCage {
    fn new(mesh: &ba_blend::mesh::Mesh) -> Self {
        let original = eval::paint_provenance_columns(mesh).0.map(|tags| {
            let mut sums = HashMap::<usize, (Vec3, usize)>::new();
            for (&tag, &point) in tags.iter().zip(&mesh.positions) {
                if let Some(index) = eval::paint_source_point(tag) {
                    let (sum, count) = sums.entry(index).or_default();
                    *sum += Vec3::from(point);
                    *count += 1;
                }
            }
            sums.into_iter().map(|(index, (sum, count))| (index, sum * (1.0 / count as f32))).collect()
        });
        Self { points: mesh.positions.clone(), original }
    }

    fn vertex(&self, child: ba_blend::Value<'_>, index: i64) -> Option<Vec3> {
        const PARENT_USE_FINAL_INDICES: i64 = 1 << 14;
        if child.int("transflag") & PARENT_USE_FINAL_INDICES == 0
            && let Some(original) = &self.original
        {
            return Some(original.get(&usize::try_from(index).ok()?).copied().unwrap_or(Vec3::ZERO));
        }
        parent_vertex(&self.points, index)
    }
}

fn parent_vertex(points: &[[f32; 3]], index: i64) -> Option<Vec3> {
    Some(points.get(usize::try_from(index).ok()?).copied().unwrap_or_default().into())
}

fn vertex_parent_world(
    file: &Blend<'_>, child: ba_blend::Value<'_>, frame: f32, world: Mat4,
    cage: Option<&ParentCage>, vertices: &[[f32; 3]],
) -> Option<Mat4> {
    let parent_local = animation::parent_local(file, child, frame)?;
    let vertex = |name| {
        let index = child.int(name);
        cage.map_or_else(|| parent_vertex(vertices, index), |cage| cage.vertex(child, index))
    };
    let v1 = vertex("par1")?;
    let parent = if child.int("partype") & 15 == 5 {
        Mat4::from_translation(world.transform_point3(v1))
    } else {
        triangle_parent_matrix(world, [v1, vertex("par2")?, vertex("par3")?])
    };
    let solved = parent * parent_local;
    (solved.is_finite() && solved.determinant() != 0.).then_some(solved)
}

pub(crate) fn vertex_parent_world_read(
    child: ba_blend::Value<'_>, world: Mat4, mesh: Option<&ba_blend::mesh::Mesh>,
) -> Option<Mat4> {
    let (frame, subframe) = scene_frame(child.file());
    let cage = mesh.map(ParentCage::new);
    let points;
    let vertices = if let Some(cage) = &cage {
        cage.points.as_slice()
    } else {
        points = nonmesh_vertex_parent_points(child.follow("parent")?)?;
        &points
    };
    vertex_parent_world(child.file(), child, frame as f32 + subframe, world, cage.as_ref(), vertices)
}

pub(crate) fn triangle_parent_matrix(world: Mat4, [v1, v2, v3]: [Vec3; 3]) -> Mat4 {
    let mut local = Mat4::from_quat(tri_to_quat(v1, v2, v3));
    local.w_axis = ((v1 + v2 + v3) / 3.0).extend(1.0);
    world * local
}

fn tri_to_quat(v1: Vec3, v2: Vec3, v3: Vec3) -> glam::Quat {
    let e1 = v2 - v1;
    let e2 = v3 - v1;
    let no_orig = e1.cross(e2).try_normalize().unwrap_or(Vec3::Z);
    let mut n = Vec3::new(no_orig.y, -no_orig.x, 0.0)
        .try_normalize()
        .unwrap_or(Vec3::ZERO);
    if n.x == 0.0 && n.y == 0.0 {
        n.x = 1.0;
    }
    let a1 = -0.5 * no_orig.z.clamp(-1.0, 1.0).acos();
    let q1 = glam::Quat::from_xyzw(n.x * a1.sin(), n.y * a1.sin(), 0.0, a1.cos());
    let imat = glam::Mat3::from_quat(q1).inverse();
    let mut vec = imat * (v2 - v1);
    vec.z = 0.0;
    let vec = vec.try_normalize().unwrap_or(Vec3::X);
    let a2 = 0.5 * vec.y.atan2(vec.x);
    let q2 = glam::Quat::from_xyzw(0.0, 0.0, a2.sin(), a2.cos());
    (q1 * q2).normalize()
}

fn matrix(t: graph::Affine) -> Mat4 {
    Mat4::from_cols_array(&[
        t[0], t[4], t[8], 0., t[1], t[5], t[9], 0., t[2], t[6], t[10], 0., t[3], t[7], t[11], 1.,
    ])
}
fn decompose(m: Mat4) -> Result<writer::Transform> {
    let (scale, q, p) = m.to_scale_rotation_translation();
    let (z, y, x) = q.to_euler(EulerRot::ZYX);
    let t = writer::Transform {
        location: p.to_array(),
        rotation: [x, y, z],
        scale: scale.to_array(),
    };
    let actual = ba_blend::scene::mat4_from_trs(t.location, t.rotation, t.scale);
    ensure!(
        m.to_cols_array()
            .into_iter()
            .zip(actual.into_iter().flatten())
            .all(|(a, b)| (a - b).abs() <= 2e-5 * a.abs().max(1.)),
        "transform cannot be represented as Blender TRS"
    );
    Ok(t)
}

fn patch(s: &Snapshot, sidecar: &BlendSidecar) -> Result<Vec<u8>> {
    let original = &sidecar.original;
    let key = |domain: &[u8], address| key(sidecar.namespace(), domain, address);
    ensure!(
        s.root_record().document_id == original.root_record().document_id,
        "wrong blend sidecar"
    );
    let mut blend = Blend::parse(sidecar.blend.as_bytes())?;
    if s.root() == original.root() {
        return Ok(blend.as_bytes().to_vec());
    }
    ensure!(
        scene::entities(s).count() == scene::entities(original).count(),
        "object list changed: realize instances or use a fresh export"
    );
    let root = s.root_record();
    let prior = original.root_record();
    ensure!(
        graph::Root {
            pages: prior.pages,
            geometry: prior.geometry,
            materials: prior.materials,
            ..root.clone()
        } == prior,
        "unsupported scene settings edit in sidecar"
    );
    ensure!(
        scene::ids(s, root.materials).eq(scene::ids(original, prior.materials)),
        "material list changed: use a fresh export"
    );
    let material_ids: HashSet<_> = sidecar
        .blend
        .ids("MA")
        .map(|m| key(b"MA", m.old()))
        .collect();
    for id in scene::ids(s, root.materials).filter(|id| !material_ids.contains(id)) {
        ensure!(
            original.material(id) == s.material(id),
            "edited synthetic material requires a fresh export"
        );
    }
    let mut meshes = BTreeMap::new();
    let mut off_scene_data = HashSet::new();
    for o in sidecar.blend.objects() {
        let id = key(b"OB", o.old);
        let Some(old) = original.entity(id) else {
            // Off-scene objects cannot be compensated with a new local
            // transform and have no independent edited mesh in this view.
            off_scene_data.insert(o.data);
            let parent = key(b"OB", o.parent_old);
            ensure!(
                original.entity(parent).map(|e| e.transform)
                    == s.entity(parent).map(|e| e.transform),
                "transform would move an off-scene child: use a fresh export"
            );
            continue;
        };
        let entity = s.entity(id).context("deleted object: use a fresh export")?;
        ensure!(
            (old.geometry == [0; 16]) == (entity.geometry == [0; 16])
                && Entity {
                    transform: old.transform,
                    geometry: old.geometry,
                    ..entity.clone()
                } == old,
            "unsupported object edit on {}",
            o.name
        );
        let parent = key(b"OB", o.parent_old);
        let parent_pose = |snapshot: &Snapshot| snapshot.entity(parent).map(|e| e.transform);
        // Never write the non-singular display proxy into an unedited
        // zero-scale child just because its authored parent moved.
        if matrix(world_transform(&o)).determinant() == 0. {
            ensure!(
                old.transform == entity.transform,
                "cannot edit a singular transform proxy"
            );
        } else if old.transform != entity.transform || parent_pose(s) != parent_pose(original) {
            ensure!(
                blend.get(o.old).unwrap().ptr("constraints.first") == 0,
                "cannot write evaluated transform to constrained object {}",
                o.name
            );
            let raw = blend.get(o.old).context("missing transform owner")?;
            ensure!(
                raw.ptr("adt") == 0 && raw.int("partype") & 15 != 7,
                "cannot write evaluated transform to animated or bone-parented object {}",
                o.name
            );
            let mut local = matrix(entity.transform);
            ensure!(
                o.parent_old == 0 || parent_pose(s).is_some(),
                "cannot reconstruct an off-scene parent transform"
            );
            if let Some(pose) = parent_pose(s) {
                let inv = blend.get(o.old).unwrap().floats::<16>("parentinv");
                let inverse = if inv == [0.; 16] {
                    Mat4::IDENTITY
                } else {
                    Mat4::from_cols_array(&inv)
                };
                local = (matrix(pose) * inverse).inverse() * local;
            }
            let t = decompose(local)?;
            blend.set_transform(o.old, t.location, t.rotation, t.scale)?;
            blend.set_rotation_mode(o.old, 1)?;
        }
        if old.geometry != [0; 16] {
            let view = s
                .mesh_view(entity.geometry)
                .context("missing replacement mesh")?;
            ensure!(
                original.mesh(old.geometry).unwrap().slots == view.record.slots,
                "material slot rebinding requires a fresh export"
            );
            // Evaluated vertices are not editable cage coordinates. A
            // transform-only save must not write them into a shared Mesh ID.
            if old.geometry == key(b"evaluated", o.old)
                || blend.get(o.data).is_some_and(|v| v.ptr("key") != 0)
            {
                ensure!(
                    original.mesh(old.geometry).as_ref() == Some(&view.record),
                    "editing evaluated geometry requires a fresh export"
                );
                continue;
            }
            if let Some(&(_, other)) = meshes.get(&o.data) {
                let a = s.mesh(other).context("missing shared mesh")?;
                ensure!(
                    graph::MeshRecord {
                        slots: view.record.slots,
                        ..a
                    } == view.record,
                    "divergent shared mesh users: use a fresh export"
                );
            } else {
                meshes.insert(o.data, (old.geometry, entity.geometry));
            }
        }
    }
    for o in blend.objects() {
        let id = key(b"OB", o.old);
        if original.entity(id).is_none() {
            continue;
        }
        let expected = s.entity(id).unwrap().transform;
        let parent = key(b"OB", o.parent_old);
        if expected == original.entity(id).unwrap().transform
            && (matrix(world_transform(&o)).determinant() == 0.
                || s.entity(parent).map(|e| e.transform)
                    == original.entity(parent).map(|e| e.transform))
        {
            continue;
        }
        ensure!(
            expected
                .iter()
                .enumerate()
                .all(|(i, x)| (o.matrix_world[i % 4][i / 4] - x).abs() <= 5e-5 * x.abs().max(1.)),
            "unsupported delta transform on {}",
            o.name
        );
    }
    for m in sidecar.blend.materials() {
        let id = key(b"MA", m.old);
        let before = original.material(id).context("unknown material")?;
        let after = s.material(id).context("removed material")?;
        if before != after {
            surface::patch(&mut blend, m.old, &before, &after)?;
        }
    }
    let mut replacements = Vec::new();
    for (address, (old, new)) in meshes {
        let before = original.mesh(old).unwrap();
        let after = s.mesh_view(new).unwrap();
        let current = &after.record;
        if before == *current {
            continue;
        }
        ensure!(
            !off_scene_data.contains(&address),
            "mesh shared with an off-scene object: use a fresh export"
        );
        ensure!(
            before.attrs == current.attrs && before.deform == current.deform,
            "unsupported mesh attribute or motion edit"
        );
        ensure!(
            before.positions != current.positions
                || before.indices != current.indices
                || before.uv != current.uv
                || before.tri_flags != current.tri_flags
                || before.tri_material != current.tri_material,
            "unsupported normals-only edit"
        );
        ensure!(
            current.tri_flags == before.tri_flags || after.tri_flags.iter().all(|f| *f <= 1),
            "unsupported triangle flag edit"
        );
        if before.positions != current.positions
            && before.normals == current.normals
            && before.flags == current.flags
            && before.vertices == current.vertices
            && before.indices == current.indices
            && before.tri_material == current.tri_material
            && before.tri_flags == current.tri_flags
            && before.uv == current.uv
        {
            ensure!(
                sidecar
                    .blend
                    .meshes()
                    .find_map(|m| match m {
                        Ok(m) if m.old == address => Some(Ok(m)),
                        Err(e) => Some(Err(e)),
                        _ => None,
                    })
                    .context("missing authored mesh")??
                    .custom_normals
                    .is_none(),
                "custom normals require explicit re-evaluation"
            );
            let positions: Vec<_> = (0..after.positions.len())
                .map(|i| after.position(i).unwrap())
                .collect();
            blend.set_positions(address, &positions)?;
        } else {
            replacements.push((address, after));
        }
    }
    let mut bytes = blend.as_bytes().to_vec();
    for (address, mesh) in replacements {
        bytes = topology::replace(bytes, address, &mesh)?;
        bytes = smooth::add_sharp_faces(bytes, address, mesh.tri_flags)?;
    }
    Ok(bytes)
}

fn fresh(s: &Snapshot) -> Result<Vec<u8>> {
    let mut out = writer::Scene::default();
    out.world_color = out.world_color.map(|c| c * s.world().strength);
    if let Some(bytes) = s.bytes(s.world().shader) {
        let strings = s
            .bytes(bytes[32..64].try_into()?)
            .context("missing background strings")?;
        let graph = MaterialGraph::decode(bytes, strings)?;
        if let Some(node) = graph.nodes.values().find(|n| n.ty == "background_shader")
            && let Some(graph::shader::Value::F3(color)) = node.params.get("color")
            && let Some(graph::shader::Value::F32(strength)) = node.params.get("strength")
        {
            out.world_color = color.map(|c| c * strength * s.world().strength);
        }
    }
    let mut slots = BTreeMap::new();
    for (index, id) in scene::ids(s, s.root_record().materials).enumerate() {
        slots.insert(id, i32::try_from(index)?);
        out.materials.push(surface::fresh(
            format!("Material.{index:03}"),
            &s.material(id).unwrap(),
        )?);
    }
    if let Some(c) = s.camera(s.render_settings().camera).or_else(|| {
        scene::ids(s, s.root_record().cameras)
            .next()
            .and_then(|id| s.camera(id))
    }) {
        out.camera = decompose(matrix(s.entity(c.entity).unwrap().transform))?;
        out.lens = c.lens_mm;
    }
    if let Some(id) = scene::ids(s, s.root_record().lights).next() {
        let light = s.light(id).unwrap();
        out.light = decompose(matrix(s.entity(light.entity).unwrap().transform))?;
        out.light_color = light.rgb;
        out.energy = light.energy;
    } else {
        out.energy = 0.;
    }
    let mut shading = Vec::new();
    let mut names = HashSet::from(["Camera".to_string(), "Light".to_string()]);
    for e in scene::entities(s).filter(|e| e.geometry != [0; 16] && e.visibility != 0) {
        shading.push(s.mesh_view(e.geometry).unwrap().tri_flags);
        let m = s.mesh_view(e.geometry).unwrap();
        let effective = s
            .bytes(e.override_slots)
            .map_or(m.slots, |b| b.as_chunks::<16>().0);
        let slot_map: Vec<_> = effective.iter().map(|id| slots[id]).collect();
        let mut name = s
            .bytes(e.name)
            .and_then(|b| std::str::from_utf8(b.get(8..)?).ok())
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Mesh.{:032x}", u128::from_be_bytes(e.id)));
        name.truncate(name.floor_char_boundary(63));
        if !names.insert(name.clone()) {
            let base = format!("Mesh.{:032x}", u128::from_be_bytes(e.id));
            name = base.clone();
            let mut i = 1;
            while !names.insert(name.clone()) {
                name = format!("{base}.{i}");
                i += 1;
            }
        }
        out.meshes.push(writer::MeshObject {
            name,
            transform: decompose(matrix(e.transform))?,
            geometry: geometry::fresh(&m, &slot_map)?,
        });
    }
    let mut bytes = out.encode(Compression::Raw)?;
    let addresses = Blend::parse(&bytes)?
        .ids("ME")
        .map(|v| v.old())
        .collect::<Vec<_>>();
    for (address, flags) in addresses.into_iter().zip(shading) {
        bytes = smooth::add_sharp_faces(bytes, address, flags)?;
    }
    Ok(bytes)
}

/// Rendering overrides for the studio writer, whose template otherwise has
/// fixed resolution and frame rate. Only patch these fields on a freshly
/// generated document; arbitrary input SDNA never supplies write offsets.
pub fn studio_bytes(
    path: &Path,
    settings: &serde_json::Value,
    compressed: bool,
) -> Result<Vec<u8>> {
    let file = Blend::from_reader(File::open(path)?, usize::MAX)?;
    patch_studio(file, settings, compressed)
}

/// Patch a fresh indexed studio export without parsing its raw bytes again.
pub fn studio_export(
    file: Blend<'static>,
    settings: &serde_json::Value,
    compressed: bool,
) -> Result<Vec<u8>> {
    patch_studio(file, settings, compressed)
}

fn patch_studio(
    mut file: Blend<'_>,
    settings: &serde_json::Value,
    compressed: bool,
) -> Result<Vec<u8>> {
    for patch in studio_patches(&file, settings)? {
        file.data_mut(patch.id)?[patch.start..patch.start + patch.len]
            .copy_from_slice(&patch.bytes[..patch.len]);
    }
    Ok(file.into_bytes(if compressed {
        Compression::Zstd
    } else {
        Compression::Raw
    })?)
}

struct StudioPatch {
    id: u64,
    start: usize,
    len: usize,
    bytes: [u8; 8],
}

const STUDIO_FIELDS: [(&str, &str); 4] = [
    ("width", "r.xsch"),
    ("height", "r.ysch"),
    ("fps", "r.frs_sec"),
    ("samples", "eevee.taa_render_samples"),
];

fn studio_patches(file: &Blend<'_>, settings: &serde_json::Value) -> Result<Vec<StudioPatch>> {
    let mut patches = Vec::new();
    let mut scene = None;
    for (key, field) in STUDIO_FIELDS {
        let Some(number) = settings[key].as_u64() else {
            continue;
        };
        let scene = *scene.get_or_insert_with(|| file.ids("SC").next())
            .as_ref()
            .context("missing studio scene")?;
        let value = scene.field(field).context("missing studio render setting")?;
        let len = value.bytes().len();
        ensure!(
            matches!(len, 2 | 4) && number < (1u64 << (len * 8 - 1)),
            "invalid {key}"
        );
        patches.push(StudioPatch {
            id: scene.old(),
            start: value.offset(),
            len,
            bytes: number.to_le_bytes(),
        });
    }
    // The schema template requires camera and light IDs. Keep absent
    // devices hidden and unselectable; importing this exact template
    // restores their absence instead of fabricating two authored objects.
    for name in settings["placeholders"].as_array().into_iter().flatten() {
        let object = file
            .ids("OB")
            .find(|o| name.as_str() == Some(o.id_name()))
            .context("missing studio device")?;
        let field = object
            .field("visibility_flag")
            .or_else(|| object.field("restrictflag"))
            .context("missing visibility")?;
        let len = field.bytes().len();
        ensure!(matches!(len, 1 | 2 | 4), "unexpected visibility size");
        patches.push(StudioPatch {
            id: object.old(),
            start: field.offset(),
            len,
            bytes: 7u64.to_le_bytes(),
        });
    }
    Ok(patches)
}

/// Sample target world matrices without building a scene snapshot.
pub fn sample_object_world_matrices(
    blend: &Blend<'_>,
    dir: &Path,
    targets: &[u64],
    frames: &[f32],
) -> Vec<Option<Vec<Mat4>>> {
    if targets.is_empty() {
        return Vec::new();
    }
    let membership = source_scene(blend).and_then(members);
    let in_scene = |old: u64| membership.as_ref().is_none_or(|ids| ids.contains(&old));

    let mut closure = HashSet::new();
    let mut stack = Vec::with_capacity(targets.len());
    for &old in targets {
        if in_scene(old) && closure.insert(old) {
            stack.push(old);
        }
    }
    let mut needed_rigs = BTreeSet::new();
    let mut needs_constraints = false;
    let mut vertex_parents = BTreeSet::new();
    let mut any_action = false;
    while let Some(old) = stack.pop() {
        let Some(raw) = blend.get(old) else {
            continue;
        };
        if raw.ty() != "Object" {
            continue;
        }
        if !any_action
            && let Some(data) = ba_anim::action::anim_data(raw)
            && (data.action != 0 || !data.tracks.is_empty())
        {
            any_action = true;
        }
        let parent = raw.ptr("parent");
        if parent != 0 {
            let partype = raw.int("partype") & 15;
            if partype == 7 && !raw.string("parsubstr").is_empty() {
                needs_constraints = true;
                needed_rigs.insert(parent);
            } else if matches!(partype, 5 | 6) {
                vertex_parents.insert(parent);
            }
            if closure.insert(parent) {
                stack.push(parent);
            }
        }
        if raw.ptr("constraints.first") != 0 {
            needs_constraints = true;
            if let Some(list) = constraints::constraint_targets(raw, source_scene(blend)) {
                for target in list {
                    if target != 0 && closure.insert(target) {
                        stack.push(target);
                    }
                }
            }
            for con in raw.list("constraints") {
                if let Some(data) = con.follow("data")
                    && !data.string("subtarget").is_empty()
                    && data.ptr("tar") != 0
                {
                    let tar = data.ptr("tar");
                    needed_rigs.insert(tar);
                    if closure.insert(tar) {
                        stack.push(tar);
                    }
                }
            }
        }
    }

    let mut base_objects = Vec::with_capacity(closure.len());
    for &old in &closure {
        if let Some(obj) = blend.object(old) {
            base_objects.push(obj);
        }
    }
    let present: HashSet<u64> = base_objects
        .iter()
        .map(|o| o.old)
        .filter(|&old| in_scene(old))
        .collect();
    let mut results: Vec<Option<Vec<Mat4>>> = targets
        .iter()
        .map(|old| {
            present
                .contains(old)
                .then(|| Vec::with_capacity(frames.len()))
        })
        .collect();
    if frames.is_empty() || present.is_empty() {
        return results;
    }

    let owned_actions = any_action.then(|| {
        let actions: Vec<_> = blend.actions().collect();
        let stacks = ba_anim::fmodifier::stacks(blend, &actions);
        (actions, stacks)
    });
    let cached_actions = owned_actions
        .as_ref()
        .map(|(actions, stacks)| (actions.as_slice(), stacks));

    let bone_rigs = rigs::BoneRigs::prepare(blend, dir, &base_objects, &needed_rigs);

    // Pre-fetch static or actor-driven parent vertices only when vertex parenting
    // is actually used in the target closure.
    let mut static_parent_verts: HashMap<u64, Vec<[f32; 3]>> = HashMap::new();
    let mut dynamic_parent_verts: HashSet<u64> = HashSet::new();
    let mut actor_parent_ids: Vec<u64> = Vec::new();
    for &parent in &vertex_parents {
        let Some(raw) = blend.get(parent) else {
            continue;
        };
        let is_actor = crate::dom::frame_data::binding(raw).is_some()
            || (raw.ptr("parent") != 0
                && blend
                    .get(raw.ptr("parent"))
                    .is_some_and(|p| crate::dom::frame_data::binding(p).is_some()));
        if is_actor {
            actor_parent_ids.push(parent);
            continue;
        }
        let Some(obj) = base_objects.iter().find(|o| o.old == parent) else {
            continue;
        };
        if obj.ty != ObjectType::Mesh || obj.data == 0 {
            continue;
        }
        let has_mods = obj
            .modifiers
            .iter()
            .any(|m| eval::modifier_visible(blend, m) && m.kind != "COLLISION" && m.kind != "PARTICLE_SYSTEM");
        let has_keys = blend
            .get(object_mesh_data_old(blend, obj))
            .is_some_and(|v| v.ptr("key") != 0);
        if has_mods || has_keys {
            dynamic_parent_verts.insert(parent);
        } else if let Ok(mesh) = blend.mesh(object_mesh_data_old(blend, obj)) {
            static_parent_verts.insert(parent, mesh.positions.into_vec());
        }
    }
    let actor_samples = if actor_parent_ids.is_empty() {
        Vec::new()
    } else {
        crate::dom::frame_data::sample_targets(blend, &actor_parent_ids, frames).unwrap_or_default()
    };

    let temp_id = |old: u64| -> Id {
        let mut id = [0u8; 16];
        id[..8].copy_from_slice(&old.to_le_bytes());
        id[8] = 0x43;
        id
    };
    let normalize_affine = |object: &Object| -> graph::Affine {
        let mut t = world_transform(object);
        if matrix(t).determinant() == 0. {
            t = graph::IDENTITY;
            for i in 0..3 {
                t[i * 4 + 3] = object.matrix_world[3][i];
            }
        }
        t
    };

    let mut worlds: HashMap<u64, Mat4> = HashMap::with_capacity(base_objects.len());
    let mut warnings = Vec::new();
    let bone_targets: Vec<u64> = needed_rigs.iter().copied().collect();
    for (frame_idx, &frame) in frames.iter().enumerate() {
        let mut objects = base_objects.clone();
        let influences =
            animation::sample_actions(blend, &mut objects, frame, &mut warnings, None, cached_actions);
        warnings.clear();
        worlds.clear();
        if needs_constraints {
            let sampled_bones = crate::dom::frame_data::sample_bones_for(blend, &bone_targets, frame);
            let poses = bone_rigs.evaluate(blend, dir, &objects, frame, &sampled_bones);
            let mut probe = Scene::default();
            let whole = frame.floor();
            probe.frame = whole as i32;
            probe.subframe = frame - whole;
            for object in &objects {
                if !in_scene(object.old) {
                    continue;
                }
                let id = temp_id(object.old);
                let mut entity = Entity::new(id);
                entity.transform = normalize_affine(object);
                probe.entities.insert(id, entity);
            }
            constraints::solve_with_previous(blend, dir, &mut probe, &poses, &influences, &temp_id, &mut Vec::new(), None, Some(&objects));
            for object in &objects {
                if let Some(entity) = probe.entities.get(&temp_id(object.old)) {
                    worlds.insert(object.old, matrix(entity.transform));
                }
            }
        } else {
            for object in &objects {
                if in_scene(object.old) {
                    worlds.insert(object.old, matrix(normalize_affine(object)));
                }
            }
        }

        if !vertex_parents.is_empty() {
            let mut eval_verts: HashMap<u64, Vec<[f32; 3]>> = HashMap::new();
            for &parent in &dynamic_parent_verts {
                if let Ok(mesh) = evaluate_polygon_mesh_at(blend, dir, parent, Some(frame), &mut Vec::new()) {
                    eval_verts.insert(parent, mesh.positions.into_vec());
                }
            }
            let actor_frame = actor_samples.get(frame_idx);
            for object in &objects {
                let Some(raw) = blend.get(object.old) else {
                    continue;
                };
                let partype = raw.int("partype") & 15;
                if !matches!(partype, 5 | 6) {
                    continue;
                }
                let parent = raw.ptr("parent");
                let verts: Option<&[[f32; 3]]> = actor_frame
                    .and_then(|s| s.get(&parent))
                    .map(|v| v.as_slice())
                    .or_else(|| eval_verts.get(&parent).map(Vec::as_slice))
                    .or_else(|| static_parent_verts.get(&parent).map(Vec::as_slice));
                let (Some(verts), Some(&par_world), Some(parent_local)) = (
                    verts,
                    worlds.get(&parent),
                    animation::parent_local(blend, raw, frame),
                ) else {
                    continue;
                };
                let get_v = |idx: i64| -> Option<Vec3> {
                    usize::try_from(idx)
                        .ok()
                        .and_then(|i| verts.get(i))
                        .copied()
                        .map(Vec3::from)
                };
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
                    let q = tri_to_quat(v1, v2, v3);
                    let mut local_tri = Mat4::from_quat(q);
                    local_tri.w_axis = ((v1 + v2 + v3) / 3.0).extend(1.0);
                    par_world * local_tri
                };
                let solved = parmat * parent_local;
                if solved.is_finite() && solved.determinant() != 0.0 {
                    worlds.insert(object.old, solved);
                }
            }
        }

        for (&old, slot) in targets.iter().zip(results.iter_mut()) {
            if let Some(out) = slot
                && let Some(&m) = worlds.get(&old)
            {
                out.push(m);
            }
        }
    }
    results
}

/// Fast batch evaluation of a modifier-free mesh object's shape-key vertex
/// positions across `frames` without evaluating unrelated scene rigs or
/// re-parsing the mesh and shape-key blocks on every frame.
pub fn sample_shape_key_positions(
    blend: &Blend<'_>,
    object_old: u64,
    frames: &[f32],
) -> Result<Vec<Vec<[f32; 3]>>> {
    let owner = blend
        .objects()
        .find(|o| o.old == object_old)
        .context("missing object")?;
    if owner.ty != ObjectType::Mesh || owner.data == 0 {
        anyhow::bail!("the object has no mesh");
    }
    let mesh = blend.mesh(object_mesh_data_old(blend, &owner))?;
    shapes::positions_batch_for_object(blend, owner.old, &mesh, frames)
}

/// Evaluate the object's polygon mesh at a frame without editing the scene.
pub fn evaluate_polygon_mesh_at(
    blend: &Blend<'_>,
    dir: &Path,
    object_old: u64,
    frame_override: Option<f32>,
    warnings: &mut Vec<String>,
) -> Result<ba_blend::mesh::Mesh> {
    let frame = frame_override.unwrap_or_else(|| {
        source_scene(blend)
            .and_then(|scene| scene.field("r"))
            .map_or(1.0, |r| r.int("cfra") as f32 + r.float("subframe"))
    });
    evaluate_polygon_mesh_with_options(blend, dir, object_old, frame, false, warnings, true, |_| true, None)
}

/// Evaluate a single mesh object's active modifier stack and return its
/// evaluated polygon mesh (preserving quads/ngons and attributes before BSG1
/// triangulation). Says why when the object is not a mesh or its stack cannot
/// produce a polygon mesh.
pub fn evaluate_polygon_mesh(
    blend: &Blend<'_>,
    dir: &Path,
    object_old: u64,
    warnings: &mut Vec<String>,
) -> Result<ba_blend::mesh::Mesh> {
    evaluate_polygon_mesh_filtered(blend, dir, object_old, warnings, true, |_| true)
}

pub(crate) fn evaluate_polygon_mesh_filtered(
    blend: &Blend<'_>,
    dir: &Path,
    object_old: u64,
    warnings: &mut Vec<String>,
    shapes: bool,
    filter: impl Fn(&ba_blend::scene::ModifierSummary) -> bool,
) -> Result<ba_blend::mesh::Mesh> {
    let source = source_scene(blend);
    let frame = source
        .and_then(|sc| sc.field("r"))
        .map_or(1.0, |r| r.int("cfra") as f32 + r.float("subframe"));
    evaluate_polygon_mesh_with_options(blend, dir, object_old, frame, false, warnings, shapes, filter, None)
}

fn is_local_subdivision(owner: &Object) -> bool {
    !owner.modifiers.is_empty() && owner.modifiers.iter().all(|m| m.kind == "SUBSURF")
}

pub(crate) fn read_polygon_batch<T: Send>(objects: &[u64], read: impl Fn(u64) -> T + Sync) -> Vec<T> {
    use rayon::prelude::*;
    if let Some(pool) = subdivision_workers() {
        pool.install(|| objects.par_iter().map(|&old| read(old)).collect())
    } else {
        objects.iter().map(|&old| read(old)).collect()
    }
}

// Most subdivision batches have only a few expensive cages and may share a
// single evaluation flight. Keep the full Rayon pool asleep for these jobs.
fn subdivision_workers() -> Option<&'static rayon::ThreadPool> {
    static WORKERS: std::sync::LazyLock<Option<rayon::ThreadPool>> = std::sync::LazyLock::new(|| {
        let threads = std::env::var("RAYON_NUM_THREADS").ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&threads| threads != 0)
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from).min(4));
        if threads <= 1 {
            return None;
        }
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("baku-subdivision-{i}"))
            .build().ok()
    });
    WORKERS.as_ref()
}

#[allow(clippy::too_many_arguments)]
fn solve_worlds(
    file: &Blend<'_>, dir: &Path, stem: Option<&std::ffi::OsStr>, scene: &mut Scene,
    objects: &[Object], poses: &HashMap<u64, rigs::Pose>, influences: &animation::Influences,
    entity_id: &impl Fn(u64) -> Id, warnings: &mut Vec<String>, previous_pose: Option<&Snapshot>,
    playback: Option<(&rigid::Playback, u64)>,
) -> HashSet<u64> {
    let unposed = constraints::solve_with_previous(
        file, dir, scene, poses, influences, entity_id, warnings, previous_pose, Some(objects),
    );
    rigid::apply(file, dir, stem, source_scene(file), objects, scene, entity_id, warnings, playback);
    unposed
}

/// Saved-frame object transforms before the final vertex-parent geometry read.
pub(crate) struct TransformFrame {
    worlds: HashMap<u64, Mat4>,
    pub(crate) file_independent: bool,
}

impl TransformFrame {
    pub(crate) fn needs_scoped_geometry(file: &Blend<'_>) -> bool {
        // Rigid bodies form one interacting system. Constraints can request
        // meshes individually, so their work is rooted at the queried object.
        if rigid::has_world(source_scene(file)) {
            return false;
        }
        let reads_mesh = |owner: ba_blend::Value<'_>| owner.list("constraints").any(|constraint| {
            let vertex_group = |target, name: &str| !name.is_empty()
                && file.get(target).is_some_and(|object| object.int("type") == 1);
            vertex_group(constraint.ptr("space_object"), constraint.string("space_subtarget"))
                || constraint.follow("data").is_some_and(|data| {
                    matches!(data.ty(), "bShrinkwrapConstraint" | "bGeometryAttributeConstraint")
                        || vertex_group(data.ptr("tar"), data.string("subtarget"))
                })
        });
        file.ids("OB").any(|object| reads_mesh(object)
            || object.follow("pose").is_some_and(|pose| pose.list("chanbase").any(reads_mesh)))
    }

    fn dependency_objects(file: &Blend<'_>, root: u64) -> Vec<Object> {
        let source = source_scene(file);
        let mut pending = vec![root];
        let mut seen = HashSet::new();
        let mut objects = Vec::new();
        while let Some(id) = pending.pop() {
            if id == 0 || !seen.insert(id) {
                continue;
            }
            let Some(raw) = file.get(id).filter(|raw| raw.ty() == "Object") else { continue };
            pending.push(raw.ptr("parent"));
            pending.extend(constraints::constraint_targets(raw, source).into_iter().flatten());
            if let Some(pose) = raw.follow("pose") {
                for channel in pose.list("chanbase") {
                    pending.extend(constraints::constraint_targets(channel, source).into_iter().flatten());
                }
            }
            if let Some(object) = file.object(id) {
                pending.extend(modifier_targets(file, &object));
                objects.push(object);
            }
        }
        objects
    }

    pub(crate) fn new(
        file: &Blend<'_>, path: &Path, namespace: impl FnOnce() -> Id, previous_pose: Option<&Snapshot>,
        cache: &EvalCache, revision: u64, root: Option<u64>,
    ) -> Self {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let external_start = eval::external_touches();
        let source = source_scene(file);
        let membership = source.and_then(members);
        let dicing_camera = source.filter(|scene| scene.string("r.engine") == "CYCLES")
            .map_or(0, adaptive_subd::camera);
        let (frame, subframe) = scene_frame(file);
        let time = frame as f32 + subframe;
        let mut objects = if let Some(object) = root {
            Self::dependency_objects(file, object)
        } else {
            file.objects().collect()
        };
        let mut warnings = Vec::new();
        let actions = cache.actions_for_rev(revision);
        let influences = animation::sample_actions(
            file, &mut objects, time, &mut warnings, None,
            actions.as_ref().map(|(actions, stacks)| (actions.as_slice(), stacks.as_ref())),
        );
        let poses = rigs::transform_poses(file, dir, &objects, time);
        let mut scene = Scene { frame, subframe, ..Scene::default() };
        // Only a previous graph or an external rigid-body playback consumes
        // these graph keys. A transient transform solve indexes local IDs.
        let namespace = (previous_pose.is_some() || rigid::has_world(source)).then(namespace);
        let id = |old: u64| namespace.map_or_else(
            || u128::from(old).to_le_bytes(), |namespace| key(namespace, b"OB", old),
        );
        for object in &objects {
            if object.old == dicing_camera || membership.as_ref().is_none_or(|ids| ids.contains(&object.old)) {
                let mut entity = Entity::new(id(object.old));
                set_object_transform(&mut entity, object);
                scene.entities.insert(entity.id, entity);
            }
        }
        solve_worlds(
            file, dir, path.file_stem(), &mut scene, &objects, &poses, &influences, &id,
            &mut warnings, previous_pose, Some((&cache.5, revision)),
        );
        Self {
            worlds: objects.into_iter().filter_map(|object| {
                scene.entities.get(&id(object.old)).map(|entity| (object.old, matrix(entity.transform)))
            }).collect(),
            file_independent: file.ids("LI").next().is_none() && eval::external_touches() == external_start,
        }
    }

    pub(crate) fn world(&self, object: u64) -> Option<Mat4> {
        self.worlds.get(&object).copied()
    }
}

/// Stacks for which the viewport cage reader either returns the source or
/// replaces only positions. Other deform-only modifiers can still fail while
/// resolving attributes, charge work during a stacked GPU pass, or lower for
/// rendering before returning their cage.
pub(crate) fn polygon_count_stack(object: ba_blend::Value<'_>) -> bool {
    let file = object.file();
    // Animated inputs are already materialized in a script graph copy. Check
    // standalone callers separately rather than assuming modifier modes held.
    if object.ptr("id.lib") != 0
        || object.int("visibility_flag") & 5 == 5 || object.int("restrictflag") & 5 == 5
        || file.ids("LI").next().is_some()
    {
        return false;
    }
    let mut armatures = 0;
    object.list("modifiers").all(|modifier| {
        let base = modifier.field("modifier").unwrap_or(modifier);
        let mode = base.int("mode") as u32;
        if mode & ((1 << 31) | 1) != 1 {
            return true;
        }
        let kind = ba_blend::scene::modifier_kind(base.int("type") as i32);
        match kind {
            "COLLISION" => true,
            // A particle-only stack can yield a hair render component.
            "PARTICLE_SYSTEM" => false,
            "BEVEL" if modifier.float("value") == 0. => true,
            "ARMATURE" if rigid::deform_only(kind) => {
                armatures += 1;
                armatures == 1
            }
            _ => false,
        }
    })
}

pub(crate) struct PolygonFrame {
    file: Blend<'static>,
    directory: std::path::PathBuf,
    namespace: Id,
    inputs: PolygonInputs,
    warnings: Vec<String>,
    failed_meshes: std::sync::Mutex<HashMap<u64, Arc<[String]>>>,
}

impl PolygonFrame {
    pub(crate) fn new(
        file: Blend<'static>, path: &Path, namespace: Id,
        cached_actions: Option<(&[ba_blend::rig::Action], &ba_anim::fmodifier::Stacks)>,
        programs: Option<(u64, &EvalCache)>,
    ) -> Self {
        let objects = file.objects().collect();
        Self::with_objects(file, path, namespace, cached_actions, programs, objects)
    }

    pub(crate) fn local_owner(file: &Blend<'_>, old: u64) -> Option<Object> {
        let raw = file.get_id(old).filter(|o| o.ty() == "Object"
            && o.ptr("parent") == 0 && o.ptr("constraints.first") == 0 && o.ptr("id.lib") == 0)?;
        raw.follow("data").filter(|m| m.ty() == "Mesh" && m.ptr("id.lib") == 0 && m.ptr("key") == 0)?;
        let object = file.object(old)?;
        object.modifiers.iter().all(|m| eval::evaluated_geometry_cache::independent(file, m))
            .then_some(object)
    }

    pub(crate) fn with_objects(
        file: Blend<'static>, path: &Path, namespace: Id,
        cached_actions: Option<(&[ba_blend::rig::Action], &ba_anim::fmodifier::Stacks)>,
        programs: Option<(u64, &EvalCache)>, mut objects: Vec<Object>,
    ) -> Self {
        let (frame, subframe) = scene_frame(&file);
        let frame = frame as f32 + subframe;
        let mut warnings = Vec::new();
        animation::sample_with_actions(&file, &mut objects, frame, &mut warnings, cached_actions);
        let directory = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let inputs = PolygonInputs::new(&file, directory, path.file_stem(), objects, frame, programs.map(|(rev, _)| rev));
        Self {
            file, directory: directory.into(), namespace, inputs, warnings,
            failed_meshes: Default::default(),
        }
    }

    /// Scene-wide path dependence (for example a material node tree) need not
    /// prohibit a cage whose own dependency closure cannot read those assets.
    pub(crate) fn local_for_batch(&self, object: u64) -> bool {
        if ["LI", "MC", "CF"].iter().any(|code| self.file.ids(code).next().is_some())
            || rigid::has_world(source_scene(&self.file))
        {
            return false;
        }
        let Some(owner) = self.inputs.object(object) else { return false; };
        self.inputs.geometry_dependencies(&self.file, owner).into_iter().all(|old| {
            self.inputs.object(old).is_some_and(|ob| ob.modifiers.iter().all(|m| {
                !eval::modifier_visible(&self.file, m)
                    || matches!(m.kind.as_str(), "ARMATURE" | "COLLISION")
                    || eval::evaluated_geometry_cache::independent(&self.file, m)
            }))
        })
    }

    pub(crate) fn has_finite_transform(&self, object: u64) -> bool {
        self.inputs.worlds.get(&object).is_some_and(|world| {
            let det = world.determinant();
            world.is_finite() && det.is_finite() && det != 0.0
        })
    }

    /// A checked triangle cage with one active armature changes only its point coordinates.
    pub(crate) fn validate_imported_skin(&self, object: u64, mesh: ba_blend::Value<'_>, cache: &EvalCache) -> bool {
        let Some(owner) = self.inputs.object(object) else { return false };
        let [modifier] = owner.modifiers.as_slice() else { return false };
        let count = |modern, legacy| mesh.field(modern).or_else(|| mesh.field(legacy)).map(|v| v.int(""));
        let (Some(vertices), Some(faces), Some(corners)) = (
            count("verts_num", "totvert"), count("faces_num", "totpoly"), count("corners_num", "totloop"),
        ) else { return false };
        if !self.warnings.is_empty() || mesh.ty() != "Mesh" || mesh.ptr("key") != 0 || mesh.ptr("adt") != 0
            || owner.data != mesh.old() || self.inputs.vertex_parents.contains(&object)
            || modifier.kind != "ARMATURE" || !eval::modifier_visible(&self.file, modifier)
            || vertices <= 0 || faces <= 0 || faces.checked_mul(3) != Some(corners)
        {
            return false;
        }
        let dependencies = self.inputs.geometry_dependencies(&self.file, owner);
        let sample = rigs::evaluate_geometry_for(
            &self.file, &self.directory, self.inputs.source_stem.as_deref(), &self.inputs.objects,
            self.inputs.frame, &dependencies, self.inputs.revision.map(|rev| (rev, &cache.3)),
        );
        let mut remaining = 64_000_000;
        eval::charge(&mut remaining, (vertices.max(corners)) as usize).is_ok()
            && sample.cache_warnings.is_empty() && sample.skins.get(&object).is_some_and(|positions| {
                positions.len() == vertices as usize
                    && positions.iter().flatten().copied().all(ba_blend::mesh::safe_local_position)
            })
    }

    pub(crate) fn mesh_cache_warnings(
        &self, objects: impl Iterator<Item = u64>, cache: &EvalCache, warnings: &mut Vec<String>,
    ) {
        let members = source_scene(&self.file).and_then(members);
        // Full-scene lowering reports staged cache diagnostics before stack
        // diagnostics, and processes bound owners in mesh/geometry order.
        let mut owners: Vec<_> = objects.filter_map(|old| self.inputs.object(old))
            .filter(|owner| members.as_ref().is_none_or(|members| members.contains(&owner.old)))
            .collect();
        let mut staged = Vec::new();
        let mut stack = Vec::new();
        let mut mesh_order: HashMap<_, _> = owners.iter().map(|owner| (owner.data, usize::MAX)).collect();
        for (index, mesh) in self.file.ids("ME").enumerate() {
            if let Some(order) = mesh_order.get_mut(&mesh.old()) {
                *order = index;
            }
        }
        owners.sort_unstable_by_key(|owner| {
            (mesh_order[&owner.data], owner.data, key(self.namespace, b"evaluated", owner.old))
        });
        for owner in owners {
            let mut current = Vec::new();
            self.mesh(owner.old, &mut current, None, cache, false);
            for warning in current {
                if warning.contains("MESH_SEQUENCE_CACHE") || warning.contains("MESH_CACHE")
                    || warning.contains("unresolved saved cache")
                {
                    let out = if warning.contains("unsupported modifier") || warning.contains("modifier stack failed") {
                        &mut stack
                    } else {
                        &mut staged
                    };
                    if !out.iter().any(|seen: &(usize, String)| seen.1 == warning) {
                        out.push((self.inputs.by_old[&owner.old], warning));
                    }
                }
            }
        }
        staged.sort_by_key(|entry| entry.0);
        warnings.extend(staged.into_iter().chain(stack).map(|(_, warning)| warning));
    }

    pub(crate) fn mesh(
        &self, object: u64, warnings: &mut Vec<String>, slots: Option<&mut Vec<u64>>, cache: &EvalCache,
        independent: bool,
    ) -> Option<Arc<ba_blend::mesh::Mesh>> {
        warnings.extend_from_slice(&self.warnings);
        let owner = self.inputs.object(object)?;
        // This frame is retained only when its inputs cannot change on disk.
        // Slot readers must still receive the same partial output as on a miss.
        let remember_failure = independent && slots.is_none();
        if remember_failure
            && let Some(messages) = self.failed_meshes.lock().unwrap_or_else(|e| e.into_inner()).get(&object)
        {
            warnings.extend_from_slice(messages);
            return None;
        }
        let first_warning = warnings.len();
        let result = self.inputs.mesh(
            &self.file, &self.directory, owner, warnings, true, slots, Some((self.namespace, cache)),
        );
        match result {
            Ok(mesh) => Some(mesh),
            Err(error) => {
                warnings.push(format!("{error:#}"));
                let added = &warnings[first_warning..];
                if remember_failure && added.len() <= 64 && added.iter().map(String::len).sum::<usize>() <= 4096 {
                    let mut failed = self.failed_meshes.lock().unwrap_or_else(|e| e.into_inner());
                    if failed.len() < 64 {
                        failed.insert(object, added.into());
                    }
                }
                None
            }
        }
    }
}

struct PolygonInputs {
    revision: Option<u64>,
    source_stem: Option<std::ffi::OsString>,
    objects: Vec<Object>,
    by_old: HashMap<u64, usize>,
    worlds: HashMap<u64, Mat4>,
    vertex_parents: HashSet<u64>,
    frame: f32,
}

fn evaluate_polygon_mesh_with_options(
    blend: &Blend<'_>,
    dir: &Path,
    object_old: u64,
    frame: f32,
    deform_only: bool,
    warnings: &mut Vec<String>,
    shapes: bool,
    filter: impl Fn(&ba_blend::scene::ModifierSummary) -> bool,
    output_slots: Option<&mut Vec<u64>>,
) -> Result<ba_blend::mesh::Mesh> {
    let mut objects: Vec<_> = blend.objects().collect();
    if let Some(owner) = objects.iter_mut().find(|ob|ob.old==object_old) {
        owner.modifiers.retain(|m|filter(m));
    }
    animation::sample_with_warnings(blend, &mut objects, frame, warnings);
    if deform_only && let Some(owner) = objects.iter_mut().find(|o| o.old == object_old)
        && let Some(first_constructive) = owner.modifiers.iter().position(|m| eval::modifier_visible(blend, m)
            && !rigid::deform_only(&m.kind) && !matches!(m.kind.as_str(), "COLLISION" | "PARTICLE_SYSTEM"))
    {
        owner.modifiers.truncate(first_constructive);
    }
    let inputs = PolygonInputs::new(blend, dir, None, objects, frame, None);
    let owner = inputs.object(object_old).context("missing object")?;
    let result = inputs.mesh(blend, dir, owner, warnings, shapes, output_slots, None);
    result.inspect_err(|error| warnings.push(format!("{error:#}"))).map(|mut mesh| {
        eval::complete_cage(&mut mesh);
        Arc::unwrap_or_clone(mesh)
    })
}

impl PolygonInputs {
    fn new(
        blend: &Blend<'_>, dir: &Path, stem: Option<&std::ffi::OsStr>, mut objects: Vec<Object>, frame: f32,
        revision: Option<u64>,
    ) -> Self {
        let worlds = objects.iter().map(|o| (o.old, matrix(world_transform(o)))).collect();
        let by_old = objects.iter().enumerate().map(|(i, o)| (o.old, i)).collect();
        let vertex_parents = vertex_parent_objects(blend, &objects);
        eval::boolean::bind_materials(blend, &mut objects);
        eval::boolean::bind_linked_materials(blend,dir,&mut objects);
        eval::nodes_geometry::bind(blend, &mut objects);
        Self { objects, by_old, worlds, vertex_parents, frame, source_stem: stem.map(std::ffi::OsStr::to_os_string), revision }
    }

    fn object(&self, old: u64) -> Option<&Object> {
        self.by_old.get(&old).map(|&i| &self.objects[i])
    }

    fn geometry_dependencies(&self, file: &Blend<'_>, owner: &Object) -> HashSet<u64> {
        let mut objects = HashSet::from([owner.old]);
        let mut pending = modifier_targets(file, owner);
        let mut collections = HashSet::new();
        while let Some(old) = pending.pop() {
            if let Some(object) = self.object(old) {
                if objects.insert(old) {
                    pending.extend(modifier_targets(file, object));
                }
            } else if let Some(collection) = file.get(old).filter(|v| v.ty() == "Collection")
                && collections.insert(old)
            {
                pending.extend(collection.list("gobject").map(|link| link.ptr("ob")));
                pending.extend(collection.list("children").map(|link| link.ptr("collection")));
            }
        }
        objects
    }

    #[allow(clippy::too_many_arguments)]
    fn mesh(
        &self, blend: &Blend<'_>, dir: &Path, owner: &Object, warnings: &mut Vec<String>,
        shapes: bool, output_slots: Option<&mut Vec<u64>>, cache: Option<(Id, &EvalCache)>,
    ) -> Result<Arc<ba_blend::mesh::Mesh>> {
        ensure!(owner.ty == ObjectType::Mesh, "the object has no mesh");
        let mesh_old = object_mesh_data_old(blend, owner);
        ensure!(mesh_old != 0, "the object has no mesh");
        let has_active = owner.modifiers.iter().any(|m| {
            eval::modifier_visible(blend, m) && !matches!(m.kind.as_str(), "COLLISION" | "PARTICLE_SYSTEM")
        });
        // Use scene slot IDs so that RNA can borrow the exact viewport cage
        // already evaluated by lowering. Slots never affect polygon topology
        // beyond their count, but do affect the companion render mesh.
        let slot_id = |old| cache.map_or([0; 16], |(namespace, _)| key(namespace, b"MA", old));
        let slots: Vec<Id> = if owner.material_slots.is_empty() {
            vec![slot_id(0)]
        } else {
            owner.material_slots.iter().map(|slot| slot_id(slot.material)).collect()
        };
        let mut remaining = 64_000_000usize;
        let nodes_cage = owner.modifiers.iter().any(|m| m.kind == "NODES" && eval::modifier_visible(blend, m));
        // A Sculpt-mode Multires mesh exposes the cage's RNA columns, not
        // the display mesh lowered from the CCG grids.
        let sculpt_multires = blend.evaluation() == ba_blend::scene::InstanceMode::Viewport
            && blend.get(owner.old).is_some_and(|object| object.int("mode") == 2)
            && owner.modifiers.iter().any(|m| m.kind == "MULTIRES" && eval::modifier_visible(blend, m));
        let key_for = |mesh: Option<&ba_blend::mesh::Mesh>| (has_active && !sculpt_multires && mesh_old == owner.data
            && !self.vertex_parents.contains(&owner.old)).then(|| {
            let (_, cache) = cache?;
            eval::evaluated_geometry_cache::key_with_worlds(blend, mesh, owner, &slots, Some(&self.worlds)).map(|key| {
                let key = if nodes_cage {
                    // The viewport renderer can build a proxy for a non-mesh
                    // component. That proxy is not the object's evaluated mesh.
                    let mut hash = blake3::Hasher::new();
                    hash.update(b"Geometry Nodes RNA mesh component");
                    hash.update(&key);
                    *hash.finalize().as_bytes()
                } else { key };
                (&cache.1, key)
            })
        }).flatten();
        let cache_key = key_for(None);
        let mut output_slots = output_slots;
        let mut publish = |mesh:&ba_blend::mesh::Mesh| {
            if let Some(output) = output_slots.take() {
                if let Some(evaluated) = mesh.evaluated_material_slots.as_deref() {
                    output.extend_from_slice(evaluated);
                } else {
                    output.extend(owner.material_slots.iter().map(|slot| slot.material));
                }
            }
        };
        if let Some((cache, key)) = cache_key {
            if let Some(cage) = cache.polygon(key, Some(&mut remaining))
                .or_else(|| cache.diagnostic_polygon(key, &owner.name, &mut remaining, warnings))
            {
                publish(&cage);
                return Ok(cage);
            }
        }
        #[cfg(test)]
        if has_active || shapes && blend.get(mesh_old).is_some_and(|raw| raw.ptr("key") != 0) {
            EVAL_COUNTS.with(|counts| counts.borrow_mut().mesh_lowers += 1);
        }
        let mut rig = rigs::Sample::default();
        // Local stacks and shape keys have no rig, physics, or geometry
        // targets. A foreign stack may need a dependent object's skin, but
        // evaluating it must not deform all other users of that armature.
        if has_active && owner.modifiers.iter().any(|m| eval::modifier_visible(blend, m)
            && !eval::evaluated_geometry_cache::independent(blend, m))
        {
            let dependencies = self.geometry_dependencies(blend, owner);
            rig = rigs::evaluate_geometry_for(
                blend, dir, self.source_stem.as_deref(), &self.objects, self.frame, &dependencies,
                self.revision.zip(cache.map(|(_, cache)| &cache.3)),
            );
            warnings.append(&mut rig.cache_warnings);
        }
        let rigs::Sample { skins, poses, cache_meshes, .. } = &rig;
        let skin = (shapes || owner.modifiers.iter().any(|m| m.kind == "ARMATURE"))
            .then(|| skins.get(&owner.old).cloned()).flatten();
        let mut mesh = match cache {
            Some((_, cache)) => cache.authored_cage(blend, mesh_old)?,
            None => Arc::new(blend.mesh(mesh_old)?),
        };
        if shapes && skin.is_none() && blend.get(mesh.old).is_some_and(|v| v.ptr("key") != 0) {
            let locked = shapes::locked_key(blend, owner.old);
            let positions = cache.and_then(|(_, cache)| {
                cache.2.shape_positions(blend, &mesh, locked, self.frame, warnings)
            }).unwrap_or_else(|| shapes::positions_for_key_with_warnings(blend, locked, &mesh, self.frame, warnings));
            match positions {
                Ok(positions) => {
                    let custom_normals = mesh.custom_normals.is_some();
                    let mut deformed = mesh.with_replaced_positions(positions, false);
                    if custom_normals {
                        blend.refresh_deformed_custom_normals(&mut deformed)?;
                    }
                    mesh = Arc::new(deformed);
                }
                Err(error) => warnings.push(format!("Mesh '{}': shape keys failed: {error:#}", mesh.name)),
            }
        }
        if !has_active {
            publish(&mesh);
            return Ok(mesh);
        }
        let cache_key = if cache_key.is_none() && skin.is_none()
            && blend.get(mesh_old).is_some_and(|raw| raw.ptr("key") != 0)
        {
            // Animated shape keys are part of the cache identity through the
            // sampled positions, not just through the key datablock revision.
            let shaped = key_for(Some(&mesh));
            if let Some((cache, key)) = shaped
                && let Some(cage) = cache.polygon(key, Some(&mut remaining))
            {
                publish(&cage);
                return Ok(cage);
            }
            shaped
        } else {
            cache_key
        };
        let nodes = eval::NodesContext::new(&self.objects, skins, &self.worlds, poses)
            .with_vertex_parents(&self.vertex_parents)
            .with_simzone_dir(dir)
            .with_point_cache_stem(self.source_stem.as_deref())
            .with_cache_meshes(cache_meshes)
            .with_geometry_cache(cache.map(|(_, cache)| &cache.1))
            .with_paint(self.frame, self.revision.zip(cache.map(|(_, cache)| cache.3.physics(blend.evaluation()))));
        let modifier_error = || format!("Object '{}': modifier stack failed", owner.name);
        if skin.is_none() && is_local_subdivision(owner) {
            let cage = eval::subdivision_polygon(
                blend, &mesh, owner, &slots, &mut remaining, &nodes, warnings, cache_key,
            ).with_context(modifier_error)?;
            publish(&cage);
            return Ok(cage);
        }
        if nodes_cage || sculpt_multires || (cache.is_some() && owner.modifiers.iter().filter(|m| eval::modifier_visible(blend, m)).all(|m| {
            matches!(m.kind.as_str(), "ARMATURE" | "DISPLACE" | "ARRAY" | "MIRROR"
                | "SOLIDIFY" | "SUBSURF" | "WELD" | "COLLISION")
        })) {
            let initial = remaining;
            let warnings_before = warnings.len();
            let (cage, conversion) = eval::polygon_cage(
                blend, mesh, owner, &slots, skin, &mut remaining, &nodes, warnings,
            ).with_context(modifier_error)?;
            if let Some((cache, revision)) = cache_key && warnings.len() == warnings_before {
                let prepared = conversion.filter(|_| eval::evaluated_geometry_cache::mode_independent(blend, owner));
                cache.insert_polygon(revision, &cage, initial - remaining, prepared);
                cache.alias(revision, revision, owner.old);
            }
            publish(&cage);
            return Ok(cage);
        }
        let mut mesh = Arc::unwrap_or_clone(mesh);
        let mut cage = None;
        eval::lower_in_with_cage_warnings(
            blend, &mut mesh, owner, &slots, skin, &mut remaining, &nodes, Some(&mut cage), warnings,
        )
        .with_context(modifier_error)?;
        if let Some((cache, key)) = cache_key
            && let Some(cage) = cache.polygon(key, None)
        {
            publish(&cage);
            return Ok(cage);
        }
        let cage = cage.context("the modifiers leave no polygon mesh")?;
        publish(&cage);
        Ok(cage)
    }
}

pub(crate) fn studio_settings(file: &Blend<'_>) -> Result<serde_json::Value> {
    let sc = file.ids("SC").next().context("no scene")?;
    let placeholders: Vec<_> = file
        .ids("OB")
        .filter_map(|o| {
            let name = o.id_name();
            if !matches!(name, "Camera" | "Light") {
                return None;
            }
            let flags = if o.field("visibility_flag").is_some() {
                o.int("visibility_flag")
            } else {
                o.int("restrictflag")
            };
            (flags & 7 == 7).then_some(name)
        })
        .collect();
    Ok(
        serde_json::json!({"placeholders":placeholders,"width":sc.int("r.xsch"),"height":sc.int("r.ysch"),"fps":sc.int("r.frs_sec"),"samples":sc.int("eevee.taa_render_samples")}),
    )
}
