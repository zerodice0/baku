//! One authoring document for session, asset, mesh and script adapters.
//!
//! An edit constructs a candidate SDNA stream and evaluates it before publishing
//! either half. Handles name a block *and* its lifetime, never a byte offset.
//! A checkpoint pins the original bytes and the evaluated graph together.
#![forbid(unsafe_code)]
mod actions;
pub mod apimesh;
pub use apimesh::{api_mesh_normals, api_mesh_triangles, mesh_split_mapping, normals_domain as api_mesh_normals_domain, smooth_groups as api_mesh_smooth_groups, tangents as api_mesh_tangents};
pub use ids::grease_pencil::{GpBakeSource,GpEvaluatedLayer,GpVectorAttribute,GpVectorGeometry,GpView};
pub use actions::BoundAction;
mod authoring;
mod assets;
pub use assets::AssetJob;
mod geometry_compare;
mod legacy_curves;
pub use legacy_curves::{LegacyBezierPoint, LegacyEditPoint, LegacyEditSpline, LegacyFontChar, LegacyFontEdit, LegacySplineGeometry, fit_draw_stroke};
pub use custom::{ListEntryEdit, RegisteredFields, RegisteredProperty};
mod rays;
pub mod screen_session;
mod working_space;
pub mod session_jobs;
pub mod screen_fields;
pub mod screen_layout;
pub mod spreadsheet;
mod screen_camera;
mod screen_spaces;
mod undo;
pub use undo::SavedScene;
mod animation;
pub use animation::BakedFcurveKeys;
pub mod transform;
pub use animation::author::{AnimationEditorRequest, KeyFilter, KeySegmentEdit, KeyValueEdit, KeyframeMerge, KeyframeOffset, KeyframePaste, KeyframeValueOffset, NlaEditTime};
mod bulk;
pub(crate) use bulk::position_payload;
pub use bulk::{AuthoredMeshColumns, EditFaceGeometry, MeshAttributeColumn, MeshAttributeDomain, MeshAttributeInfo, MeshAttributeType, MeshAttributeValues, MeshFaceVertices, MeshFloatColumn, MeshLoopTriangle, PaintCurveRow};
pub use crate::blend_bridge::MeshDataTransfer;
mod custom;
pub mod drivers;
mod edit;
mod epochs;
pub mod deformable;
mod fields;
mod generated_rna;
pub use fields::FieldEdits;
pub mod frame_data;
mod shader_nodes;
pub use shader_nodes::StorageField;
mod shader_slots;
mod stack;
pub use stack::StackDecline;
#[cfg(test)]
mod tests;
pub use epochs::Subscription;
mod error;
pub mod eval;
pub mod geom;
pub mod gpu_gate;
mod ids;
pub use ids::{GpSelectionEdit, SingleUserOptions};
mod inspect;
mod library;
pub use library::{LibraryChange, LibraryRead};
mod outliner_collections;
mod outliner_previews;
pub mod outliner_tree;
mod light_linking;
mod object_visibility;
mod object_scene_ops;
mod object_probe_bake;
mod object_cache;
mod object_mesh_ops;
pub mod media;
pub mod mesh;
mod nested;
pub use nested::ParticleRnaFrame;
mod node_edit;
pub use node_edit::{NodeExecution, NodeProfile};
pub(crate) use node_edit::{captures_geometry_profile, record_geometry_node};
mod preferences;
mod editor_clipboard;
mod editor_console;
pub use editor_console::ConsoleLine;
use editor_clipboard::EditorClipboard;
mod simzone;
mod sequencer_edit;
mod sequencer_sound;
pub use simzone::{SimzoneBake, SimzoneTarget};
pub mod vse {
    pub use super::sequencer_sound::{AudioBake, AudioPose, SceneAudioBake, packed_sound_bytes};
    pub use super::nested::vse::{NewStrip, bounds, content_length, fps, name, nearest_disjoint_offset, rate, record_type, source_frame};
}
mod particle_lists;
mod particle_edit;
pub(crate) use particle_edit::PARTICLE_ORIGINAL_SPACE;
mod pointcloud_edit;
mod curve_editor;
mod paths;
mod project_browser;
pub use project_browser::{FileBrowserState, FileEditorRequest, FileSelectGesture, FileTrashConfirmation,
    browser_file_type,browser_glob_match,browser_natural_cmp};
mod project_config;
pub use project_config::{BlenderProject, ProjectTable, ProjectValue, encode_project_table, parse_project_table};
mod project_media;
pub use project_media::{ExternalPath, PackedEntry, PackedNodeBake};
mod armature_join;
mod pose;
mod pose_ops;
mod rig_heat;
pub use rig_heat::{spatial_mirror_vertices, topology_mirror_vertices};
mod rig_heat_system;
mod rig_constraints;
mod rig_vrm;
pub use rig_vrm::VrmRig;
pub use animation::pose_action::decode_pose_action;
mod rig_pose_asset;
pub use light_linking::LightLink;
pub use pose::{BendyBoneRestDelta, EvaluatedBone, EvaluatedPose, PoseClipboardTransform};
mod properties;
mod screen_rna;
pub use properties::init_studio_cycles;
pub(crate) use properties::cryptomatte_code;
pub mod render;
pub mod xr;
mod grease_pencil_splines;
pub use render::{RenderCancel, RenderOutput, preview_mesh, render_preview_raster_with_options};
mod reset;
mod startup;
pub use startup::APP_TEMPLATES;
mod rna;
pub use rna::{RnaRef, RnaValue};
mod types;
mod tracking_data;
mod tracking_rna;
mod tracking_edit;
mod tracking_cache;
pub use tracking_cache::TrackingFrame;
pub use tracking_data::TrackingMarker;
pub use tracking_edit::{PlaneMarker,TrackEdit};
mod users;

use crate::{SceneStore, cycles_live::LiveRenderer, file_source};
use ba_blend::{Blend, Compression, Value};
use ba_scene_graph::{H, Snapshot};
use edit::{Edit, Key};
pub use error::*;
use rustc_hash::FxHashMap;
pub use reset::ResetSpec;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};
use types::unique_name;
pub use types::{Handle, HandleTable, Kind};

static GENERATION: AtomicU64 = AtomicU64::new(1);
fn generation() -> u64 {
    GENERATION.fetch_add(1, Ordering::Relaxed)
}

fn empty_snapshot() -> Arc<Snapshot> {
    static EMPTY: OnceLock<Arc<Snapshot>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| {
        Arc::new(
            ba_scene_graph::Scene::default()
                .build()
                .expect("empty BSG1 snapshot"),
        )
    }))
}

/// Cached direct members of one collection. Object enumeration keeps list
/// order, while link membership and removal do not move the remaining members.
#[derive(Clone, Debug, Default)]
pub(super) struct CollectionData {
    pub links: Vec<(u64, u64)>,
    pub children: Vec<(u64, u64)>,
    pub objects: BTreeMap<usize, u64>,
    next_object: usize,
    duplicate_links: usize,
    by_object: HashMap<u64, (usize, Vec<u64>)>,
    link_pos: HashMap<u64, usize>,
}

impl CollectionData {
    pub(super) fn object_links(&self, object: u64) -> &[u64] {
        self.by_object
            .get(&object)
            .map_or(&[], |(_, links)| links.as_slice())
    }
    fn add_link(&mut self, link: u64, object: u64) {
        self.link_pos.insert(link, self.links.len());
        self.links.push((link, object));
        let (_, links) = self.by_object.entry(object).or_insert_with(|| {
            let index = self.next_object;
            self.next_object += 1;
            self.objects.insert(index, object);
            (index, Vec::new())
        });
        self.duplicate_links += usize::from(!links.is_empty());
        links.push(link);
    }
    fn remove_link(&mut self, link: u64, object: u64) {
        if let Some(pos) = self.link_pos.remove(&link) {
            self.links.swap_remove(pos);
            if let Some((moved_link, _)) = self.links.get(pos).copied() {
                self.link_pos.insert(moved_link, pos);
            }
        }
        if let Some((index, links)) = self.by_object.get_mut(&object) {
            let before = links.len();
            links.retain(|old| *old != link);
            self.duplicate_links -= before.saturating_sub(1) - links.len().saturating_sub(1);
            if links.is_empty() {
                self.objects.remove(index);
                self.by_object.remove(&object);
            }
        }
    }
}

/// Cached object bases of one view layer: object address -> base addresses.
#[derive(Clone, Debug, Default)]
pub(super) struct ViewData {
    bases: FxHashMap<u64, u64>,
    duplicate_bases: FxHashMap<u64, Vec<u64>>,
    selected: BTreeMap<usize, u64>,
    positions: FxHashMap<u64, usize>,
    order: Vec<u64>,
}

impl ViewData {
    pub(super) fn contains_object(&self, object: u64) -> bool {
        self.bases.contains_key(&object)
    }
    pub(super) fn bases_for(&self, object: u64) -> &[u64] {
        if let Some(bases) = self.duplicate_bases.get(&object) {
            bases.as_slice()
        } else {
            self.bases.get(&object).map_or(&[], std::slice::from_ref)
        }
    }
    fn add_base(&mut self, object: u64, base: u64) {
        use std::collections::hash_map::Entry;
        match self.bases.entry(object) {
            Entry::Vacant(slot) => { slot.insert(base); }
            Entry::Occupied(first) => {
                self.duplicate_bases.entry(object)
                    .or_insert_with(|| vec![*first.get()]).push(base);
            }
        }
    }
    fn remove_base(&mut self, object: u64, base: u64) {
        if let Some(bases) = self.duplicate_bases.get_mut(&object) {
            bases.retain(|&old| old != base);
            if let Some(first) = bases.first() {
                self.bases.insert(object, *first);
            } else {
                self.bases.remove(&object);
            }
            if bases.len() < 2 {
                self.duplicate_bases.remove(&object);
            }
        } else if self.bases.get(&object) == Some(&base) {
            self.bases.remove(&object);
        }
    }
    fn record_base(&mut self, base: u64, position: Option<usize>) -> usize {
        let position = if let Some(position) = position {
            self.order[position] = base;
            position
        } else {
            let position = self.order.len();
            self.order.push(base);
            position
        };
        self.positions.insert(base, position);
        position
    }
    fn compact_order(&mut self) {
        let selected = std::mem::take(&mut self.selected);
        self.order.retain(|&base| base != 0);
        for (i, &base) in self.order.iter().enumerate() {
            let position = self.positions.get_mut(&base).unwrap();
            if selected.contains_key(position) {
                self.selected.insert(i, base);
            }
            *position = i;
        }
    }
    fn is_selected(&self, base: u64) -> bool {
        self.selected.contains_key(&self.positions[&base])
    }
    fn set_selected(&mut self, base: u64, select: bool) {
        let position = self.positions[&base];
        if select {
            self.selected.insert(position, base);
        } else {
            self.selected.remove(&position);
        }
    }
}

#[derive(Default)]
pub(super) struct DomCache {
    inner: Mutex<CacheInner>,
    gp_drawings: Mutex<render::grease_pencil::DrawingCache>,
    default_shader_tree: Mutex<Option<Arc<shader_slots::ShaderTreeTemplate>>>,
    action_reads: animation::ActionReads,
    sequencer_audio_bake: Mutex<Option<(u64, Arc<sequencer_sound::AudioBake>)>>,
    ray_scene: Mutex<rays::SceneCache>,
    ray_meshes: Mutex<rays::MeshCache>,
    position_bounds: Mutex<bulk::PositionBoundsCache>,
    inspect_meshes: Mutex<inspect::MeshSummaries>,
    fluid_replay: Mutex<HashMap<Handle, Box<dyn std::any::Any + Send>>>,
    fluid_replay_domains: Mutex<Option<(Handle,u64,Arc<[(Handle,Handle)]>)>>,
}

#[derive(Default)]
struct CacheInner {
    collections: im::HashMap<Key, Arc<CollectionData>>,
    views: im::HashMap<Key, Arc<ViewData>>,
    // Once loaded, membership changes are indexed by object without visiting
    // unrelated IDs or decoding their pointer fields.
    object_collections_complete: bool,
    object_collections: HashMap<u64, Vec<(Key, u64)>>,
}

fn scan_collection(value: Value<'_>) -> CollectionData {
    let mut data = CollectionData::default();
    let mut ob_offset = None;
    for link in value.list("gobject") {
        let old = link.old();
        let object = match *ob_offset.get_or_insert_with(|| link.path_offset("ob").map(|(offset, _)| offset)) {
            Some(offset) => link.ptr_at(offset),
            None => link.ptr("ob"),
        };
        if object != 0 {
            data.add_link(old, object);
        } else {
            data.link_pos.insert(old, data.links.len());
            data.links.push((old, 0));
        }
    }
    let mut collection_offset = None;
    data.children = value
        .list("children")
        .map(|link| {
            let child = match *collection_offset.get_or_insert_with(|| link.path_offset("collection").map(|(offset, _)| offset)) {
                Some(offset) => link.ptr_at(offset),
                None => link.ptr("collection"),
            };
            (link.old(), child)
        })
        .collect();
    data
}

fn active_view_layer_record<'a>(file: &'a Blend<'a>, scene: Value<'a>) -> Option<Value<'a>> {
    let active = file.ids("GLOB").next().map_or(0, |glob| glob.ptr("cur_view_layer"));
    scene.list("view_layers").find(|layer| layer.old() == active)
        .or_else(|| scene.list("view_layers").next())
}

fn scan_view(value: Value<'_>) -> ViewData {
    let mut data = ViewData::default();
    let mut object_offset = None;
    let mut flag_layout = None;
    for base in value.list("object_bases") {
        let old = base.old();
        data.record_base(old, None);
        let object = match *object_offset.get_or_insert_with(|| base.path_offset("object").map(|(offset, _)| offset)) {
            Some(offset) => base.ptr_at(offset),
            None => base.ptr("object"),
        };
        if object != 0 {
            data.add_base(object, old);
        }
        let flags = match *flag_layout.get_or_insert_with(|| base.path_layout("flag").map(|(offset, size, _)| (offset, size))) {
            Some((offset, size)) => base.uint_at(offset, size) as i64,
            None => base.int("flag"),
        };
        if flags & 1 != 0 {
            data.set_selected(old, true);
        }
    }
    data
}

fn collection_data(
    cache: Option<&DomCache>,
    key: Key,
    value: Value<'_>,
) -> Arc<CollectionData> {
    let Some(cache) = cache else {
        return Arc::new(scan_collection(value));
    };
    let mut inner = cache.inner.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(data) = inner.collections.get(&key) {
        return Arc::clone(data);
    }
    let data = Arc::new(scan_collection(value));
    inner.collections.insert(key, Arc::clone(&data));
    data
}

fn view_data(
    cache: Option<&DomCache>,
    key: Key,
    value: Value<'_>,
) -> Arc<ViewData> {
    let Some(cache) = cache else {
        return Arc::new(scan_view(value));
    };
    let mut inner = cache.inner.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(data) = inner.views.get(&key) {
        return Arc::clone(data);
    }
    let data = Arc::new(scan_view(value));
    inner.views.insert(key, Arc::clone(&data));
    data
}

impl DomCache {
    fn fork_topology(&self) -> Self {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self {
            inner: Mutex::new(CacheInner {
                collections: inner.collections.clone(),
                views: inner.views.clone(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn reset(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.collections.clear();
        inner.views.clear();
        inner.object_collections.clear();
        inner.object_collections_complete = false;
        drop(inner);
        *self.position_bounds.lock().unwrap_or_else(|e| e.into_inner()) = bulk::PositionBoundsCache::default();
        *self.ray_scene.lock().unwrap_or_else(|e| e.into_inner()) = rays::SceneCache::default();
    }

    fn reclaim(&self) {
        // Collection membership, bounds and inspection summaries are compact
        // indexes. Keep them; rebuilding them can touch all scene geometry.
        *self.ray_scene.lock().unwrap_or_else(|e| e.into_inner()) = Default::default();
        *self.ray_meshes.lock().unwrap_or_else(|e| e.into_inner()) = Default::default();
    }

    fn object_collection_links(&self, file: &Blend<'_>, old: u64, batch: bool) -> Vec<(Key, u64)> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.object_collections_complete && !inner.object_collections.contains_key(&old) {
            let mut links = HashMap::<u64, Vec<(Key, u64)>>::new();
            let mut scoped = Vec::new();
            let mut collect = |key, collection: Value<'_>| {
                for link in collection.list("gobject") {
                    let object = link.ptr("ob");
                    if batch && object != 0 {
                        links.entry(object).or_default().push((key, link.old()));
                    } else if !batch && object == old {
                        scoped.push((key, link.old()));
                    }
                }
            };
            for scene in file.ids("SC") {
                if let Some(collection) = scene.follow("master_collection") {
                    collect(Key::data(scene.old(), collection.old()), collection);
                }
            }
            for collection in file.ids("GR") {
                collect(Key::id(collection.old()), collection);
            }
            if batch {
                inner.object_collections = links;
                inner.object_collections_complete = true;
            } else {
                inner.object_collections.insert(old, scoped);
            }
        }
        inner.object_collections.get(&old).cloned().unwrap_or_default()
    }

    fn classify_key(file: &Blend<'_>, key: Key) -> u8 {
        if key.is_data() && file.local_block_meta(key.owner, key.old).is_some_and(|b| b.sdna == 0) {
            return 0;
        }
        let Ok(value) = key.value(file) else {
            return 0;
        };
        match value.ty() {
            "Collection" => 1,
            "ViewLayer" => 2,
            "Object" => 3,
            _ => 0,
        }
    }

    fn invalidate_changed_bases(&self, blend: &Blend<'_>, delta: &ba_blend::BlockDelta) {
        let mut invalidate = None;
        for (owner, old, bytes) in &delta.changed_data {
            let Some(base) = blend.get(*owner).and_then(|id| id.local_get(*old)).filter(|value| value.ty() == "Base") else { continue };
            if ["flag", "object"].iter().any(|field| base.field(field).is_some_and(|field| {
                let offset = field.offset() - base.offset();
                field.bytes() != &bytes[offset..offset + field.bytes().len()]
            })) {
                invalidate.get_or_insert_with(HashSet::new).insert(*owner);
            }
        }
        if let Some(owners) = invalidate {
            self.inner.lock().unwrap_or_else(|e| e.into_inner())
                .views.retain(|key, _| !owners.contains(&key.owner));
        }
    }

    fn apply_edit_classified(
        &self,
        ops: &[edit::CacheOp],
        changed: &[(Key, u8)],
        deleted: &[(Key, u8)],
    ) {
        if ops.is_empty() && changed.is_empty() && deleted.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut handled: HashSet<Key> = HashSet::new();
        let mut prior_base_positions = HashMap::new();
        for op in ops {
            match op {
                edit::CacheOp::ObjectCreated { old } => {
                    inner
                        .object_collections
                        .insert(*old, Vec::new());
                }
                edit::CacheOp::ObjectDeleted { old } => {
                    inner.object_collections.remove(old);
                }
                edit::CacheOp::CollectionLinkAdded {
                    collection,
                    link,
                    object,
                } => {
                    handled.insert(*collection);
                    if let Some(entry) = inner.collections.get_mut(collection) {
                        Arc::make_mut(entry).add_link(*link, *object);
                    }
                    if inner.object_collections_complete {
                        inner.object_collections.entry(*object).or_default().push((*collection, *link));
                    } else if let Some(entry) = inner.object_collections.get_mut(object) {
                        entry.push((*collection, *link));
                    }
                }
                edit::CacheOp::CollectionLinkRemoved {
                    collection,
                    link,
                    object,
                } => {
                    handled.insert(*collection);
                    if let Some(entry) = inner.collections.get_mut(collection) {
                        Arc::make_mut(entry).remove_link(*link, *object);
                    }
                    if let Some(entry) = inner.object_collections.get_mut(object) {
                        entry.retain(|&(key, old)| key != *collection || old != *link);
                    }
                }
                edit::CacheOp::CollectionChildAdded {
                    collection,
                    link,
                    child,
                } => {
                    handled.insert(*collection);
                    if let Some(entry) = inner.collections.get_mut(collection) {
                        Arc::make_mut(entry).children.push((*link, *child));
                    }
                }
                edit::CacheOp::CollectionChildRemoved {
                    collection,
                    link,
                    child,
                } => {
                    handled.insert(*collection);
                    if let Some(entry) = inner.collections.get_mut(collection) {
                        Arc::make_mut(entry).children.retain(|pair| pair != &(*link, *child));
                    }
                }
                edit::CacheOp::ViewBaseAdded {
                    view_layer,
                    base,
                    object,
                    selected,
                } => {
                    handled.insert(*view_layer);
                    if let Some(entry) = inner.views.get_mut(view_layer) {
                        let entry = Arc::make_mut(entry);
                        let position = entry.record_base(*base, prior_base_positions.remove(&(*view_layer, *base)));
                        entry.add_base(*object, *base);
                        if *selected {
                            entry.selected.insert(position, *base);
                        }
                    }
                }
                edit::CacheOp::ViewBaseRemoved {
                    view_layer,
                    base,
                    object,
                } => {
                    handled.insert(*view_layer);
                    if let Some(entry) = inner.views.get_mut(view_layer) {
                        let bases = Arc::make_mut(entry);
                        if let Some(position) = bases.positions.remove(base) {
                            bases.selected.remove(&position);
                            bases.order[position] = 0;
                            // A retargeted Base stays where it was in the list.
                            prior_base_positions.insert((*view_layer, *base), position);
                        }
                        bases.remove_base(*object, *base);
                    }
                }
                edit::CacheOp::CollectionDeleted { key } => {
                    inner.collections.remove(key);
                    inner.object_collections.clear();
                    inner.object_collections_complete = false;
                }
            }
        }
        // A remove/add pair can reuse its old slot until all CacheOps have been applied.
        for (layer, _) in prior_base_positions.into_keys() {
            if let Some(view) = inner.views.get_mut(&layer)
                && view.order.len() - view.positions.len() > view.positions.len()
            {
                Arc::make_mut(view).compact_order();
            }
        }
        for &(key, kind) in changed {
            if handled.contains(&key) {
                continue;
            }
            if kind == 1 {
                inner.collections.remove(&key);
                inner.object_collections.clear();
                inner.object_collections_complete = false;
            } else if kind == 2 {
                inner.views.remove(&key);
            }
        }
        for &(key, kind) in deleted {
            if kind == 1 {
                inner.collections.remove(&key);
                inner.object_collections.clear();
                inner.object_collections_complete = false;
            } else if kind == 2 {
                inner.views.remove(&key);
            } else if kind == 3 {
                inner.object_collections.remove(&key.old);
            }
        }
    }
}

#[derive(Default)]
struct LazyDoc {
    flushed: OnceLock<Arc<Document>>,
    sampled_channels: OnceLock<Result<Option<Blend<'static>>>>,
    transforms: Arc<OnceLock<Arc<crate::blend_bridge::TransformFrame>>>,
    scoped_geometry_transforms: OnceLock<bool>,
    published: AtomicU64,
    polygon_path_dependent: OnceLock<bool>,
    polygon_scope_owner: OnceLock<Option<u64>>,
    polygon_frame: Arc<OnceLock<crate::blend_bridge::PolygonFrame>>,
    row_dependencies: Arc<OnceLock<Option<Vec<u64>>>>,
    row_validation: Arc<OnceLock<bool>>,
    topology_validation: OnceLock<bool>,
    cold_validated: OnceLock<ColdValidation>,
    viewport_modifiers: Arc<OnceLock<Option<ViewportModifierReads>>>,
}

#[derive(Clone, Default)]
struct ColdValidation {
    stable_shading: bool,
    /// All object animation bindings have been discovered, not just edits.
    frame_scope: bool,
    /// The verified action and world matrix for this revision's sampled time.
    animated: im::HashMap<u64, crate::blend_bridge::ColdObjectSample>,
    shader_lights: im::HashSet<u64>,
    /// Raw AnimData ownership is independent of the current frame sample.
    channel_owners: Arc<OnceLock<Vec<([u8; 2], u64)>>>,
}

type ViewportModifierReads = HashMap<u64, (eval::PolygonRead, Vec<Option<Handle>>)>;

#[derive(Clone)]
struct PendingStudioProp {
    target: Handle,
    key: String,
    value: String,
}

#[derive(Clone, Copy)]
struct PendingBindAction {
    owner: Handle,
    action: Handle,
    slot: i32,
    need_adt: bool,
}

/// What a [`NativeEngine::publish_meshes`] run wrote.
pub struct MeshPublish<T> {
    pub value: T,
    /// Meshes the run wrote.
    pub meshes: Vec<WrittenMesh>,
    /// Objects the run created on those meshes.
    pub objects: Vec<Handle>,
}

pub struct WrittenMesh {
    pub mesh: Handle,
    /// Its geometry was checked column by column as it was written.
    pub typed: bool,
    /// The run created it, and only new objects of the run use it.
    pub new: bool,
}

/// Append a wall-time sample to the file named by `BAKU_TRACE_FILE_PHASES`.
pub fn file_phase(label: &'static str) -> impl Drop {
    use std::io::Write as _;
    use std::sync::LazyLock;
    static TRACE: LazyLock<Option<std::fs::File>> = LazyLock::new(|| {
        let path = std::env::var_os("BAKU_TRACE_FILE_PHASES")?;
        std::fs::OpenOptions::new().create(true).append(true).open(path).ok()
    });
    struct Timer(&'static str, Option<std::time::Instant>);
    impl Drop for Timer {
        fn drop(&mut self) {
            if let (Some(started), Some(mut file)) = (self.1, TRACE.as_ref()) {
                let _ = writeln!(file, "{} {}", self.0, started.elapsed().as_micros());
            }
        }
    }
    Timer(label, TRACE.is_some().then(std::time::Instant::now))
}

pub(crate) struct ModalPhase(&'static str, Option<std::time::Instant>);

pub(crate) fn modal_phase(label: &'static str) -> ModalPhase {
    static ENABLED: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("BAKU_TRACE_MODAL").is_some());
    ModalPhase(label, (*ENABLED).then(std::time::Instant::now))
}

impl Drop for ModalPhase {
    fn drop(&mut self) {
        if let Some(start) = self.1 { eprintln!("BAKU_EVAL {} {}", self.0, start.elapsed().as_micros()); }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalEditKind {
    Frame,
    Transform,
    Pose,
    ObjectName,
    ObjectStructure,
    LocalAnimation,
    LocalModifier,
    ApplyModifier,
    Material,
}

/// Proven local changes since the last evaluated revision.
#[derive(Clone)]
struct LocalEdits {
    kind: LocalEditKind,
    base: u64,
    plain_mesh_basis: bool,
    owners: im::HashSet<u64>,
    pose_channels: im::HashMap<u64, im::HashSet<u64>>,
    /// Modifier stacks dirtied independently of their source mesh ID.
    modifiers: im::HashSet<u64>,
    applied_modifiers: im::HashSet<u64>,
    keyframes: im::HashSet<u64>,
    frame_changed: bool,
    meshes: im::HashSet<u64>,
    material_owners: im::HashSet<u64>,
    links: im::Vector<(u64, u64, bool)>,
    child_links: im::Vector<(u64, u64)>,
    /// View-layer base changes as `(layer, object, added)`, in edit order.
    bases: im::Vector<(u64, u64, bool)>,
}

impl LocalEdits {
    fn new(kind: LocalEditKind, base: u64, plain_mesh_basis: bool) -> Self {
        Self {
            kind, base, plain_mesh_basis,
            owners: im::HashSet::new(), pose_channels: im::HashMap::new(),
            modifiers: im::HashSet::new(), applied_modifiers: im::HashSet::new(),
            keyframes: im::HashSet::new(), frame_changed: kind == LocalEditKind::Frame,
            meshes: im::HashSet::new(), material_owners: im::HashSet::new(), links: im::Vector::new(),
            child_links: im::Vector::new(), bases: im::Vector::new(),
        }
    }
}

impl LocalEditKind {
    fn merge(self, next: Self) -> Option<Self> {
        if self == next || next == Self::Frame {
            return Some(self);
        }
        if self == Self::Frame {
            return Some(next);
        }
        if matches!((self, next), (Self::Transform, Self::LocalAnimation) | (Self::LocalAnimation, Self::Transform)) {
            return Some(Self::LocalAnimation);
        }
        (self != Self::Pose && next != Self::Pose).then_some(Self::ObjectStructure)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum MeshEditKind {
    Positions,
    Uv,
    Color,
    Shading,
    Weights,
    UnlinkedCopy,
    Points,
    Edges,
    Faces,
    Corners,
}

#[derive(Clone, Default)]
pub(super) struct MeshRowRanges {
    spans: im::OrdMap<usize, usize>,
}

impl MeshRowRanges {
    fn insert(&mut self, range: std::ops::Range<usize>) {
        let (mut start, mut end) = (range.start, range.end);
        if start >= end { return; }
        if let Some((&prior_start, &prior_end)) = self.spans.range(..=start).next_back()
            && prior_end >= start
        {
            start = prior_start;
            end = end.max(prior_end);
            self.spans.remove(&prior_start);
        }
        while let Some((&next_start, &next_end)) = self.spans.range(start..=end).next() {
            end = end.max(next_end);
            self.spans.remove(&next_start);
        }
        self.spans.insert(start, end);
    }

    pub(super) fn spans(&self) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
        self.spans.iter().map(|(&start, &end)| start..end)
    }
}

type MeshRows = im::HashMap<(u64, MeshEditKind), MeshRowRanges>;

#[derive(Clone)]
pub(super) struct MeshRowEdits {
    base: u64,
    ranges: MeshRows,
}

impl MeshRowEdits {
    pub(super) fn base_plan_rev(&self) -> u64 {
        self.base
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (u64, MeshEditKind, &MeshRowRanges)> + '_ {
        self.ranges.iter().map(|(&(old, kind), rows)| (old, kind, rows))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MeshTopologyProof {
    /// The writer checked all of the render input columns it replaced.
    Typed,
    /// The writer checked the new rows and kept the rest of a validated cage.
    Local,
    /// A custom column or coordinate range needs the general cage checks.
    Inspect,
}

#[derive(Clone)]
struct MeshTopologyEdits {
    base: u64,
    plain_base: bool,
    import_only: bool,
    meshes: im::HashMap<u64, MeshTopologyProof>,
    /// Meshes written since a command boundary last checked them. Any edit
    /// that could change a checked cage drops this whole record instead.
    unchecked: im::HashSet<u64>,
    validated: bool,
    positions: im::HashMap<u64, MeshRowRanges>,
    unlinked_copies: im::HashSet<u64>,
    new_objects: im::HashSet<u64>,
}

impl MeshTopologyEdits {
    fn new(base: u64, plain_base: bool) -> Self {
        Self {
            base, plain_base, import_only: false, meshes: Default::default(), unchecked: Default::default(), validated: false,
            positions: Default::default(), unlinked_copies: Default::default(), new_objects: Default::default(),
        }
    }

    fn record(&mut self, mesh: u64, proof: MeshTopologyProof) {
        self.unchecked.insert(mesh);
        if proof != MeshTopologyProof::Local {
            self.positions.remove(&mesh);
        }
        let old = self.meshes.entry(mesh).or_insert(proof);
        // A local proof covers only the rows it wrote. It keeps an earlier
        // requirement to inspect other columns.
        if proof != MeshTopologyProof::Local {
            *old = proof;
        }
    }

    fn record_rows(&mut self, old: u64, kind: MeshEditKind, rows: &std::ops::Range<usize>) -> bool {
        if kind == MeshEditKind::UnlinkedCopy {
            self.unlinked_copies.insert(old);
            return true;
        }
        if !self.meshes.contains_key(&old) {
            return false;
        }
        match kind {
            MeshEditKind::Positions => {
                self.positions.entry(old).or_default().insert(rows.clone());
            }
            MeshEditKind::Shading | MeshEditKind::Uv | MeshEditKind::Color | MeshEditKind::Weights => {}
            _ => return false,
        }
        self.unchecked.insert(old);
        true
    }
}

/// Validation carried across an operator which rewrites columns in several edits.
/// The individual edits forget it. `finish_mesh_rewrite` restores it after the
/// caller has accounted for everything they changed.
pub struct MeshRewrite(Option<MeshTopologyEdits>);

impl NativeEngine {
    pub fn begin_mesh_rewrite(&self) -> MeshRewrite {
        MeshRewrite(self.topology_rewrite_basis())
    }

    /// Only booleans which cannot make evaluation fail changed on `mesh`.
    pub fn note_rewritten_flags(&self, rewrite: &mut MeshRewrite, mesh: Handle) {
        if let Some(edits) = &mut rewrite.0 {
            edits.record(mesh.old(), MeshTopologyProof::Local);
        }
    }

    /// Columns without a typed check changed on `mesh`.
    pub fn note_unchecked_columns(&self, rewrite: &mut MeshRewrite, mesh: Handle) {
        if let Some(edits) = &mut rewrite.0 {
            edits.record(mesh.old(), MeshTopologyProof::Inspect);
        }
    }

    /// Defer the render evaluation of these rewrites to its first read.
    pub fn finish_mesh_rewrite(&mut self, rewrite: MeshRewrite) {
        if let Some(edits) = rewrite.0 {
            self.doc.mesh_topology = Some(edits);
        }
    }

    /// Removing these objects cannot change how another data-block evaluates.
    pub fn objects_only_listed_in_scene(&self, objects: &[Handle]) -> bool {
        let blend = self.doc.blend();
        if !objects.iter().all(|object| blend.get(object.old()).is_some_and(|object| {
            object.ptr("modifiers.first") == 0 && object.ptr("constraints.first") == 0
                && object.ptr("particlesystem.first") == 0 && object.ptr("adt") == 0
        })) {
            return false;
        }
        let ids: HashSet<_> = objects.iter().map(|o| o.old()).collect();
        blend.id_referrers_to(&ids).iter().all(|(&old, blocks)| {
            blocks.iter().all(|block| {
                block.owner == old || blend.dna().structure(block.meta.sdna)
                    .is_some_and(|structure| matches!(structure.name.as_str(), "Base" | "CollectionObject"))
            })
        })
    }
}

const LIFETIME_PAGE_SIZE: usize = 32;

#[derive(Clone, Default)]
struct LifetimePage {
    entries: [(u64, u64); LIFETIME_PAGE_SIZE],
    live: usize,
}

/// Imported blocks share a generation and use the file's directory for
/// existence. Only deviations need entries; newly allocated addresses use
/// consecutive slots in persistent pages.
#[derive(Clone)]
struct Lifetimes {
    imported: u64,
    ids: im::HashMap<u64, u64, rustc_hash::FxBuildHasher>,
    data: im::HashMap<(u64, u64), u64, rustc_hash::FxBuildHasher>,
    first_created: u64,
    created: im::HashMap<u64, Arc<LifetimePage>, rustc_hash::FxBuildHasher>,
    // Reopening a saved document invalidates every previously issued handle,
    // without re-inserting the unchanged set of tracked keys.
    generation_floor: u64,
}

impl Lifetimes {
    fn new(first_created: u64, imported: u64) -> Self {
        Self { imported, ids: Default::default(), data: Default::default(), first_created, created: Default::default(), generation_floor: 0 }
    }

    fn for_blend(file: &Blend<'_>, first_created: u64, fresh: u64, previous: Option<&Document>) -> Self {
        let Some(previous) = previous else { return Self::new(first_created, fresh) };
        let imported = previous.lifetimes.imported.max(previous.lifetimes.generation_floor);
        let mut lifetimes = Self::new(first_created, imported);
        for key in keys(file) {
            let lifetime = previous.lifetimes.get(previous.blend(), &key).unwrap_or(fresh);
            if lifetime != imported {
                lifetimes.insert(key, lifetime);
            }
        }
        lifetimes
    }

    fn location(&self, key: &Key) -> Option<(u64, usize, u64)> {
        self.first_created.checked_add(8)?;
        let offset = key.old.checked_sub(self.first_created)?;
        if offset % 8 != 0 {
            return None;
        }
        let index = offset / 8;
        Some((index / LIFETIME_PAGE_SIZE as u64, index as usize % LIFETIME_PAGE_SIZE,
            if key.is_data() { key.owner } else { 0 }))
    }

    fn get(&self, file: &Blend<'_>, key: &Key) -> Option<u64> {
        let lifetime = if let Some((page, index, owner)) = self.location(key) {
            let (actual_owner, lifetime) = self.created.get(&page)?.entries[index];
            (actual_owner == owner && lifetime != 0).then_some(lifetime)?
        } else if key.is_data() {
            self.data.get(&(key.owner, key.old)).copied().or_else(|| {
                file.local_block_meta(key.owner, key.old)
                    .filter(|block| block.sdna != 0)
                    .map(|_| self.imported)
            })?
        } else {
            self.ids.get(&key.old).copied().or_else(|| {
                file.id_block_meta(key.old).filter(|block| block.sdna != 0).map(|_| self.imported)
            })?
        };
        Some(lifetime.max(self.generation_floor))
    }

    /// `old` came from the ID directory, so imported IDs need no second lookup.
    fn known_id(&self, old: u64) -> Option<u64> {
        let generation = if let Some((page, index, _)) = self.location(&Key::id(old)) {
            let (owner, generation) = self.created.get(&page)?.entries[index];
            (owner == 0 && generation != 0).then_some(generation)?
        } else {
            self.ids.get(&old).copied().unwrap_or(self.imported)
        };
        Some(generation.max(self.generation_floor))
    }

    fn insert(&mut self, key: Key, generation: u64) {
        if let Some((page, index, owner)) = self.location(&key) {
            let page = Arc::make_mut(self.created.entry(page).or_default());
            page.live += usize::from(page.entries[index].1 == 0);
            page.entries[index] = (owner, generation);
        } else if key.is_data() {
            self.data.insert((key.owner, key.old), generation);
        } else {
            self.ids.insert(key.old, generation);
        }
    }

    fn insert_all(&mut self, mut keys: &[Key], generation: u64) {
        while let Some(&key) = keys.first() {
            let Some((page, index, owner)) = self.location(&key) else {
                self.insert(key, generation);
                keys = &keys[1..];
                continue;
            };
            let count = keys.iter().take(LIFETIME_PAGE_SIZE - index).enumerate()
                .take_while(|&(i, next)| {
                    next.is_data() == key.is_data() && next.owner == key.owner
                        && key.old.checked_add(i as u64 * 8) == Some(next.old)
                }).count();
            let page = Arc::make_mut(self.created.entry(page).or_default());
            for entry in &mut page.entries[index..index + count] {
                page.live += usize::from(entry.1 == 0);
                *entry = (owner, generation);
            }
            keys = &keys[count..];
        }
    }

    fn remove(&mut self, key: &Key) {
        if let Some((index, slot, owner)) = self.location(key) {
            if let Some(page) = self.created.get_mut(&index) {
                let page = Arc::make_mut(page);
                let entry = &mut page.entries[slot];
                if entry.0 == owner && entry.1 != 0 {
                    *entry = (0, 0);
                    page.live -= 1;
                    if page.live == 0 {
                        self.created.remove(&index);
                    }
                }
            }
        } else if key.is_data() {
            self.data.remove(&(key.owner, key.old));
        } else {
            self.ids.remove(&key.old);
        }
    }
}

#[derive(Clone)]
struct Document {
    file: Arc<crate::blend_bridge::BlendSidecar>,
    pending_frame: Option<i32>,
    pending_bind: Option<PendingBindAction>,
    pending_studio_props: Vec<PendingStudioProp>,
    evaluated: Option<Arc<crate::blend_bridge::BlendSidecar>>,
    graph: Arc<Snapshot>,
    pending_writes: Vec<drivers::PendingAnimWrite>,
    pending_rna_warnings: Vec<String>,
    // Runtime sampling tables belong to the checkpoint, not the saved SDNA.
    curve_profiles: Option<Arc<HashMap<Handle, Arc<properties::CurveProfileSamples>>>>,
    node_editor_cursors: Option<Arc<HashMap<Handle, [f32; 2]>>>,
    transform_original_matrices: Option<Arc<HashMap<Handle, [f32; 16]>>>,
    id_uids: Arc<std::sync::Mutex<types::IdUids>>,
    driver_state: Arc<drivers::DriverState>,
    frame_bindings: frame_data::FrameBindings,
    // Checkpoints share ordered evaluation hooks; changing one does not clone the rest.
    stacks: im::OrdMap<Key, eval::StackHook>,
    // A raw stream already lives in Blend; keep only the original compressed
    // representation separately, until the first actual edit.
    original: Option<Arc<Vec<u8>>>,
    path: PathBuf,
    generation: u64,
    doc_generation: u64,
    lifetimes: Lifetimes,
    object_ids: Arc<std::sync::OnceLock<HashMap<String, ba_scene_graph::Id>>>,
    users_cache: Arc<users::UserCounts>,
    apidata_cleared_users: Arc<HashMap<u64,i64>>,
    asset_catalog_session: Arc<assets::CatalogSession>,
    paint_previous_brushes: Arc<HashMap<(u64, &'static str), Handle>>,
    dirty_images: Arc<HashSet<u64>>,
    ephemeral_packed: Arc<HashSet<u64>>,
    apidata_buffers: Arc<std::sync::Mutex<media::ApiImageBuffers>>,
    eval_cache: Arc<crate::blend_bridge::EvalCache>,
    authored_rev: u64,
    plan_rev: u64,
    tracking_writeback: bool,
    local_edits: Option<LocalEdits>,
    mesh_rows: Option<MeshRowEdits>,
    mesh_topology: Option<MeshTopologyEdits>,
    plain_mesh_validated: bool,
    // The original has not been lowered, and every non-metadata change is
    // still accounted for by the authored journals.
    cold_edit_basis: bool,
    denoise_use_gpu_override: Option<bool>,
    cache: Arc<DomCache>,
    editor_undo: Option<Arc<undo::History>>,
    undo_bytes: usize,
    next_addr: u64,
    dirty: bool,
    external_reads: bool,
    library_reads: im::OrdMap<u64, (PathBuf, LibraryRead)>,
    /// A Stretch To constraint may still need its first evaluated length recorded.
    stretch_unmeasured: bool,
    validate_library_geometry: bool,
    lazy: Arc<LazyDoc>,
}

fn next_authored_rev() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn keys<'a>(file: &'a Blend<'_>) -> impl Iterator<Item = Key> + 'a {
    let mut owner = 0;
    file.blocks().iter().filter_map(move |b| {
        if b.code != *b"DATA" {
            owner = b.old;
        }
        (b.old != 0 && b.sdna != 0).then_some(if b.code == *b"DATA" {
            Key::data(owner, b.old)
        } else {
            Key::id(b.old)
        })
    })
}

fn scene<'a>(file: &'a Blend<'_>) -> Option<Value<'a>> {
    file.ids("GLOB")
        .next()
        .and_then(|v| v.follow("curscene"))
        .filter(|v| v.ty() == "Scene")
        .or_else(|| file.ids("SC").next())
}

fn next_address(file: &Blend<'_>) -> u64 {
    let max = file.max_block_address();
    let next = max.saturating_add(0x1000).saturating_add(7) & !7;
    next.max(max.saturating_add(8))
}

fn unlinked_mesh_copy(file: &Blend<'_>, old: u64, new_objects: Option<&im::HashSet<u64>>) -> bool {
    file.mesh_origin(old).is_some()
        && file.get(old).is_some_and(|mesh| mesh.ty() == "Mesh" && mesh.ptr("key") == 0)
        && file.object_data_users(old).iter().all(|object| {
            new_objects.is_some_and(|objects| objects.contains(object))
        })
}

/// A mesh's translation does not invalidate validation of its local geometry
/// or the linear part of its transform.
fn mesh_translation_only(object: Value<'_>, replacement: &[u8]) -> bool {
    if object.int("type") != 1 {
        return false;
    }
    let [Some(location), Some(delta)] = ["loc", "dloc"].map(|name| object.field(name)) else {
        return false;
    };
    let mut positions = [location, delta].map(|field| {
        let start = field.offset() - object.offset();
        start..start + field.bytes().len()
    });
    positions.sort_unstable_by_key(|range| range.start);
    let [loc, delta] = positions;
    let old = object.bytes();
    if loc.len() != 12 || delta.len() != 12 || loc.end > delta.start
        || old.len() != replacement.len() || delta.end > old.len()
        || old[..loc.start] != replacement[..loc.start]
        || old[loc.end..delta.start] != replacement[loc.end..delta.start]
        || old[delta.end..] != replacement[delta.end..]
    {
        return false;
    }
    replacement[loc].as_chunks::<4>().0.iter()
        .zip(replacement[delta].as_chunks::<4>().0)
        .all(|(&loc, &delta)| (f32::from_le_bytes(loc) + f32::from_le_bytes(delta)).is_finite())
}

impl Document {
    fn parse(bytes: &[u8], path: PathBuf, previous: Option<&Self>) -> Result<Self> {
        Self::parse_input(
            Some(bytes),
            path,
            previous,
            previous.map(|doc| doc.file.namespace()),
            previous.map(|doc| doc.file.document_id()),
            None,
            false,
            || Ok(Blend::from_reader(bytes, usize::MAX)?),
        )
    }
    /// A cached initial sidecar is shared by every engine built from the same
    /// reset bytes; its authored blend carries mutable name/ID indexes, so each
    /// document owns a freshly parsed blend with the cached schema and snapshot.
    fn decouple_sidecar(
        cached: &Arc<crate::blend_bridge::BlendSidecar>,
    ) -> Result<Arc<crate::blend_bridge::BlendSidecar>> {
        let source = cached.blend();
        let blend = Blend::from_bytes_with_dna(source.as_bytes().to_vec(), source.dna_arc())?;
        Ok(Arc::new(
            crate::blend_bridge::BlendSidecar::from_parts(
                blend,
                cached.namespace(),
                cached.document_id(),
                Arc::clone(cached.original()),
            )
            .with_original_and_polygons(
                Arc::clone(cached.original()),
                cached.warnings().to_vec(),
                cached.polygons_map(),
            ),
        ))
    }

    fn parse_input(
        bytes: Option<&[u8]>,
        path: PathBuf,
        previous: Option<&Self>,
        namespace: Option<ba_scene_graph::Id>,
        document_id: Option<ba_scene_graph::Id>,
        reuse_cache: Option<Arc<crate::blend_bridge::EvalCache>>,
        defer_evaluation: bool,
        read_authored: impl FnOnce() -> Result<Blend<'static>>,
    ) -> Result<Self> {
        let external_start = crate::blend_bridge::eval::external_touches();
        let authored_rev = next_authored_rev();
        let driver_state;
        let plan_rev = authored_rev;
        let eval_cache = reuse_cache
            .or_else(|| previous.map(|doc| Arc::clone(&doc.eval_cache)))
            .unwrap_or_default();
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let use_init_cache = !defer_evaluation
            && previous.is_none()
            && namespace.is_none()
            && document_id.is_none()
            && path.as_os_str().is_empty();
        type CachedInit = (
            [u8; 32],
            Arc<crate::blend_bridge::BlendSidecar>,
            crate::blend_bridge::InitialEvaluation,
        );
        static INIT_CACHE: std::sync::OnceLock<std::sync::Mutex<Vec<CachedInit>>> =
            std::sync::OnceLock::new();
        const MAX_INIT_SOURCE: usize = 2 << 20;
        let init_digest = bytes.filter(|bytes| use_init_cache && bytes.len() <= MAX_INIT_SOURCE)
            .map(|bytes| *blake3::hash(bytes).as_bytes());
        let cached_init = init_digest.and_then(|digest| {
            INIT_CACHE
                .get_or_init(|| std::sync::Mutex::new(Vec::with_capacity(8)))
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|(h, ..)| *h == digest)
                .map(|(_, file, evaluation)| (Arc::clone(file), evaluation.clone()))
        });
        let (file, evaluated, graph, cache_entry) = if defer_evaluation {
            let authored = read_authored()?;
            let graph = empty_snapshot();
            let file = Arc::new(crate::blend_bridge::BlendSidecar::from_open(
                authored, namespace, document_id, Arc::clone(&graph),
            ));
            driver_state = Arc::new(drivers::DriverState::default());
            (file, None, graph, None)
        } else if let Some((cached_file, evaluation)) = cached_init {
            driver_state = Arc::new(drivers::DriverState::default());
            let namespace = cached_file.namespace();
            let document_id = cached_file.document_id();
            if let Some(patched) =
                eval::compute_channel_patches_blend(cached_file.blend(), None, Some(&driver_state), None)?
            {
                let (sampled, graph) = eval::lower_blend_rev(
                    patched,
                    &path,
                    Some(namespace),
                    Some(document_id),
                    Some(&eval_cache),
                    Some(authored_rev),
                )?;
                let original = Arc::clone(sampled.original());
                let authored = read_authored()?;
                let file = Arc::new(crate::blend_bridge::BlendSidecar::unlowered(
                    authored,
                    namespace,
                    document_id,
                    original,
                ));
                (file, Some(sampled), graph, None)
            } else {
                let file = Self::decouple_sidecar(&cached_file)?;
                eval_cache.seed_initial_evaluation(&evaluation, plan_rev);
                (file, None, Arc::clone(cached_file.original()), None)
            }
        } else {
            let authored = read_authored()?;
            driver_state = Arc::new(previous.map(|doc| doc.driver_state.next(&authored)).unwrap_or_default());
            let patches = eval::compute_channel_patches_blend(&authored, None, Some(&driver_state), None)?;
            let (namespace, document_id) =
                crate::blend_bridge::derive_identity(&authored, namespace, document_id);
            match patches {
                Some(patched) => {
                    let (sampled, graph) = eval::lower_blend_rev(
                        patched,
                        &path,
                        Some(namespace),
                        Some(document_id),
                        Some(&eval_cache),
                        Some(authored_rev),
                    )?;
                    let original = Arc::clone(sampled.original());
                    let file = Arc::new(crate::blend_bridge::BlendSidecar::unlowered(
                        authored,
                        namespace,
                        document_id,
                        original,
                    ));
                    (file, Some(sampled), graph, None)
                }
                None => {
                    let loaded = crate::blend_bridge::load_blend_cached_rev(
                        authored,
                        dir,
                        path.file_stem(),
                        Some(namespace),
                        Some(document_id),
                        Some(&eval_cache),
                        Some(authored_rev),
                        true,
                    )?;
                    let sidecar = Arc::new(loaded.sidecar);
                    let graph = Arc::clone(sidecar.original());
                    let cache_entry = init_digest
                        .filter(|_| sidecar.blend().serialized_len() <= MAX_INIT_SOURCE)
                        .and_then(|digest| {
                            let evaluation = eval_cache.initial_evaluation()?;
                            Some((digest, Arc::clone(&sidecar), evaluation))
                        });
                    let file = if cache_entry.is_some() {
                        Self::decouple_sidecar(&sidecar)?
                    } else {
                        sidecar
                    };
                    (file, None, graph, cache_entry)
                }
            }
        };
        if let Some(entry) = cache_entry {
            let cache = INIT_CACHE.get_or_init(|| std::sync::Mutex::new(Vec::with_capacity(8)));
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.iter().any(|(digest, ..)| *digest == entry.0) {
                if guard.len() >= 8 {
                    guard.remove(0);
                }
                guard.push(entry);
            }
        }
        let original = bytes
            .filter(|bytes| !bytes.starts_with(b"BLENDER"))
            .map(|bytes| Arc::new(bytes.to_vec()));
        let fresh = generation();
        let next_addr = next_address(file.blend());
        let blend = file.blend();
        let cache = Arc::new(DomCache::default());
        let index_view = || {
            if let Some(scene) = scene(blend)
                && let Some(layer) = active_view_layer_record(blend, scene)
            {
                view_data(Some(&cache), Key::data(scene.old(), layer.old()), layer);
            }
        };
        if !defer_evaluation {
            if blend.mapping().is_some_and(|mapping| mapping.len() >= 4 << 20) {
                rayon::join(|| blend.index_object_names(), index_view);
            } else {
                blend.index_object_names();
                index_view();
            }
            driver_state.index_file(blend);
        }
        let lifetimes = Lifetimes::for_blend(blend, next_addr, fresh, previous);
        let mut doc = Self {
            pending_frame: None,
            pending_bind: None,
            pending_studio_props: Vec::new(),
            evaluated,
            pending_writes: previous
                .map(|doc| doc.pending_writes.clone())
                .unwrap_or_default(),
            pending_rna_warnings: previous.map(|doc| doc.pending_rna_warnings.clone()).unwrap_or_default(),
            curve_profiles: previous.and_then(|doc| doc.curve_profiles.clone()),
            node_editor_cursors: previous.and_then(|doc| doc.node_editor_cursors.clone()),
            transform_original_matrices: None,
            id_uids: previous.map(|doc| Arc::clone(&doc.id_uids)).unwrap_or_default(),
            driver_state,
            frame_bindings: Arc::new(OnceLock::new()),
            stacks: previous.map(|doc| doc.stacks.clone()).unwrap_or_default(),
            file,
            graph,
            original,
            path,
            generation: previous.map_or(fresh, |d| d.generation),
            doc_generation: fresh,
            lifetimes,
            object_ids: Arc::new(std::sync::OnceLock::new()),
            users_cache: Arc::default(),
            apidata_cleared_users: previous.map(|d| Arc::clone(&d.apidata_cleared_users)).unwrap_or_default(),
            asset_catalog_session: previous.map(|d| d.asset_catalog_session.clone()).unwrap_or_default(),
            paint_previous_brushes: previous.map(|d| d.paint_previous_brushes.clone()).unwrap_or_default(),
            dirty_images: previous
                .map(|d| Arc::clone(&d.dirty_images))
                .unwrap_or_default(),
            ephemeral_packed: previous
                .map(|d| Arc::clone(&d.ephemeral_packed))
                .unwrap_or_default(),
            apidata_buffers: previous.map(|d| Arc::clone(&d.apidata_buffers)).unwrap_or_default(),
            eval_cache,
            authored_rev,
            plan_rev,
            tracking_writeback: false,
            local_edits: None,
            mesh_rows: None,
            mesh_topology: None,
            plain_mesh_validated: false,
            cold_edit_basis: defer_evaluation,
            denoise_use_gpu_override: None,
            next_addr,
            cache,
            editor_undo: previous.and_then(|d| d.editor_undo.clone()),
            undo_bytes: previous.map_or(0, |d| d.undo_bytes),
            dirty: defer_evaluation,
            external_reads: false,
            library_reads: Default::default(),
            stretch_unmeasured: previous.is_some_and(|doc| doc.stretch_unmeasured),
            validate_library_geometry: false,
            lazy: Arc::new(LazyDoc::default()),
        };
        if !defer_evaluation {
            if rig_constraints::tracking_has_pending(doc.file.blend()) {
                doc = doc.lower_document(false)?;
            } else {
                doc.apply_stacks_only()?;
            }
        }
        doc.object_ids = Arc::new(std::sync::OnceLock::new());
        doc.users_cache = Arc::default();
        doc.external_reads = doc.eval_cache.external_reads(external_start);
        Ok(doc)
    }
    fn tracking_result(&self) -> Option<&Document> {
        self.lazy.flushed.get().map(Arc::as_ref).filter(|doc| doc.tracking_writeback)
    }

    fn blend(&self) -> &Blend<'static> {
        self.tracking_result().unwrap_or(self).file.blend()
    }

    fn authored_for_save(&self) -> Result<&Document> {
        if let Some(resolved) = self.tracking_result() { return Ok(resolved); }
        if self.dirty && rig_constraints::tracking_has_pending(self.file.blend()) {
            return self.evaluation();
        }
        Ok(self)
    }
    pub(super) fn id_users(&self, old: u64) -> i64 {
        (self.id_users_computed(old) - self.apidata_cleared_users.get(&old).copied().unwrap_or(0)).max(0)
    }
    fn id_users_computed(&self, old:u64) -> i64 {
        self.users_cache.exact(self.blend(), old)
    }
    pub(super) fn has_id_users(&self, old: u64, minimum: i64) -> bool {
        let minimum = minimum + self.apidata_cleared_users.get(&old).copied().unwrap_or(0);
        self.users_cache.at_least(self.blend(), old, minimum)
    }
    fn bulk_id_users(&self, old: u64) -> i64 {
        let map = self.users_cache.all(self.blend());
        (map.get(&old).copied().unwrap_or(0) - self.apidata_cleared_users.get(&old).copied().unwrap_or(0)).max(0)
    }
    fn frame(&self) -> i32 {
        if let Some(f) = self.pending_frame {
            return f;
        }
        scene(self.blend()).map_or(1, |v| v.int("r.cfra") as i32)
    }
    pub(super) fn object_entity_id(&self, name: &str) -> Option<ba_scene_graph::Id> {
        let map = self.object_ids.get_or_init(|| {
            let sidecar = self.evaluated();
            let blend = sidecar.blend();
            let sidecar_key = |ns: [u8; 16], domain: &[u8], addr: u64| -> [u8; 16] {
                let mut h = blake3::Hasher::new();
                h.update(&ns).update(domain).update(&addr.to_le_bytes());
                h.finalize().as_bytes()[..16].try_into().unwrap()
            };
            let ns = sidecar.namespace();
            let mut out = HashMap::new();
            for ob in blend.ids("OB") {
                let ob_name = ob.id_name();
                if out.contains_key(ob_name) {
                    continue;
                }
                let id = sidecar_key(ns, b"OB", ob.old());
                if self.graph.entity(id).is_some() {
                    out.insert(ob_name.to_owned(), id);
                }
            }
            out
        });
        map.get(name).copied()
    }

    fn clear_caches(&self) {
        self.cache.reset();
        self.file.blend().reset_indexes();
    }
    pub(super) fn collection_data(&self, key: Key, value: Value<'_>) -> Arc<CollectionData> {
        collection_data(Some(&self.cache), key, value)
    }
    /// Apply a finished `Edit` in O(|delta|) time when this `Document`'s
    /// `BlendSidecar` and `lifetimes` are uniquely owned, and via copy-on-write
    /// (without copying untouched payload bytes) when shared with a checkpoint.
    pub(super) fn apply_edit_in_place(
        &mut self,
        finished: edit::EditFinish,
        preserve_authored_rev: bool,
        preserve_plan_rev: bool,
    ) -> Result<()> {
        let empty_graph = empty_snapshot();
        // Capture pre-edit metadata strictly for touched keys (O(|delta|)).
        let (deleted_ids, changed_kinds, deleted_kinds) = {
            let prev_blend = self.file.blend();
            let deleted_ids: Vec<_> = finished.deleted.iter().filter(|key| !key.is_data())
                .map(|key| (key.old, prev_blend.owned_data_olds(key.old))).collect();
            let changed_kinds: Vec<(Key, u8)> = finished
                .changed_keys
                .iter()
                .filter_map(|&k| {
                    let kind = DomCache::classify_key(prev_blend, k);
                    (kind == 1 || kind == 2).then_some((k, kind))
                })
                .collect();
            let deleted_kinds: Vec<(Key, u8)> = finished
                .deleted
                .iter()
                .filter_map(|&k| {
                    let kind = DomCache::classify_key(prev_blend, k);
                    (kind != 0).then_some((k, kind))
                })
                .collect();
            (deleted_ids, changed_kinds, deleted_kinds)
        };

        let metadata_only = finished.metadata_only;
        let plain_structure = finished.plain_objects.is_some();
        if !self.cold_edit_basis && !self.plain_mesh_validated && self.dirty && self.local_edits.is_none()
            && self.lazy.flushed.get().is_none()
            && self.file.original().root() == empty_snapshot().root()
            && (finished.object_transforms_only || finished.local_modifier_only
                || plain_structure || !finished.mesh_rows.is_empty())
        {
            // Only edit paths needing a validated plain-mesh basis pay for
            // the proof; an open/read never scans all polygon columns.
            self.plain_mesh_validated = NativeEngine::validate_plain_mesh_scene(
                self.blend(), &self.path, || (self.file.namespace(), self.file.document_id()), false,
            );
        }
        let was_plain = self.plain_mesh_validated;
        let was_topology = self.mesh_topology.is_some();
        let created_objects: Vec<u64> = finished.delta.added.iter()
            .filter(|block| block.owner.is_none() && block.code == *b"OB\0\0")
            .map(|block| block.old)
            .collect();
        let copied_meshes: Vec<u64> = finished.delta.mesh_copies.iter().map(|&(copy, _)| copy).collect();
        let (frame_bindings_changed, binding_owners) = {
            let mut owners = frame_data::changed_binding_owners(self.blend(), &finished.delta).peekable();
            let changed = owners.peek().is_some();
            let owners = if self.frame_bindings.get().is_some() {
                owners.collect::<im::HashSet<_>>()
            } else {
                im::HashSet::new()
            };
            (changed, owners)
        };
        let frame_only = preserve_authored_rev && (preserve_plan_rev || metadata_only);
        let independent_fields = finished.object_transforms_only || finished.object_names_only;
        let driver_owners = (!frame_only && !independent_fields)
            .then(|| self.driver_state.owner_changes(self.blend(), &finished.delta));
        let validated_translation = self.plain_mesh_validated && finished.object_transforms_only
            && finished.delta.changed_ids.iter().all(|(old, bytes)| {
                self.blend().get(*old).is_some_and(|object| mesh_translation_only(object, bytes))
            });
        let preserve_plan_rev = preserve_plan_rev || metadata_only;
        if !preserve_plan_rev {
            self.transform_original_matrices = None;
        }
        let evaluated_basis = !self.dirty || self.lazy.flushed.get().is_some();
        self.cold_edit_basis &= !evaluated_basis;
        let base = (evaluated_basis || self.cold_edit_basis || frame_only
                || (self.plain_mesh_validated && self.mesh_rows.is_none()))
            .then_some(self.plan_rev);
        let keys = || finished.added.iter().chain(&finished.deleted).chain(&finished.changed_keys);
        let kind = if base.is_none() && self.local_edits.is_none() {
            None
        } else if frame_only && !metadata_only {
            Some(LocalEditKind::Frame)
        } else if preserve_plan_rev {
            None
        } else if finished.object_transforms_only {
            Some(LocalEditKind::Transform)
        } else if finished.pose_transforms_only {
            Some(LocalEditKind::Pose)
        } else if finished.object_names_only {
            Some(LocalEditKind::ObjectName)
        } else if finished.local_modifier_only {
            Some(LocalEditKind::LocalModifier)
        } else if finished.plain_objects.is_some() {
            Some(LocalEditKind::ObjectStructure)
        } else if keys().all(|key| {
            self.file.blend().id_block_meta(key.owner).is_some_and(|b| b.code == *b"MA\0\0")
                || finished.delta.added.iter().any(|b| b.owner.is_none() && b.old == key.owner && b.code == *b"MA\0\0")
        }) && finished.deleted.iter().all(|key| key.is_data()) {
            Some(LocalEditKind::Material)
        } else {
            None
        };

        let plain_mesh_basis = self.plain_mesh_validated && self.mesh_rows.is_none()
            || (kind == Some(LocalEditKind::LocalModifier) && base.is_some()
                && crate::blend_bridge::external_reads_confined()
                // Confined lowering never records a shared render plan. Verify
                // the authored basis here while the modifier list is unchanged.
                && NativeEngine::validate_plain_mesh_scene(
                    self.file.blend(), &self.path, || (self.file.namespace(), self.file.document_id()), false,
                ));

        if self.editor_undo.is_some() {
            let delta = &finished.delta;
            let added = delta.added.iter().map(|b| b.payload.len());
            let ids = delta.changed_ids.iter().map(|(_, bytes)| bytes.len());
            let data = delta.changed_data.iter().map(|(_, _, bytes)| bytes.len());
            let deleted = delta.deleted_data.iter().filter_map(|&(owner, old)| {
                self.file.blend().local_block_meta(owner, old).map(|b| b.len)
            });
            self.undo_bytes = added.chain(ids).chain(data).chain(deleted)
                .fold(self.undo_bytes, |total, len| total.saturating_add(len));
        }

        // A relation broken to resolve a cycle reads its previous evaluated
        // transform. A script may have obtained it through a lazy getter.
        let relation_basis = if !metadata_only && frame_bindings_changed && !self.plain_mesh_validated {
            Arc::clone(self.lazy.flushed.get().map_or(self.file.original(), |doc| &doc.graph))
        } else {
            Arc::clone(&empty_graph)
        };
        // Release any lazily cached flushed copy so `Arc::get_mut` / `Arc::make_mut`
        // can mutate `self.file` and `self.lifetimes` in place when no checkpoint
        // holds a reference.
        self.lazy = Arc::new(if metadata_only {
            LazyDoc {
                polygon_frame: Arc::clone(&self.lazy.polygon_frame),
                row_dependencies: Arc::clone(&self.lazy.row_dependencies),
                row_validation: Arc::clone(&self.lazy.row_validation),
                cold_validated: self.lazy.cold_validated.clone(),
                ..Default::default()
            }
        } else {
            LazyDoc::default()
        });
        self.evaluated = None;

        self.cache.invalidate_changed_bases(self.blend(), &finished.delta);
        if metadata_only {
            self.file = Arc::new(self.file.with_view_delta(finished.delta)?);
        } else if let Some(sidecar) = Arc::get_mut(&mut self.file) {
            sidecar.apply_delta_unlowered(finished.delta, relation_basis)?;
        } else {
            let new_blend = self.file.blend().with_delta(finished.delta)?;
            self.file = Arc::new(self.file.with_unlowered_blend(new_blend, relation_basis));
        }

        self.cache
            .apply_edit_classified(&finished.ops, &changed_kinds, &deleted_kinds);

        if !metadata_only {
            let keep_basis = finished.mesh_topology.is_some()
                || finished.topology_neutral
                || (plain_structure && (was_plain || was_topology));
            if keep_basis {
                let topology_base = self.mesh_topology.as_ref().map(|edits| edits.base).or(base);
                if self.mesh_topology.is_none()
                    && let Some(base) = topology_base
                {
                    self.mesh_topology = Some(MeshTopologyEdits::new(base, was_plain));
                }
                let mut keep = true;
                if let Some(edits) = &mut self.mesh_topology {
                    for &key in &finished.deleted {
                        if !key.is_data() {
                            let old = key.old;
                            edits.unchecked.remove(&old);
                            edits.meshes.remove(&old);
                            edits.unlinked_copies.remove(&old);
                            edits.new_objects.remove(&old);
                            edits.positions.remove(&old);
                        }
                    }
                    if let Some((mesh, proof)) = finished.mesh_topology {
                        edits.record(mesh, proof);
                    }
                    if finished.topology_neutral {
                        edits.new_objects.extend(finished.ops.iter().filter_map(|op| match op {
                            edit::CacheOp::ObjectCreated { old } => Some(*old),
                            _ => None,
                        }));
                    }
                    edits.new_objects.extend(created_objects.iter().copied());
                    for &copy in &copied_meshes {
                        edits.record(copy, MeshTopologyProof::Typed);
                    }
                    for (&(old, kind), rows) in &finished.mesh_rows {
                        let ok = if kind == MeshEditKind::UnlinkedCopy {
                            edits.record_rows(old, kind, &(0..0))
                        } else {
                            rows.spans().all(|span| edits.record_rows(old, kind, &span))
                        };
                        if !ok {
                            keep = false;
                            break;
                        }
                    }
                }
                if !keep {
                    self.mesh_topology = None;
                }
            } else if !finished.mesh_rows.is_empty() {
                self.mesh_topology = self.mesh_topology.take().and_then(|mut edits| {
                    (finished.mesh_rows.iter().all(|(&(old, kind), rows)| {
                        if kind == MeshEditKind::UnlinkedCopy {
                            edits.record_rows(old, kind, &(0..0))
                        } else {
                            rows.spans().all(|span| edits.record_rows(old, kind, &span))
                        }
                    })).then_some(edits)
                });
            }
        }

        if let Some(edits) = &mut self.mesh_topology
            && !edits.plain_base
            && !edits.validated
            && !edits.unchecked.is_empty()
            && edits.unchecked.iter().all(|old| {
                edits.meshes.get(old) == Some(&MeshTopologyProof::Typed)
            })
        {
            let blend = self.file.blend();
            let cache = &self.eval_cache;
            let valid = edits.unchecked.iter().all(|&old| {
                blend.get(old).is_some_and(|mesh| mesh.ty() == "Mesh" && mesh.ptr("key") == 0)
                    && cache.authored_cage(blend, old).is_ok_and(|cage| {
                        crate::blend_bridge::EvalCache::cage_valid_without_lowering(&cage)
                    })
            });
            if valid {
                edits.validated = true;
            }
        }

        if let Some(kind) = kind {
            if let Some(base) = base.filter(|_| self.local_edits.is_none() || evaluated_basis) {
                self.local_edits = Some(LocalEdits::new(kind, base, plain_mesh_basis));
            }
            self.local_edits = self.local_edits.take().and_then(|mut edits| {
                edits.kind = edits.kind.merge(kind)?;
                Some(edits)
            });
            self.cold_edit_basis &= self.local_edits.is_some();
            if let Some(edits) = &mut self.local_edits {
                if kind == LocalEditKind::Frame {
                    edits.frame_changed = true;
                } else if let Some((owners, meshes)) = finished.plain_objects {
                    edits.owners.extend(owners);
                    edits.meshes.extend(meshes);
                    edits.links.extend(finished.ops.iter().filter_map(|op| match *op {
                        edit::CacheOp::CollectionLinkAdded { collection, object, .. } => Some((object, collection.old, true)),
                        edit::CacheOp::CollectionLinkRemoved { collection, object, .. } => Some((object, collection.old, false)),
                        _ => None,
                    }));
                    edits.child_links.extend(finished.ops.iter().filter_map(|op| match *op {
                        edit::CacheOp::CollectionChildAdded { collection, child, .. } => Some((collection.old, child)),
                        _ => None,
                    }));
                    edits.bases.extend(finished.ops.iter().filter_map(|op| match *op {
                        edit::CacheOp::ViewBaseAdded { view_layer, object, .. } => Some((view_layer.old, object, true)),
                        edit::CacheOp::ViewBaseRemoved { view_layer, object, .. } => Some((view_layer.old, object, false)),
                        _ => None,
                    }));
                } else if kind == LocalEditKind::Material {
                    edits.material_owners.extend(keys().map(|key| key.owner));
                } else {
                    edits.owners.extend(keys().map(|key| key.owner));
                    if kind == LocalEditKind::LocalModifier {
                        edits.modifiers.extend(keys().map(|key| key.owner));
                    }
                    if kind == LocalEditKind::Pose {
                        for key in &finished.changed_keys {
                            edits.pose_channels.entry(key.owner).or_default().insert(key.old);
                        }
                    }
                }
            }
        } else if !metadata_only && !(self.cold_edit_basis
            && (!finished.mesh_rows.is_empty() || finished.mesh_topology.is_some() || finished.topology_neutral))
        {
            self.local_edits = None;
            self.cold_edit_basis = false;
        }

        if !preserve_plan_rev && !finished.mesh_rows.is_empty() {
            if let Some(base) = base.filter(|_| !self.cold_edit_basis || self.mesh_rows.is_none()) {
                self.mesh_rows = Some(MeshRowEdits { base, ranges: Default::default() });
            }
            if let Some(edits) = &mut self.mesh_rows {
                for (key, rows) in finished.mesh_rows {
                    let range = edits.ranges.entry(key).or_default();
                    for span in rows.spans() {
                        range.insert(span);
                    }
                }
            }
        } else if !metadata_only && !validated_translation && !finished.topology_neutral && !self.cold_edit_basis {
            self.mesh_rows = None;
            self.plain_mesh_validated = false;
        }

        if !finished.added.is_empty() || !finished.deleted.is_empty() {
            let map = &mut self.lifetimes;
            for &key in &finished.deleted {
                if key.is_data() {
                    map.remove(&key);
                }
            }
            for (id_old, owned) in deleted_ids {
                map.remove(&Key::id(id_old));
                for data_old in owned {
                    map.remove(&Key::data(id_old, data_old));
                }
            }
            map.insert_all(&finished.added, generation());
        }

        self.driver_state = Arc::new(match driver_owners {
            Some(changes) => self.driver_state.next_edited(self.file.blend(), changes),
            None => self.driver_state.next_frame(self.file.blend()),
        });
        if !frame_only && !independent_fields {
            self.update_frame_bindings(binding_owners);
        }
        let old_generation = self.doc_generation;
        self.doc_generation = generation();
        self.cache.ray_scene.lock().unwrap_or_else(|e| e.into_inner()).record_edit(
            old_generation, self.doc_generation, finished.object_transforms_only,
            finished.changed_keys.iter().map(|key| key.owner),
        );
        if !metadata_only {
            self.graph = empty_graph;
            self.dirty = true;
        }
        self.original = None;
        if self.object_ids.get().is_some() || Arc::strong_count(&self.object_ids) > 1 {
            self.object_ids = Arc::new(OnceLock::new());
        }
        if !frame_only && !independent_fields
            && (!self.users_cache.is_pristine() || Arc::strong_count(&self.users_cache) > 1)
        {
            self.users_cache = Arc::default();
        }
        if !preserve_authored_rev {
            self.authored_rev = next_authored_rev();
        }
        if !preserve_plan_rev {
            self.plan_rev = next_authored_rev();
        }
        self.next_addr = finished.next_addr;
        Ok(())
    }
    fn from_replacement(blend: Blend<'static>, original: Option<Arc<Vec<u8>>>, previous: &Document) -> Document {
        let fresh = generation();
        let next_addr = next_address(&blend);
        let lifetimes = Lifetimes::for_blend(&blend, next_addr, fresh, Some(previous));
        let driver_state = Arc::new(previous.driver_state.next(&blend));
        let empty_graph = empty_snapshot();
        let sidecar = Arc::new(previous.file.with_unlowered_blend(blend, Arc::clone(&empty_graph)));
        Self {
            pending_frame: previous.pending_frame,
            pending_bind: previous.pending_bind,
            pending_studio_props: previous.pending_studio_props.clone(),
            doc_generation: fresh,
            evaluated: None,
            pending_writes: previous.pending_writes.clone(),
            pending_rna_warnings: previous.pending_rna_warnings.clone(),
            curve_profiles: previous.curve_profiles.clone(),
            node_editor_cursors: previous.node_editor_cursors.clone(),
            transform_original_matrices: None,
            id_uids: Arc::clone(&previous.id_uids),
            driver_state,
            frame_bindings: Arc::new(OnceLock::new()),
            stacks: previous.stacks.clone(),
            file: sidecar,
            graph: empty_graph,
            original,
            path: previous.path.clone(),
            generation: previous.generation,
            lifetimes,
            object_ids: Arc::new(OnceLock::new()),
            users_cache: Arc::default(),
            apidata_cleared_users: Arc::clone(&previous.apidata_cleared_users),
            asset_catalog_session: previous.asset_catalog_session.clone(),
            paint_previous_brushes: previous.paint_previous_brushes.clone(),
            dirty_images: Arc::clone(&previous.dirty_images),
            ephemeral_packed: Arc::clone(&previous.ephemeral_packed),
            apidata_buffers: Arc::clone(&previous.apidata_buffers),
            eval_cache: Arc::clone(&previous.eval_cache),
            authored_rev: next_authored_rev(),
            plan_rev: next_authored_rev(),
            tracking_writeback: false,
            local_edits: None,
            mesh_rows: None,
            mesh_topology: None,
            plain_mesh_validated: false,
            cold_edit_basis: false,
            denoise_use_gpu_override: previous.denoise_use_gpu_override,
            cache: Arc::new(DomCache::default()),
            editor_undo: previous.editor_undo.clone(),
            undo_bytes: if previous.editor_undo.is_some() { usize::MAX } else { 0 },
            next_addr,
            dirty: true,
            external_reads: true,
            library_reads: previous.library_reads.clone(),
            stretch_unmeasured: previous.stretch_unmeasured,
            validate_library_geometry: false,
            lazy: Arc::new(LazyDoc::default()),
        }
    }
    fn flush_document(&self) -> Result<Arc<Document>> {
        if let Some(doc) = self.lazy.flushed.get() {
            return Ok(Arc::clone(doc));
        }
        let _phase = modal_phase("lazy-lower");
        let doc = Arc::new(match self.with_materialized_studio_edits()? {
            Some(doc) => doc.lower_document(false)?,
            None => self.lower_document(false)?,
        });
        if self.lazy.flushed.set(Arc::clone(&doc)).is_err() {
            return Ok(Arc::clone(self.lazy.flushed.get().unwrap()));
        }
        Ok(doc)
    }
    fn with_materialized_studio_edits(&self) -> Result<Option<Document>> {
        if self.pending_frame.is_none() && self.pending_bind.is_none() && self.pending_studio_props.is_empty() {
            return Ok(None);
        }
        let mut staged = NativeEngine::from_document(self.clone());
        let pending_bind = staged.doc.pending_bind.take();
        let pending_frame = staged.doc.pending_frame.take();
        let props = std::mem::take(&mut staged.doc.pending_studio_props);
        let mut guard = CacheGuard { doc: self.clone(), active: true };
        staged.defer_edit_no_flush(|staged| {
            if let Some(pb) = pending_bind {
                if pb.need_adt {
                    staged.animation_data_create(pb.owner)?;
                }
                let frame = pending_frame.unwrap_or_else(|| staged.frame());
                staged.bind_action_at_frame(pb.owner, pb.action, pb.slot, frame)?;
            } else if let Some(frame) = pending_frame {
                staged.frame_set(frame)?;
            }
            for prop in props {
                staged.idprop_set(prop.target, &prop.key, serde_json::Value::String(prop.value))?;
            }
            Ok(())
        })?;
        guard.active = false;
        Ok(Some(staged.doc))
    }

    /// Animation/driver channel sampling does not require a render graph.
    fn sampled_blend(&self) -> Result<&Blend<'static>> {
        if !self.dirty {
            return Ok(self.evaluated().blend());
        }
        self.lazy.sampled_channels.get_or_init(|| {
            let materialized = self.with_materialized_studio_edits()?;
            let doc = materialized.as_ref().unwrap_or(self);
            let actions = doc.eval_cache.actions_for_rev(doc.plan_rev);
            let owners = doc.eval_cache.adt_owners_for_rev(doc.plan_rev);
            let owners = owners.as_deref().or_else(|| {
                doc.lazy.cold_validated.get().map(|proof| {
                    proof.channel_owners.get_or_init(|| eval::channel_owners(doc.blend())).as_slice()
                })
            });
            let sampled = eval::compute_channel_patches_blend(
                doc.blend(), owners, Some(&doc.driver_state),
                actions.as_ref().map(|(actions, stacks)| (actions.as_slice(), stacks.as_ref())),
            )?;
            Ok(sampled.or_else(|| materialized.map(|doc| doc.blend().clone_shared())))
        }).as_ref().map(|file| file.as_ref().unwrap_or(self.blend())).map_err(Clone::clone)
    }

    fn transform_frame(&self, object: u64) -> Result<Arc<crate::blend_bridge::TransformFrame>> {
        let confined = crate::blend_bridge::external_reads_confined();
        if let Some(frame) = self.lazy.transforms.get()
            && (!confined || frame.file_independent)
        {
            return Ok(Arc::clone(frame));
        }
        let blend = self.sampled_blend()?;
        let root = self.lazy.scoped_geometry_transforms.get_or_init(|| {
            crate::blend_bridge::TransformFrame::needs_scoped_geometry(blend)
        }).then_some(object);
        let previous = self.file.original();
        let frame = Arc::new(crate::blend_bridge::TransformFrame::new(
            blend, &self.path, || self.file.namespace(),
            (previous.root() != empty_snapshot().root()).then_some(previous.as_ref()),
            &self.eval_cache, self.plan_rev, root,
        ));
        if root.is_none() && (frame.file_independent || !confined) {
            let _ = self.lazy.transforms.set(Arc::clone(&frame));
        }
        Ok(frame)
    }

    fn lower_document(&self, refresh: bool) -> Result<Document> {
        let external_start = crate::blend_bridge::eval::external_touches();
        let mut doc = self.tracking_result().unwrap_or(self).clone();
        doc.lazy = Arc::new(LazyDoc::default());
        doc.tracking_writeback = self.tracking_result().is_some();
        let tracking_pending = rig_constraints::tracking_has_pending(doc.file.blend());
        let stretch_pending = self.stretch_unmeasured && rig_constraints::stretch_has_pending(doc.file.blend());
        doc.stretch_unmeasured = stretch_pending;
        doc.dirty = false;
        doc.validate_library_geometry = false;
        doc.evaluated = None;
        doc.local_edits = None;
        doc.cold_edit_basis = false;
        // Building a render snapshot does not change an already validated
        // authored cage. Preserve its proof only when nothing touched its rows.
        doc.plain_mesh_validated &= !tracking_pending && !stretch_pending && doc.stacks.is_empty()
            && doc.mesh_rows.is_none() && doc.mesh_topology.is_none();
        doc.mesh_rows = None;
        doc.mesh_topology = None;
        doc.object_ids = Arc::new(OnceLock::new());
        let confined = crate::blend_bridge::external_reads_confined();
        if crate::blend_bridge::position_page_trace_enabled() {
            eprintln!("BA_MESH_PAGES lower rows={} confined={confined} tracking={} stacks={}",
                self.mesh_rows.is_some(), tracking_pending || doc.tracking_writeback, self.stacks.len());
        }
        if (!confined || !self.external_reads) && !tracking_pending && !stretch_pending && !doc.tracking_writeback && self.stacks.is_empty()
            && let Some(edits) = &self.mesh_rows
            && let Some((snapshot, polygons)) = self.eval_cache.lower_position_edits(
                &self.file, &self.path, self.plan_rev, edits,
            )?
        {
            doc.file = Arc::new(self.file.with_original_and_polygons(
                Arc::clone(&snapshot), Vec::new(), polygons,
            ));
            doc.graph = snapshot;
            doc.external_reads = doc.eval_cache.external_reads(external_start);
            return Ok(doc);
        }
        let mut local_frame_basis = false;
        if !tracking_pending && !stretch_pending && !doc.tracking_writeback {
            match self.lower_local_journal(confined)? {
                eval::LocalLowering::Current(sidecar, graph) => {
                    doc.file = sidecar;
                    doc.graph = graph;
                    doc.external_reads = doc.eval_cache.external_reads(external_start);
                    return Ok(doc);
                }
                eval::LocalLowering::PreviousFrame => local_frame_basis = true,
                eval::LocalLowering::Unavailable => {}
            }
        }
        // Only a file outside the document can have changed behind the cache. A deferred
        // evaluation leaves its record there, not on the authored document.
        if refresh && !confined && !local_frame_basis
            && (self.external_reads || self.eval_cache.external_reads(external_start))
        {
            self.eval_cache.clear();
        }
        crate::blend_bridge::with_denoise_use_gpu_override(self.denoise_use_gpu_override, || -> Result<()> {
            let mut patched = if self.dirty && !refresh && !tracking_pending && !stretch_pending && !doc.tracking_writeback {
                let blend = self.sampled_blend()?;
                (!std::ptr::eq(blend, self.blend())).then(|| blend.clone_shared())
            } else {
                let adt_owners = self.eval_cache.adt_owners_for_rev(self.plan_rev);
                let actions = self.eval_cache.actions(doc.file.blend());
                eval::compute_channel_patches_blend(
                    doc.file.blend(),
                    adt_owners.as_deref(),
                    Some(&doc.driver_state),
                    Some((actions.actions.as_slice(), actions.stacks.as_ref())),
                )?
            };
            if tracking_pending {
                let updates = rig_constraints::tracking_writebacks(
                    patched.as_ref().unwrap_or(doc.file.blend()), &doc.path);
                if !updates.is_empty() {
                    let delta = rig_constraints::tracking_writeback_delta(doc.file.blend(), &updates)?;
                    doc.file = Arc::new(doc.file.with_view_delta(delta)?);
                    if let Some(patched) = &mut patched {
                        let delta = rig_constraints::tracking_writeback_delta(patched, &updates)?;
                        patched.apply_delta_in_place(delta)?;
                    }
                    doc.original = None;
                    doc.authored_rev = next_authored_rev();
                    doc.plan_rev = doc.authored_rev;
                    doc.tracking_writeback = true;
                }
            }
            if stretch_pending {
                let updates = rig_constraints::stretch_writebacks(
                    patched.as_ref().unwrap_or(doc.file.blend()), &doc.path);
                if !updates.is_empty() {
                    let delta = rig_constraints::stretch_writeback_delta(doc.file.blend(), &updates)?;
                    doc.file = Arc::new(doc.file.with_view_delta(delta)?);
                    if let Some(patched) = &mut patched {
                        let delta = rig_constraints::stretch_writeback_delta(patched, &updates)?;
                        patched.apply_delta_in_place(delta)?;
                    }
                    doc.original = None;
                    doc.authored_rev = next_authored_rev();
                    doc.plan_rev = doc.authored_rev;
                    doc.stretch_unmeasured = rig_constraints::stretch_has_pending(doc.file.blend());
                }
            }
            if let Some(patched) = patched {
                let (sampled, graph) = eval::lower_blend_rev(
                    patched,
                    &self.path,
                    Some(doc.file.namespace()),
                    Some(doc.file.document_id()),
                    Some(&doc.eval_cache),
                    Some(doc.plan_rev),
                )?;
                doc.file = Arc::new(doc.file.with_original_and_polygons(
                    Arc::clone(&graph),
                    sampled.warnings().to_vec(),
                    sampled.polygons_map(),
                ));
                doc.evaluated = Some(sampled);
                doc.graph = graph;
            } else {
                let (sidecar, graph) = eval::lower_existing_sidecar_rev(
                    &doc.file,
                    &doc.path,
                    Some(&doc.eval_cache),
                    Some(doc.plan_rev),
                )?;
                doc.file = sidecar;
                doc.graph = graph;
            }
            Ok(())
        })?;
        doc.apply_stacks_only()?;
        doc.external_reads = doc.eval_cache.external_reads(external_start);
        Ok(doc)
    }
    fn lower_local_journal(&self, confined: bool) -> Result<eval::LocalLowering> {
        let Some(edits) = &self.local_edits else { return Ok(eval::LocalLowering::Unavailable); };
        if self.cold_edit_basis || !self.stacks.is_empty() || confined && (edits.frame_changed || self.external_reads || !matches!(edits.kind,
            LocalEditKind::Transform | LocalEditKind::Pose | LocalEditKind::LocalAnimation | LocalEditKind::ObjectName))
        {
            return Ok(eval::LocalLowering::Unavailable);
        }
        eval::lower_local_edits(&self.file, &self.path, &self.eval_cache, self.plan_rev, edits)
    }

    fn evaluation(&self) -> Result<&Document> {
        if self.dirty {
            self.flush_document()?;
            Ok(self.lazy.flushed.get().expect("successful evaluation is cached"))
        } else {
            Ok(self)
        }
    }
    fn bytes(&self) -> &[u8] {
        let doc = self.tracking_result().unwrap_or(self);
        doc.original.as_ref().map_or_else(|| doc.file.blend().as_bytes(), |bytes| bytes.as_slice())
    }

    fn same_bytes(&self, other: &Self) -> bool {
        let this = self.tracking_result().unwrap_or(self);
        let other = other.tracking_result().unwrap_or(other);
        match (&this.original, &other.original) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
            (None, None) => this.blend().same_bytes(other.blend()),
            _ => false,
        }
    }

}

#[derive(Clone)]
pub struct Checkpoint {
    document: Document,
    store_head: Arc<Snapshot>,
    evaluated: Arc<OnceLock<Arc<Snapshot>>>,
    transaction_edits: usize,
    transaction_created: Option<u64>,
    transaction_pending_link: Option<PendingLink>,
    editor_clipboard: EditorClipboard,
    mode_transfer_view: Option<object_scene_ops::ModeTransferView>,
}

impl Checkpoint {
    pub fn exact_save(&self) -> &[u8] {
        self.document.bytes()
    }
    pub fn doc_generation(&self) -> u64 {
        self.document.doc_generation
    }
    pub fn frame_time(&self) -> (i32, u32) {
        let subframe = scene(self.document.file.blend()).map_or(0.0, |value| value.float("r.subframe"));
        (self.document.frame(), subframe.to_bits())
    }
    pub fn document(&self) -> &Blend<'static> {
        self.document.blend()
    }
    fn snapshot_arc(&self) -> &Arc<Snapshot> {
        self.evaluated.get_or_init(|| {
            if self.document.dirty
                && let Ok(flushed) = self.document.flush_document()
            {
                return Arc::clone(&flushed.graph);
            }
            Arc::clone(&self.store_head)
        })
    }
    pub fn snapshot(&self) -> &Snapshot {
        self.snapshot_arc()
    }
}

#[derive(Debug)]
pub struct Diff {
    pub authored_changed: bool,
    pub added_slabs: Vec<H>,
    pub removed_slabs: Vec<H>,
}

#[derive(Clone, Copy)]
struct PendingLink {
    collection: Key,
    scene: Key,
    object: u64,
}

pub struct NativeEngine {
    doc: Document,
    store: SceneStore,
    epochs: epochs::Epochs,
    renderer: Option<LiveRenderer>,
    xr: Option<xr::Session>,
    shader_limits: Mutex<render::ShaderLimits>,
    cancel: RenderCancel,
    gpu: bool,
    defer_eval: bool,
    temp: std::sync::OnceLock<tempfile::TempDir>,
    in_transaction: bool,
    transaction_base: Option<Document>,
    transaction_edits: usize,
    transaction_created: Option<u64>,
    transaction_pending_link: Option<PendingLink>,
    defer_eval_depth: usize,
    freestyle_clipboard: Option<std::sync::Arc<nested::freestyle::LineSetClipboard>>,
    legacy_curve_row: Option<((Handle,usize,usize),bool)>,
    editor_clipboard: EditorClipboard,
    session_jobs: session_jobs::SessionJobs,
    editor_repeat_operator: Option<Arc<dyn std::any::Any + Send + Sync>>,
    grease_interpolation_preview: Option<(Arc<Checkpoint>,u64,Handle,i32,f32)>,
    asset_job_history: assets::AssetJobHistory,
    browser_states: project_browser::BrowserStates,
    outliner_pages: std::sync::Mutex<outliner_tree::OutlinerPages>,
    socket_menu_graphs: std::sync::Mutex<properties::SocketMenuGraphs>,
    project_state: project_config::ProjectState,
    preferences: Arc<std::sync::Mutex<preferences::PreferenceState>>,
    freestyle_view_map: render::freestyle::ViewMapCache,
    preview_cache: Arc<Mutex<render::PreviewMeshCache>>,
    preserve_plan_rev_depth: usize,
    frame_eval_active: bool,
    pending_keyframes: Option<Box<animation::PendingKeyframes>>,
    animation_property_default: Option<fn(&str, &str, usize) -> Option<f32>>,
    /// Live edit meshes by mesh datablock address.
    live_meshes: HashMap<u64, mesh::LiveMesh>,
    node_editor_runtime: node_edit::NodeEditorRuntime,
    tracking_cache: Arc<std::sync::Mutex<tracking_cache::TrackingCache>>,
    sequencer_rename_channel: Option<(Handle,i64)>,
    sculpt_surface_cache: Option<bulk::SculptSurfaceCache>,
    sculpt_texture_sampling: HashMap<Handle,ba_sculpt::TextureSampling>,
    paint_points: std::sync::Mutex<Option<eval::PaintPointCache>>,
    sculpt_collider_times: Option<(Handle,f32,Option<f32>)>,
    sculpt_pivots: std::collections::HashMap<Handle,[f32;3]>,
    /// Particle systems whose edit session exists since the file was loaded.
    particle_edit_sessions: std::collections::HashSet<Handle>,
    mode_transfer_view: Option<object_scene_ops::ModeTransferView>,
    /// `bpy.types.Pose.backup_create` snapshots, by object. Blender keeps them in the
    /// object's runtime data, so they are not saved.
    pose_backups: std::collections::HashMap<Handle, Arc<Vec<animation::pose_action::PoseChannelBackup>>>,
}

struct CacheGuard {
    doc: Document,
    active: bool,
}

impl Drop for CacheGuard {
    fn drop(&mut self) {
        if self.active {
            self.doc.clear_caches();
        }
    }
}

fn strip_fluid_trailer(bytes: &[u8]) -> &[u8] {
    if bytes.len() >= 12 && bytes.ends_with(b"BASIM001") {
        let end = bytes.len() - 12;
        let Ok(len_bytes) = bytes[end..end + 4].try_into() else {
            return bytes;
        };
        let len = u32::from_le_bytes(len_bytes) as usize;
        if len < 12 || len > end {
            return bytes;
        }
        let body = &bytes[end - len..end];
        let version = u32::from_le_bytes(body[0..4].try_into().unwrap());
        let Ok(blend) = usize::try_from(u64::from_le_bytes(body[4..12].try_into().unwrap()))
        else {
            return bytes;
        };
        // BASIM001 version 1 = sim tracks only; version 2 = VERSION_WITH_ACTORS
        // (emitted by `--bake-actors` when `actor_tracks` is non-empty).
        if matches!(version, 1 | 2) && blend <= end - len {
            return &bytes[..blend];
        }
        return bytes;
    }
    if !bytes.ends_with(b"BAFLUID1") || bytes.len() < 12 {
        return bytes;
    }
    let end = bytes.len() - 12;
    let Ok(len_bytes) = bytes[end..end + 4].try_into() else {
        return bytes;
    };
    let len = u32::from_le_bytes(len_bytes) as usize;
    if len > (32 << 20) || len > end {
        return bytes;
    }
    #[derive(serde::Deserialize)]
    struct Header {
        blend: usize,
    }
    let Ok(header) = serde_json::from_slice::<Header>(&bytes[end - len..end]) else {
        return bytes;
    };
    if header.blend <= end - len {
        &bytes[..header.blend]
    } else {
        bytes
    }
}
fn open_linked_libraries(
    blend: &mut Blend<'static>,
    original: &mut Option<Arc<Vec<u8>>>,
    path: &Path,
    reads: &mut library::LibraryReads,
) -> Result<HashSet<u64>> {
    if path.as_os_str().is_empty() || blend.libraries().next().is_none() {
        return Ok(HashSet::new());
    }
    // Placeholders have no previous payload for the byte-level reload to compare against.
    // Materialize the references first, then resync the override hierarchy from its operations.
    if blend.blocks().iter().any(|block| block.code == *b"ID\0\0") {
        let libraries = blend.ids("ID").map(|id| id.ptr("lib")).filter(|&id| id != 0).collect();
        ba_blend::linker::materialize_file_links(blend, path, |input| reads.read_external(input))?;
        return Ok(libraries);
    }
    let canonical = (!crate::blend_bridge::external_reads_confined())
        .then(|| std::fs::canonicalize(path).ok())
        .flatten();
    let reloaded = ba_blend::linker::reload_libraries_with(blend, Some(path), |input| {
        if canonical.is_some() && std::fs::canonicalize(input).ok() == canonical {
            return Ok(None);
        }
        match reads.read_external(Path::new(input)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    })?;
    if let Some(bytes) = reloaded {
        *blend = Blend::from_owned_bytes(bytes, usize::MAX)?;
        *original = None;
    }
    Ok(HashSet::new())
}

fn read_blend(path: &Path) -> Result<(Blend<'static>, Option<Arc<Vec<u8>>>)> {
    file_source::wait();
    // A large uncompressed file is mapped from a private clone: its bytes never enter the heap,
    // and a save shares the extents of what did not change.
    let mut file = std::fs::File::open(path)?;
    if let Some(mut source) = file_source::Source::clone_raw_blend(&mut file, path)?
        && source.starts_with(b"BLENDER")
    {
        let len = strip_fluid_trailer(&source).len();
        source.truncate(len);
        return Ok((source.into_blend()?, None));
    }
    let mut raw = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut raw)?;
    raw.truncate(strip_fluid_trailer(&raw).len());
    if raw.starts_with(b"BLENDER") {
        Ok((Blend::from_raw(raw)?, None))
    } else {
        let raw = Arc::new(raw);
        Ok((Blend::from_compressed(Arc::clone(&raw))?, Some(raw)))
    }
}

impl NativeEngine {
    pub fn new() -> Result<Self> {
        Self::from_bytes(&ResetSpec::default().encode()?)
    }
    pub fn init_default(gpu: bool) -> Result<Self> {
        Self::init_from_startup(gpu, || startup::indexed("", false))
    }

    /// Packed General startup, also used as the source of the built-in workspaces.
    pub fn factory_startup_bytes() -> &'static [u8] {
        startup::packed("", false).unwrap()
    }

    fn init_from_startup(gpu: bool, parse: impl FnOnce() -> Result<Blend<'static>>) -> Result<Self> {
        let doc = Document::parse_input(None, PathBuf::new(), None, None, None, None, false, parse)?;
        let mut engine = Self::from_document(doc);
        engine.gpu = gpu;
        Ok(engine)
    }
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        Self::load(bytes, PathBuf::new())
    }

    /// A document from memory whose relative paths resolve beside `path`.
    pub fn from_bytes_at(bytes: &[u8], path: PathBuf, gpu: bool) -> Result<Self> {
        let mut engine = Self::load(bytes, path)?;
        engine.gpu = gpu;
        Ok(engine)
    }
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_at(path, None)
    }
    pub fn open_at(path: impl AsRef<Path>, frame: Option<i32>) -> Result<Self> {
        let path = path.as_ref();
        let (blend, original) = read_blend(path)?;
        Self::open_blend(blend, path, frame, original, false)
    }

    /// Inspect the saved state before resync drops the edits we need to report.
    pub fn inspect_written_libraries(path: &Path, limit: usize) -> Result<serde_json::Value> {
        let (blend, _) = read_blend(path)?;
        Ok(library::reopen_losses(&blend, &path.to_string_lossy(), limit))
    }
    pub(crate) fn from_parsed_at(blend: Blend<'static>, path: &Path, frame: Option<i32>) -> Result<Self> {
        let raw = blend.as_bytes();
        if strip_fluid_trailer(raw).len() != raw.len() {
            return Self::open_at(path, frame);
        }
        Self::open_blend(blend, path, frame, None, false)
    }

    fn open_blend(
        mut blend: Blend<'static>,
        path: &Path,
        frame: Option<i32>,
        mut original: Option<Arc<Vec<u8>>>,
        defer_evaluation: bool,
    ) -> Result<Self> {
        if let Some(frame) = frame {
            if !(-1_048_574..=1_048_574).contains(&frame) {
                return Err(ShimError::range("frame outside scene limits"));
            }
            let current = scene(&blend).map_or(1, |v| v.int("r.cfra") as i32);
            if current != frame {
                let target = scene(&blend).ok_or_else(|| ShimError::missing("no scene"))?;
                let mut edit = Edit::new(&blend);
                edit.int(Key::id(target.old()), "r.cfra", frame.into())?;
                let finished = edit.finish_meta()?;
                blend.apply_delta_in_place(finished.delta)?;
                original = None;
            }
        }
        if blend.clean_file_paths()? {
            original = None;
        }
        let mut reads = library::LibraryReads::default();
        let materialized = open_linked_libraries(&mut blend, &mut original, path, &mut reads)?;
        if ids::repair_image_stereo_formats(&mut blend)? {
            original = None;
        }
        let mut doc = Document::parse_input(
            None, path.to_owned(), None, None, None, None, defer_evaluation, || Ok(blend),
        )?;
        doc.original = original;
        doc.library_reads = reads.bind(doc.blend(), &doc.path, |_| true);
        let mut engine = Self::from_document(doc);
        if !materialized.is_empty() {
            let resync = |engine: &mut Self| engine.transaction(|engine| engine.resync_library_overrides(&materialized));
            if defer_evaluation {
                engine.defer_edit_no_flush(resync)?;
            } else {
                resync(&mut engine)?;
            }
        }
        Ok(engine)
    }

    fn validate_plain_mesh_scene(
        blend: &Blend<'static>,
        path: &Path,
        identity: impl FnOnce() -> (ba_scene_graph::Id, ba_scene_graph::Id),
        allow_resolved_libraries: bool,
    ) -> bool {
        Self::plain_mesh_scene_candidate(blend, allow_resolved_libraries)
            && blend.plain_mesh_columns_valid()
            && Self::validate_mesh_scene_metadata(blend, path, identity, false)
    }

    fn plain_mesh_scene_candidate(blend: &Blend<'static>, allow_resolved_libraries: bool) -> bool {
        if blend.ids("ME").next().is_none()
            || ["AC", "KE", "AR", "PA"].into_iter().any(|code| blend.ids(code).next().is_some())
            || blend.ids("OB").any(|object| {
                let ty = object.int("type");
                !matches!(ty, 1 | 10 | 11) || object.ptr("adt") != 0 || object.ptr("parent") != 0
                    || object.ptr("modifiers.first") != 0 || object.ptr("constraints.first") != 0
                    || (ty == 1 && !object.follow("data").is_some_and(|data| data.ty() == "Mesh"))
            })
            || ["SC", "ME", "MA", "WO", "LA", "CA", "NT"].into_iter()
                .flat_map(|code| blend.ids(code))
                .any(|id| id.ptr("adt") != 0
                    || id.follow("nodetree").is_some_and(|tree| tree.ptr("adt") != 0))
        {
            return false;
        }
        // Only eligible scenes need a scan for external file dependencies. In
        // particular, each object added by a curve importer already disqualifies it.
        if allow_resolved_libraries {
            !blend.linked_ids().any(|id| blend.get(id.old).is_none_or(|v| v.ty() == "ID"))
                && !crate::blend_bridge::path_dependent_assets(blend)
        } else {
            !crate::blend_bridge::path_dependent(blend)
        }
    }

    /// Keep camera, materials, transforms and scene settings on the original
    /// lowering path, without constructing any proven mesh streams. Decline
    /// on diagnostics so the real evaluation preserves their order and text.
    fn validate_mesh_scene_metadata(
        blend: &Blend<'static>,
        path: &Path,
        identity: impl FnOnce() -> (ba_scene_graph::Id, ba_scene_graph::Id),
        remove_validated_skins: bool,
    ) -> bool {
        let validate = || -> Result<()> {
            let mut edit = Edit::new(blend);
            if remove_validated_skins {
                for object in blend.objects_with_modifiers() {
                    let key = Key::id(object.old());
                    edit.ptr(key, "modifiers.first", 0)?;
                    edit.ptr(key, "modifiers.last", 0)?;
                }
            }
            for mesh in blend.ids("ME") {
                let key = Key::id(mesh.old());
                for (current, legacy) in [
                    ("verts_num", "totvert"), ("edges_num", "totedge"),
                    ("faces_num", "totpoly"), ("corners_num", "totloop"),
                ] {
                    edit.int(key, if mesh.field(current).is_some() { current } else { legacy }, 0)?;
                }
                if mesh.field("attribute_storage.dna_attributes_num").is_some() {
                    edit.int(key, "attribute_storage.dna_attributes_num", 0)?;
                }
            }
            let metadata = blend.with_delta(edit.finish_meta()?.delta)?;
            let dir = path.parent().unwrap_or_else(|| Path::new("."));
            let (namespace, document_id) = identity();
            let loaded = crate::blend_bridge::load_blend_cached_rev(
                metadata, dir, path.file_stem(), Some(namespace), Some(document_id), None, None, false,
            )?;
            if !loaded.sidecar.warnings().is_empty() {
                return Err(ShimError::invalid("scene requires evaluation"));
            }
            Ok(())
        };
        validate().is_ok()
    }

    fn load(bytes: &[u8], path: PathBuf) -> Result<Self> {
        Ok(Self::from_document(Document::parse(bytes, path, None)?))
    }

    pub fn uv_copy_islands(&mut self, islands: Vec<crate::bmesh::uv::ClipboardIsland>) {
        self.editor_clipboard.uv = Some(islands.into());
    }

    pub fn uv_clipboard(&self) -> Option<std::sync::Arc<[crate::bmesh::uv::ClipboardIsland]>> {
        self.editor_clipboard.uv.clone()
    }

    /// Private RNA storage for a dependency graph. Share the sampled document
    /// until an evaluated property is written; never publish those edits.
    pub fn apidata_evaluated_copy(&self, layer: Handle, checkpoint: Option<&Checkpoint>) -> Result<Self> {
        let mut copy = Self::from_document(checkpoint.map_or(&self.doc, |checkpoint| &checkpoint.document).clone());
        if copy.active_scene()?.old() != layer.owner() {
            let scene = copy.handle(Key::id(layer.owner()))?;
            copy.activate_scene(scene)?;
        }
        if copy.view_layer()? != layer {
            copy.set_view_layer(layer)?;
        }
        if let Some(flushed) = copy.doc.lazy.flushed.get() {
            copy.doc = (**flushed).clone();
        }
        if let Some(sampled) = &copy.doc.evaluated && !copy.doc.dirty {
            copy.doc.file = Arc::clone(sampled);
            copy.doc.evaluated = None;
        } else {
            let blend = copy.doc.sampled_blend()?;
            if !std::ptr::eq(blend, copy.doc.blend()) {
                let file = &copy.doc.file;
                copy.doc.file = Arc::new(crate::blend_bridge::BlendSidecar::unlowered(
                    blend.clone_shared(), file.namespace(), file.document_id(), Arc::clone(file.original()),
                ));
                copy.doc.pending_frame = None;
                copy.doc.pending_bind = None;
                copy.doc.pending_studio_props.clear();
                copy.doc.evaluated = None;
            }
        }
        copy.doc.original = None;
        copy.project_state = self.project_state.clone();
        // Current graph copies have identical collection and Base topology,
        // even if RNA channel patches changed evaluated visibility. Private
        // graph writes get their own indexes on mutation. An older checkpoint
        // cannot borrow topology indexes that may now describe another edit.
        copy.doc.cache = Arc::new(if copy.doc.doc_generation == self.doc.doc_generation {
            copy.doc.cache.fork_topology()
        } else {
            DomCache::default()
        });
        copy.doc.lazy = Arc::new(LazyDoc {
            sampled_channels: OnceLock::from(Ok(None)),
            cold_validated: copy.doc.lazy.cold_validated.clone(),
            transforms: Arc::clone(&copy.doc.lazy.transforms),
            polygon_frame: Arc::clone(&copy.doc.lazy.polygon_frame),
            viewport_modifiers: Arc::clone(&copy.doc.lazy.viewport_modifiers),
            ..LazyDoc::default()
        });
        copy.frame_eval_active = true;
        Ok(copy)
    }

    pub fn apidata_replay_evaluated_edits(
        &mut self, base: &Blend<'_>, previous: &NativeEngine, tagged: &std::collections::HashSet<u64>,
    ) -> Result<()> {
        let edited = previous.document();
        let owners = edited.changed_owners_since(base).unwrap_or_else(|| {
            // Older checkpoints or a bulk edit can exceed the short SDNA journal.
            edited.blocks().iter().filter_map(|block| {
                let revision = edited.id_revision(block.old)?;
                (base.id_revision(block.old) != Some(revision)).then_some((block.old, None))
            }).collect()
        });
        if owners.is_empty() { return Ok(()); }
        self.edit(|edit| {
            for (id, changed) in owners {
                if changed == Some(false) || tagged.contains(&id) || edited.id_payload(id).is_none() {
                    continue;
                }
                let current = edit.file;
                let (Some(old), Some(new)) = (base.id_payload(id), current.id_payload(id)) else { continue; };
                // Usually both snapshots still share the owner's revision. If a
                // sampled frame changed its revision, compare the owned records.
                if base.id_revision(id) == current.id_revision(id) || (old == new
                    && base.owned_data(id).eq(current.owned_data(id)))
                {
                    edit.replay_graph_owner(id, base, edited)?;
                }
            }
            Ok(())
        })
    }

    fn from_document(doc: Document) -> Self {
        let graph = (*doc.graph).clone();
        Self {
            doc,
            store: SceneStore::new(graph),
            renderer: None,
            xr: None,
            shader_limits: Mutex::default(),
            cancel: RenderCancel::default(),
            epochs: epochs::Epochs::default(),
            gpu: false,
            defer_eval: false,
            temp: std::sync::OnceLock::new(),
            in_transaction: false,
            transaction_base: None,
            transaction_edits: 0,
            transaction_created: None,
            transaction_pending_link: None,
            defer_eval_depth: 0,
            freestyle_clipboard: None,
            legacy_curve_row: None,
            editor_clipboard: Default::default(),
            session_jobs: Default::default(),
            editor_repeat_operator: None,
            grease_interpolation_preview: None,
            asset_job_history: Default::default(),
            browser_states: Default::default(),
            outliner_pages: Default::default(),
            socket_menu_graphs: Default::default(),
            mode_transfer_view: None,
            project_state: Default::default(),
            preferences: Default::default(),
            freestyle_view_map: Default::default(),
            preview_cache: Arc::default(),
            preserve_plan_rev_depth: 0,
            frame_eval_active: false,
            pending_keyframes: None,
            animation_property_default: None,
            live_meshes: Default::default(),
            node_editor_runtime: Default::default(),
            tracking_cache: Default::default(),
            sequencer_rename_channel: None,
            sculpt_surface_cache: None,
            sculpt_texture_sampling: Default::default(),
            paint_points: Default::default(),
            pose_backups: Default::default(),
            sculpt_collider_times: None,
            sculpt_pivots: Default::default(),
            particle_edit_sessions: Default::default(),
        }
    }

    fn has_live_observers(&self) -> bool {
        self.xr_is_running() || !(self
            .renderer
            .as_ref()
            .is_none_or(LiveRenderer::is_explicit_only)
            && self.epochs.readers.iter().all(|r| r.strong_count() == 0))
    }
    /// Publish freshly written meshes and objects without the transaction's
    /// copy of the document: `run` must remove what it created before it fails.
    /// Live observers still get one transaction. The proof that lets the command
    /// boundary check only the written cages survives the publication.
    pub fn publish_meshes<T>(&mut self, run: impl FnOnce(&mut Self) -> Result<MeshPublish<T>>) -> Result<T> {
        if self.has_live_observers() {
            return self.transaction(|engine| run(engine).map(|published| published.value));
        }
        let basis = self.topology_rewrite_basis();
        // The writers record their proof in here as they go.
        self.doc.mesh_topology.clone_from(&basis);
        let published = run(self)?;
        if let Some(mut basis) = basis {
            // Nothing can depend on a new mesh and its new object while no
            // object has a modifier, so its typed write is the whole check.
            let independent = self.document().objects_with_modifiers().next().is_none();
            for WrittenMesh { mesh, typed, new } in published.meshes {
                let proof = if typed { MeshTopologyProof::Typed } else { MeshTopologyProof::Inspect };
                basis.record(mesh.old(), proof);
                if independent && typed && new {
                    basis.unchecked.remove(&mesh.old());
                }
            }
            basis.new_objects.extend(published.objects.iter().map(|object| object.old()));
            self.doc.mesh_topology = Some(basis);
        }
        Ok(published.value)
    }

    /// Keep known-good authored cages through the remaining edits of a mixed
    /// import. Only the import validator can use these proofs; placements,
    /// animation, existing dependencies and deformers still need their checks.
    pub fn record_imported_meshes(&mut self, meshes: Vec<WrittenMesh>) {
        let mut basis = MeshTopologyEdits::new(self.doc.plan_rev, false);
        basis.import_only = true;
        for WrittenMesh { mesh, typed, new } in meshes {
            if new && typed {
                basis.meshes.insert(mesh.old(), MeshTopologyProof::Typed);
            }
        }
        if !basis.meshes.is_empty() {
            self.doc.mesh_topology = Some(basis);
        }
    }

    /// Whether the writer of `mesh`'s geometry checked every render input column.
    pub fn mesh_write_is_typed(&self, mesh: Handle) -> bool {
        matches!(self.topology_proof(mesh), MeshTopologyProof::Typed)
    }

    pub fn document(&self) -> &Blend<'static> {
        self.doc.blend()
    }
    /// Own the authored bytes without holding the evaluated scene snapshot.
    pub fn document_arc(&self) -> Arc<Blend<'static>> {
        self.doc.tracking_result().unwrap_or(&self.doc).file.blend_arc()
    }
    /// Run a batch of authored SDNA edits (such as interactive clip switching or timeline/pose
    /// writes) without re-running CPU mesh deformation on every intermediate edit. Call
    /// [`Self::flush_deferred_eval`] before operations that consume evaluated BSG1 geometry.
    pub fn with_deferred_eval<T>(&mut self, run: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let prev = std::mem::replace(&mut self.defer_eval, true);
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
        self.defer_eval = prev;
        match out {
            Ok(out) => out,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
    /// O(1) stage of scene frame seek for interactive scrubbing; flushed by [`Self::flush_deferred_eval`].
    pub fn stage_deferred_frame(&mut self, frame: i32) -> Result<()> {
        if !(-1_048_574..=1_048_574).contains(&frame) {
            return Err(ShimError::range("frame outside scene limits"));
        }
        let scene_h = self.active_scene()?;
        self.writable(scene_h)?;
        self.doc.pending_frame = Some(frame);
        self.invalidate_staged_evaluation();
        Ok(())
    }
    /// O(1) stage of active studio action + frame switch; flushed into SDNA & BSG1 by [`Self::flush_deferred_eval`].
    pub fn stage_deferred_bind_action_at_frame(
        &mut self,
        owner: Handle,
        action: Handle,
        slot: i32,
        frame: i32,
        need_adt: bool,
    ) -> Result<()> {
        if !(-1_048_574..=1_048_574).contains(&frame) {
            return Err(ShimError::range("frame outside scene limits"));
        }
        if self.value(action)?.ty() != "bAction" {
            return Err(ShimError::invalid("expected an action"));
        }
        let scene_h = self.active_scene()?;
        self.writable(owner)?;
        self.writable(scene_h)?;
        self.doc.pending_bind = Some(PendingBindAction {
            owner,
            action,
            slot,
            need_adt,
        });
        self.doc.pending_frame = Some(frame);
        self.invalidate_staged_evaluation();
        Ok(())
    }
    pub fn stage_deferred_idprop_string(&mut self, target: Handle, key: &str, value: String) {
        if let Some(existing) = self
            .doc
            .pending_studio_props
            .iter_mut()
            .find(|p| p.target == target && p.key == key)
        {
            existing.value = value;
        } else {
            self.doc.pending_studio_props.push(PendingStudioProp {
                target,
                key: key.to_owned(),
                value,
            });
        }
        self.invalidate_staged_evaluation();
    }

    fn invalidate_staged_evaluation(&mut self) {
        // A prior read may have evaluated a deferred inverse. Keep the
        // write-back when replacing the old lazy graph with a new seek.
        if let Some((file, authored_rev, plan_rev)) = self.doc.tracking_result()
            .map(|doc| (Arc::clone(&doc.file), doc.authored_rev, doc.plan_rev))
        {
            self.doc.file = file;
            self.doc.authored_rev = authored_rev;
            self.doc.plan_rev = plan_rev;
            self.doc.original = None;
        }
        self.doc.local_edits = None;
        self.doc.cold_edit_basis = false;
        self.doc.mesh_rows = None;
        self.doc.mesh_topology = None;
        self.doc.plain_mesh_validated = false;
        self.doc.doc_generation = generation();
        self.doc.dirty = true;
        self.doc.lazy = Arc::new(LazyDoc::default());
    }

    /// Bind `owner`'s `AnimData.action` + `slot` and set active scene frame in one single SDNA edit.
    pub fn bind_action_at_frame(
        &mut self,
        owner: Handle,
        action: Handle,
        slot: i32,
        frame: i32,
    ) -> Result<()> {
        let value = self.value(owner)?;
        let adt = value
            .follow("adt")
            .filter(|a| a.ty() == "AnimData")
            .ok_or_else(|| ShimError::missing("the ID has no animation data"))?;
        if self.value(action)?.ty() != "bAction" {
            return Err(ShimError::invalid("expected an action"));
        }
        let slot_field = if adt.field("slot_handle").is_some() {
            "slot_handle"
        } else {
            "action_slot_handle"
        };
        let adt_key = Key::data(owner.key.owner, adt.old());
        let action_addr = action.old();
        let scene_h = self.active_scene()?;
        self.writable(owner)?;
        self.writable(scene_h)?;
        self.edit(move |e| {
            e.ptr(adt_key, "action", action_addr)?;
            e.int(adt_key, slot_field, i64::from(slot))?;
            e.int(scene_h.key, "r.cfra", i64::from(frame))?;
            if e.value(scene_h.key)?.field("r.subframe").is_some() {
                e.floats(scene_h.key, "r.subframe", &[0.0])?;
            }
            Ok(())
        })
    }
    /// Whether a save would miss data that only evaluation puts into the stream: a pending
    /// link or Studio edit, or motion tracking results.
    pub fn save_needs_evaluation(&self) -> bool {
        self.transaction_pending_link.is_some()
            || self.doc.pending_frame.is_some()
            || self.doc.pending_bind.is_some()
            || !self.doc.pending_studio_props.is_empty()
            || self.doc.tracking_result().is_some()
            || (self.doc.dirty && rig_constraints::tracking_has_pending(self.doc.file.blend()))
    }
    pub fn has_deferred_eval(&self) -> bool {
        self.doc.dirty || self.transaction_pending_link.is_some()
    }
    /// Update an RNA graph's authored inputs without requesting geometry.
    pub fn prepare_evaluated_view(&mut self, refresh: bool) -> Result<()> {
        self.materialize_pending_link()?;
        if refresh {
            if let Some(doc) = self.doc.tracking_result() {
                self.doc = doc.clone();
            }
            self.doc.lazy = Arc::default();
            self.doc.dirty = true;
            *self.doc.cache.ray_scene.lock().unwrap_or_else(|e| e.into_inner()) = rays::SceneCache::default();
        }
        Ok(())
    }

    /// Start an export that reads sampled transforms and polygon cages, not the render graph.
    pub fn prepare_polygon_export(&mut self) -> Result<()> {
        if !self.doc.dirty || self.has_live_observers() || !self.doc.stacks.is_empty()
            || self.doc.has_frame_bindings() || self.save_needs_evaluation()
            || *self.doc.lazy.polygon_path_dependent.get_or_init(|| crate::blend_bridge::polygon_path_dependent(self.document()))
        {
            return self.depsgraph_update();
        }
        Ok(())
    }

    pub fn flush_deferred_eval(&mut self) -> Result<()> {
        self.materialize_pending_link()?;
        self.finish_evaluation(false)
    }
    /// Lower the authored scene inside the current external read scope instead
    /// of using a snapshot populated before those permissions were installed.
    pub fn flush_confined_render(&mut self) -> Result<()> {
        self.materialize_pending_link()?;
        self.refresh_frame_data()?;
        if !self.doc.dirty && !self.doc.external_reads
            && self.doc.pending_frame.is_none() && self.doc.pending_bind.is_none()
            && self.doc.pending_studio_props.is_empty()
        {
            return Ok(());
        }
        let authored = self.doc.with_materialized_studio_edits()?;
        let next = authored.as_ref().unwrap_or(&self.doc).lower_document(false)?;
        self.publish_evaluation(next)
    }

    fn finish_evaluation(&mut self, refresh: bool) -> Result<()> {
        if refresh && !self.doc.dirty && self.doc.stacks.is_empty()
            && self.doc.pending_frame.is_none()
            && self.doc.pending_bind.is_none()
            && self.doc.pending_studio_props.is_empty()
            && self.doc.tracking_result().is_none()
            && !(self.doc.stretch_unmeasured && rig_constraints::stretch_has_pending(self.doc.file.blend()))
            && (self.doc.eval_cache.can_reuse_static_snapshot(self.doc.plan_rev, &self.doc.graph)
                || (!self.doc.external_reads
                    && self.doc.graph.root() == self.store.head().root()))
        {
            return Ok(());
        }
        let doc = if refresh {
            let _phase = modal_phase("refresh");
            let authored = self.doc.with_materialized_studio_edits()?;
            authored.as_ref().unwrap_or(&self.doc).reevaluated()?
        } else if self.doc.dirty {
            (*self.doc.flush_document()?).clone()
        } else {
            return Ok(());
        };
        self.publish_evaluation(doc)
    }
    fn publish_evaluation(&mut self, mut doc: Document) -> Result<()> {
        let _phase = modal_phase("publish");
        if !self.in_transaction {
            let head = self.store.head();
            if doc.graph.root() != head.root() {
                if !self.has_live_observers() && self.renderer.is_none() {
                    return self.publish_restored_snapshot(doc);
                }
                let graph = (*doc.graph).clone();
                return self.publish(doc, graph);
            }
            doc.graph = head;
        }
        self.doc = doc;
        Ok(())
    }
    /// Install an already validated graph without diffing it against the discarded head.
    /// Callers have no live readers of the current store.
    fn publish_restored_snapshot(&mut self, mut doc: Document) -> Result<()> {
        let revision = self.store.head().revision().checked_add(1)
            .ok_or_else(|| ShimError::range("scene revision exhausted"))?;
        let graph = (*doc.graph).clone();
        if graph.revision() > revision {
            return self.publish(doc, graph);
        }
        self.store = SceneStore::new(crate::store::retag(graph, revision)?);
        doc.graph = self.store.head();
        self.doc = doc;
        self.epochs = epochs::Epochs::default();
        Ok(())
    }

    pub fn exact_save(&self) -> &[u8] {
        self.doc.bytes()
    }
    /// The visible store's revision without evaluating deferred authored edits.
    pub fn published_scene_revision(&self) -> u64 {
        self.store.head().revision()
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        if self.doc.dirty {
            match self.doc.flush_document() {
                Ok(doc) => {
                    let published = if !self.in_transaction
                        && self.doc.lazy.published.load(Ordering::Relaxed) == 0
                        && matches!(self.publish_deferred(&doc.graph), Ok(true))
                    {
                        self.doc.lazy.published.store(1, Ordering::Relaxed);
                        true
                    } else {
                        self.store.head().root() == doc.graph.root()
                    };
                    if published {
                        return self.store.head();
                    }
                    return Arc::clone(&doc.graph);
                }
                Err(_) => return self.store.head(),
            }
        }
        if self.in_transaction {
            return Arc::clone(&self.doc.graph);
        }
        self.store.head()
    }
    /// Drop working geometry, preserving the published graph and edit indexes.
    pub fn reclaim_idle_caches(&mut self) {
        self.doc.eval_cache.reclaim();
        self.doc.cache.reclaim();
        self.live_meshes = Default::default();
        self.freestyle_view_map = Default::default();
    }

    pub fn eval_cache_stats(&self) -> (u64, u64) {
        (self.doc.eval_cache.hits(), self.doc.eval_cache.misses())
    }
    pub fn warnings(&self) -> &[String] {
        self.doc.evaluation().unwrap_or(&self.doc).evaluated().warnings()
    }

    /// Warnings already available without expanding the current scene.
    pub fn cached_evaluation_warnings(&self) -> &[String] {
        let doc = if self.doc.dirty {
            self.doc.lazy.flushed.get().map(Arc::as_ref)
        } else {
            Some(&self.doc)
        };
        doc.map_or(&[], |doc| doc.evaluated().warnings())
    }
    /// The evaluated BSG1 entity id of the authored scene object named `name`,
    /// distinct from any synthetic instance copies sharing that name.
    pub fn object_entity_id(&self, name: &str) -> Option<ba_scene_graph::Id> {
        self.doc.evaluation().ok()?.object_entity_id(name)
    }
    pub fn doc_generation(&self) -> u64 {
        self.doc.doc_generation
    }
    pub fn checkpoint(&self) -> Checkpoint {
        let store_head = self.store.head();
        let evaluated = Arc::new(OnceLock::new());
        if !self.doc.dirty {
            let graph = if self.in_transaction { &self.doc.graph } else { &store_head };
            let _ = evaluated.set(Arc::clone(graph));
        } else if let Some(flushed) = self.doc.lazy.flushed.get() {
            let _ = evaluated.set(Arc::clone(&flushed.graph));
        }
        Checkpoint {
            document: self.doc.clone(),
            store_head,
            evaluated,
            transaction_edits: self.transaction_edits,
            transaction_created: self.transaction_created,
            transaction_pending_link: self.transaction_pending_link,
            editor_clipboard: self.editor_clipboard.clone(),
            mode_transfer_view: self.mode_transfer_view,
        }
    }
    /// Compare the authored document without evaluating either revision.
    pub fn authored_changed_since(&self, checkpoint: &Checkpoint) -> bool {
        self.doc.doc_generation != checkpoint.document.doc_generation
            && !self.doc.same_bytes(&checkpoint.document)
    }
    /// Detect authored or already published changes without evaluating a
    /// candidate that may be about to be rolled back.
    pub fn changed_since(&self, checkpoint: &Checkpoint) -> bool {
        self.doc.doc_generation != checkpoint.document.doc_generation
            || !Arc::ptr_eq(&self.store.head(), &checkpoint.store_head)
    }
    fn deferred_mesh_dependencies(&self) -> Option<&[u64]> {
        if !self.doc.dirty || !self.doc.stacks.is_empty() || self.doc.pending_frame.is_some()
            || self.doc.pending_bind.is_some() || !self.doc.pending_studio_props.is_empty()
            || self.transaction_pending_link.is_some() || self.has_live_observers() || self.renderer.is_some()
        {
            return None;
        }
        self.doc.lazy.row_dependencies.get_or_init(|| {
            let Some(edits) = self.doc.mesh_rows.as_ref() else {
                return self.doc.plain_mesh_validated.then(Vec::new);
            };
            if !edits.iter().all(|(old, kind, rows)| {
                let Some(mesh) = self.doc.blend().get(old).filter(|v| v.ty() == "Mesh") else {
                    return false;
                };
                match kind {
                    MeshEditKind::Uv | MeshEditKind::Color | MeshEditKind::Shading | MeshEditKind::Weights => true,
                    MeshEditKind::UnlinkedCopy => unlinked_mesh_copy(
                        self.doc.blend(), old,
                        self.doc.mesh_topology.as_ref().map(|edits| &edits.new_objects),
                    ),
                    MeshEditKind::Positions => bulk::validated_position_ranges(mesh, rows),
                    _ => false,
                }
            }) {
                return None;
            }
            let doc = &self.doc;
            if doc.plain_mesh_validated {
                Some(Vec::new())
            } else if doc.cold_edit_basis && edits.iter().all(|(_, kind, _)| kind == MeshEditKind::Positions) {
                // An explicit viewport update must also diagnose untouched
                // authored inputs. Prove the whole plain scene once, reusing
                // each cage's proof across bounded position writes.
                let file = doc.blend();
                (self.cold_local_scope() && Self::plain_mesh_scene_candidate(file, false)
                    && file.ids("ME").all(|mesh| doc.eval_cache.validated_plain_cage(mesh))
                    && Self::validate_mesh_scene_metadata(file, &doc.path,
                        || (doc.file.namespace(), doc.file.document_id()), false))
                    .then(Vec::new)
            } else {
                doc.eval_cache.mesh_row_dependencies(&doc.file, &doc.path, edits)
            }
        }).as_deref()
    }

    fn topology_rewrite_basis(&self) -> Option<MeshTopologyEdits> {
        if !self.doc.dirty || self.doc.lazy.flushed.get().is_some()
            || (self.doc.cold_edit_basis && self.doc.mesh_topology.is_none())
            || (self.doc.plain_mesh_validated && self.doc.mesh_rows.is_none())
        {
            Some(MeshTopologyEdits::new(self.doc.plan_rev, self.doc.plain_mesh_validated))
        } else {
            self.doc.mesh_topology.clone()
        }
    }

    /// What the writer proved about `mesh`, before a later edit drops it.
    fn topology_proof(&self, mesh: Handle) -> MeshTopologyProof {
        self.doc.mesh_topology.as_ref()
            .and_then(|edits| edits.meshes.get(&mesh.old()).copied())
            .unwrap_or(MeshTopologyProof::Inspect)
    }

    /// Restore the proofs that later non-topology writes of the same operation
    /// (weights, selection) dropped, adding what was proved about `mesh`.
    fn finish_topology_rewrite(&mut self, basis: Option<MeshTopologyEdits>, mesh: Handle, proof: MeshTopologyProof) {
        if let Some(mut basis) = basis {
            basis.record(mesh.old(), proof);
            self.doc.mesh_topology = Some(basis);
        }
    }

    fn can_defer_topology_evaluation(&self) -> bool {
        let Some(edits) = &self.doc.mesh_topology else { return false };
        if edits.import_only || !self.doc.dirty || !self.doc.stacks.is_empty() || self.doc.pending_frame.is_some()
            || self.doc.pending_bind.is_some() || !self.doc.pending_studio_props.is_empty()
            || self.transaction_pending_link.is_some() || self.has_live_observers() || self.renderer.is_some()
        {
            return false;
        }
        *self.doc.lazy.topology_validation.get_or_init(|| {
            let file = self.doc.blend();
            if edits.unlinked_copies.iter().any(|&old| {
                !unlinked_mesh_copy(file, old, Some(&edits.new_objects))
            }) {
                return false;
            }
            if edits.unchecked.is_empty() {
                return true;
            }
            let cache = &self.doc.eval_cache;
            let basis = (edits.plain_base || (edits.validated
                && edits.unchecked.iter().all(|old| edits.meshes.get(old) == Some(&MeshTopologyProof::Typed))))
                .then_some(None)
                .or_else(|| cache.topology_basis(&self.doc.file, &self.doc.path, edits.base).map(Some));
            let Some(basis) = basis else { return false };
            let mut evaluate = Vec::new();
            let referrers = file.id_referrers();
            for &old in &edits.unchecked {
                let Some(&proof) = edits.meshes.get(&old) else { return false };
                let Some(mesh) = file.get(old).filter(|v| v.ty() == "Mesh") else { return false };
                if let Some(rows) = edits.positions.get(&old)
                    && !bulk::validated_position_ranges(mesh, rows)
                {
                    return false;
                }
                // The basis revision validated the retained rows; positions
                // only need to stay in the range lowering never rechecks.
                let typed = matches!(proof, MeshTopologyProof::Typed)
                    || (proof == MeshTopologyProof::Local && (edits.plain_base
                        || basis.as_ref().is_some_and(|b| b.bounded_positions(old))
                        || bulk::all_positions_bounded(mesh)));
                if edits.plain_base && typed && mesh.ptr("key") == 0 {
                    continue;
                }
                if !crate::blend_bridge::topology_dependencies(file, &referrers, mesh, typed, &mut evaluate) {
                    return false;
                }
            }
            self.validate_topology_cages(&mut evaluate)
        })
    }

    /// Reading the dependency graph does not consume the render graph.
    pub fn can_defer_graph_render(&self) -> bool {
        if self.deferred_mesh_dependencies().is_some() || self.can_defer_topology_evaluation()
            || self.doc.lazy.viewport_modifiers.get().is_some_and(Option::is_some)
        {
            return true;
        }
        let reason = if !self.doc.dirty { Some("document clean") }
            else if self.has_live_observers() { Some("live observer") }
            else if self.editor_geometry_timing_enabled() { Some("editor timing") }
            else if self.transaction_pending_link.is_some() || !self.doc.stacks.is_empty()
                || self.doc.has_frame_bindings() || self.doc.pending_frame.is_some()
                || self.doc.pending_bind.is_some() || !self.doc.pending_studio_props.is_empty()
                || !self.doc.pending_writes.is_empty() { Some("staged writes or frame bindings") }
            else { None };
        if let Some(reason) = reason {
            if crate::blend_bridge::profile_geometry_frames() {
                eprintln!("GN frame viewport: {reason}");
            }
            return false;
        }
        self.doc.eval_cache.can_defer_frame_node_geometry(&self.doc.file, self.doc.plan_rev)
    }

    /// An undeformed evaluated mesh reads the authored position pages. With
    /// no live render consumer, a viewport update need not lower those same
    /// pages to triangle streams for the renderer.
    pub fn update_local_position_viewport(&self) -> bool {
        let doc = &self.doc;
        let Some(rows) = doc.mesh_rows.as_ref() else { return false; };
        if self.editor_geometry_timing_enabled() || !rows.iter().all(|(_, kind, _)| kind == MeshEditKind::Positions) {
            return false;
        }
        if !doc.cold_edit_basis && (doc.local_edits.is_some()
            || !doc.plain_mesh_validated && !doc.eval_cache.has_plain_position_basis(rows.base_plan_rev()))
            || !self.deferred_mesh_dependencies().is_some_and(<[u64]>::is_empty)
        {
            return false;
        }
        *self.doc.cache.ray_scene.lock().unwrap_or_else(|e| e.into_inner()) = rays::SceneCache::default();
        true
    }

    /// Explicit viewport updates need the viewport cage, not the distinct
    /// render-level mesh. Retain this validated cage for the graph's RNA reads.
    pub fn update_local_modifier_viewport(&self) -> bool {
        if self.transaction_pending_link.is_some() || self.renderer.is_some() || self.has_live_observers()
            || !self.doc.stacks.is_empty() || self.doc.pending_frame.is_some() || self.doc.pending_bind.is_some()
            || !self.doc.pending_studio_props.is_empty()
        {
            return false;
        }
        let Some(edits) = self.doc.local_edits.as_ref().filter(|edits| edits.kind == LocalEditKind::LocalModifier) else {
            return false;
        };
        self.doc.lazy.viewport_modifiers.get_or_init(|| {
            if !self.doc.eval_cache.can_defer_local_modifier_render(
                &self.doc.file, &self.doc.path, edits.base, &edits.owners, edits.plain_mesh_basis,
            ) {
                return None;
            }
            let mut warnings = Vec::new();
            let mut reads = HashMap::with_capacity(edits.owners.len());
            for &owner in &edits.owners {
                let object = self.handle(Key::id(owner)).ok()?;
                let mut slots = Vec::new();
                let read = self.object_polygon_columns(object, true, &mut warnings, Some(&mut slots)).ok()??;
                if !warnings.is_empty() || !crate::blend_bridge::EvalCache::cage_valid_without_lowering(&read.mesh) {
                    return None;
                }
                reads.insert(owner, (read, slots));
            }
            Some(reads)
        }).is_some()
    }

    /// Confirm the inputs and any changed cages before dropping the rollback point.
    pub fn can_defer_mesh_row_evaluation(&self) -> bool {
        self.can_defer_topology_evaluation() ||
            self.deferred_mesh_dependencies().is_some_and(|owners| owners.is_empty()
            || *self.doc.lazy.row_validation.get_or_init(|| {
                let mut warnings = Vec::new();
                owners.iter().all(|&old| {
                    let Ok(object) = self.handle(Key::id(old)) else { return false };
                    self.object_polygon_columns(object, true, &mut warnings, None)
                        .is_ok_and(|read| read.is_some_and(|read| {
                            crate::blend_bridge::EvalCache::cage_valid_without_lowering(&read.mesh)
                        })) && warnings.is_empty()
                })
            }))
    }

    fn transform_keyframe_basis(&self, object: Handle, path: &str) -> Option<(LocalEdits, bool)> {
        if self.transaction_pending_link.is_some() || object.key.is_data() || !eval::is_transform_animation_path(path)
            || self.value(object).ok()?.ty() != "Object"
        {
            return None;
        }
        let cold = self.doc.cold_edit_basis && self.doc.lazy.flushed.get().is_none();
        let mut edits = if !self.doc.dirty || self.doc.lazy.flushed.get().is_some() {
            LocalEdits::new(LocalEditKind::LocalAnimation, self.doc.plan_rev, false)
        } else if let Some(edits) = &self.doc.local_edits {
            edits.clone()
        } else if cold {
            LocalEdits::new(LocalEditKind::LocalAnimation, self.doc.plan_rev, false)
        } else {
            return None;
        };
        edits.kind = edits.kind.merge(LocalEditKind::LocalAnimation)?;
        edits.owners.insert(object.old());
        edits.keyframes.insert(object.old());
        Some((edits, cold))
    }

    fn modifier_apply_base(&self, object: Handle) -> Option<(LocalEdits, bool)> {
        if self.transaction_pending_link.is_some() {
            return None;
        }
        let cold = self.doc.cold_edit_basis && self.doc.lazy.flushed.get().is_none();
        let mut edits = if !self.doc.dirty || self.doc.lazy.flushed.get().is_some() {
            LocalEdits::new(LocalEditKind::ApplyModifier, self.doc.plan_rev, false)
        } else if let Some(edits) = &self.doc.local_edits {
            edits.clone()
        } else if cold {
            LocalEdits::new(LocalEditKind::ApplyModifier, self.doc.plan_rev, false)
        } else {
            return None;
        };
        edits.kind = if edits.kind == LocalEditKind::LocalModifier && edits.owners.len() == 1
            && edits.owners.contains(&object.old())
        {
            LocalEditKind::ApplyModifier
        } else {
            edits.kind.merge(LocalEditKind::ApplyModifier)?
        };
        Some((edits, cold))
    }

    fn note_modifier_apply(&mut self, edits: Option<(LocalEdits, bool)>, object: Handle) {
        if let Some((mut edits, cold)) = edits {
            self.doc.cold_edit_basis = cold;
            edits.owners.insert(object.old());
            edits.modifiers.insert(object.old());
            edits.applied_modifiers.insert(object.old());
            self.doc.local_edits = Some(edits);
        }
    }

    /// Use the exact local snapshot as the topology proof when a mixed edit
    /// costs less to lower than to discover its dependents. The snapshot stays
    /// private until a consumer evaluates; the authored document stays dirty.
    fn validate_small_local_topology(&mut self) -> Result<bool> {
        let (Some(edits), Some(topology)) = (&self.doc.local_edits, &self.doc.mesh_topology)
        else { return Ok(false); };
        if edits.kind != LocalEditKind::ObjectStructure || topology.unchecked.is_empty()
            || self.transaction_pending_link.is_some() || self.doc.mesh_rows.is_some()
            || self.has_live_observers() || self.renderer.is_some()
            || self.doc.pending_frame.is_some() || self.doc.pending_bind.is_some()
            || !self.doc.pending_studio_props.is_empty() || !self.doc.pending_writes.is_empty()
            || self.doc.tracking_result().is_some() || rig_constraints::tracking_has_pending(self.doc.blend())
            || self.doc.stretch_unmeasured && rig_constraints::stretch_has_pending(self.doc.blend())
        {
            return Ok(false);
        }
        const IMMEDIATE_TOUCHES: usize = 64;
        if edits.owners.len() + edits.meshes.len() + edits.material_owners.len()
            + edits.links.len() + edits.child_links.len() + edits.bases.len()
            + topology.unchecked.len() > IMMEDIATE_TOUCHES
        {
            return Ok(false);
        }
        let file = self.doc.blend();
        let mut meshes: std::collections::HashSet<_> =
            topology.unchecked.iter().chain(&edits.meshes).copied().collect();
        for &old in &edits.owners {
            let Some(owner) = file.get(old).filter(|owner| owner.ty() == "Object") else { continue; };
            // Authored row counts bound local construction only without a
            // remaining stack that could expand the evaluated geometry.
            if owner.ptr("modifiers.first") != 0 {
                return Ok(false);
            }
            if owner.int("type") == 1 {
                meshes.insert(owner.ptr("data"));
            }
        }
        // Count all domains: a few very large faces must not pass a face-only limit.
        const IMMEDIATE_ROWS: usize = 4096;
        let mut remaining = IMMEDIATE_ROWS;
        for old in meshes {
            let Some(mesh) = file.get(old).filter(|mesh| mesh.ty() == "Mesh") else { return Ok(false); };
            for (modern, legacy) in [("verts_num", "totvert"), ("edges_num", "totedge"),
                ("faces_num", "totpoly"), ("corners_num", "totloop")]
            {
                let count = mesh.field(modern).or_else(|| mesh.field(legacy)).map(|v| v.int(""));
                let Some(next) = count.and_then(|count| usize::try_from(count).ok())
                    .and_then(|count| remaining.checked_sub(count))
                else { return Ok(false); };
                remaining = next;
            }
        }
        match self.doc.lower_local_journal(crate::blend_bridge::external_reads_confined())? {
            eval::LocalLowering::Unavailable => Ok(false),
            eval::LocalLowering::Current(..) | eval::LocalLowering::PreviousFrame => {
                // Both journals must move to the validated basis, even
                // though the renderer has not yet seen the new snapshot.
                let revision = self.doc.plan_rev;
                self.doc.local_edits = Some(LocalEdits::new(LocalEditKind::Frame, revision, false));
                if let Some(topology) = &mut self.doc.mesh_topology {
                    topology.base = revision;
                }
                self.doc.lazy = Arc::new(LazyDoc { topology_validation: OnceLock::from(true), ..Default::default() });
                Ok(true)
            }
        }
    }

    /// The frame writer has checked its own fields. A static graph can reuse
    /// its old verdict; a supported animated graph still checks its new sample.
    fn can_defer_frame_render(&self, before: &Document) -> bool {
        let doc = &self.doc;
        doc.authored_rev == before.authored_rev && doc.plan_rev == before.plan_rev
            && doc.local_edits.as_ref().is_some_and(|edits| edits.kind == LocalEditKind::Frame)
            && self.renderer.is_none() && !self.has_live_observers()
            && self.transaction_pending_link.is_none() && doc.stacks.is_empty()
            && doc.pending_frame.is_none() && doc.pending_bind.is_none()
            && doc.pending_studio_props.is_empty() && doc.pending_writes.is_empty()
            && !doc.has_frame_bindings() && doc.tracking_result().is_none()
            && !rig_constraints::tracking_has_pending(doc.blend())
            && !(doc.stretch_unmeasured && rig_constraints::stretch_has_pending(doc.blend()))
            && (doc.eval_cache.has_frame_invariant_lowering(&doc.file, &doc.path, doc.plan_rev)
                || (doc.mesh_rows.is_none() && doc.mesh_topology.is_none()
                    && doc.sampled_blend().is_ok_and(|sampled| {
                        let external = crate::blend_bridge::eval::external_touches();
                        crate::blend_bridge::validate_frame_skin_geometry(
                            sampled, &doc.path, doc.plan_rev, &doc.eval_cache,
                        ) && crate::blend_bridge::with_denoise_use_gpu_override(doc.denoise_use_gpu_override, || {
                            Self::validate_mesh_scene_metadata(
                                sampled, &doc.path, || (doc.file.namespace(), doc.file.document_id()), true,
                            )
                        }) && crate::blend_bridge::eval::external_touches() == external
                    })))
    }

    /// Armature edits are checked by the pose/edit-bone writers. Their
    /// dependent meshes remain dirty until a geometry consumer asks for them.
    fn can_defer_armature_geometry(&self, before: &Document) -> bool {
        let doc = &self.doc;
        if self.renderer.is_some() || self.has_live_observers() || !doc.stacks.is_empty()
            || self.transaction_pending_link.is_some() || doc.pending_frame.is_some() || doc.pending_bind.is_some()
            || !doc.pending_studio_props.is_empty() || doc.tracking_result().is_some()
            || (doc.stretch_unmeasured && rig_constraints::stretch_has_pending(doc.blend()))
        {
            return false;
        }
        let file = doc.blend();
        let Some(owners) = file.changed_owners_since(before.blend()) else { return false };
        let mut armature = false;
        owners.into_iter().all(|(old, changed)| {
            if changed == Some(false) {
                return true;
            }
            match file.get(old).or_else(|| before.blend().get(old)) {
                Some(record) if record.ty() == "bArmature"
                    || (record.ty() == "Object" && record.int("type") == 25) =>
                {
                    armature = true;
                    true
                }
                // Mode entry/exit can edit the scene's view-layer records
                // without changing scene render settings or the frame.
                Some(record) if record.ty() == "Scene" => {
                    file.id_payload(old) == before.blend().id_payload(old)
                }
                Some(record) => matches!(record.ty(), "FileGlobal" | "bScreen" | "WorkSpace" | "wmWindowManager"),
                None => false,
            }
        }) && armature
    }

    /// An importer authors new IDs, links them into the existing scene, and
    /// returns authored names, not a render snapshot. Only accept that proof
    /// for an additive change with no pre-existing procedural consumers.
    fn can_defer_imported_additions(&self, before: &Document) -> bool {
        let doc = &self.doc;
        if self.has_live_observers() || self.renderer.is_some() || !doc.stacks.is_empty()
            || self.transaction_pending_link.is_some() || doc.pending_frame.is_some() || doc.pending_bind.is_some()
            || !doc.pending_studio_props.is_empty() || !doc.pending_writes.is_empty()
            || doc.tracking_result().is_some() || doc.stretch_unmeasured
        {
            return false;
        }
        let file = doc.blend();
        let previous = before.blend();
        // A new collection member can change an existing Geometry Nodes,
        // particle, instance, or constraint result without editing its ID.
        if previous.objects_with_any_pointer([
            "modifiers.first", "particlesystem.first", "instance_collection", "constraints.first",
            "rigidbody_object",
        ]).next().is_some() || previous.ids("LI").next().is_some() {
            return false;
        }
        let changed = match file.touched_owners_since(previous) {
            Some(owners) => owners.collect(),
            None => {
                let Some(owners) = file.owner_revision_changes(previous) else { return false };
                owners
            }
        };
        let mut cages = Vec::new();
        let mut transforms = Vec::new();
        let mut meshes = Vec::new();
        let mut added = false;
        for old in changed {
            let Some(id) = file.get_id(old) else { return false };
            if let Some(prior) = previous.get_id(old) {
                // Imports can write membership, selection, frame range/FPS,
                // and user counts for reused materials, but cannot change
                // which pre-existing world, camera or frame is lowered.
                let same_pointers = |paths: &[&str]| paths.iter().all(|path| id.ptr(path) == prior.ptr(path));
                let neutral = match id.ty() {
                    "Scene" => {
                        let same_frame = id.int("r.cfra") == prior.int("r.cfra")
                            && id.float("r.subframe").to_bits() == prior.float("r.subframe").to_bits();
                        let static_basis = || !before.has_frame_bindings() && prior.ptr("rigidbody_world") == 0
                            && ["SC", "OB", "ME", "MA", "WO", "LA", "CA", "NT", "AR", "KE"]
                                .into_iter().flat_map(|code| previous.ids(code))
                                .all(|value| value.ptr("adt") == 0
                                    && value.follow("nodetree").is_none_or(|tree| tree.ptr("adt") == 0));
                        let camera = id.ptr("camera");
                        (same_frame || static_basis())
                            && (camera == prior.ptr("camera") || (prior.ptr("camera") == 0
                                && previous.get(camera).is_none()
                                && id.follow("camera").is_some_and(|object| object.int("type") == 11)))
                            && same_pointers(&["world", "rigidbody_world", "adt"])
                    }
                    "FileGlobal" => same_pointers(&["curscene"]),
                    "Collection" | "Material" | "bScreen" | "WorkSpace" | "wmWindowManager" => true,
                    _ => false,
                };
                if !neutral { return false }
                continue;
            }
            added = true;
            match id.ty() {
                "Object" => {
                    let ty = id.int("type");
                    if id.ptr("instance_collection") != 0 || id.ptr("constraints.first") != 0
                        || id.ptr("particlesystem.first") != 0 || id.ptr("rigidbody_object") != 0
                    {
                        return false;
                    }
                    if !matches!(ty, 0 | 1 | 2 | 10 | 11 | 25)
                        || matches!(ty, 10 | 11) && !crate::blend_bridge::static_import_optics_valid(file, id)
                    {
                        return false;
                    }
                    let dynamic_cage = if ty == 1 {
                        let Some(mesh) = id.follow("data").filter(|mesh| mesh.ty() == "Mesh") else { return false };
                        id.ptr("modifiers.first") != 0 || mesh.ptr("key") != 0 || mesh.ptr("adt") != 0
                    } else {
                        if id.ptr("modifiers.first") != 0 { return false }
                        false
                    };
                    if dynamic_cage {
                        cages.push(old);
                    } else if crate::blend_bridge::standalone_world_matrix(file, old, || true).is_none() {
                        transforms.push(old);
                    }
                }
                "Mesh" => {
                    if !doc.mesh_topology.as_ref().is_some_and(|proofs| {
                        proofs.import_only && proofs.meshes.get(&old) == Some(&MeshTopologyProof::Typed)
                    }) {
                        meshes.push(old);
                    }
                }
                "Curve" | "Camera" | "Light" | "Collection" | "Material" | "Image"
                    | "bNodeTree" | "bAction" | "bArmature" | "Key" | "CacheFile" => {}
                _ => return false,
            }
        }
        use rayon::prelude::*;
        // The mesh decoder checks layer/index storage. The cage check verifies
        // topology spans, bounds, UVs and custom/split normals without emitting
        // triangles or duplicating them into a render snapshot.
        added && meshes.par_iter().all(|&old| file.mesh_for_edit(old).is_ok_and(|mesh| {
            crate::blend_bridge::EvalCache::cage_valid_without_lowering(&mesh)
        })) && self.validate_cages_and_transforms_impl(&mut cages, &transforms, true)
    }

    /// Validate imported authored data at the command rollback point. Unknown
    /// dependency patterns use the same evaluation/error path as ordinary edits.
    pub fn validate_import_edits(&mut self, checkpoint: &Checkpoint) -> Result<()> {
        let result = self.validate_command_edits_impl(checkpoint, true);
        self.doc.mesh_topology.take_if(|proofs| proofs.import_only);
        result
    }

    /// Prove that an authored edit can affect only the inputs named in its
    /// journal. Features with implicit consumers still use regular lowering.
    fn cold_local_scope(&self) -> bool {
        self.cold_local_scope_for(None)
    }

    fn cold_local_scope_for(&self, touched: Option<&HashSet<u64>>) -> bool {
        const POINTERS: [&str; 4] = ["instance_collection", "constraints.first", "particlesystem.first", "rigidbody_object"];
        let doc = &self.doc;
        let file = doc.blend();
        let typed = |name| file.dna().find(name).is_some_and(|sdna| file.has_block_sdna(sdna));
        doc.cold_edit_basis && doc.lazy.flushed.get().is_none()
            && self.renderer.is_none() && !self.has_live_observers()
            && self.transaction_pending_link.is_none() && doc.stacks.is_empty()
            && doc.pending_frame.is_none() && doc.pending_bind.is_none()
            && doc.pending_studio_props.is_empty() && doc.pending_writes.is_empty()
            && !doc.has_frame_bindings() && !doc.stretch_unmeasured
            && !["LI", "AR", "KE", "PA"].into_iter().any(|code| file.ids(code).next().is_some())
            && !["ChannelDriver", "bConstraint", "NodesModifierData", "ParticleSystem", "RigidBodyOb", "RigidBodyWorld"]
                .into_iter().any(typed)
            && match touched {
                Some(owners) => owners.iter().filter_map(|&old| file.get_id(old))
                    .filter(|id| id.ty() == "Object")
                    .all(|object| POINTERS.iter().all(|path| object.ptr(path) == 0)),
                None => file.objects_with_any_pointer(POINTERS).next().is_none(),
            }
    }

    fn can_defer_cold_local_edit(&self, before: &Document) -> bool {
        let doc = &self.doc;
        let file = doc.blend();
        let previous = before.blend();
        // The full journals also drive later reads, so validating a command
        // must not consume them. Use the certified checkpoint as the frontier.
        let prior = before.lazy.cold_validated.get();
        let touched: Option<HashSet<_>> = prior.and_then(|_| {
            file.touched_owners_since(previous).map(Iterator::collect)
                .or_else(|| file.owner_revision_changes(previous).map(|owners| owners.into_iter().collect()))
        });
        if !self.cold_local_scope_for(touched.as_ref()) {
            return false;
        }
        let changed = |old| touched.as_ref().is_none_or(|owners| owners.contains(&old));
        let previous_edits = touched.as_ref().and(before.local_edits.as_ref());
        let prior = touched.as_ref().and(prior);
        let mut proof = prior.cloned().unwrap_or_default();
        if let Some(owners) = touched.as_ref() {
            if owners.iter().any(|&old| eval::channel_owner_at(file, old) != eval::channel_owner_at(previous, old)) {
                proof.channel_owners = Arc::default();
            }
            // Lights share the certified shader only across Object-only
            // writes: data, node inputs and the render settings are unchanged.
            if !proof.shader_lights.is_empty() && owners.iter().any(|&old| {
                [file, previous].into_iter().any(|file| file.get_id(old).is_none_or(|id| id.ty() != "Object"))
            }) {
                proof.shader_lights.clear();
            }
        }
        let mut cages = Vec::new();
        let world_valid = |old| {
            use glam::Mat4;
            let Some(world) = file.object_world(old).map(|m| Mat4::from_cols_array_2d(&m)) else { return false; };
            let det = world.determinant();
            world.is_finite() && det.is_finite() && det != 0.
        };
        let mut checked = std::collections::HashSet::new();
        let mut mesh_valid = |old| {
            if !checked.insert(old) {
                return true;
            }
            let Some(mesh) = file.get(old).filter(|m| m.ty() == "Mesh" && m.ptr("key") == 0 && m.ptr("adt") == 0)
                else { return false; };
            doc.eval_cache.validated_plain_cage(mesh) || doc.eval_cache.authored_cage(file, old).is_ok_and(|cage| {
                crate::blend_bridge::EvalCache::cage_valid_without_lowering(&cage)
            })
        };
        if let Some(rows) = &doc.mesh_rows {
            if rows.iter().any(|(old, kind, _)| {
                (changed(old) || !before.mesh_rows.as_ref().is_some_and(|rows| rows.ranges.contains_key(&(old, kind))))
                    && !mesh_valid(old)
            }) {
                return false;
            }
        }
        if let Some(topology) = &doc.mesh_topology {
            if topology.unlinked_copies.iter().any(|&old| !unlinked_mesh_copy(file, old, Some(&topology.new_objects)))
                || topology.unchecked.iter().any(|&old| {
                    (changed(old) || !before.mesh_topology.as_ref().is_some_and(|proof| proof.unchecked.contains(&old)))
                        && !mesh_valid(old)
                })
            {
                return false;
            }
        }
        let Some(edits) = &doc.local_edits else {
            // A certified mode-only write retains the plan revision but
            // drops evaluated document copies containing the old view state.
            let valid = doc.plan_rev == before.plan_rev || (doc.mesh_rows.is_some() || doc.mesh_topology.is_some())
                && file.objects_with_modifiers().all(|object| {
                    crate::blend_bridge::cold_stack_independent(file, object.old())
                        && (!checked.contains(&object.ptr("data"))
                            || crate::blend_bridge::validate_cold_stack(file, object.old(), &doc.eval_cache))
                });
            if valid {
                let _ = doc.lazy.cold_validated.set(ColdValidation::default());
            }
            return valid;
        };
        use crate::blend_bridge;
        // A material owns its embedded tree; a free tree may instead be shared
        // by a light or world. Only the first kind has a local shader proof.
        let uncertain_shading = touched.as_ref().is_some_and(|owners| owners.iter().any(|&old| {
            [file, previous].into_iter().filter_map(|file| file.get_id(old))
                .any(|id| id.ty() == "bNodeTree")
        }));
        if !edits.child_links.is_empty() || edits.kind == LocalEditKind::Pose || uncertain_shading
            || (!proof.stable_shading && !blend_bridge::materials_frame_stable(file))
            || !blend_bridge::validate_cold_materials(file, &doc.path, edits.material_owners.iter().copied()
                .filter(|&old| changed(old)
                    || previous_edits.is_none_or(|edits| !edits.material_owners.contains(&old))))
        {
            return false;
        }
        proof.stable_shading = true;
        if edits.keyframes.iter().any(|&old| {
            file.get(old).and_then(|object| object.follow("adt")).and_then(|adt| adt.follow("action"))
                .is_none_or(|action| action.int("id.us") > 1)
        }) {
            return false;
        }
        let time_changed = edits.frame_changed && (prior.is_none()
            || blend_bridge::scene_sample_time(file) != blend_bridge::scene_sample_time(previous));
        let discover_animation = edits.frame_changed && !proof.frame_scope;
        let mut animated = HashSet::new();
        if edits.frame_changed && (discover_animation || touched.as_ref().is_some_and(|owners| {
            owners.iter().filter_map(|&old| file.get_id(old)).any(|id| {
                matches!(id.ty(), "Scene" | "Camera" | "Light" | "Lamp" | "World")
                    && (id.ptr("adt") != 0 || id.follow("nodetree").is_some_and(|tree| tree.ptr("adt") != 0))
            })
        })) {
            // Shape keys are excluded by the authored scope. Mesh IDs are
            // not sampled by the channel evaluator.
            if ["SC", "CA", "LA", "WO"].iter().flat_map(|code| file.ids(code))
                .any(|id| id.ptr("adt") != 0 || id.follow("nodetree").is_some_and(|tree| tree.ptr("adt") != 0))
            {
                return false;
            }
        }
        if discover_animation {
            animated.extend(file.objects_with_any_pointer(["adt"]).map(|v| v.old()));
            proof.frame_scope = true;
        }
        for (&old, sample) in &proof.animated {
            if time_changed || changed(old) || changed(sample.action) {
                animated.insert(old);
            }
        }
        if proof.frame_scope && let Some(touched) = &touched {
            animated.extend(touched.iter().copied().filter(|&old| {
                file.get_id(old).is_some_and(|id| id.ty() == "Object" && id.ptr("adt") != 0)
            }));
        }
        if edits.meshes.iter().any(|&old| {
            (changed(old) || previous_edits.is_none_or(|edits| !edits.meshes.contains(&old))) && !mesh_valid(old)
        }) {
            return false;
        }
        let mut optics = blend_bridge::ColdOptics::new(std::mem::take(&mut proof.shader_lights));
        let mut placements = HashSet::new();
        let mut validated = HashSet::new();
        for &old in &edits.owners {
            if !changed(old) && previous_edits.is_some_and(|edits| edits.owners.contains(&old)) {
                continue;
            }
            let Some(object) = file.get(old) else {
                if previous.get(old).is_none_or(|v| v.ty() != "Object" || v.ptr("adt") != 0) {
                    if previous_edits.is_some_and(|edits| edits.owners.contains(&old)) && previous.get(old).is_none() {
                        continue;
                    }
                    return false;
                }
                placements.insert(old);
                continue;
            };
            if object.ty() == "Mesh" && edits.kind == LocalEditKind::ObjectName {
                continue;
            }
            if object.ty() != "Object" || !matches!(object.int("type"), 0 | 1 | 10 | 11) {
                return false;
            }
            validated.insert(old);
            if prior.is_none() || previous.get_id(old).is_none_or(|before| {
                before.ptr("parent") != object.ptr("parent") || before.int("partype") != object.int("partype")
                    || before.ptr("data") != object.ptr("data")
                    || before.string("parsubstr") != object.string("parsubstr")
                    || before.field("parentinv").map(|v| v.bytes()) != object.field("parentinv").map(|v| v.bytes())
                    || ba_blend::scene::local_matrix(before) != ba_blend::scene::local_matrix(object)
            }) {
                placements.insert(old);
            }
            if object.ptr("adt") != 0 {
                animated.insert(old);
            } else if !world_valid(old) {
                return false;
            }
            if matches!(object.int("type"), 10 | 11) && !optics.validate(file, object, &doc.path) {
                return false;
            }
            if object.int("type") == 1 && !mesh_valid(object.ptr("data")) {
                return false;
            }
            if object.ptr("modifiers.first") != 0 {
                cages.push(old);
            }
        }
        if !placements.is_empty() && file.objects_with_any_pointer(["parent"]).any(|v| {
            let parent = v.ptr("parent");
            placements.contains(&parent) && (!validated.contains(&v.old()) || file.get_id(parent).is_none())
        })
        {
            return false;
        }
        // A newly animated parent needs a full child search. For an existing
        // sample, only new/changed Object records can introduce such an edge.
        if touched.as_ref().is_some_and(|owners| owners.iter().filter_map(|&old| file.get_id(old))
            .any(|object| object.ty() == "Object" && proof.animated.contains_key(&object.ptr("parent"))))
            || animated.iter().any(|&old| !proof.animated.contains_key(&old))
                && file.objects_with_any_pointer(["parent"]).any(|object| {
                    let parent = object.ptr("parent");
                    animated.contains(&parent) && !proof.animated.contains_key(&parent)
                })
        {
            return false;
        }
        if !animated.is_empty() {
            let inputs = doc.eval_cache.actions(file);
            for old in animated {
                if file.get_id(old).is_none_or(|id| id.ty() != "Object" || id.ptr("adt") == 0) {
                    proof.animated.remove(&old);
                    continue;
                }
                let Some(sample) = blend_bridge::sample_cold_object(file, old, &inputs) else { return false; };
                proof.animated.insert(old, sample);
            }
        }
        // A modified mesh can be consumed by an otherwise untouched stack.
        for object in file.objects_with_modifiers() {
            if !blend_bridge::cold_stack_independent(file, object.old()) {
                return false;
            }
            let mesh = object.ptr("data");
            if checked.contains(&mesh) {
                cages.push(object.old());
            }
        }
        cages.sort_unstable();
        cages.dedup();
        if !cages.into_iter().all(|old| blend_bridge::validate_cold_stack(file, old, &doc.eval_cache)) {
            return false;
        }
        proof.shader_lights = optics.into_lights();
        let _ = doc.lazy.cold_validated.set(proof);
        true
    }

    /// Validate at the command boundary while its rollback point is still
    /// available. Explicitly deferred interactive edits retain their policy.
    pub fn validate_command_edits(&mut self, checkpoint: &Checkpoint) -> Result<()> {
        self.validate_command_edits_impl(checkpoint, false)
    }

    fn validate_command_edits_impl(&mut self, checkpoint: &Checkpoint, imported: bool) -> Result<()> {
        if !self.defer_eval
            && self.defer_eval_depth == 0
            && self.doc.generation == checkpoint.document.generation
            && self.doc.doc_generation != checkpoint.document.doc_generation
            // Selection and other view-storage edits retain the lazy
            // candidate; an earlier edit's pending evaluation is not theirs.
            && !Arc::ptr_eq(&self.doc.lazy, &checkpoint.document.lazy)
            && self.has_deferred_eval()
            && !(imported && self.can_defer_imported_additions(&checkpoint.document))
            && !(self.doc.cold_edit_basis && self.can_defer_cold_local_edit(&checkpoint.document))
            && !self.can_defer_frame_render(&checkpoint.document)
            && !self.can_defer_armature_geometry(&checkpoint.document)
            && (self.doc.cold_edit_basis || (!self.validate_small_local_topology()?
                && !self.can_defer_mesh_row_evaluation()
                && !self.doc.lazy.viewport_modifiers.get().is_some_and(Option::is_some)))
        {
            if std::mem::take(&mut self.doc.validate_library_geometry)
                && self.doc.stacks.is_empty()
                && self.doc.pending_frame.is_none()
                && self.doc.pending_bind.is_none()
                && self.doc.pending_studio_props.is_empty()
                && self.renderer.is_none()
                && !self.has_live_observers()
            {
                self.materialize_pending_link()?;
                if Self::validate_plain_mesh_scene(
                    self.doc.blend(), &self.doc.path,
                    || (self.doc.file.namespace(), self.doc.file.document_id()), true,
                ) {
                    return Ok(());
                }
            }
            self.flush_deferred_eval()?;
        }
        if self.doc.lazy.topology_validation.get() == Some(&true)
            && let Some(edits) = &mut self.doc.mesh_topology
        {
            edits.unchecked.clear();
            edits.validated = true;
            edits.positions.clear();
            edits.unlinked_copies.clear();
        }
        Ok(())
    }
    /// Whether [`Self::exact_save`] would return the checkpoint's bytes, compared without
    /// serializing either document.
    pub fn exact_save_eq(&self, checkpoint: &Checkpoint) -> bool {
        self.doc.same_bytes(&checkpoint.document)
    }
    pub fn diff(&self, checkpoint: &Checkpoint) -> Diff {
        let now = self.snapshot();
        let before = checkpoint.snapshot_arc();
        Diff {
            authored_changed: self.authored_changed_since(checkpoint),
            added_slabs: now.diff(before).collect(),
            removed_slabs: before.diff(&now).collect(),
        }
    }
    pub fn restore(&mut self, checkpoint: &Checkpoint) -> Result<()> {
        let reset_dom = self.doc.doc_generation != checkpoint.document.doc_generation;
        if reset_dom {
            self.live_meshes.clear();
            self.doc.cache.reset();
            checkpoint.document.cache.reset();
            self.doc.eval_cache.clear();
            checkpoint.document.eval_cache.clear();
        }
        if self.in_transaction {
            self.doc = checkpoint.document.clone();
            self.transaction_edits = checkpoint.transaction_edits;
            self.transaction_created = checkpoint.transaction_created;
            self.transaction_pending_link = checkpoint.transaction_pending_link;
            self.editor_clipboard = checkpoint.editor_clipboard.clone();
            self.mode_transfer_view = checkpoint.mode_transfer_view;
            return Ok(());
        }
        if !self.has_live_observers() {
            let head = if checkpoint.document.dirty {
                &checkpoint.store_head
            } else {
                checkpoint.snapshot_arc()
            };
            self.store = SceneStore::new((**head).clone());
            if let Some(live) = &self.renderer {
                live.reattach(&self.store);
            }
            self.doc = checkpoint.document.clone();
            self.epochs = epochs::Epochs::default();
            self.editor_clipboard = checkpoint.editor_clipboard.clone();
            self.mode_transfer_view = checkpoint.mode_transfer_view;
            return Ok(());
        }
        let doc = if checkpoint.document.dirty {
            (*checkpoint.document.flush_document()?).clone()
        } else {
            checkpoint.document.clone()
        };
        let snap = checkpoint.snapshot_arc();
        self.publish(doc, (**snap).clone())?;
        self.editor_clipboard = checkpoint.editor_clipboard.clone();
        self.mode_transfer_view = checkpoint.mode_transfer_view;
        Ok(())
    }

    /// Keep intermediate states private, even from live render subscribers.
    /// Dropping the candidate rolls back both `Err` and unwinding closures.
    pub fn transaction<T>(&mut self, run: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.transaction_with(run, std::convert::identity)
    }

    /// Run a transaction whose caller uses a different error type.
    pub fn transaction_with<T, E>(
        &mut self,
        run: impl FnOnce(&mut Self) -> std::result::Result<T, E>,
        map_error: impl Fn(ShimError) -> E,
    ) -> std::result::Result<T, E> {
        if !self.has_live_observers() {
            let backup = self.doc.clone();
            let mut guard = CacheGuard {
                doc: backup.clone(),
                active: true,
            };
            let outer_transaction = self.in_transaction;
            let outer_base = self.transaction_base.take();
            let outer_edits = std::mem::replace(&mut self.transaction_edits, 0);
            let outer_created = self.transaction_created.take();
            let outer_pending = self.transaction_pending_link.take();
            let freestyle_clipboard = self.freestyle_clipboard.clone();
            let legacy_curve_row = self.legacy_curve_row;
            let editor_clipboard = self.editor_clipboard.clone();
            let mode_transfer_view = self.mode_transfer_view;
            self.in_transaction = true;
            self.transaction_base = Some(backup.clone());
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
            self.in_transaction = outer_transaction;
            self.transaction_base = outer_base;
            self.transaction_edits = outer_edits;
            self.transaction_created = outer_created;
            return match outcome {
                Ok(Ok(value)) => {
                    if let Err(error) = self.materialize_pending_link() {
                        self.freestyle_clipboard = freestyle_clipboard;
                        self.legacy_curve_row = legacy_curve_row;
                        self.editor_clipboard = editor_clipboard;
                        self.mode_transfer_view = mode_transfer_view;
                        self.transaction_pending_link = None;
                        self.transaction_pending_link = outer_pending;
                        self.doc = backup;
                        guard.active = false;
                        guard.doc.clear_caches();
                        return Err(map_error(error));
                    }
                    self.transaction_pending_link = outer_pending;
                    if !outer_transaction && !self.doc.dirty {
                        let head = self.store.head();
                        if self.doc.graph.root() == head.root() {
                            self.doc.graph = head;
                        } else {
                            let doc = self.doc.clone();
                            if let Err(error) = self.publish_evaluation(doc) {
                                self.freestyle_clipboard = freestyle_clipboard;
                                self.legacy_curve_row = legacy_curve_row;
                                self.editor_clipboard = editor_clipboard;
                                self.mode_transfer_view = mode_transfer_view;
                                self.doc = backup;
                                guard.active = false;
                                guard.doc.clear_caches();
                                return Err(map_error(error));
                            }
                        }
                    }
                    guard.active = false;
                    Ok(value)
                }
                Ok(Err(error)) => {
                    self.freestyle_clipboard = freestyle_clipboard;
                    self.legacy_curve_row = legacy_curve_row;
                    self.editor_clipboard = editor_clipboard;
                    self.mode_transfer_view = mode_transfer_view;
                    self.transaction_pending_link = outer_pending;
                    self.doc = backup;
                    guard.active = false;
                    guard.doc.clear_caches();
                    Err(error)
                }
                Err(payload) => {
                    self.freestyle_clipboard = freestyle_clipboard;
                    self.legacy_curve_row = legacy_curve_row;
                    self.editor_clipboard = editor_clipboard;
                    self.mode_transfer_view = mode_transfer_view;
                    self.transaction_pending_link = outer_pending;
                    self.doc = backup;
                    guard.active = false;
                    guard.doc.clear_caches();
                    std::panic::resume_unwind(payload)
                }
            };
        }
        let backup = self.doc.clone();
        let mut guard = CacheGuard {
            doc: backup,
            active: true,
        };
        let mut staged = self.preview_candidate();
        staged.sculpt_surface_cache = self.sculpt_surface_cache.take();
        staged.paint_points = std::mem::take(&mut self.paint_points);
        staged.live_meshes = std::mem::take(&mut self.live_meshes);
        let result = run(&mut staged)?;
        staged.materialize_pending_link().map_err(&map_error)?;
        let doc = staged.doc.evaluation().map_err(&map_error)?;
        if doc.doc_generation != self.doc.doc_generation
            && !doc.blend().same_bytes(self.document())
        {
            // Subscribers follow authored edits, including ones the graph does not show.
            self.publish(doc.clone(), (*doc.graph).clone()).map_err(&map_error)?;
        } else {
            self.publish_evaluation(doc.clone()).map_err(map_error)?;
        }
        self.freestyle_clipboard = staged.freestyle_clipboard;
        self.legacy_curve_row = staged.legacy_curve_row;
        self.editor_clipboard = staged.editor_clipboard;
        self.grease_interpolation_preview = staged.grease_interpolation_preview;
        self.session_jobs.commit(staged.session_jobs);
        self.sequencer_rename_channel = staged.sequencer_rename_channel;
        self.browser_states = staged.browser_states;
        self.mode_transfer_view = staged.mode_transfer_view;
        self.project_state = staged.project_state;
        self.sculpt_surface_cache = staged.sculpt_surface_cache;
        self.sculpt_texture_sampling = staged.sculpt_texture_sampling;
        self.paint_points = staged.paint_points;
        self.live_meshes = staged.live_meshes;
        self.sculpt_collider_times = staged.sculpt_collider_times;
        self.sculpt_pivots = staged.sculpt_pivots;
        self.particle_edit_sessions = staged.particle_edit_sessions;
        guard.active = false;
        Ok(result)
    }

    /// A private document evaluation for sampling another scene or frame.
    /// It shares authored data but never publishes edits to the live store.
    pub fn preview_candidate(&self) -> Self {
        Self {
            doc: self.doc.clone(),
            store: SceneStore::new((*self.store.head()).clone()),
            renderer: None,
            xr: None,
            shader_limits: Mutex::default(),
            cancel: RenderCancel::default(),
            epochs: epochs::Epochs::default(),
            gpu: self.gpu,
            defer_eval: self.defer_eval,
            temp: std::sync::OnceLock::new(),
            in_transaction: true,
            transaction_base: None,
            transaction_edits: 0,
            transaction_created: None,
            transaction_pending_link: None,
            defer_eval_depth: 0,
            freestyle_clipboard: self.freestyle_clipboard.clone(),
            legacy_curve_row: self.legacy_curve_row,
            editor_clipboard: self.editor_clipboard.clone(),
            session_jobs: Default::default(),
            editor_repeat_operator: self.editor_repeat_operator.clone(),
            grease_interpolation_preview: self.grease_interpolation_preview.clone(),
            asset_job_history: Default::default(),
            browser_states: self.browser_states.clone(),
            outliner_pages: Default::default(),
            socket_menu_graphs: Default::default(),
            mode_transfer_view: self.mode_transfer_view,
            project_state: self.project_state.clone(),
            preferences: self.preferences.clone(),
            freestyle_view_map: Default::default(),
            preview_cache: Arc::default(),
            preserve_plan_rev_depth: 0,
            frame_eval_active: false,
            pending_keyframes: None,
            animation_property_default: self.animation_property_default,
            live_meshes: Default::default(),
            node_editor_runtime: Default::default(),
            tracking_cache: self.tracking_cache.clone(),
            sequencer_rename_channel: self.sequencer_rename_channel,
            sculpt_surface_cache: None,
            sculpt_texture_sampling: self.sculpt_texture_sampling.clone(),
            paint_points: Default::default(),
            pose_backups: Default::default(),
            sculpt_collider_times: self.sculpt_collider_times,
            sculpt_pivots: self.sculpt_pivots.clone(),
            particle_edit_sessions: self.particle_edit_sessions.clone(),
        }
    }
    /// Install authored SDNA edits without changing the open file's identity.
    pub fn replace_bytes(&mut self, bytes: Vec<u8>) -> Result<()> {
        if self.document().eq_bytes(&bytes) {
            return Ok(());
        }
        let (blend, original) = if bytes.starts_with(b"BLENDER") {
            (Blend::from_bytes_with_dna(bytes, self.document().dna_arc())?, None)
        } else {
            let blend = Blend::from_reader(bytes.as_slice(), usize::MAX)?;
            (blend, Some(Arc::new(bytes)))
        };
        self.replace_blend(blend, original)
    }

    fn replace_blend(&mut self, blend: Blend<'static>, original: Option<Arc<Vec<u8>>>) -> Result<()> {
        let lazy = self.defer_eval || self.defer_eval_depth > 0 || self.in_transaction || !self.has_live_observers();
        let doc = Document::from_replacement(blend, original, &self.doc);
        if lazy {
            self.doc = doc;
            return Ok(());
        }
        let flushed = doc.flush_document()?;
        let graph = flushed.graph.clone();
        self.publish((*flushed).clone(), (*graph).clone())
    }
    fn edit<T>(&mut self, stage: impl FnOnce(&mut Edit<'_>) -> Result<T>) -> Result<T> {
        self.edit_with_revs(false, false, stage)
    }
    pub(super) fn with_preserved_plan_rev<T>(
        &mut self,
        run: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let prev = self.preserve_plan_rev_depth;
        self.preserve_plan_rev_depth += 1;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
        self.preserve_plan_rev_depth = prev;
        match outcome {
            Ok(outcome) => outcome,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
    fn edit_with_revs<T>(
        &mut self,
        preserve_authored_rev: bool,
        preserve_plan_rev: bool,
        stage: impl FnOnce(&mut Edit<'_>) -> Result<T>,
    ) -> Result<T> {
        if self.transaction_pending_link.is_some() {
            self.materialize_pending_link()?;
        }
        if let Some(resolved) = self.doc.tracking_result() {
            self.doc = resolved.clone();
        }
        let mut editor = Edit::with_cache(
            self.document(),
            Arc::clone(&self.doc.cache),
            self.doc.next_addr,
        );
        let result = match stage(&mut editor) {
            Ok(result) => result,
            Err(error) => {
                self.doc.file.blend().reset_indexes();
                return Err(error);
            }
        };
        let finished = match editor.finish_meta() {
            Ok(finished) => finished,
            Err(error) => {
                self.doc.file.blend().reset_indexes();
                return Err(error);
            }
        };
        if finished.delta.is_empty() {
            return Ok(result);
        }
        let in_transaction = self.in_transaction;
        // Authored SDNA is immediately available. Lower only when a live
        // observer needs a publication, or at an evaluated read/commit.
        let defer = self.defer_eval_depth > 0
            || self.defer_eval
            || in_transaction
            || !self.has_live_observers();
        let preserve_authored_rev = preserve_authored_rev || self.frame_eval_active;
        let preserve_plan = preserve_plan_rev || self.preserve_plan_rev_depth > 0;
        if defer {
            if let Err(error) =
                self.doc
                    .apply_edit_in_place(finished, preserve_authored_rev, preserve_plan)
            {
                self.doc.file.blend().reset_indexes();
                return Err(error);
            }
            if in_transaction {
                self.transaction_edits = self.transaction_edits.saturating_add(1);
            }
            return Ok(result);
        }
        let backup = self.doc.clone();
        if let Err(error) =
            self.doc
                .apply_edit_in_place(finished, preserve_authored_rev, preserve_plan)
        {
            self.doc = backup;
            self.doc.clear_caches();
            return Err(error);
        }
        let flushed = match self.doc.flush_document() {
            Ok(flushed) => flushed,
            Err(error) => {
                self.doc = backup;
                self.doc.clear_caches();
                return Err(error);
            }
        };
        let graph = flushed.graph.clone();
        if let Err(error) = self.publish((*flushed).clone(), (*graph).clone()) {
            self.doc = backup;
            self.doc.clear_caches();
            return Err(error);
        }
        Ok(result)
    }
    /// Stage DOM edits without eagerly flushing scene evaluation. The next
    /// `snapshot()`, `defer_evaluation()`, or explicit edit flushes once.
    pub fn defer_edit_no_flush<T>(
        &mut self,
        run: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.defer_eval_depth = self.defer_eval_depth.saturating_add(1);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
        self.defer_eval_depth = self.defer_eval_depth.saturating_sub(1);
        match outcome {
            Ok(outcome) => outcome,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
    /// Flush any deferred edits and publish the evaluated snapshot, returning
    /// any evaluation error loudly instead of falling back to a prior snapshot.
    pub fn flush_deferred(&mut self) -> Result<()> {
        self.refresh_frame_data()?;
        self.flush_deferred_eval()
    }
    /// Batch a sequence of DOM edits (such as building a multi-node shader graph) and
    /// run evaluation once when the outermost batch finishes.
    pub fn defer_evaluation<T>(&mut self, run: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let value = self.defer_edit_no_flush(run)?;
        if self.defer_eval_depth == 0 {
            self.flush_deferred_eval()?;
        }
        Ok(value)
    }
    pub fn frame(&self) -> i32 {
        self.doc.frame()
    }
    pub fn subframe(&self) -> f32 {
        scene(self.doc.file.blend()).map_or(0.0, |v| v.float("r.subframe"))
    }
    /// Monotonic revision bumped on every non-frame scene mutation, open, or reset.
    pub fn authored_rev(&self) -> u64 {
        self.doc.tracking_result().unwrap_or(&self.doc).authored_rev
    }
    /// Whether the document has unflushed edits pending evaluation.
    pub fn is_dirty(&self) -> bool {
        self.has_deferred_eval()
    }
    /// Set or clear an ephemeral render-time override for `cycles.denoising_use_gpu`
    /// without mutating the authored `.blend` byte buffer (zero copy, O(1)).
    pub fn set_denoise_use_gpu_override(&mut self, value: Option<bool>) -> Option<bool> {
        let prev = self.doc.denoise_use_gpu_override;
        if prev != value {
            self.doc.local_edits = None;
            self.doc.cold_edit_basis = false;
            self.doc.mesh_rows = None;
            self.doc.mesh_topology = None;
            self.doc.plain_mesh_validated = false;
            self.doc.denoise_use_gpu_override = value;
            self.doc.dirty = true;
            self.doc.lazy = Arc::new(LazyDoc::default());
        }
        prev
    }
    /// Whether frame sampling can use authored channels without extension writes.
    pub fn can_sample_authored_frames(&self) -> bool {
        !self.doc.has_frame_bindings()
            && self.doc.pending_writes.is_empty()
            && self.doc.pending_bind.is_none()
            && self.doc.pending_frame.is_none()
            && self.doc.pending_studio_props.is_empty()
    }

    pub fn frame_set(&mut self, frame: i32) -> Result<()> {
        self.frame_set_subframe(frame, 0.)
    }
    pub fn frame_set_subframe(&mut self, frame: i32, subframe: f32) -> Result<()> {
        if subframe.is_finite() && !(0.0..=1.0).contains(&subframe) {
            return Err(ShimError::range("subframe outside 0..1"));
        }
        let scene=self.active_scene()?;
        let before=self.frame() as f32+self.subframe();
        self.evaluate_frame(frame, subframe, true)?;
        let now=frame as f32+subframe;
        let previous=match self.sculpt_collider_times {
            Some((s,current,previous)) if s==scene && now==current=>previous,
            Some((s,current,_)) if s==scene && now>current=>Some(current),
            None if now>before=>Some(before),
            _=>None,
        };
        self.sculpt_collider_times=Some((scene,now,previous));
        Ok(())
    }

    /// A render request changes render time without updating the original scene's RenderData.
    pub fn frame_set_for_render(&mut self, frame: i32) -> Result<()> {
        self.frame_set_subframe_for_render(frame, 0.)
    }

    pub fn frame_set_subframe_for_render(&mut self, frame: i32, subframe: f32) -> Result<()> {
        self.evaluate_frame(frame, subframe, false)
    }

    fn evaluate_frame(&mut self, frame: i32, subframe: f32, update_render_data: bool) -> Result<()> {
        if !subframe.is_finite() {
            return Err(ShimError::value("non-finite subframe"));
        }
        if !(-1.0..=1.0).contains(&subframe) {
            return Err(ShimError::range("subframe outside -1..1"));
        }
        if !(-1_048_574..=1_048_574).contains(&frame) {
            return Err(ShimError::range("frame outside scene limits"));
        }
        let scene = self.active_scene()?;
        self.writable(scene)?;
        let source = self.value(scene)?;
        // Blender copies the animated shutter from the evaluated Scene back to
        // its original RenderData on scene.frame_set, not on a render request.
        let sample = |path| -> Result<Option<f32>> {
            if !update_render_data || source.ptr("adt") == 0 {
                return Ok(None);
            }
            Ok(self.animated_values_at(scene, path, 1, frame as f32 + subframe)?
                .and_then(|values| values[0]))
        };
        let shutter_field = if source.field("r.motion_blur_shutter").is_some() { "r.motion_blur_shutter" } else { "r.blurfac" };
        let shutter = sample("render.motion_blur_shutter")?
            .map(|value| value.max(0.))
            .filter(|value| *value != source.float(shutter_field));
        let position = sample("render.motion_blur_position")?
            .map(|value| value.clamp(0., 2.) as i64)
            .filter(|value| *value != source.int("r.motion_blur_position"));
        let moved = self.frame() != frame || self.subframe().to_bits() != subframe.to_bits();
        let unchanged = !moved && shutter.is_none() && position.is_none();
        let seek = |engine: &mut Self| {
            if unchanged {
                return Ok(());
            }
            engine.edit_with_revs(shutter.is_none() && position.is_none(), shutter.is_none() && position.is_none(), |e| {
                e.int(scene.key, "r.cfra", frame.into())?;
                if e.value(scene.key)?.field("r.subframe").is_some() {
                    e.floats(scene.key, "r.subframe", &[subframe])?;
                }
                if let Some(shutter) = shutter {
                    e.floats(scene.key, shutter_field, &[shutter])?;
                }
                if let Some(position) = position {
                    e.int(scene.key, "r.motion_blur_position", position)?;
                }
                Ok(())
            })
        };
        if self.frame_eval_active || !self.doc.has_frame_bindings() {
            seek(self)?;
        } else {
            // Extension inputs can change without moving the playhead.
            let before = self.doc.clone();
            let outcome = self.defer_edit_no_flush(|engine| {
                seek(engine)?;
                engine.refresh_frame_data()
            });
            if let Err(error) = outcome {
                self.doc = before;
                self.doc.clear_caches();
                return Err(error);
            }
            if self.defer_eval_depth == 0 && !self.defer_eval && !self.in_transaction
                && self.has_live_observers()
            {
                self.flush_deferred_eval()?;
            }
        }
        self.expire_animated_writes();
        if !unchanged {
            self.doc.transform_original_matrices = None;
            self.doc.driver_state.sample_frame(self.doc.blend());
        }
        Ok(())
    }
    pub fn scene_set_frame(&mut self, frame: i32) -> Result<()> {
        self.frame_set(frame)
    }
    pub fn set_geometry_randomization(&mut self, enable: bool) -> Result<()> {
        let previous = crate::blend_bridge::geometry_randomization::set_enabled(enable);
        if previous == enable { return Ok(()); }
        self.doc.eval_cache.clear();
        self.doc.doc_generation = generation();
        self.doc.dirty = true;
        self.doc.lazy = Arc::new(LazyDoc::default());
        self.doc.local_edits = None;
        self.doc.cold_edit_basis = false;
        self.doc.mesh_rows = None;
        self.doc.mesh_topology = None;
        *self.doc.cache.ray_scene.lock().unwrap_or_else(|e| e.into_inner()) = rays::SceneCache::default();
        Ok(())
    }

    /// Whether this journal proves that existing objects kept their dependency edges.
    pub fn apidata_graph_relations_unchanged(&self, checkpoint: &Checkpoint) -> bool {
        self.doc.doc_generation == checkpoint.document.doc_generation
            || self.doc.local_edits.as_ref().is_some_and(|edits| {
                edits.base == checkpoint.document.plan_rev
                    && matches!(edits.kind, LocalEditKind::Transform | LocalEditKind::Pose | LocalEditKind::ObjectName)
            })
    }

    pub fn depsgraph_update(&mut self) -> Result<()> {
        self.materialize_pending_link()?;
        *self.doc.cache.ray_scene.lock().unwrap_or_else(|e| e.into_inner()) = rays::SceneCache::default();
        // A cached lazy evaluation can predate a change to files on disk even
        // if the authored document has not changed since that evaluation.
        self.finish_evaluation(true)
    }

    fn handle(&self, key: Key) -> Result<Handle> {
        let generation = self.doc.lifetimes.get(self.doc.blend(), &key)
            .ok_or_else(|| ShimError::removed("unknown handle"))?;
        Ok(Handle { key, generation, row: None })
    }
    pub fn value(&self, h: Handle) -> Result<Value<'_>> {
        if !h.key.is_data() && h.row.is_none()
            && let Some(value) = self.document().get_id(h.old())
        {
            let generation = self.doc.lifetimes.known_id(h.old())
                .ok_or_else(|| ShimError::removed("unknown handle"))?;
            return if generation == h.generation { Ok(value) } else { Err(ShimError::removed("stale handle")) };
        }
        if self.handle(h.key)?.generation != h.generation {
            return Err(ShimError::removed("stale handle"));
        }
        self.handle_value(h, self.document())
    }
    /// Read an ID or embedded value after the scene's sampled RNA channels are applied.
    pub fn evaluated_value(&self, h: Handle) -> Result<Value<'_>> {
        self.value(h)?;
        self.handle_value(h, self.doc.sampled_blend()?)
    }
    fn handle_value<'a>(&self, h: Handle, file: &'a ba_blend::Blend<'_>) -> Result<Value<'a>> {
        match h.row {
            None => h.key.value(file),
            Some(index) => file.get(h.owner()).and_then(|owner| owner.owned_at(h.old(), index))
                .ok_or_else(|| ShimError::removed("missing packed record")),
        }
    }
    pub fn kind(&self, h: Handle) -> Result<Kind> {
        Ok(Kind::from_type(self.value(h)?.ty()))
    }
    fn writable(&self, h: Handle) -> Result<()> {
        self.value(h)?;
        let owner = Key::id(h.key.owner).value(self.document())?;
        if owner.ty() == "ID" || (owner.ptr("id.lib") != 0 && !assets::is_editable_brush(owner)) {
            return Err(ShimError::linked(format!(
                "ID datablock '{}' is linked and read-only: create a local override before writing to it",
                owner.id_name()
            )));
        }
        Ok(())
    }
    pub fn items(&self, kind: Kind) -> Vec<Handle> {
        if kind.code().is_empty() {
            return vec![];
        }
        self.document()
            .ids(kind.code())
            .filter_map(|v| self.handle(Key::id(v.old())).ok())
            .collect()
    }
    pub fn find(&self, kind: Kind, name: &str) -> Result<Handle> {
        self.document()
            .find_id(kind.code(), name)
            .ok_or_else(|| ShimError::missing(format!("{kind:?} {name:?}")))
            .and_then(|v| self.handle(Key::id(v.old())))
    }
    pub fn active_scene(&self) -> Result<Handle> {
        self.handle(Key::id(
            scene(self.document())
                .ok_or_else(|| ShimError::missing("no scene"))?
                .old(),
        ))
    }
    pub fn view_layer(&self) -> Result<Handle> {
        let sc = self.value(self.active_scene()?)?;
        let layer = active_view_layer_record(self.document(), sc)
            .ok_or_else(|| ShimError::missing("no view layer"))?;
        self.handle(Key::data(sc.old(), layer.old()))
    }
    pub fn active_object(&self) -> Option<Handle> {
        let base = self.value(self.view_layer().ok()?).ok()?.follow("basact")?;
        self.handle(Key::id(base.ptr("object"))).ok()
    }
    pub fn selected_objects(&self) -> Result<Vec<Handle>> {
        let layer = self.view_layer()?;
        let record = self.value(layer)?;
        let view = view_data(Some(&self.doc.cache), layer.key, record);
        view.selected.values().copied().map(|base| {
            let base = record.local_get(base).ok_or_else(|| ShimError::removed("missing selected base"))?;
            self.handle(Key::id(base.ptr("object")))
        }).collect()
    }

    /// Test direct membership without constructing all of a collection's object handles.
    pub fn collection_contains_object(&self, collection: Handle, object: Handle) -> Result<bool> {
        let value = self.value(collection)?;
        Ok(!collection_data(Some(&self.doc.cache), collection.key, value).object_links(object.old()).is_empty())
    }
    pub fn object_selected(&self, object: Handle) -> Result<bool> {
        self.object_selected_in_layer(object, self.view_layer()?)
    }

    pub fn object_selected_in_layer(&self, object: Handle, layer: Handle) -> Result<bool> {
        self.value(object)?;
        let record = self.value(layer)?;
        if record.ty() != "ViewLayer" { return Err(ShimError::value("expected a ViewLayer")); }
        let view = view_data(Some(&self.doc.cache), layer.key, record);
        Ok(view.bases_for(object.old()).iter().any(|&base| {
            record.local_get(base).is_some_and(|base| base.int("flag") & 1 != 0)
        }))
    }

    pub fn set_object_selected(&mut self, object: Handle, selected: bool) -> Result<()> {
        self.materialize_pending_link()?;
        self.set_object_selected_in_layer(object, self.view_layer()?, selected)
    }

    pub fn set_object_selected_in_layer(&mut self, object: Handle, layer: Handle, selected: bool) -> Result<()> {
        self.materialize_pending_link()?;
        self.value(object)?;
        if selected && self.kind(object)? != Kind::Object {
            return Err(ShimError::value("expected an object"));
        }
        self.writable(layer)?;
        let record = self.value(layer)?;
        if record.ty() != "ViewLayer" { return Err(ShimError::value("expected a ViewLayer")); }
        let view = view_data(Some(&self.doc.cache), layer.key, record);
        let bases = view.bases_for(object.old());
        if bases.is_empty() && selected {
            return Err(ShimError::missing("object outside view layer"));
        }
        if let [base] = *bases {
            let changed = view.is_selected(base) != selected;
            drop(view);
            return if changed { self.apply_view_selection(layer, &[(base, selected)], None) } else { Ok(()) };
        }
        let changes = bases.iter().enumerate().filter_map(|(i, &base)| {
            let select = selected && i == 0;
            (view.is_selected(base) != select).then_some((base, select))
        }).collect::<Vec<_>>();
        drop(view);
        self.apply_view_selection(layer, &changes, None)
    }

    /// Apply selection bits and the active Base pointer without invalidating
    /// evaluation. These fields don't contribute to the lowered scene.
    fn edit_view_state(&mut self, stage: impl Fn(&mut Edit<'_>) -> Result<()>) -> Result<()> {
        self.edit_view_state_indexed(stage,None,false)
    }

    // Viewport transforms round-trip in SDNA without publishing a scene edit.
    fn edit_layout_state(&mut self,stage:impl Fn(&mut Edit<'_>)->Result<()>)->Result<()> {
        self.edit_view_state_indexed(stage,None,true)
    }

    fn edit_view_state_indexed(
        &mut self,
        stage: impl Fn(&mut Edit<'_>) -> Result<()>,
        selection: Option<(Key, &[(u64, bool)])>,
        layout_only:bool,
    ) -> Result<()> {
        if !layout_only&&self.has_live_observers() {
            // Keep the authored change notification used by live subscribers.
            return self.edit(stage);
        }
        fn stage_edit(
            sidecar: &crate::blend_bridge::BlendSidecar,
            next_addr: u64,
            stage: &impl Fn(&mut Edit<'_>) -> Result<()>,
        ) -> Result<edit::EditFinish> {
            let mut edit = Edit::with_next(sidecar.blend(), None, next_addr);
            stage(&mut edit)?;
            edit.finish_view_meta()
        }

        if let Some(resolved) = self.doc.tracking_result() {
            self.doc = resolved.clone();
        }
        let finished = stage_edit(&self.doc.file, self.doc.next_addr, &stage)?;
        if finished.delta.is_empty() {
            return Ok(());
        }
        if selection.is_none()&&!layout_only {
            self.doc.cache.invalidate_changed_bases(self.doc.blend(), &finished.delta);
        }
        let fresh = generation();
        let authored_rev = if layout_only {self.doc.authored_rev} else {next_authored_rev()};
        let update = |doc: &mut Document, finished: edit::EditFinish| -> Result<()> {
            let authored = Arc::new(doc.file.with_view_delta(finished.delta)?);
            let sampled = doc.evaluated.as_ref().map(|file| -> Result<_> {
                let staged = stage_edit(file, doc.next_addr, &stage)?;
                Ok(Arc::new(file.with_view_delta(staged.delta)?))
            }).transpose()?;
            for key in &finished.deleted {
                doc.lifetimes.remove(key);
            }
            doc.lifetimes.insert_all(&finished.added, fresh);
            doc.next_addr = finished.next_addr;
            (doc.file, doc.evaluated) = (authored, sampled);
            doc.original = None;
            doc.doc_generation = fresh;
            doc.authored_rev = authored_rev;
            Ok(())
        };
        let lazy = if let Some(flushed) = self.doc.lazy.flushed.get() {
            let mut flushed = (**flushed).clone();
            let finished = stage_edit(&flushed.file, flushed.next_addr, &stage)?;
            update(&mut flushed, finished)?;
            let lazy = LazyDoc::default();
            lazy.published.store(self.doc.lazy.published.load(Ordering::Relaxed), Ordering::Relaxed);
            let _ = lazy.flushed.set(Arc::new(flushed));
            Some(Arc::new(lazy))
        } else {
            None
        };
        update(&mut self.doc, finished)?;
        if let Some(lazy) = lazy {
            self.doc.lazy = lazy;
        }
        if let Some((layer, changes)) = selection
            && !changes.is_empty()
            && let Some(view) = self.doc.cache.inner.lock().unwrap_or_else(|e| e.into_inner()).views.get_mut(&layer)
        {
            let view = Arc::make_mut(view);
            for &(base, select) in changes {
                view.set_selected(base, select);
            }
        }
        if self.in_transaction {
            self.transaction_edits = self.transaction_edits.saturating_add(1);
        }
        Ok(())
    }

    fn apply_view_selection(&mut self, layer: Handle, changes: &[(u64, bool)], active: Option<u64>) -> Result<()> {
        if changes.is_empty() && active.is_none_or(|active| self.value(layer).is_ok_and(|view| view.ptr("basact") == active)) {
            return Ok(());
        }
        self.edit_view_state_indexed(|edit| {
            edit.flag_column(layer.owner(), changes)?;
            if let Some(active) = active && edit.value(layer.key)?.ptr("basact") != active {
                edit.ptr(layer.key, "basact", active)?;
            }
            Ok(())
        },Some((layer.key,changes)),false)
    }

    fn apply_view_flags(
        &mut self,
        layer: Handle,
        updates: &[(u64, i64)],
        selection: &[(u64, bool)],
        active: Option<u64>,
    ) -> Result<()> {
        if updates.is_empty()
            && active.is_none_or(|active| self.value(layer).is_ok_and(|view| view.ptr("basact") == active))
        {
            return Ok(());
        }
        self.edit_view_state_indexed(|edit| {
            edit.word_column(layer.owner(), updates, "flag")?;
            if let Some(active) = active && edit.value(layer.key)?.ptr("basact") != active {
                edit.ptr(layer.key, "basact", active)?;
            }
            Ok(())
        }, Some((layer.key, selection)), false)
    }

    pub fn select(&mut self, selected: &[Handle], active: Option<Handle>) -> Result<()> {
        self.select_view(None, selected, active)
    }

    pub fn select_in_layer(&mut self, layer: Handle, selected: &[Handle], active: Option<Handle>) -> Result<()> {
        self.select_view(Some(layer), selected, active)
    }

    fn select_view(&mut self, layer: Option<Handle>, selected: &[Handle], active: Option<Handle>) -> Result<()> {
        self.materialize_pending_link()?;
        let layer = match layer { Some(layer) => layer, None => self.view_layer()? };
        self.writable(layer)?;
        for &h in selected.iter().chain(active.iter()) {
            if self.kind(h)? != Kind::Object {
                return Err(ShimError::value("expected an object"));
            }
        }
        let view = view_data(Some(&self.doc.cache), layer.key, self.value(layer)?);
        let missing = || ShimError::missing("object outside view layer");
        let mut wanted = HashSet::with_capacity(selected.len());
        for object in selected {
            wanted.insert(*view.bases_for(object.old()).first().ok_or_else(missing)?);
        }
        let active = active.map(|object| view.bases_for(object.old()).last().copied()
            .ok_or_else(missing)).transpose()?.unwrap_or(0);
        let changes = view.selected.values().copied().filter(|base| !wanted.contains(base))
            .map(|base| (base, false))
            .chain(wanted.iter().copied().filter(|&base| !view.is_selected(base)).map(|base| (base, true)))
            .collect::<Vec<_>>();
        drop(view);
        self.apply_view_selection(layer, &changes, Some(active))
    }

    pub fn reset(&mut self, spec: ResetSpec) -> Result<()> {
        let next = Self::from_bytes(&spec.encode()?)?;
        self.reset_to(next)
    }

    pub fn reset_with_layout(&mut self, spec: ResetSpec) -> Result<()> {
        let authored = spec.encode()?;
        let blend = Blend::parse(&authored)?;
        let blend = ba_blend::linker::reuse_layout(&blend,self.document(),"",&self.doc.path.to_string_lossy())?;
        let next = Self::open_blend(blend,Path::new(""),None,None,false)?;
        self.reset_to(next)
    }

    fn reset_to(&mut self, next: Self) -> Result<()> {
        // A reset replaces the entire scene; drop any prior persistent worker
        // and clear cached lowering state so nothing leaks across documents.
        self.doc.eval_cache.clear();
        self.stop_renderer();
        self.xr.take();
        self.publish(next.doc, (*next.store.head()).clone())?;
        self.clear_file_editor_state();
        self.sculpt_collider_times=None;
        self.node_editor_runtime = Default::default();
        self.session_jobs_clear();
        self.tracking_cache_clear();
        Ok(())
    }
    pub fn file_reset(&mut self, width: i32, height: i32, samples: i32, fps: i32) -> Result<()> {
        self.reset(ResetSpec {
            width,
            height,
            samples,
            fps,
            factory: false,
        })
    }
    /// A plain open without observers does not need the command's snapshot
    /// checkpoint: the engine keeps the authoring document until the open succeeds.
    pub fn file_open_can_reclaim_evaluation(&self) -> bool {
        self.renderer.is_none() && !self.in_transaction && !self.has_live_observers()
            && !self.has_deferred_eval()
    }

    /// Release reproducible derived state before opening a different document.
    /// Live subscriptions and documents that depend on external inputs keep
    /// the normal, fully pinned publication path.
    pub fn file_open_reclaiming_evaluation(&mut self, path: impl AsRef<Path>) -> Result<i32> {
        if !self.file_open_can_reclaim_evaluation()
            || !self.doc.stacks.is_empty()
            || self.doc.has_frame_bindings()
            || self.doc.blend().ids("PA").next().is_some()
            || crate::blend_bridge::path_dependent(self.doc.blend())
        {
            return self.file_open(path);
        }
        let path = path.as_ref();
        // Missing files, invalid block streams, and unsupported versions
        // fail here without disturbing either the document or its evaluation.
        let (blend, original) = read_blend(path)?;
        let revision = self.store.head().revision();
        let next_revision = revision.checked_add(1)
            .ok_or_else(|| ShimError::range("scene revision exhausted"))?;
        let empty = empty_snapshot();
        let previous = SceneStore::new(crate::store::retag((*empty).clone(), revision)?);
        self.doc.eval_cache.clear();
        self.doc.evaluated = None;
        self.doc.graph = Arc::clone(&empty);
        self.doc.lazy = Arc::new(LazyDoc::default());
        self.doc.local_edits = None;
        self.doc.cold_edit_basis = false;
        self.doc.mesh_rows = None;
        self.doc.mesh_topology = None;
        self.doc.plain_mesh_validated = false;
        self.doc.dirty = true;
        self.doc.file = Arc::new(self.doc.file.without_evaluation(empty));
        self.store = previous;

        let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<_> {
            let mut next = Self::open_blend(blend, path, None, original, true)?;
            next.defer_edit_no_flush(Self::restore_override_values_on_open)?;
            let count = next.document().object_count() as i32;
            let graph = crate::store::retag((*next.store.head()).clone(), next_revision)?;
            Ok((next.doc, graph, count))
        }));
        match loaded {
            Ok(Ok((mut doc, graph, count))) => {
                self.store = SceneStore::new(graph);
                doc.graph = self.store.head();
                self.doc = doc;
                self.epochs = epochs::Epochs::default();
                self.editor_clipboard.clear_for_load();
                self.editor_repeat_operator = None;
                self.grease_interpolation_preview = None;
                self.node_editor_runtime = Default::default();
                self.session_jobs_clear();
                self.tracking_cache_clear();
                self.sculpt_pivots.clear();
                self.particle_edit_sessions.clear();
                Ok(count)
            }
            failed => {
                let restored = self.doc.lower_document(false).and_then(|mut doc| {
                    let graph = crate::store::retag((*doc.graph).clone(), revision)?;
                    self.store = SceneStore::new(graph);
                    doc.graph = self.store.head();
                    self.doc = doc;
                    Ok(())
                });
                match failed {
                    Ok(Err(error)) => match restored {
                        Ok(()) => Err(error),
                        Err(restore) => Err(ShimError::invalid(format!(
                            "{error}; could not rebuild the previous evaluation: {restore}"
                        ))),
                    },
                    Err(panic) => std::panic::resume_unwind(panic),
                    Ok(Ok(_)) => unreachable!(),
                }
            }
        }
    }

    pub fn file_open(&mut self, path: impl AsRef<Path>) -> Result<i32> {
        self.file_open_with_layout(path.as_ref(), true, false)
    }

    pub fn file_open_factory_startup(&mut self, template: &str, empty: bool, load_ui: bool) -> Result<i32> {
        self.doc.eval_cache.clear();
        let next = if load_ui {
            Self::init_from_startup(self.gpu, || startup::indexed(template, empty))?
        } else {
            let authored = startup::indexed(template, empty)?;
            let blend = ba_blend::linker::reuse_layout(
                &authored, self.document(), "", &self.doc.path.to_string_lossy(),
            )?;
            Self::open_blend(blend, Path::new(""), None, None, false)?
        };
        self.publish_open(next)
    }

    pub fn file_open_with_layout(&mut self, path: &Path, load_ui: bool, startup_empty: bool) -> Result<i32> {
        // The authored document and visible snapshot remain available until
        // publish succeeds. The lowering plan is only a memo: it need not
        // coexist with evaluation of a different file.
        self.doc.eval_cache.clear();
        let (mut blend, original) = read_blend(path)?;
        let next = if load_ui && !startup_empty {
            Self::open_blend(blend, path, None, original, true)?
        } else {
            if !load_ui {
                blend = ba_blend::linker::reuse_layout(
                    &blend, self.document(), &path.to_string_lossy(), &self.doc.path.to_string_lossy(),
                )?;
            }
            if startup_empty {
                ba_blend::linker::empty_startup(&mut blend)?;
                let mut edit = Edit::new(&blend);
                for scene in blend.ids("SC") {
                    let owner = scene.old();
                    let clear_list = |edit: &mut Edit<'_>, base: Value<'_>, field: &str| -> Result<()> {
                        for entry in base.list(field) { edit.delete(Key::data(owner,entry.old()))?; }
                        let base = Key::data(owner,base.old());
                        edit.ptr(base,&format!("{field}.first"),0)?;
                        edit.ptr(base,&format!("{field}.last"),0)?;
                        Ok(())
                    };
                    if let Some(collection) = scene.follow("master_collection") {
                        clear_list(&mut edit,collection,"gobject")?;
                        clear_list(&mut edit,collection,"children")?;
                    }
                    for layer in scene.list("view_layers") {
                        clear_list(&mut edit,layer,"object_bases")?;
                        edit.ptr(Key::data(owner,layer.old()),"basact",0)?;
                    }
                }
                blend.apply_delta_in_place(edit.finish_meta()?.delta)?;
            }
            Self::open_blend(blend, path, None, None, true)?
        };
        self.publish_open(next)
    }

    pub fn file_recover(&mut self, backup: &Path, authorize: impl FnOnce(&Path) -> Result<PathBuf>) -> Result<i32> {
        let (blend, original) = read_blend(backup)?;
        let stored = blend.ids("GLOB").next().map(|g| {
            if g.field("filepath").is_some() { g.string("filepath") } else { g.string("filename") }
        }).filter(|path| !path.is_empty());
        let path = match stored { Some(path) => authorize(Path::new(path))?, None => backup.to_owned() };
        let next = Self::open_blend(blend,&path,None,original,true)?;
        self.publish_open(next)
    }

    fn publish_open(&mut self, mut next: Self) -> Result<i32> {
        if next.doc.dirty {
            next.defer_edit_no_flush(Self::restore_override_values_on_open)?;
        } else {
            next.restore_override_values_on_open()?;
        }
        let count = next.document().object_count() as i32;
        // Opening a different .blend replaces the scene; drop any prior
        // persistent Cycles worker so stale scene/attribute state never leaks.
        self.stop_renderer();
        self.xr.take();
        self.publish(next.doc, (*next.store.head()).clone())?;
        self.clear_file_editor_state();
        self.sculpt_collider_times=None;
        self.sculpt_pivots.clear();
        self.particle_edit_sessions.clear();
        let attached=self.screen_editor_attached();
        self.editor_clipboard.clear_for_load();
        self.editor_repeat_operator = None;
        self.grease_interpolation_preview = None;
        self.set_screen_editor_attached(attached);
        self.node_editor_runtime = Default::default();
        self.session_jobs_clear();
        self.tracking_cache_clear();
        Ok(count)
    }
    pub fn file_open_copy(&mut self, path: impl AsRef<Path>) -> Result<i32> {
        self.file_open_copy_with_home(path, None)
    }
    /// Read back what [`Self::file_save_exact`] wrote. Unlike [`Self::file_open_copy`], linked
    /// libraries stay as the copy holds them instead of being read again from disk.
    pub fn file_open_exact(&mut self, path: impl AsRef<Path>) -> Result<i32> {
        let (blend, original) = read_blend(path.as_ref())?;
        self.open_copy_blend(blend, original, None, false)
    }
    pub fn file_open_copy_with_home(
        &mut self,
        path: impl AsRef<Path>,
        document_path: Option<&Path>,
    ) -> Result<i32> {
        let (blend, original) = read_blend(path.as_ref())?;
        self.open_copy_blend(blend, original, document_path, true)
    }

    fn open_copy_blend(
        &mut self,
        mut blend: Blend<'static>,
        mut original: Option<Arc<Vec<u8>>>,
        document_path: Option<&Path>,
        reload_libraries: bool,
    ) -> Result<i32> {
        // Prefer the authoring session's live document path (for resolving //
        // relative caches/textures when a .blend was moved between directories
        // or machines), falling back to self.doc.path or GLOB.filename.
        let mut home = document_path
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.doc.path.clone());
        if home.as_os_str().is_empty()
            && let Some(global) = blend.ids("GLOB").next()
        {
            home = PathBuf::from(global.string("filename"));
        }
        if blend.clean_file_paths()? {
            original = None;
        }
        let mut reads = library::LibraryReads::default();
        if reload_libraries {
            open_linked_libraries(&mut blend, &mut original, &home, &mut reads)?;
        }
        if ids::repair_image_stereo_formats(&mut blend)? {
            original = None;
        }
        let mut doc = Document::parse_input(
            None,
            home,
            None,
            Some(self.doc.file.namespace()),
            Some(self.doc.file.document_id()),
            Some(Arc::clone(&self.doc.eval_cache)),
            false,
            || Ok(blend),
        )?;
        doc.original = original;
        doc.library_reads = reads.bind(doc.blend(), &doc.path, |_| true);
        let count = doc.file.blend().object_count() as i32;
        let graph = (*doc.graph).clone();
        self.publish(doc, graph)?;
        self.session_jobs_clear();
        self.tracking_cache_clear();
        Ok(count)
    }
    pub fn file_generation(&self) -> u64 {
        self.doc.generation
    }
    pub fn file_path(&self) -> String {
        self.doc.path.to_string_lossy().into_owned()
    }
    pub fn file_set_filepath(&mut self, path: Option<&str>) -> Result<()> {
        if path.is_some_and(|p| p.contains('\0')) {
            return Err(ShimError::value("NUL in file path"));
        }
        let path = PathBuf::from(path.unwrap_or_default());
        if path == self.doc.path {
            return Ok(());
        }
        let old = &self.doc.path;
        let read_external = self.doc.eval_cache.external_reads(crate::blend_bridge::eval::external_touches());
        if crate::blend_bridge::relocation_path_dependent(self.document(), old, &path, read_external) {
            // Publish new external inputs on demand, not while saving. Keep
            // the authored document, handles, and caches of decoded geometry.
            if let Some(resolved) = self.doc.tracking_result() {
                self.doc = resolved.clone();
            }
            self.doc.dirty = true;
            self.doc.local_edits = None;
            self.doc.mesh_rows = None;
            self.doc.lazy = Arc::default();
        } else {
            self.doc.eval_cache.rebase_path(old, &path);
            if let Some(lazy) = Arc::get_mut(&mut self.doc.lazy)
                && let Some(flushed) = lazy.flushed.get_mut()
            {
                Arc::make_mut(flushed).path.clone_from(&path);
            } else if let Some(flushed) = self.doc.lazy.flushed.get() {
                // A later publication of this same evaluation must not move
                // the authored document back to its previous location.
                let mut doc = (**flushed).clone();
                doc.path.clone_from(&path);
                self.doc.lazy = Arc::new(LazyDoc {
                    flushed: OnceLock::from(Arc::new(doc)),
                    published: AtomicU64::new(self.doc.lazy.published.load(Ordering::Relaxed)),
                    transforms: Arc::clone(&self.doc.lazy.transforms),
                    polygon_path_dependent: self.doc.lazy.polygon_path_dependent.clone(),
                    polygon_frame: Arc::clone(&self.doc.lazy.polygon_frame),
                    row_dependencies: Arc::clone(&self.doc.lazy.row_dependencies),
                    row_validation: Arc::clone(&self.doc.lazy.row_validation),
                    topology_validation: self.doc.lazy.topology_validation.clone(),
                    viewport_modifiers: Arc::clone(&self.doc.lazy.viewport_modifiers),
                    ..Default::default()
                });
            }
        }
        self.doc.path = path;
        Ok(())
    }
    /// The authored document a save writes, with pending tracking results resolved.
    pub fn document_for_save(&self) -> Result<&Blend<'static>> {
        Ok(self.doc.authored_for_save()?.blend())
    }
    // The legacy exact copy is always an uncompressed stream: digests and
    // restores parse its blocks. `exact_save` keeps the original encoding.
    pub fn file_save_exact_bytes(&self, _path: impl AsRef<Path>) -> Result<Vec<u8>> {
        Ok(self.document_for_save()?.to_bytes(Compression::Raw)?)
    }
    pub fn file_save_exact_against(&self, _path: impl AsRef<Path>, _base: &[u8]) -> Result<&[u8]> {
        Ok(self.doc.authored_for_save()?.blend().as_bytes())
    }
    pub fn file_save_exact(&self, path: impl AsRef<Path>) -> Result<u64> {
        let file = self.doc.authored_for_save()?.blend();
        file_source::replace_file(path.as_ref(), file, 0, |out| Ok(file.write(out, Compression::Raw)?))
    }
    pub fn file_save(&mut self, path: impl AsRef<Path>, copy: bool, compress: bool) -> Result<u64> {
        self.sync_frame_metadata()?;
        let path = path.as_ref();
        let mode = if compress { Compression::Zstd } else { Compression::Raw };
        let file = self.doc.authored_for_save()?.blend();
        let len = file_source::replace_file(path, file, 0, |out| {
            Ok::<_, ShimError>(file.write(out, mode)?)
        })?;
        if !copy {
            if let Some(resolved) = self.doc.tracking_result() {
                self.doc = resolved.clone();
            }
            self.doc.path = path.to_owned();
        }
        Ok(len)
    }
    pub fn save(&mut self, path: impl AsRef<Path>) -> Result<u64> {
        let doc = self.doc.authored_for_save()?;
        let len = file_source::replace_file(path.as_ref(), doc.blend(), 0, |out| {
            if let Some(bytes) = &doc.original {
                out.write_all(bytes)?;
            } else {
                doc.blend().write(out, Compression::Raw)?;
            }
            Ok::<_, ShimError>(())
        })?;
        if let Some(resolved) = self.doc.tracking_result() {
            self.doc = resolved.clone();
        }
        self.doc.path = path.as_ref().to_owned();
        Ok(len)
    }
    pub fn version(&self) -> String {
        "5.3.0".into()
    }
    pub fn tempdir_session(&self) -> Result<PathBuf> {
        if self.temp.get().is_none() {
            let _ = self.temp.set(tempfile::tempdir()?);
        }
        Ok(self.temp.get().unwrap().path().to_owned())
    }
}

