//! Use the production blend bridge for evaluated transforms, rigs, constraints,
//! shape keys, polygon modifiers, geometry nodes and material graphs. The
//! sidecar owns the parsed document; the store receives the same evaluation.
use super::{Handle, NativeEngine, Result, ShimError, edit::{Edit, Key}};
pub mod fluid_cache;
use crate::blend_bridge::{self, BlendSidecar};
use anyhow::{anyhow, bail, ensure};
use ba_geonodes_gpu::{Engine, Modifier, NodeGraph};
use ba_scene_graph::{Id, Mesh as BsgMesh, NULL, Scene, Snapshot};
use std::{collections::{BTreeSet, HashMap, HashSet}, path::Path, sync::Arc};

/// The bridge accepts paths. Relative assets resolve against the document
/// directory, as authored; the stream is parsed in memory without a
/// temporary file.
pub(super) fn lower(bytes: &[u8], path: &Path) -> Result<(Arc<BlendSidecar>, Arc<Snapshot>)> {
    lower_in_memory(bytes, path, None, None, None)
}
thread_local! {
    static BSG_LOWER_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Number of `.blend` -> `BSG1` lowerings performed on the current thread.
pub fn bsg_lower_calls() -> u64 {
    BSG_LOWER_CALLS.with(std::cell::Cell::get)
}

pub(super) fn lower_in_memory(
    bytes: &[u8],
    path: &Path,
    namespace: Option<Id>,
    document_id: Option<Id>,
    cache: Option<&blend_bridge::EvalCache>,
) -> Result<(Arc<BlendSidecar>, Arc<Snapshot>)> {
    BSG_LOWER_CALLS.with(|c| c.set(c.get() + 1));
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let loaded = blend_bridge::load_blend_bytes_cached(bytes, dir, namespace, document_id, cache)?;
    let snapshot = Arc::clone(loaded.sidecar.original());
    Ok((Arc::new(loaded.sidecar), snapshot))
}

pub(super) fn lower_blend_rev(
    blend: ba_blend::Blend<'static>,
    path: &Path,
    namespace: Option<Id>,
    document_id: Option<Id>,
    cache: Option<&blend_bridge::EvalCache>,
    authored_rev: Option<u64>,
) -> Result<(Arc<BlendSidecar>, Arc<Snapshot>)> {
    BSG_LOWER_CALLS.with(|c| c.set(c.get() + 1));
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let loaded = blend_bridge::load_blend_cached_rev(
        blend,
        dir,
        path.file_stem(),
        namespace,
        document_id,
        cache,
        authored_rev,
        false,
    )?;
    let snapshot = Arc::clone(loaded.sidecar.original());
    Ok((Arc::new(loaded.sidecar), snapshot))
}

pub(super) fn lower_existing_sidecar_rev(
    sidecar: &BlendSidecar,
    path: &Path,
    cache: Option<&blend_bridge::EvalCache>,
    authored_rev: Option<u64>,
) -> Result<(Arc<BlendSidecar>, Arc<Snapshot>)> {
    BSG_LOWER_CALLS.with(|c| c.set(c.get() + 1));
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let (snapshot, warnings, polygons) = blend_bridge::lower_existing_blend_cached_with_polygons_rev(
        sidecar.blend(),
        dir,
        path.file_stem(),
        sidecar.namespace(),
        sidecar.document_id(),
        cache,
        authored_rev,
        Some(sidecar.original()),
    )?;
    Ok((
        Arc::new(sidecar.with_original_and_polygons(Arc::clone(&snapshot), warnings, polygons)),
        snapshot,
    ))
}

pub(super) enum LocalLowering {
    Unavailable,
    Current(Arc<BlendSidecar>, Arc<Snapshot>),
    PreviousFrame,
}

pub(super) fn lower_local_edits(
    sidecar: &BlendSidecar,
    path: &Path,
    cache: &blend_bridge::EvalCache,
    plan_rev: u64,
    edits: &super::LocalEdits,
) -> Result<LocalLowering> {
    if edits.kind == super::LocalEditKind::Frame {
        return Ok(LocalLowering::Unavailable);
    }
    let previous_frame = edits.frame_changed.then(|| cache.local_basis_frame(edits.base, sidecar)).flatten();
    let sidecar = previous_frame.as_ref().unwrap_or(sidecar);
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let structural = || cache.lower_object_structure(
        sidecar, dir, path.file_stem(), edits.base, plan_rev, &edits.owners, &edits.meshes, &edits.modifiers,
        &edits.applied_modifiers, &edits.keyframes, &edits.material_owners, &edits.links, &edits.child_links, &edits.bases,
        edits.kind == super::LocalEditKind::Transform,
    );
    let lowered = match edits.kind {
        super::LocalEditKind::Frame => unreachable!(),
        super::LocalEditKind::Transform => match cache.lower_transform_edits(
            sidecar, dir, path.file_stem(), edits.base, plan_rev, &edits.owners, false,
        )? {
            Some(lowered) => Ok(Some(lowered)),
            None => structural(),
        },
        super::LocalEditKind::Pose => cache.lower_pose_edits(
            sidecar, dir, path.file_stem(), edits.base, plan_rev, &edits.pose_channels,
        ),
        super::LocalEditKind::LocalAnimation => cache.lower_transform_edits(
            sidecar, dir, path.file_stem(), edits.base, plan_rev, &edits.owners, true,
        ),
        super::LocalEditKind::ObjectName => cache.lower_object_names(
            sidecar, dir, path.file_stem(), edits.base, plan_rev, &edits.owners,
        ),
        super::LocalEditKind::ObjectStructure => structural(),
        super::LocalEditKind::LocalModifier | super::LocalEditKind::ApplyModifier => cache.lower_modifier_edits(
            sidecar, dir, path.file_stem(), edits.base, plan_rev, &edits.owners,
            edits.kind == super::LocalEditKind::ApplyModifier,
        ),
        super::LocalEditKind::Material => cache.lower_material_edits(
            sidecar, dir, path.file_stem(), edits.base, plan_rev, &edits.material_owners,
        ),
    };
    let Some((snapshot, warnings, polygons)) = lowered? else {
        return Ok(LocalLowering::Unavailable);
    };
    if previous_frame.is_some() {
        // The revision now has a complete plan at the previous time. The
        // ordinary frame path samples it, including drivers and channels.
        return Ok(LocalLowering::PreviousFrame);
    }
    Ok(LocalLowering::Current(
        Arc::new(sidecar.with_original_and_polygons(Arc::clone(&snapshot), warnings, polygons)),
        snapshot,
    ))
}

fn snapshot_name(snapshot: &Snapshot, name: ba_scene_graph::H) -> String {
    snapshot
        .bytes(name)
        .and_then(|bytes| crate::scene::decode_string(bytes, "entity name").ok())
        .unwrap_or_default()
}

/// One evaluated object geometry read from an immutable BSG1 snapshot.
#[derive(Clone, Debug)]
pub struct EvaluatedMesh {
    pub entity: Id,
    pub name: String,
    pub geometry: Id,
    pub visibility: u32,
    pub flags: u32,
    pub transform: ba_scene_graph::Affine,
    pub positions: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub corner_normals: bool,
    pub uvs: Vec<[f32; 2]>,
    pub tri_material: Vec<u32>,
    pub tri_flags: Vec<u8>,
    pub slots: Vec<Id>,
}

fn pointcloud_evaluated_mesh(
    snapshot: &Snapshot,
    record: &ba_scene_graph::Entity,
) -> Option<EvaluatedMesh> {
    use crate::blend_bridge::pointcloud_instances::decode_bapcld02;

    let root = snapshot.root_record();
    let cloud = crate::scene::ids(snapshot, root.assets)
        .filter_map(|id| snapshot.asset(id))
        .filter_map(decode_bapcld02)
        .find(|cloud| cloud.entity == record.id)?;
    let rows = cloud.points_le.as_chunks::<16>().0;
    let active = rows
        .iter()
        .filter(|row| f32::from_le_bytes(row[12..16].try_into().unwrap()) > 0.0)
        .count();
    let mut positions = Vec::with_capacity(active.checked_mul(6)?);
    let mut triangles = Vec::with_capacity(active.checked_mul(8)?);
    for row in rows {
        let x = f32::from_le_bytes(row[0..4].try_into().unwrap());
        let y = f32::from_le_bytes(row[4..8].try_into().unwrap());
        let z = f32::from_le_bytes(row[8..12].try_into().unwrap());
        let radius = f32::from_le_bytes(row[12..16].try_into().unwrap());
        if radius <= 0.0 {
            continue;
        }
        let base = u32::try_from(positions.len()).ok()?;
        positions.extend_from_slice(&[
            [x + radius, y, z],
            [x - radius, y, z],
            [x, y + radius, z],
            [x, y - radius, z],
            [x, y, z + radius],
            [x, y, z - radius],
        ]);
        for [a, b, c] in [
            [0u32, 2, 4],
            [2, 1, 4],
            [1, 3, 4],
            [3, 0, 4],
            [2, 0, 5],
            [1, 2, 5],
            [3, 1, 5],
            [0, 3, 5],
        ] {
            triangles.push([
                base.checked_add(a)?,
                base.checked_add(b)?,
                base.checked_add(c)?,
            ]);
        }
    }
    if positions.is_empty() {
        return None;
    }
    let mut normals = vec![[0.0f32; 3]; positions.len()];
    for triangle in &triangles {
        let a = positions[usize::try_from(triangle[0]).ok()?];
        let b = positions[usize::try_from(triangle[1]).ok()?];
        let c = positions[usize::try_from(triangle[2]).ok()?];
        let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let normal = [
            ab[1] * ac[2] - ab[2] * ac[1],
            ab[2] * ac[0] - ab[0] * ac[2],
            ab[0] * ac[1] - ab[1] * ac[0],
        ];
        if normal.iter().all(|value| value.is_finite()) {
            for &index in triangle {
                let sum = &mut normals[usize::try_from(index).ok()?];
                sum[0] += normal[0];
                sum[1] += normal[1];
                sum[2] += normal[2];
            }
        }
    }
    for normal in &mut normals {
        let length = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
        if length.is_finite() && length > 1e-20 {
            for value in normal.iter_mut() {
                *value /= length;
            }
        } else {
            *normal = [0.0, 0.0, 1.0];
        }
    }
    let tri_count = triangles.len();
    Some(EvaluatedMesh {
        entity: record.id,
        name: snapshot_name(snapshot, record.name),
        geometry: record.geometry,
        visibility: record.visibility,
        flags: record.flags,
        transform: record.transform,
        positions,
        triangles,
        normals,
        corner_normals: false,
        uvs: Vec::new(),
        tri_material: vec![0; tri_count],
        tri_flags: vec![0; tri_count],
        slots: vec![cloud.material],
    })
}

fn evaluated_mesh_inner(snapshot: &Snapshot, entity: Id) -> anyhow::Result<EvaluatedMesh> {
    let record = snapshot
        .entity(entity)
        .ok_or_else(|| anyhow!("missing evaluated entity"))?;
    if record.geometry == [0; 16]
        && let Some(mesh) = pointcloud_evaluated_mesh(snapshot, &record)
    {
        return Ok(mesh);
    }
    ensure!(
        record.geometry != [0; 16],
        "entity has no evaluated mesh geometry"
    );
    let view = snapshot
        .mesh_view(record.geometry)
        .ok_or_else(|| anyhow!("missing evaluated mesh"))?;
    let vectors = |rows: &[[u8; 12]]| {
        rows.iter()
            .map(|row| {
                row.as_chunks::<4>()
                    .0
                    .first_chunk::<3>()
                    .unwrap()
                    .map(f32::from_le_bytes)
            })
            .collect()
    };
    Ok(EvaluatedMesh {
        entity: record.id,
        name: snapshot_name(snapshot, record.name),
        geometry: record.geometry,
        visibility: record.visibility,
        flags: record.flags,
        transform: record.transform,
        positions: vectors(view.positions),
        triangles: view
            .indices
            .iter()
            .map(|row| {
                row.as_chunks::<4>()
                    .0
                    .first_chunk::<3>()
                    .unwrap()
                    .map(u32::from_le_bytes)
            })
            .collect(),
        normals: vectors(view.normals.unwrap_or_default()),
        corner_normals: view.record.flags & 1 != 0,
        uvs: view
            .uv
            .unwrap_or_default()
            .iter()
            .map(|row| {
                row.as_chunks::<4>()
                    .0
                    .first_chunk::<2>()
                    .unwrap()
                    .map(f32::from_le_bytes)
            })
            .collect(),
        tri_material: view
            .tri_material
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect(),
        tri_flags: view.tri_flags.to_vec(),
        slots: view.slots.to_vec(),
    })
}
/// Read the evaluated mesh attached to one entity.
pub fn evaluated_mesh(snapshot: &Snapshot, entity: Id) -> Result<EvaluatedMesh> {
    evaluated_mesh_inner(snapshot, entity).map_err(ShimError::from)
}

#[derive(Clone)]
pub struct PolygonRead {
    pub mesh: Arc<ba_blend::mesh::Mesh>,
    /// The polygon buffers come directly from the authored Mesh ID.
    pub authored: bool,
    pub source_old: u64,
    source_name: Option<String>,
}

enum PaintPointSource {
    Evaluated(Arc<ba_blend::mesh::Mesh>),
    Authored(ba_blend::Blend<'static>, u64, usize),
}

pub(super) struct PaintPointCache {
    source: PaintPointSource,
    index: Arc<ba_sculpt::PointIndex>,
}

impl NativeEngine {
    #[doc(hidden)]
    pub fn check_incremental_evaluation_for_test(&self) -> Result<()> {
        let current = self.snapshot();
        let mut cold = self.doc.clone();
        cold.local_edits = None;
        cold.eval_cache = Default::default();
        cold.driver_state = Default::default();
        let cold = cold.lower_document(true)?;
        let expected = &cold.graph;
        if current.root() != expected.root()
            || !current.slabs().map(ba_scene_graph::Slab::bytes)
                .eq(expected.slabs().map(ba_scene_graph::Slab::bytes))
        {
            return Err(ShimError::invalid(format!(
                "incremental graph differs from full evaluation: {:?} vs {:?}",
                current.root_record(), expected.root_record(),
            )));
        }
        let mut diagnostics = self.warnings().iter().map(String::as_str).collect::<Vec<_>>();
        let mut expected_diagnostics = cold.file.warnings().iter().map(String::as_str).collect::<Vec<_>>();
        diagnostics.sort_unstable();
        expected_diagnostics.sort_unstable();
        if diagnostics != expected_diagnostics {
            return Err(ShimError::invalid(format!(
                "incremental warnings differ from full evaluation: {diagnostics:?} vs {expected_diagnostics:?}",
            )));
        }
        if let Some((old, cached, full)) = self.doc.users_cache.mismatch(self.document()) {
            return Err(ShimError::invalid(format!(
                "cached user count for {old:#x} differs from full count: {cached} vs {full}",
            )));
        }
        Ok(())
    }

    /// Use the evaluated cage's identity or the authored position payload's
    /// identity. Weight and color edits alone do not invalidate authored BVHs.
    pub fn paint_point_index(
        &self, authored: &ba_blend::mesh::Mesh, cage: Option<&PolygonRead>,
    ) -> Arc<ba_sculpt::PointIndex> {
        let mesh = cage.map_or(authored, |c| c.mesh.as_ref());
        let positions = &mesh.positions;
        let evaluated = cage.filter(|c| !c.authored);
        let file = self.document();
        let current = evaluated.is_none().then(|| file.mesh_position_storage(mesh.old)).flatten();
        let mut cache = self.paint_points.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cache) = cache.as_mut() {
            let hit = match (&mut cache.source, evaluated) {
                (PaintPointSource::Evaluated(previous), Some(c)) => Arc::ptr_eq(previous, &c.mesh),
                (PaintPointSource::Authored(previous, id, len), None) if *id == mesh.old && *len == positions.len() => {
                    let hit = previous.mesh_position_storage(*id).zip(current).is_some_and(|((a, single), (b, now))| {
                        single == now && std::ptr::eq(a, b)
                    });
                    if hit { *previous = file.clone_shared(); }
                    hit
                }
                _ => false,
            };
            if hit { return Arc::clone(&cache.index); }
        }
        let index = Arc::new(ba_sculpt::PointIndex::new(positions));
        let source = if let Some(c) = evaluated {
            PaintPointSource::Evaluated(Arc::clone(&c.mesh))
        } else if current.is_some() {
            PaintPointSource::Authored(file.clone_shared(), mesh.old, positions.len())
        } else {
            return index;
        };
        *cache = Some(PaintPointCache { source, index: Arc::clone(&index) });
        index
    }
}

pub struct PaintMeshSource<'a> {
    points: Option<&'a [[f32;4]]>,
    faces: Option<&'a [[f32;4]]>,
    aligned: bool,
    point_count: usize,
    face_count: usize,
}

impl PaintMeshSource<'_> {
    pub fn point(&self,index:usize)->Option<usize> {
        let source=if let Some(tags)=self.points { blend_bridge::eval::paint_source_point(*tags.get(index)?)? }
            else if self.aligned { index } else { return None; };
        (source<self.point_count).then_some(source)
    }

    pub fn face(&self,index:usize)->Option<usize> {
        let source=if let Some(tags)=self.faces { tags.get(index)?[0].to_bits().checked_sub(1)? as usize }
            else if self.aligned { index } else { return None; };
        (source<self.face_count).then_some(source)
    }

    pub fn points_are_aligned(&self)->bool { self.points.is_none()&&self.aligned }
}

impl PolygonRead {
    pub fn name(&self) -> &str {
        self.source_name.as_deref().unwrap_or(&self.mesh.name)
    }

    /// The mesh under its source's identity.
    pub fn into_mesh(self) -> ba_blend::mesh::Mesh {
        let mut mesh = Arc::unwrap_or_clone(self.mesh);
        mesh.old = self.source_old;
        if let Some(name) = self.source_name {
            mesh.name = name;
        }
        mesh
    }

    fn from_mesh(mesh: Arc<ba_blend::mesh::Mesh>, authored: bool) -> Self {
        Self { source_old: mesh.old, mesh, authored, source_name: None }
    }

    /// Source rows in the authored paint target. Generated rows have no source.
    pub fn paint_source<'a>(&'a self, authored:&ba_blend::mesh::Mesh)->PaintMeshSource<'a> {
        let (points,faces)=blend_bridge::eval::paint_provenance_columns(&self.mesh);
        let point_count=authored.positions.len();
        let aligned=(points.is_none()||faces.is_none()) && self.mesh.positions.len()==point_count
            && self.mesh.face_offsets==authored.face_offsets && self.mesh.corner_verts==authored.corner_verts;
        PaintMeshSource{points,faces,aligned,point_count,face_count:authored.face_count()}
    }
}

fn undeformed_mesh(value: ba_blend::Value<'_>, mesh: ba_blend::Value<'_>) -> bool {
    mesh.ptr("key") == 0 && value.list("modifiers").all(|md| {
        matches!(md.ty(), "CollisionModifierData" | "ParticleSystemModifierData")
            || (md.ty() == "SubsurfModifierData"
                && mesh.int("edges_num").max(mesh.int("totedge")) == 0
                && mesh.int("faces_num").max(mesh.int("totpoly")) == 0)
    })
}

#[derive(Clone, Copy)]
pub struct PolygonCounts {
    pub columns: [usize; 4],
    pub triangles: Option<usize>,
}

type PolygonBatchResult = (Option<Arc<ba_blend::mesh::Mesh>>, Vec<String>, Vec<u64>);

/// Script-local speculative cage results. Only the requested result publishes
/// warnings, material IDs or failures to the caller.
#[derive(Default)]
pub struct PolygonReadBatch {
    version: Option<(u64, i32, u32)>,
    first: Option<u64>,
    owners: Option<Vec<Handle>>,
    seen: HashSet<u64>,
    ready: HashMap<u64, PolygonBatchResult>,
}

impl PolygonReadBatch {
    fn read(
        &mut self, engine: &NativeEngine, layer: Handle, frame: &blend_bridge::PolygonFrame, object: Handle,
        independent: bool,
    ) -> PolygonBatchResult {
        let old = object.old();
        let version = (engine.doc_generation(), engine.frame(), engine.subframe().to_bits());
        if self.version != Some(version) {
            *self = Self { version: Some(version), ..Self::default() };
        }
        let cache = engine.doc.eval_cache.as_ref();
        let read = |old| {
            let mut warnings = Vec::new();
            let mut slots = Vec::new();
            let mesh = frame.mesh(old, &mut warnings, Some(&mut slots), cache, independent);
            (mesh, warnings, slots)
        };
        if let Some(result) = self.ready.remove(&old) {
            return result;
        }
        let Some(first) = self.first else {
            self.first = Some(old);
            return read(old);
        };
        if first == old || !self.seen.insert(old) || !self.ready.is_empty() {
            return read(old);
        }
        let owners = self.owners.get_or_insert_with(|| {
            self.seen.insert(first);
            let mut owners = engine.apidata_context_objects(layer, "visible_objects").unwrap_or_default();
            owners.retain(|&handle| {
                engine.value(handle).is_ok_and(|v| v.int("type") == 1
                    && v.follow("data").is_some_and(|m| m.ty() == "Mesh" && !undeformed_mesh(v, m))
                    && (independent || frame.local_for_batch(handle.old())))
            });
            owners.sort_unstable_by(|&a, &b| {
                let name = |h| engine.value(h).map_or("", |v| v.id_name());
                name(a).cmp(name(b)).then_with(|| a.old().cmp(&b.old()))
            });
            owners
        });
        // Limit live output and queued work, not the accepted size of a mesh.
        // Weight by authored topology; outliers always remain readable singly.
        let mut work = vec![old];
        let weight = |h| engine.value(h).ok().and_then(|v| v.follow("data"))
            .map_or(0, |m| m.int("corners_num").max(m.int("totloop")).max(0) as usize);
        let mut corners = weight(object);
        let pos = owners.iter().position(|&h| h == object).unwrap_or(0);
        for &h in owners[pos..].iter().chain(&owners[..pos]) {
            if self.seen.contains(&h.old()) {
                continue;
            }
            let size = weight(h);
            if corners.saturating_add(size) > 1_000_000 || work.len() >= 12 {
                break;
            }
            corners += size;
            work.push(h.old());
        }
        if work.len() == 1 {
            return read(old);
        }
        let results = blend_bridge::read_polygon_batch(&work, read);
        let mut results = work.into_iter().zip(results);
        let (_, requested) = results.next().expect("batch begins with requested object");
        for (id, result) in results {
            self.seen.insert(id);
            self.ready.insert(id, result);
        }
        requested
    }
}

impl NativeEngine {
    /// The only lowering diagnostics surfaced in the open response concern
    /// saved mesh caches. Other diagnostics belong to their first consumer.
    pub fn mesh_cache_open_warnings(&self, warnings: &mut Vec<String>) {
        let doc = &self.doc;
        let file = doc.blend();
        if !file.dna().structures().iter().enumerate().any(|(sdna, ty)| {
            matches!(ty.name.as_str(), "MeshCacheModifierData" | "MeshSeqCacheModifierData")
                && file.has_block_sdna(sdna)
        }) {
            return;
        }
        let objects = file.objects_with_any_pointer(["modifiers.first"]).filter(|o| {
            o.list("modifiers").any(|m| matches!(
                m.ty(), "MeshCacheModifierData" | "MeshSeqCacheModifierData"
            ))
        }).map(|o| o.old());
        let mut objects = objects.peekable();
        if objects.peek().is_none() {
            return;
        }
        if let Ok(sampled) = doc.sampled_blend() {
            let actions = doc.eval_cache.actions_for_rev(doc.plan_rev);
            let frame = blend_bridge::PolygonFrame::new(
                sampled.clone_shared(), &doc.path, doc.file.namespace(),
                actions.as_ref().map(|(actions, stacks)| (actions.as_slice(), stacks.as_ref())), None,
            );
            frame.mesh_cache_warnings(objects, &doc.eval_cache, warnings);
        }
    }

    /// Pin the current graph's file and evaluation state for delayed geometry
    /// reads. One reader is shared by all count-only meshes of the graph version.
    pub fn frozen_polygon_reader(&self) -> Self {
        Self::from_document(self.doc.clone())
    }

    /// Exact RNA counts from the same authored stream branch as a mesh snapshot.
    /// Decline when a malformed stream would need the cage reader's diagnostics.
    pub fn object_polygon_count_columns(&self, object: Handle) -> Result<Option<PolygonCounts>> {
        let value = self.value(object)?;
        let Some(mesh) = value.follow("data").filter(|mesh| value.int("type") == 1 && mesh.ty() == "Mesh")
        else { return Ok(None); };
        let from_packed = |mesh: ba_blend::Value<'_>| {
            if mesh.header().endian != ba_blend::Endian::Little { return None; }
            let ([vertices, edges, faces, corners], custom_normals) =
                self.doc.eval_cache.validated_cage_counts(mesh)?;
            let columns = [vertices, edges, if faces == 0 { 0 } else { faces + 1 }, corners];
            Some((PolygonCounts { columns, triangles: Some(corners - 2 * faces) }, custom_normals))
        };
        if let Some((read, _)) = self.doc.lazy.viewport_modifiers.get().and_then(Option::as_ref)
            .and_then(|reads| reads.get(&object.old()))
        {
            let cage = &read.mesh;
            // Leave snapshots with an implicit edge domain to the lazy edge
            // reader, which computes the edge count from the evaluated cage.
            if cage.corner_edges.is_empty() && !cage.corner_verts.is_empty() {
                return Ok(None);
            }
            return Ok(Some(PolygonCounts {
                columns: [cage.positions.len(), cage.edges.len(), cage.face_offsets.len(), cage.corner_verts.len()],
                triangles: None,
            }));
        }
        let authored = undeformed_mesh(value, mesh);
        if authored {
            if let Some((counts, _)) = from_packed(mesh) {
                return Ok(Some(counts));
            }
            if let Some((_, columns)) = self.object_authored_polygon_columns(object, true)? {
                return Ok(Some(PolygonCounts { columns: columns.lengths(), triangles: None }));
            }
        }
        let file = self.doc.sampled_blend()?;
        let Some(value) = file.get(object.old()).filter(|&value| blend_bridge::polygon_count_stack(value))
        else { return Ok(None); };
        let Some(mesh) = value.follow("data").filter(|m| m.ty() == "Mesh")
        else { return Ok(None); };
        let counts = if let Some((counts, custom_normals)) = from_packed(mesh) {
            if custom_normals && mesh.ptr("key") != 0
                && !blend_bridge::shapes::count_preserving(mesh, counts.columns[0])
            {
                // The packed proof covers the fan topology; the shape
                // coefficients must not introduce a coordinate diagnostic.
                return Ok(None);
            }
            counts
        } else {
            // Reject unusual attributes or legacy cages whenever the regular
            // reader would need to rebuild their edge domain or diagnose them.
            let Ok(cage) = self.doc.eval_cache.authored_cage(file, mesh.old()) else { return Ok(None); };
            if (cage.custom_normals.is_some() && mesh.ptr("key") != 0)
                || (cage.edges.is_empty() && !cage.corner_verts.is_empty())
                || cage.corner_edges.len() != cage.corner_verts.len()
            {
                return Ok(None);
            }
            let columns = [cage.positions.len(), cage.edges.len(), cage.face_offsets.len(), cage.corner_verts.len()];
            let triangles = (cage.face_offsets.first() == Some(&0)
                && cage.face_offsets.last().is_some_and(|&end| end as usize == columns[3])
                && cage.face_offsets.windows(2).all(|p| p[1].checked_sub(p[0]).is_some_and(|n| n >= 3)))
                .then(|| columns[3] - 2 * cage.face_count());
            PolygonCounts { columns, triangles }
        };
        // Both the generated-skin and fallback cage charges fit, even if the
        // deform itself is unsupported (which then only adds a diagnostic).
        let keys = mesh.follow("key").map_or(0, |k| k.int("totkey"));
        let [vertices, _, _, corners] = counts.columns;
        let base = vertices.max(corners);
        let cost = vertices.saturating_mul(keys.max(0) as usize + 1).max(corners);
        Ok((base.saturating_mul(2).saturating_add(cost) <= 64_000_000).then_some(counts))
    }

    pub fn has_viewport_polygon_overrides(&self) -> bool {
        self.doc.lazy.viewport_modifiers.get().is_some_and(Option::is_some)
    }

    /// Exact counts for ordinary evaluated objects, gathered on first bulk use.
    /// Deformation, invalid IDs and unusual cages stay on the scalar reader.
    pub fn prevalidate_polygon_count_columns(&self) -> HashMap<Handle, PolygonCounts> {
        let file = self.document();
        let evaluated = self.doc.lazy.viewport_modifiers.get().and_then(Option::as_ref);
        if file.header().endian != ba_blend::Endian::Little {
            return HashMap::new();
        }
        self.doc.eval_cache.prevalidate_cage_counts(file, |count| {
            file.ids("OB").filter_map(|object| {
                let key = Key::id(object.old());
                let generation = self.doc.lifetimes.known_id(key.old)?;
                if object.ty() != "Object" || object.int("type") != 1
                    || evaluated.is_some_and(|reads| reads.contains_key(&key.old))
                {
                    return None;
                }
                let mesh = object.follow("data").filter(|&mesh| mesh.ty() == "Mesh" && undeformed_mesh(object, mesh))?;
                let [vertices, edges, faces, corners] = count(mesh.old())?;
                let columns = [vertices, edges, if faces == 0 { 0 } else { faces + 1 }, corners];
                Some((Handle { key, generation, row: None }, PolygonCounts {
                    columns,
                    triangles: Some(corners - 2 * faces),
                }))
            }).collect()
        })
    }

    /// The full snapshot's undeformed fallback can represent atypical cages
    /// that fail the packed proof. Count that same cage without installing
    /// columns or callbacks; any failure still goes through the snapshot.
    pub fn object_authored_cage_count_columns(&self, object: Handle) -> Option<PolygonCounts> {
        let value = self.value(object).ok()?;
        if value.int("type") != 1 || self.doc.lazy.viewport_modifiers.get().and_then(Option::as_ref)
            .is_some_and(|reads| reads.contains_key(&object.old()))
        {
            return None;
        }
        let mesh = value.follow("data").filter(|&mesh| mesh.ty() == "Mesh" && undeformed_mesh(value, mesh))?;
        let mesh_handle = self.handle(Key::id(mesh.old())).ok()?;
        if self.kind(mesh_handle).ok()? != super::Kind::Mesh {
            return None;
        }
        let cage = self.doc.eval_cache.authored_cage(self.document(), mesh.old()).ok()?;
        let edges = if cage.corner_edges.is_empty() && !cage.corner_verts.is_empty() {
            blend_bridge::cage_edge_columns(&cage).edges.len()
        } else {
            cage.edges.len()
        };
        Some(PolygonCounts {
            columns: [cage.positions.len(), edges, cage.face_offsets.len(), cage.corner_verts.len()],
            triangles: None,
        })
    }

    /// Borrow validated authored streams when this object needs no deformed cage.
    pub fn object_authored_mesh_columns(
        &self, object: Handle, evaluated: bool,
    ) -> Result<Option<(ba_blend::Value<'_>, super::AuthoredMeshColumns)>> {
        let column_base = self.doc.mesh_rows.as_ref().map_or(self.doc.plan_rev, |edits| edits.base_plan_rev());
        Ok(self.object_authored_polygon_columns(object, evaluated)?.map(|(mesh, columns)| {
            (mesh, columns.with_normal_topology(|| self.doc.eval_cache.authored_normal_topology(
                &self.doc.file, column_base, mesh.old(),
            )))
        }))
    }

    /// Borrow the source columns without building adjacency for smooth vertex normals.
    pub fn object_authored_polygon_columns(
        &self, object: Handle, evaluated: bool,
    ) -> Result<Option<(ba_blend::Value<'_>, super::AuthoredMeshColumns)>> {
        let value = self.value(object)?;
        let Some(mesh) = value.follow("data").filter(|mesh| {
            value.int("type") == 1 && mesh.ty() == "Mesh" && (!evaluated || undeformed_mesh(value, *mesh))
        }) else {
            return Ok(None);
        };
        if self.has_deferred_eval() && self.doc.lazy.flushed.get().is_none()
            && !(evaluated && self.doc.lazy.cold_validated.get().is_some()
                && self.transaction_pending_link.is_none() && self.doc.stacks.is_empty()
                && value.ptr("modifiers.first") == 0 && self.doc.eval_cache.validated_plain_cage(mesh))
            && !self.can_defer_graph_render()
        {
            // The eager reader still diagnoses any invalid, unvalidated edit.
            return Ok(None);
        }
        Ok(super::AuthoredMeshColumns::new(mesh).map(|columns| (mesh, columns)))
    }

    pub(super) fn vertex_parent_transform(
        &self, child: ba_blend::Value<'_>, parent: Handle, world: glam::Mat4,
    ) -> Result<Option<glam::Mat4>> {
        let mesh = if self.value(parent)?.int("type") == 1 {
            self.object_polygon_columns(parent, true, &mut Vec::new(), None)?
        } else {
            None
        };
        Ok(blend_bridge::vertex_parent_world_read(child, world, mesh.as_ref().map(|read| read.mesh.as_ref())))
    }

    /// Use the graph's already evaluated, topology-preserving armature stream.
    /// Other modifiers, different viewport settings, and file-dependent inputs
    /// must go through the polygon evaluator instead.
    pub fn object_skin_snapshot(
        &self, object: Handle,
    ) -> Result<Option<(Arc<Snapshot>, Id)>> {
        if self.doc.dirty && self.doc.lazy.flushed.get().is_none() {
            return Ok(None);
        }
        let value = self.value(object)?;
        if value.int("type") != 1 || value.ptr("id.lib") != 0 {
            return Ok(None);
        }
        let mut modifiers = value.list("modifiers").filter(|m| m.int("modifier.mode") & 3 != 0);
        let Some(armature) = modifiers.next() else { return Ok(None); };
        if armature.ty() != "ArmatureModifierData" || armature.int("modifier.mode") & 3 != 3
            || armature.ptr("object") == 0 || modifiers.next().is_some()
        {
            return Ok(None);
        }
        let file = self.document();
        if *self.doc.lazy.polygon_path_dependent.get_or_init(|| blend_bridge::polygon_path_dependent(file))
            || file.ids("OB").any(|ob| ob.list("modifiers").any(|m| {
                let mode = m.int("modifier.mode") & 3;
                matches!(mode, 1 | 2) || (mode == 3 && match m.ty() {
                    "SubsurfModifierData" => m.int("levels") != m.int("renderLevels"),
                    "MultiresModifierData" => m.int("lvl") != m.int("renderlvl"),
                    _ => false,
                })
            }))
        {
            return Ok(None);
        }
        let doc = self.doc.evaluation()?;
        let sidecar = doc.evaluated.as_ref().unwrap_or(&doc.file);
        let Some(entity) = doc.graph.entity(sidecar.object_key(object.old())) else {
            return Ok(None);
        };
        let Some(poly) = sidecar.polygons(entity.geometry) else { return Ok(None); };
        let Some(view) = doc.graph.mesh_view(entity.geometry) else { return Ok(None); };
        let count = value.follow("data").map_or(0, |m| m.int("verts_num"));
        Ok((poly.vertex_count == view.positions.len() && usize::try_from(count) == Ok(poly.vertex_count))
            .then(|| (Arc::clone(&doc.graph), entity.geometry)))
    }

    /// Evaluated Curves point positions and the displacement basis for the authored controls.
    pub fn curves_sculpt_deformation(&self,object:Handle)->Result<Option<(Vec<[f32;3]>,Vec<glam::Mat3>)>> {
        let object=self.value(object)?;
        if object.int("type")!=27 || object.ptr("modifiers.first")==0 {return Ok(None);}
        let dir=self.doc.path.parent().filter(|p|!p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let file=self.document().clone_shared().with_evaluation(ba_blend::scene::InstanceMode::Viewport);
        Ok(blend_bridge::eval::curve_edit_deformation(&file,object.old(),dir)?)
    }

    /// Whether an export can reuse authored mesh samples across frame changes.
    pub fn object_polygon_export_is_static(&self, object: Handle) -> Result<bool> {
        let object = self.value(object)?;
        Ok(!self.doc.has_frame_bindings() && self.doc.stacks.is_empty()
            && object.ptr("id.lib") == 0 && object.ptr("modifiers.first") == 0 && object.ptr("particlesystem.first") == 0
            && object.follow("data").is_some_and(|mesh| {
                mesh.ty() == "Mesh" && mesh.ptr("id.lib") == 0 && mesh.ptr("key") == 0 && mesh.ptr("adt") == 0
            }))
    }

    /// Extract the object-local polygon cage used by Object.to_mesh and conversion.
    pub fn object_polygon_mesh(&self, object: Handle, evaluated: bool, warnings: &mut Vec<String>) -> Result<Option<ba_blend::mesh::Mesh>> {
        self.object_polygon_mesh_and_slots(object, evaluated, warnings, None)
    }

    pub fn object_polygon_mesh_and_slots(
        &self, object: Handle, evaluated: bool, warnings: &mut Vec<String>,
        slots: Option<&mut Vec<Option<Handle>>>,
    ) -> Result<Option<ba_blend::mesh::Mesh>> {
        self.object_polygon_mesh_in(object, evaluated, warnings, slots)
            .map(|read| read.map(PolygonRead::into_mesh))
    }

    pub fn object_polygon_mesh_in(
        &self, object: Handle, evaluated: bool, warnings: &mut Vec<String>,
        slots: Option<&mut Vec<Option<Handle>>>,
    ) -> Result<Option<PolygonRead>> {
        let mut result = self.object_polygon_columns(object, evaluated, warnings, slots)?;
        if let Some(read) = &mut result {
            blend_bridge::complete_polygon_edges(&mut read.mesh);
        }
        Ok(result)
    }

    /// [`Self::object_polygon_mesh_in`] with the modifiers a render applies.
    pub fn object_render_polygon_mesh(
        &self, object: Handle, warnings: &mut Vec<String>,
        slots: Option<&mut Vec<Option<Handle>>>,
    ) -> Result<Option<PolygonRead>> {
        let value = self.value(object)?;
        if value.ty() != "Object" { return Err(ShimError::value("expected an Object")); }
        if value.int("type") != 1 || value.follow("data").is_none_or(|mesh| undeformed_mesh(value, mesh)) {
            return self.object_polygon_mesh_in(object, true, warnings, slots);
        }
        let materialized = self.doc.with_materialized_studio_edits()?;
        let doc = materialized.as_ref().unwrap_or(&self.doc);
        let authored = doc.blend();
        let owners = doc.eval_cache.adt_owners_for_rev(doc.plan_rev);
        let actions = doc.eval_cache.actions_for_rev(doc.plan_rev);
        let actions = actions.as_ref().map(|(a, s)| (a.as_slice(), s.as_ref()));
        let file = compute_channel_patches_blend(authored, owners.as_deref(), Some(&doc.driver_state), actions)?
            .unwrap_or_else(|| authored.clone_shared())
            .with_evaluation(ba_blend::scene::InstanceMode::Render);
        let frame = blend_bridge::PolygonFrame::new(file, &doc.path, self.doc.file.namespace(), actions, None);
        // Cached cages are keyed for the viewport.
        let cache = blend_bridge::EvalCache::default();
        let mut ids = Vec::new();
        let mesh = frame.mesh(object.old(), warnings, slots.is_some().then_some(&mut ids), &cache, false);
        if let Some(slots) = slots {
            slots.extend(ids.into_iter().map(|id| self.handle(Key::id(id)).ok()));
        }
        let data = value.ptr("data");
        Ok(mesh.map(|mut mesh| {
            blend_bridge::complete_polygon_edges(&mut mesh);
            let mut read = PolygonRead::from_mesh(mesh, false);
            if read.source_old != 0 {
                read.source_old = data;
            }
            read
        }))
    }

    pub(super) fn validate_topology_cages(&self, owners: &mut Vec<u64>) -> bool {
        self.validate_cages_and_transforms(owners, &[])
    }

    pub(super) fn validate_cages_and_transforms(&self, owners: &mut Vec<u64>, transforms: &[u64]) -> bool {
        self.validate_cages_and_transforms_impl(owners, transforms, false)
    }

    pub(super) fn validate_cages_and_transforms_impl(
        &self, owners: &mut Vec<u64>, transforms: &[u64], imported: bool,
    ) -> bool {
        if owners.is_empty() && transforms.is_empty() {
            return true;
        }
        owners.sort_unstable();
        owners.dedup();
        let doc = &self.doc;
        let authored = doc.blend();
        // A plain owner has no evaluated inputs other than its authored cage.
        // Validate only that cage instead of decoding the scene for a join.
        owners.retain(|&owner| {
            let Some(raw) = authored.get(owner).filter(|o| o.ty() == "Object"
                && o.int("type") == 1 && o.ptr("modifiers.first") == 0)
            else { return true; };
            let Some(mesh) = raw.follow("data").filter(|m| m.ty() == "Mesh"
                && m.ptr("key") == 0 && m.ptr("adt") == 0)
            else { return true; };
            if blend_bridge::standalone_world_matrix(authored, owner, || true).is_none() {
                return true;
            }
            !doc.eval_cache.authored_cage(authored, mesh.old()).is_ok_and(|cage| {
                blend_bridge::EvalCache::cage_valid_without_lowering(&cage)
            })
        });
        if owners.is_empty() && transforms.is_empty() {
            return true;
        }
        let action_cache = doc.eval_cache.actions_for_rev(doc.plan_rev);
        let actions = action_cache.as_ref().map(|(a, s)| (a.as_slice(), s.as_ref()));
        let Ok(patched) = compute_channel_patches_blend(
            authored, None, Some(&doc.driver_state), actions,
        ) else { return false };
        let programs = patched.is_none().then_some((doc.plan_rev, doc.eval_cache.as_ref()));
        let file = patched.unwrap_or_else(|| authored.clone_shared()).with_evaluation(authored.evaluation());
        let frame = blend_bridge::PolygonFrame::new(file, &doc.path, doc.file.namespace(), actions, programs);
        let mut warnings = Vec::new();
        transforms.iter().all(|&owner| frame.has_finite_transform(owner))
            && owners.iter().all(|&owner| {
                let Some(raw) = authored.get(owner) else { return false };
                if !frame.has_finite_transform(owner) {
                    return false;
                }
                let proven_skin = imported && raw.follow("data").is_some_and(|mesh| {
                    doc.mesh_topology.as_ref().is_some_and(|proof| {
                        proof.import_only && proof.meshes.get(&mesh.old()) == Some(&super::MeshTopologyProof::Typed)
                    }) && frame.validate_imported_skin(owner, mesh, &doc.eval_cache)
                });
                (raw.int("type") == 0 || proven_skin || frame.mesh(owner, &mut warnings, None, &doc.eval_cache, false)
                        .is_some_and(|mesh| blend_bridge::EvalCache::cage_valid_without_lowering(&mesh)))
                    && warnings.is_empty()
            })
    }

    /// Vertex rows of the editable cage; `None` means the authored rows are used.
    pub fn object_edit_cage_positions(&self, object: Handle, authored: &ba_blend::mesh::Mesh) -> Result<Option<Vec<[f32;3]>>> {
        let document=self.document();
        let marked=blend_bridge::last_edit_cage_modifier(document,object.old());
        Ok(blend_bridge::edit_cage(document,object.old(),marked,authored)?)
    }

    /// Read the polygon columns before reconstructing an optional edge domain.
    pub fn object_polygon_columns(
        &self, object: Handle, evaluated: bool, warnings: &mut Vec<String>,
        slots: Option<&mut Vec<Option<Handle>>>,
    ) -> Result<Option<PolygonRead>> {
        self.object_polygon_columns_impl(object, evaluated, warnings, slots, None)
    }

    pub fn object_polygon_columns_batched(
        &self, object: Handle, warnings: &mut Vec<String>, slots: &mut Vec<Option<Handle>>,
        layer: Handle, batch: &mut PolygonReadBatch,
    ) -> Result<Option<PolygonRead>> {
        self.object_polygon_columns_impl(object, true, warnings, Some(slots), Some((layer, batch)))
    }

    fn object_polygon_columns_impl(
        &self, object: Handle, evaluated: bool, warnings: &mut Vec<String>,
        slots: Option<&mut Vec<Option<Handle>>>, batch: Option<(Handle, &mut PolygonReadBatch)>,
    ) -> Result<Option<PolygonRead>> {
        let value = self.value(object)?;
        if value.ty() != "Object" { return Err(ShimError::value("expected an Object")); }
        let ty = value.int("type");
        let data = value.ptr("data");
        match ty {
            1 if evaluated => {
                if let Some((read, materials)) = self.doc.lazy.viewport_modifiers.get()
                    .and_then(Option::as_ref).and_then(|reads| reads.get(&object.old()))
                {
                    if let Some(slots) = slots { slots.clone_from(materials); }
                    return Ok(Some(read.clone()));
                }
                // An undeformed mesh uses its authored cage, including loose edges
                // and repeated corners. Subdivision also leaves isolated points intact.
                if value.follow("data").is_some_and(|mesh| undeformed_mesh(value, mesh)) {
                    if let Some(slots) = slots {
                        *slots = self.object_conversion_materials(object)?;
                    }
                    return Ok(Some(PolygonRead::from_mesh(
                        self.doc.eval_cache.authored_cage(self.document(), data)?, true,
                    )));
                }
                let prepare = |owner: Option<ba_blend::scene::Object>| -> Result<_> {
                    let doc = &self.doc;
                    let sampled = doc.sampled_blend()?;
                    let actions = doc.eval_cache.actions_for_rev(doc.plan_rev);
                    let programs = std::ptr::eq(sampled, doc.blend()).then_some((doc.plan_rev, doc.eval_cache.as_ref()));
                    let file = sampled.clone_shared().with_evaluation(ba_blend::scene::InstanceMode::Viewport);
                    let actions = actions.as_ref().map(|(actions, stacks)| (actions.as_slice(), stacks.as_ref()));
                    Ok(match owner.filter(|_| programs.is_some()) {
                        Some(owner) => blend_bridge::PolygonFrame::with_objects(
                            file, &doc.path, doc.file.namespace(), actions, programs, vec![owner],
                        ),
                        None => blend_bridge::PolygonFrame::new(
                            file, &doc.path, doc.file.namespace(), actions, programs,
                        ),
                    })
                };
                let lazy = &self.doc.lazy;
                let prepared;
                let file = self.document();
                let linked = file.ids("LI").next().is_some();
                let independent = !*lazy.polygon_path_dependent.get_or_init(|| blend_bridge::polygon_path_dependent(file));
                let local = (!linked && lazy.polygon_frame.get().is_none())
                    .then(|| blend_bridge::PolygonFrame::local_owner(file, object.old())).flatten()
                    // The full frame publishes warnings from object animation
                    // even if that object was not the requested geometry.
                    .filter(|_| *lazy.polygon_scope_owner.get_or_init(|| {
                        // Keep the batch path when a second owner needs a frame.
                        (file.objects_with_any_pointer(["adt"]).next().is_none()
                            && file.ids("SC").all(|s| s.ptr("rigidbody_world") == 0))
                            .then_some(object.old())
                    }) == Some(object.old()));
                let scoped = local.is_some();
                let frame = if linked || scoped {
                    // Linked material preparation reads disk. An isolated
                    // local stack does not need any unrelated objects.
                    prepared = prepare(local)?;
                    &prepared
                } else if let Some(frame) = lazy.polygon_frame.get() {
                    frame
                } else {
                    let frame = prepare(None)?;
                    lazy.polygon_frame.get_or_init(|| frame)
                };
                let mut ids = Vec::new();
                let mesh = if let Some((layer, batch)) = batch.filter(|_| slots.is_some()
                    && (independent || frame.local_for_batch(object.old())))
                {
                    let (mesh, added, materials) = batch.read(self, layer, frame, object, independent);
                    warnings.extend(added);
                    ids = materials;
                    mesh
                } else {
                    frame.mesh(object.old(), warnings, slots.is_some().then_some(&mut ids), &self.doc.eval_cache, independent)
                };
                if let Some(slots) = slots {
                    slots.extend(ids.into_iter().map(|id| self.handle(Key::id(id)).ok()));
                }
                Ok(mesh.map(|mesh| {
                    let mut read = PolygonRead::from_mesh(mesh, false);
                    if read.source_old != 0 && read.source_old != data {
                        read.source_old = data;
                        if !read.mesh.name.is_empty() {
                            read.source_name = value.follow("data").map(|source| source.id_name().to_owned());
                        }
                    }
                    read
                }))
            }
            1 => {
                if let Some(slots) = slots {
                    *slots = self.object_conversion_materials(object)?;
                }
                let mesh = if value.follow("data").is_some_and(|mesh| mesh.ty() == "Mesh") {
                    self.doc.eval_cache.authored_cage(self.document(), data)?
                } else {
                    Arc::new(self.mesh_read(object)?)
                };
                Ok(Some(PolygonRead::from_mesh(mesh, true)))
            }
            2..=5 => {
                let surface = (evaluated && ty == 3).then(||self.document().object(object.old()))
                    .flatten().and_then(|object|blend_bridge::evaluated_surface(self.document(),&object));
                if evaluated && surface.is_none() && self.modifiers(object)?.iter().any(|m| self.value(*m).is_ok_and(|v| v.int("mode") & 1 != 0)) {
                    warnings.push(format!("{}: converting the legacy geometry without its modifiers",value.id_name()));
                }
                let mesh = surface.or_else(||blend_bridge::conversion_mesh(self.document(),
                    if ty==4 {object.old()}else{data},ty,self.doc.path.parent()));
                if let Some(slots) = slots
                    && (!matches!(ty, 2 | 3) || mesh.as_ref().is_some_and(|m| m.face_count() != 0))
                {
                    *slots = self.object_conversion_materials(object)?;
                }
                Ok(mesh.map(|mesh| PolygonRead::from_mesh(Arc::new(mesh), false)))
            }
            _ => Ok(None),
        }
    }

    pub fn object_conversion_materials(&self, object: Handle) -> Result<Vec<Option<Handle>>> {
        let Some(data) = self.value(object)?.follow("data") else { return Ok(Vec::new()); };
        if data.ty()=="Mesh" {
            return self.material_slots(self.handle(Key::id(data.old()))?);
        }
        let count = data.int("totcol").max(0) as usize;
        let mut materials: Vec<_> = data.pointers("mat").take(count)
            .map(|address| self.handle(Key::id(address)).ok()).collect();
        materials.resize(count,None);
        Ok(materials)
    }

    /// A type-changing data assignment for object conversion; Object.type remains read-only in RNA.
    pub fn object_replace_geometry(&mut self, object: Handle, data: Handle) -> Result<()> {
        let ty=match self.value(data)?.ty() {
            "Mesh" => 1,
            "Curve" => 2,
            "Curves" => 27,
            "PointCloud" => 28,
            "GreasePencil" => 30,
            _ => return Err(ShimError::value("unsupported converted geometry type")),
        };
        self.writable(object)?;
        if self.value(object)?.ty()!="Object" { return Err(ShimError::value("expected an Object")); }
        self.transaction(|e| e.defer_evaluation(|e| {
            if e.value(object)?.int("type")!=ty {
                e.edit(|edit| edit.int(object.key,"type",ty))?;
            }
            e.set_ptr(object,"data",Some(data))
        }))
    }

    pub fn object_copy_linked(&mut self, source: Handle) -> Result<Handle> {
        let linked = self.object_collections(source)?;
        let copy = self.copy_id(source)?;
        let v = self.value(copy)?;
        let data = v.ptr("data");
        let mut references: Vec<_> = v.pointers("mat").zip(v.data("matbits").unwrap_or_default())
            .filter_map(|(id,&bit)| (id!=0 && bit!=0).then_some(id)).collect();
        if data!=0 { references.push(data); }
        if !references.is_empty() {
            self.edit(|edit| {
                for address in references {
                    let key=Key::id(address);
                    let count=edit.value(key)?.int("id.us");
                    edit.int(key,"id.us",count+1)?;
                }
                Ok(())
            })?;
        }
        for coll in linked { self.link_object(coll,copy)?; }
        Ok(copy)
    }

    /// Evaluate a mesh object's active modifier stack and return its evaluated
    /// polygon mesh (preserving quads/ngons and attributes before triangulation).
    /// Evaluate world matrices for `targets` at each frame in `frames` directly
    /// from the document's animation channels, drivers, parent chains,
    /// constraints, and referenced armature poses — without flushing the
    /// document, building a BSG1 snapshot, or evaluating unrelated actors.
    pub fn sample_world_matrices(
        &self,
        targets: &[super::Handle],
        frames: &[f32],
    ) -> Result<Vec<Option<Vec<glam::Mat4>>>> {
        let mut olds = Vec::with_capacity(targets.len());
        for &handle in targets {
            let value = self.value(handle)?;
            if value.ty() != "Object" {
                return Err(ShimError::invalid("expected an Object"));
            }
            olds.push(handle.old());
        }
        let dir = self
            .doc
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Ok(blend_bridge::sample_object_world_matrices(
            self.document(),
            dir,
            &olds,
            frames,
        ))
    }

    pub fn evaluated_polygon_mesh(
        &self,
        object: super::Handle,
        warnings: &mut Vec<String>,
    ) -> Result<Option<ba_blend::mesh::Mesh>> {
        let value = self.value(object)?;
        if value.ty() != "Object" || value.int("type") != 1 {
            return Err(ShimError::invalid("expected a mesh object"));
        }
        self.object_polygon_mesh_and_slots(object, true, warnings, None)
    }

    /// Sample at a frame without changing the scene or publishing an evaluated snapshot.
    pub fn evaluated_polygon_mesh_at(
        &self,
        object: super::Handle,
        frame: f32,
        warnings: &mut Vec<String>,
    ) -> Result<Option<ba_blend::mesh::Mesh>> {
        if !frame.is_finite() {
            return Err(ShimError::value("non-finite mesh evaluation frame"));
        }
        let value = self.value(object)?;
        if value.ty() != "Object" || value.int("type") != 1 {
            return Err(ShimError::invalid("expected a mesh object"));
        }
        let dir = self.doc.path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        match blend_bridge::evaluate_polygon_mesh_at(
            self.document(), dir, object.old(), Some(frame), warnings,
        ) {
            Ok(mesh) => Ok(Some(mesh)),
            Err(error) => {
                warnings.push(format!("{error:#}"));
                Ok(None)
            }
        }
    }

    /// Batch-sample shape-keyed local vertex positions for a modifier-free mesh
    /// object across `frames`, avoiding per-frame full-scene rig evaluation.
    pub fn sample_shape_key_positions(
        &self,
        object: super::Handle,
        frames: &[f32],
    ) -> Result<Option<Vec<Vec<[f32; 3]>>>> {
        let value = self.value(object)?;
        if value.ty() != "Object" || value.int("type") != 1 {
            return Err(ShimError::invalid("expected a mesh object"));
        }
        Ok(blend_bridge::sample_shape_key_positions(self.document(), object.old(), frames).ok())
    }

    /// [`Self::evaluated_polygon_mesh`], or the reason why its modifiers leave none.
    pub fn require_polygon_mesh(&self, object: super::Handle) -> Result<ba_blend::mesh::Mesh> {
        let mut warnings = Vec::new();
        self.evaluated_polygon_mesh(object, &mut warnings)?.ok_or_else(|| {
            if warnings.is_empty() {
                ShimError::invalid("the modifiers leave no polygon mesh")
            } else {
                ShimError::invalid(warnings.join("; "))
            }
        })
    }
}

/// Read every evaluated mesh entity in stable snapshot order.
pub fn evaluated_meshes(snapshot: &Snapshot) -> Result<Vec<EvaluatedMesh>> {
    (|| -> anyhow::Result<Vec<EvaluatedMesh>> {
        let mut out = Vec::new();
        for entity in crate::scene::entities(snapshot) {
            if entity.geometry != [0; 16] && snapshot.mesh(entity.geometry).is_some() {
                out.push(evaluated_mesh_inner(snapshot, entity.id)?);
            }
        }
        Ok(out)
    })()
    .map_err(ShimError::from)
}

/// Read one evaluated mesh by object name.
pub fn evaluated_mesh_named(snapshot: &Snapshot, name: &str) -> Result<EvaluatedMesh> {
    let entity = crate::scene::entities(snapshot)
        .find(|entity| snapshot_name(snapshot, entity.name) == name)
        .ok_or_else(|| ShimError::missing(format!("mesh object {name:?}")))?
        .id;
    evaluated_mesh(snapshot, entity)
}

/// Geometry-node modifier stack input for one pinned BSG1 entity. This is
/// the typed bridge to [`crate::geonodes_bridge::evaluate_stack`].
pub fn evaluate_mesh_stack(
    snapshot: &Snapshot,
    entity: Id,
    engine: &Engine,
    stack: &[Modifier],
) -> Result<Snapshot> {
    (|| -> anyhow::Result<Snapshot> {
        let base = snapshot.revision();
        let store = crate::SceneStore::new(snapshot.clone());
        let receipt = crate::geonodes_bridge::evaluate_stack(&store, base, entity, engine, stack)?;
        Ok((*store
            .pin(receipt.revision)
            .ok_or_else(|| anyhow!("missing graph revision"))?)
        .clone())
    })()
    .map_err(ShimError::from)
}

/// Geometry-node graph evaluation on one pinned entity.
pub fn evaluate_mesh_graph<F>(
    snapshot: &Snapshot,
    entity: Id,
    engine: &Engine,
    build: F,
) -> Result<Snapshot>
where
    F: FnOnce(ba_geonodes_gpu::Mesh) -> NodeGraph,
{
    (|| -> anyhow::Result<Snapshot> {
        let base = snapshot.revision();
        let store = crate::SceneStore::new(snapshot.clone());
        let receipt = crate::geonodes_bridge::evaluate_graph(&store, base, entity, engine, build)?;
        Ok((*store
            .pin(receipt.revision)
            .ok_or_else(|| anyhow!("missing graph revision"))?)
        .clone())
    })()
    .map_err(ShimError::from)
}

/// Fallible graph construction for resident batch inputs.
pub fn try_evaluate_mesh_graph<F>(
    snapshot: &Snapshot,
    entity: Id,
    engine: &Engine,
    build: F,
) -> Result<Snapshot>
where
    F: FnOnce(ba_geonodes_gpu::Mesh) -> anyhow::Result<NodeGraph>,
{
    (|| -> anyhow::Result<Snapshot> {
        let base = snapshot.revision();
        let store = crate::SceneStore::new(snapshot.clone());
        let receipt =
            crate::geonodes_bridge::try_evaluate_graph(&store, base, entity, engine, build)?;
        Ok((*store
            .pin(receipt.revision)
            .ok_or_else(|| anyhow!("missing graph revision"))?)
        .clone())
    })()
    .map_err(ShimError::from)
}

/// Triangle mesh passed to an external GPU stack evaluator.
///
/// This mirrors the input of `ba-eval-gpu::evaluate` without adding that
/// crate as a `ba-core` dependency. Hosts can adapt their
/// `ba_eval_gpu::Mesh` to this type and the result back through
/// [`GpuMeshOutput::to_bsg`].
#[derive(Clone, Debug, PartialEq)]
pub struct GpuMesh {
    pub positions: Vec<[f32; 3]>,
    pub faces: Vec<Vec<u32>>,
    pub edges: Vec<[u32; 2]>,
}

impl GpuMesh {
    /// Extract the triangle domain. Seam splits are kept as vertices, so
    /// corner UVs and normals survive when the stack preserves topology.
    pub fn from_bsg(mesh: &BsgMesh) -> Result<Self> {
        (|| -> anyhow::Result<Self> {
            ensure!(
                !mesh.positions.is_empty(),
                "evaluated mesh has no vertices for GPU stack"
            );
            ensure!(
                mesh.positions
                    .iter()
                    .flatten()
                    .all(|value| value.is_finite()),
                "non-finite mesh position"
            );
            let count = mesh.positions.len();
            let mut edges = BTreeSet::new();
            let mut faces = Vec::with_capacity(mesh.indices.len());
            for triangle in &mesh.indices {
                for &index in triangle {
                    ensure!(
                        (index as usize) < count,
                        "mesh index out of range for GPU stack"
                    );
                }
                let [a, b, c] = *triangle;
                ensure!(
                    a != b && b != c && c != a,
                    "degenerate triangle for GPU stack"
                );
                edges.insert((a.min(b), a.max(b)));
                edges.insert((b.min(c), b.max(c)));
                edges.insert((c.min(a), c.max(a)));
                faces.push(vec![a, b, c]);
            }
            Ok(Self {
                positions: mesh.positions.to_vec(),
                faces,
                edges: edges.into_iter().map(|(a, b)| [a, b]).collect(),
            })
        })()
        .map_err(ShimError::from)
    }
}

/// Output of an external GPU stack evaluator (for example `ba-eval-gpu`).
#[derive(Clone, Debug, PartialEq)]
pub struct GpuMeshOutput {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub faces: Vec<Vec<u32>>,
    pub adapter: String,
}

impl GpuMeshOutput {
    /// Convert the result back into a BSG1 mesh. Corner attributes and
    /// material assignment are preserved only when topology is unchanged;
    /// a changed topology receives fresh triangle flags/material zero.
    pub fn to_bsg(&self, source: &BsgMesh) -> Result<BsgMesh> {
        (|| -> anyhow::Result<BsgMesh> {
            let count = self.positions.len();
            ensure!(count > 0, "evaluated mesh has no vertices");
            ensure!(
                self.positions
                    .iter()
                    .flatten()
                    .all(|value| value.is_finite()),
                "non-finite evaluated mesh position"
            );
            let mut indices = Vec::new();
            for face in &self.faces {
                ensure!(
                    face.len() >= 3,
                    "evaluated face has fewer than three vertices"
                );
                for &index in face {
                    ensure!(
                        (index as usize) < count,
                        "evaluated mesh index out of range"
                    );
                }
                for pair in face[1..].windows(2) {
                    let tri = [face[0], pair[0], pair[1]];
                    if tri[0] != tri[1] && tri[1] != tri[2] && tri[0] != tri[2] {
                        indices.push(tri);
                    }
                }
            }
            let (normals, corner_normals) = if self.normals.is_empty() {
                (Vec::new(), false)
            } else if self.normals.len() == count {
                ensure!(
                    self.normals.iter().flatten().all(|value| value.is_finite()),
                    "non-finite evaluated mesh normal"
                );
                (self.normals.clone(), false)
            } else if self.normals.len() == indices.len() * 3 {
                ensure!(
                    self.normals.iter().flatten().all(|value| value.is_finite()),
                    "non-finite evaluated mesh normal"
                );
                (self.normals.clone(), true)
            } else {
                bail!(
                    "evaluated normal count {} matches neither vertices {count} nor corners {}",
                    self.normals.len(),
                    indices.len() * 3
                );
            };
            let same_topology = indices == source.indices && count == source.positions.len();
            let (uv, tri_material, tri_flags, attrs, author_topology, deform) = if same_topology {
                (
                    source.uv.clone(),
                    source.tri_material.clone(),
                    source.tri_flags.clone(),
                    source.attrs.clone(),
                    source.author_topology,
                    source.deform,
                )
            } else {
                let triangles = indices.len();
                (
                    // A textured slot requires a UV stream. The bridge has
                    // already supplied one on the source where that applies.
                    vec![
                        [0.; 2];
                        if source.uv.is_empty() {
                            0
                        } else {
                            triangles * 3
                        }
                    ].into(),
                    vec![0; triangles].into(),
                    vec![0; triangles].into(),
                    Vec::new(),
                    NULL,
                    NULL,
                )
            };
            Ok(BsgMesh {
                positions: self.positions.clone().into(),
                indices: indices.into(),
                normals: normals.into(),
                corner_normals,
                uv,
                tri_material,
                tri_flags,
                attrs,
                slots: source.slots.clone(),
                author_topology,
                deform,
            })
        })()
        .map_err(ShimError::from)
    }
}

/// Adapter for hosts using `ba-eval-gpu`. The
/// closure blanket below also lets tests and callers pass a local evaluator
/// without defining a named type.
pub trait GpuStackEvaluator {
    fn evaluate(&self, mesh: &GpuMesh, frame: i32) -> Result<GpuMeshOutput>;
}

impl<F> GpuStackEvaluator for F
where
    F: Fn(&GpuMesh, i32) -> Result<GpuMeshOutput>,
{
    fn evaluate(&self, mesh: &GpuMesh, frame: i32) -> Result<GpuMeshOutput> {
        self(mesh, frame)
    }
}

/// Evaluate one entity through an external GPU stack hook (for example the
/// `ba_eval_gpu` modifier stack used by spatial/bake commands) and publish a
/// derived snapshot. The input snapshot is not modified.
pub fn evaluate_mesh_with_hook(
    snapshot: &Snapshot,
    entity: Id,
    hook: &dyn GpuStackEvaluator,
    frame: i32,
) -> Result<Snapshot> {
    (|| -> anyhow::Result<Snapshot> {
        let base = snapshot.revision();
        let store = crate::SceneStore::new(snapshot.clone());
        let mut scene = crate::scene::rebuild(snapshot)?;
        let (geometry_id, original) = {
            let record = scene
                .entities
                .get(&entity)
                .ok_or_else(|| anyhow!("missing entity for GPU stack"))?;
            ensure!(record.geometry != [0; 16], "entity has no mesh geometry");
            let mesh = scene
                .meshes
                .get(&record.geometry)
                .cloned()
                .ok_or_else(|| anyhow!("missing mesh geometry"))?;
            (record.geometry, mesh)
        };
        let input = GpuMesh::from_bsg(&original)?;
        let output = hook.evaluate(&input, frame).map_err(anyhow::Error::from)?;
        let mut evaluated = output.to_bsg(&original)?;
        ensure!(
            output.faces.is_empty() || !evaluated.indices.is_empty(),
            "evaluated mesh has only degenerate faces"
        );
        // The worker requires a UV stream for every textured slot, whether
        // the mesh binds the material or an entity overrides it.
        let overrides: Vec<Id> = scene
            .entities
            .values()
            .filter(|user| user.geometry == geometry_id)
            .filter_map(|user| scene.resources.bytes(user.override_slots))
            .flat_map(|ids| ids.as_chunks::<16>().0.iter().copied())
            .collect();
        if evaluated.uv.is_empty()
            && evaluated.slots.iter().chain(&overrides).any(|slot| {
                scene.materials.get(slot).is_some_and(|material| {
                    material
                        .nodes
                        .values()
                        .any(|n| matches!(n.ty, "image_texture" | "normal_map"))
                        || material.links.iter().any(|link| link.out == "UV")
                })
            })
        {
            evaluated.uv.resize(evaluated.indices.len() * 3, [0.; 2]);
        }
        let shared = scene
            .entities
            .values()
            .any(|candidate| candidate.id != entity && candidate.geometry == geometry_id);
        if shared {
            let new_id = derived_id(&scene, base, entity, geometry_id, b"gpu-stack")?;
            scene.meshes.insert(new_id, evaluated);
            if let Some(record) = scene.entities.get_mut(&entity) {
                record.geometry = new_id;
            }
        } else {
            scene.meshes.insert(geometry_id, evaluated);
        }
        let next = scene.build()?;
        let receipt = store.publish(base, "dom.gpu.eval", next)?;
        Ok((*store
            .pin(receipt.revision)
            .ok_or_else(|| anyhow!("missing graph revision"))?)
        .clone())
    })()
    .map_err(ShimError::from)
}

fn scene_uses_id(scene: &Scene, id: Id) -> bool {
    scene.entities.contains_key(&id)
        || scene.meshes.contains_key(&id)
        || scene.materials.contains_key(&id)
        || scene.cameras.contains_key(&id)
        || scene.lights.contains_key(&id)
        || scene.cameras.values().any(|camera| camera.entity == id)
        || scene.lights.values().any(|light| light.entity == id)
        || scene.assets.0.contains_key(&id)
}

fn derived_id(
    scene: &Scene,
    base: u64,
    entity: Id,
    geometry: Id,
    tag: &[u8],
) -> anyhow::Result<Id> {
    for attempt in 0u64..1024 {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"ba-core/dom/eval/v1\0");
        hasher.update(tag);
        hasher.update(&base.to_le_bytes());
        hasher.update(&entity);
        hasher.update(&geometry);
        hasher.update(&attempt.to_le_bytes());
        let digest = hasher.finalize();
        let mut id = [0u8; 16];
        id.copy_from_slice(&digest.as_bytes()[..16]);
        if id != [0; 16] && !scene_uses_id(scene, id) {
            return Ok(id);
        }
    }
    bail!("unable to allocate a unique derived mesh identifier")
}

/// A private bind-frame evaluation and the vertex groups its stack retained.
pub struct ExportBindGeometry {
    pub scene: Scene,
    pub groups: HashMap<Id, (Vec<String>, Vec<Vec<(u32, f32)>>)>,
    pub warnings: Vec<String>,
}

impl NativeEngine {
    /// Evaluate a private SDNA edit without changing the engine. An armature
    /// modifier is disabled to guarantee its identity deformation at bind.
    /// Keys are set after disconnecting their actions and drivers in the copy.
    pub fn evaluate_export_bind(
        &self,
        disabled_modifiers: &[Handle],
        keys: &[(Handle, Option<usize>)],
        weighted_objects: &[Handle],
    ) -> Result<ExportBindGeometry> {
        let authored = self.document();
        let mut edit = Edit::new(authored);
        for &modifier in disabled_modifiers {
            let mode = self.value(modifier)?.int("modifier.mode");
            // eModifierMode: realtime and render.
            edit.int(modifier.key, "modifier.mode", mode & !3)?;
        }
        for &(key, selected) in keys {
            let value = self.value(key)?;
            edit.ptr(key.key, "adt", 0)?;
            // Absolute keys have no individual values. Stage their position
            // deltas as relative to the basis, without vertex-group masks.
            let absolute_basis = (value.int("type") != 1).then(|| {
                let reference = value.ptr("refkey");
                value.list("block").position(|block| block.old() == reference).unwrap_or(0)
            });
            if absolute_basis.is_some() {
                edit.int(key.key, "type", 1)?;
            }
            for (index, block) in value.list("block").enumerate() {
                let record = Key::data(key.old(), block.old());
                let active = selected == Some(index);
                if let Some(basis) = absolute_basis {
                    edit.int(record, "relative", basis as i64)?;
                    edit.string(record, "vgroup", "")?;
                }
                edit.floats(record, "slidermin", &[0.])?;
                edit.floats(record, "slidermax", &[1.])?;
                edit.floats(record, "curval", &[if active { 1. } else { 0. }])?;
                if active {
                    edit.int(record, "flag", block.int("flag") & !1)?;
                }
            }
        }
        let bytes = edit.finish()?;
        let staged = ba_blend::Blend::parse(&bytes)?.with_evaluation(authored.evaluation());
        let dir = self.doc.path.parent()
            .filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let objects: HashSet<_> = weighted_objects.iter().map(|object| object.old()).collect();
        let (scene, groups, warnings) = blend_bridge::lower_for_export(
            &staged, dir, self.doc.file.namespace(), self.doc.file.document_id(), &objects,
        )?;
        Ok(ExportBindGeometry { scene, groups, warnings })
    }

    /// The authored-key coefficients the evaluator uses at the current frame.
    pub fn evaluated_shape_weights(
        &self,
        keys: &ba_blend::shape::ShapeKeys,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<f32>> {
        let file = self.document();
        let key = file.get(keys.old).ok_or_else(|| ShimError::missing("shape key"))?;
        let frame = self.frame() as f32 + super::scene(file).map_or(0., |s| s.float("r.subframe"));
        blend_bridge::shapes::coefficients(file, key, keys, frame, warnings).map_err(ShimError::from)
    }

    /// Sample the RNA key values themselves, before mute and slider limits are applied.
    pub fn evaluated_shape_key_values(
        &self,
        keys: &ba_blend::shape::ShapeKeys,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<f32>> {
        let file = self.document();
        let key = file.get(keys.old).ok_or_else(|| ShimError::missing("shape key"))?;
        let frame = self.frame() as f32 + self.subframe();
        blend_bridge::shapes::values_at_frame(file, key, keys, frame, warnings, None)
            .map(|(values, _)| values).map_err(ShimError::from)
    }

    /// A private transform-only export sample, when the dependency plan
    /// proves that the authored frame need not be changed.
    pub fn sample_export_transforms(
        &self,
        frames: std::ops::RangeInclusive<i32>,
    ) -> Result<Option<(Vec<HashMap<Id, ba_scene_graph::Affine>>, Vec<String>)>> {
        if !(-1_048_574..=1_048_574).contains(frames.start())
            || !(-1_048_574..=1_048_574).contains(frames.end())
        {
            return Err(ShimError::range("frame outside scene limits"));
        }
        if self.is_dirty() || !self.doc.pending_writes.is_empty()
            || super::frame_data::has_bindings(self.document())
        {
            return Ok(None);
        }
        self.writable(self.active_scene()?)?;
        Ok(self.doc.eval_cache.export_transforms(self.document(), self.doc.plan_rev, frames))
    }

    /// Evaluate the current document at the current frame without publishing
    /// it into the engine's store.
    pub fn evaluate_current(&self) -> Result<Snapshot> {
        Ok((*self.doc.reevaluated()?.graph).clone())
    }

    /// Evaluated mesh for one BSG1 entity in the current snapshot.
    pub fn evaluated_mesh(&self, entity: Id) -> Result<EvaluatedMesh> {
        evaluated_mesh(&self.snapshot(), entity)
    }

    /// All evaluated mesh entities in the current snapshot.
    pub fn evaluated_meshes(&self) -> Result<Vec<EvaluatedMesh>> {
        evaluated_meshes(&self.snapshot())
    }

    /// Whether each non-hidden mesh entity has surface geometry, without copying
    /// its evaluated mesh columns. Repeated names use the last entity in snapshot order.
    pub fn visible_mesh_surfaces(&self) -> std::collections::HashMap<String, bool> {
        let snapshot = self.snapshot();
        let mut surfaces = std::collections::HashMap::new();
        for entity in crate::scene::entities(&snapshot) {
            if entity.geometry == [0; 16] || entity.flags & ba_scene_graph::Entity::AUTHORED_HIDDEN != 0 {
                continue;
            }
            if let Some(mesh) = snapshot.mesh_view(entity.geometry) {
                surfaces.insert(snapshot_name(&snapshot, entity.name), !mesh.indices.is_empty());
            }
        }
        surfaces
    }

    /// Evaluated mesh by Blender object name.
    pub fn evaluated_mesh_named(&self, name: &str) -> Result<EvaluatedMesh> {
        evaluated_mesh_named(&self.snapshot(), name)
    }

    /// Evaluate a `ba-geonodes-gpu` modifier stack on an entity of the
    /// current snapshot and return the derived snapshot.
    pub fn evaluate_mesh_stack(
        &self,
        entity: Id,
        engine: &Engine,
        stack: &[Modifier],
    ) -> Result<Snapshot> {
        evaluate_mesh_stack(&self.snapshot(), entity, engine, stack)
    }

    /// Evaluate a geometry-node graph on an entity of the current snapshot.
    pub fn evaluate_mesh_graph<F>(&self, entity: Id, engine: &Engine, build: F) -> Result<Snapshot>
    where
        F: FnOnce(ba_geonodes_gpu::Mesh) -> NodeGraph,
    {
        evaluate_mesh_graph(&self.snapshot(), entity, engine, build)
    }

    /// Evaluate an entity through an external `ba-eval-gpu` stack hook at the
    /// current frame.
    pub fn evaluate_mesh_with_gpu(
        &self,
        entity: Id,
        hook: &dyn GpuStackEvaluator,
    ) -> Result<Snapshot> {
        evaluate_mesh_with_hook(&self.snapshot(), entity, hook, self.frame())
    }
}

/// Construct a stack adapter in a host which already depends on `ba-eval-gpu`.
/// `stack(frame)` supplies pose-dependent modifiers for the requested frame.
/// The host owns device selection and the memory budget; the DOM publishes
/// the evaluated result atomically with the rest of the frame.
#[macro_export]
macro_rules! native_eval_gpu {
    ($stack:expr, $budget:expr) => {{
        let stack = $stack;
        let budget = $budget;
        move |input: &$crate::dom::eval::GpuMesh,
              frame: i32|
              -> $crate::dom::Result<$crate::dom::eval::GpuMeshOutput> {
            let mesh = ::ba_eval_gpu::Mesh {
                positions: input.positions.clone(),
                faces: input.faces.clone(),
                edges: input.edges.clone(),
            };
            let modifiers = stack(frame);
            let result = ::ba_eval_gpu::evaluate(&mesh, &modifiers, 1, budget)?;
            Ok($crate::dom::eval::GpuMeshOutput {
                positions: result.positions,
                faces: result.faces,
                normals: result.normals,
                adapter: result.adapter,
            })
        }
    }};
}

/// RNA channel to the scalar SDNA slot the bridge reads for this ID, with
/// the property's hard range. A curve or driver may overshoot it; the
/// evaluated value is clamped as RNA does on assignment.
fn channel_field(
    id: ba_blend::Value<'_>,
    path: &str,
    index: i32,
) -> Option<(&'static str, usize, [f32; 2])> {
    const ANY: [f32; 2] = [f32::MIN, f32::MAX];
    const POSITIVE: [f32; 2] = [0., f32::MAX];
    const PI: f32 = std::f32::consts::PI;
    let at = usize::try_from(index.max(0)).ok()?;
    let scalar = |field, range| (at == 0).then_some((field, 0, range));
    match (id.ty(), path) {
        ("Object", "location") => Some(("loc", at, ANY)),
        ("Object", "rotation_euler") => Some(("rot", at, ANY)),
        ("Object", "rotation_quaternion") => Some(("quat", at, ANY)),
        ("Object", "scale") => Some(("size", at, ANY)),
        ("Object", "delta_location") => Some(("dloc", at, ANY)),
        ("Object", "delta_rotation_euler") => Some(("drot", at, ANY)),
        ("Object", "delta_rotation_quaternion") => Some(("dquat", at, ANY)),
        ("Object", "rotation_axis_angle") => {
            if at == 0 {
                Some(("rotAngle", 0, ANY))
            } else if at <= 3 {
                Some(("rotAxis", at - 1, ANY))
            } else {
                None
            }
        }
        ("Object", "delta_scale") => Some(("dscale", at, ANY)),
        ("Camera", "lens") => scalar("lens", [1., f32::MAX]),
        ("Camera", "ortho_scale") => scalar("ortho_scale", [1e-6, f32::MAX]),
        ("Camera", "clip_start") => scalar("clipsta", [1e-6, f32::MAX]),
        ("Camera", "clip_end") => scalar("clipend", [1e-6, f32::MAX]),
        ("Camera", "shift_x") => scalar("shiftx", ANY),
        ("Camera", "shift_y") => scalar("shifty", ANY),
        ("Camera", "sensor_width") => scalar("sensor_x", [1., f32::MAX]),
        ("Camera", "sensor_height") => scalar("sensor_y", [1., f32::MAX]),
        ("Camera", "dof.focus_distance") => scalar("dof.focus_distance", POSITIVE),
        ("Camera", "dof.aperture_fstop") => scalar("dof.aperture_fstop", [1e-4, f32::MAX]),
        ("Camera", "dof.aperture_blades") => scalar("dof.aperture_blades", [0., 16.]),
        ("Camera", "dof.aperture_rotation") => scalar("dof.aperture_rotation", [-PI, PI]),
        ("Camera", "dof.aperture_ratio") => scalar("dof.aperture_ratio", [0.01, f32::MAX]),
        ("Lamp", "energy") => scalar(
            if id.field("energy_new").is_some() {
                "energy_new"
            } else {
                "energy"
            },
            ANY,
        ),
        ("Lamp", "color") => ["r", "g", "b"].get(at).map(|field| (*field, 0, POSITIVE)),
        ("Lamp", "shadow_soft_size") => scalar("radius", POSITIVE),
        ("Lamp", "spot_size") => scalar("spotsize", [1f32.to_radians(), PI]),
        ("Lamp", "spot_blend") => scalar("spotblend", [0., 1.]),
        ("Lamp", "size") => scalar("area_size", [1e-5, f32::MAX]),
        ("Lamp", "size_y") => scalar("area_sizey", [1e-5, f32::MAX]),
        ("Lamp", "angle") => scalar("sun_angle", [0., PI]),
        ("Material", "diffuse_color") => ["r", "g", "b", "a"]
            .get(at)
            .map(|field| (*field, 0, POSITIVE)),
        ("Material", "metallic") => scalar("metallic", [0., 1.]),
        ("Material", "roughness") => scalar("roughness", [0., 1.]),
        ("Material", "specular_intensity") => scalar("spec", [0., 1.]),
        ("World", "color") => ["horr", "horg", "horb"]
            .get(at)
            .map(|field| (*field, 0, POSITIVE)),
        _ => None,
    }
}

fn float_bytes(value: f32, endian: ba_blend::Endian) -> [u8; 4] {
    match endian {
        ba_blend::Endian::Little => value.to_le_bytes(),
        ba_blend::Endian::Big => value.to_be_bytes(),
    }
}

fn int_bytes(value: i32, width: usize, endian: ba_blend::Endian) -> Option<Vec<u8>> {
    Some(match (width, endian) {
        (1, _) => vec![value as u8],
        (2, ba_blend::Endian::Little) => (value as i16).to_le_bytes().to_vec(),
        (2, ba_blend::Endian::Big) => (value as i16).to_be_bytes().to_vec(),
        (4, ba_blend::Endian::Little) => value.to_le_bytes().to_vec(),
        (4, ba_blend::Endian::Big) => value.to_be_bytes().to_vec(),
        _ => return None,
    })
}

/// Resolve an animated `bNodeTree` socket `default_value` channel to the owned
/// SDNA `bNodeSocketValue*` block, byte offset and replacement bytes.
fn node_socket_patch(
    owner_id_old: u64,
    tree: ba_blend::Value<'_>,
    path: &str,
    index: i32,
    value: f32,
    endian: ba_blend::Endian,
) -> Option<(super::Key, usize, Vec<u8>)> {
    if !value.is_finite() || tree.ty() != "bNodeTree" {
        return None;
    }
    let (node_name, is_output, selector) =
        ba_anim::binding::parse_node_socket_default_path(path).ok()??;
    let node = tree.list("nodes").find(|node| {
        let name = node.string("name");
        name == node_name
            || (name.is_empty() && node.string("label") == node_name)
            || node.string("label") == node_name
    })?;
    let list_name = if is_output { "outputs" } else { "inputs" };
    let socket = match selector {
        ba_anim::binding::SocketSelector::Index(i) => node.list(list_name).nth(i)?,
        ba_anim::binding::SocketSelector::Name(ref wanted) => node
            .list(list_name)
            .find(|s| s.string("identifier") == wanted)
            .or_else(|| node.list(list_name).find(|s| s.string("name") == wanted))?,
    };
    let default_val = socket.follow("default_value")?;
    let (slot, bytes) = match default_val.ty() {
        "bNodeSocketValueFloat" if matches!(index, 0 | -1) => {
            let slot = default_val.field("value")?.at(0)?;
            if slot.bytes().len() != 4 {
                return None;
            }
            (slot, float_bytes(value, endian).to_vec())
        }
        "bNodeSocketValueRGBA" if (0..4).contains(&index) => {
            let slot = default_val.field("value")?.at(index as usize)?;
            if slot.bytes().len() != 4 {
                return None;
            }
            (slot, float_bytes(value, endian).to_vec())
        }
        "bNodeSocketValueVector" if (0..3).contains(&index) => {
            let slot = default_val.field("value")?.at(index as usize)?;
            if slot.bytes().len() != 4 {
                return None;
            }
            (slot, float_bytes(value, endian).to_vec())
        }
        "bNodeSocketValueInt" if matches!(index, 0 | -1) => {
            let slot = default_val.field("value")?.at(0)?;
            let bytes = int_bytes(value as i32, slot.bytes().len(), endian)?;
            (slot, bytes)
        }
        "bNodeSocketValueBoolean" if matches!(index, 0 | -1) => {
            let slot = default_val.field("value")?.at(0)?;
            let b = i32::from(value > 1.0 - f32::EPSILON);
            let bytes = int_bytes(b, slot.bytes().len(), endian)?;
            (slot, bytes)
        }
        _ => return None,
    };
    if slot.bytes() == bytes.as_slice() {
        return None;
    }
    Some((
        super::Key::data(owner_id_old, default_val.old()),
        slot.offset(),
        bytes,
    ))
}

/// The bit of an object's visibility flags that RNA property `path` is.
fn visibility_bit(path: &str) -> Option<u8> {
    match path {
        "hide_viewport" => Some(1),
        "hide_render" => Some(1 << 2),
        _ => None,
    }
}

pub(crate) fn is_transform_animation_path(path: &str) -> bool {
    matches!(path.strip_prefix("delta_").unwrap_or(path),
        "location" | "rotation_euler" | "rotation_quaternion" | "rotation_axis_angle" | "rotation_mode" | "scale")
}

pub(crate) fn needs_object_patch(path: &str) -> bool {
    visibility_bit(path).is_some() || path.contains("modifiers[")
}

enum ModifierChannel {
    Field(String),
    NodeInput(String),
}

fn object_modifier_path<'a>(
    mut owner: ba_blend::Value<'a>,
    path: &str,
) -> Option<(ba_blend::Value<'a>, ba_blend::Value<'a>, ModifierChannel)> {
    use super::paths::Step;

    if !path.contains("modifiers[") {
        return None;
    }
    let steps = super::paths::parse_path(path).ok()?;
    let mut steps = steps.as_slice();
    while let [Step::Field(parent), rest @ ..] = steps {
        if parent != "parent" {
            break;
        }
        owner = owner.follow("parent")?;
        steps = rest;
    }
    let [Step::Field(list), Step::Key(name), channel @ ..] = steps else {
        return None;
    };
    if list != "modifiers" {
        return None;
    }
    let modifier = owner.list("modifiers").find(|record| record.string("modifier.name") == name)?;
    let channel = match channel {
        [Step::Field(field)] => ModifierChannel::Field(field.clone()),
        [Step::Field(section), Step::Field(inputs), Step::Field(id) | Step::Key(id), Step::Field(value) | Step::Key(value)]
            if section == "properties" && inputs == "inputs" && value == "value"
                && modifier.ty() == "NodesModifierData" => ModifierChannel::NodeInput(id.clone()),
        _ => return None,
    };
    Some((owner, modifier, channel))
}

fn object_modifier_patch(
    owner: ba_blend::Value<'_>,
    path: &str,
    index: i32,
    value: f32,
    endian: ba_blend::Endian,
) -> Option<(Key, usize, Vec<u8>)> {
    if !value.is_finite() {
        return None;
    }
    let (owner, modifier, channel) = object_modifier_path(owner, path)?;
    let property = match channel {
        ModifierChannel::Field(property) => property,
        ModifierChannel::NodeInput(id) => {
            return modifier_input_patch(owner.old(), modifier, &id, index, value, endian);
        }
    };
    let (slot, value) = super::properties::modifier_animation_field(modifier, &property, index, value)?;
    let bytes = if slot.ty() == "float" && slot.bytes().len() == 4 {
        float_bytes(value, endian).to_vec()
    } else {
        int_bytes(value as i32, slot.bytes().len(), endian)?
    };
    (slot.bytes() != bytes).then(|| (
        Key::data(owner.old(), modifier.old()), slot.offset(), bytes,
    ))
}

/// Objects whose modifier channels are animated by an action or driver on another object.
pub(crate) fn visit_foreign_modifier_targets(
    owner: ba_blend::Value<'_>,
    preloaded: Option<&[ba_blend::rig::Action]>,
    mut visit: impl FnMut(u64),
) {
    if owner.ptr("parent") == 0 {
        return;
    }
    let Some(adt) = owner.follow("adt") else { return; };
    let mut path = |path: &str| {
        if path.starts_with("parent.")
            && let Some((target, _, _)) = object_modifier_path(owner, path)
        {
            visit(target.old());
        }
    };
    if let Some(data) = ba_anim::action::anim_data(owner) {
        let actions = [data.action, data.temporary_action].into_iter().chain(data.strips().map(|strip| strip.action));
        let mut visit_action = |action: &ba_blend::rig::Action| {
            for curve in action.all_fcurves().filter(|curve| curve.flag & (1 << 4) == 0) {
                path(curve.path());
            }
        };
        for id in actions.filter(|&id| id != 0) {
            if let Some(actions) = preloaded {
                if let Ok(i) = actions.binary_search_by_key(&id, |action| action.old) {
                    visit_action(&actions[i]);
                }
            } else if let Some(action) = owner.file().get(id).and_then(ba_blend::rig::action) {
                visit_action(&action);
            }
        }
    }
    for curve in adt.list("drivers").filter(|curve| curve.int("flag") & ((1 << 4) | (1 << 10)) == 0) {
        path(curve.string("rna_path"));
    }
}

impl NativeEngine {
    pub fn has_foreign_modifier_animation(&self) -> bool {
        self.document().ids("OB").any(|owner| {
            let mut found = false;
            visit_foreign_modifier_targets(owner, None, |_| found = true);
            found
        })
    }
}

/// Whether an action can animate an object's visibility or modifier channels.
fn keys_object_patch(
    file: &ba_blend::Blend<'_>,
    action_id: u64,
    preloaded: Option<&[ba_blend::rig::Action]>,
) -> bool {
    if let Some(actions) = preloaded {
        let found = if actions.len() >= 16 {
            actions
                .binary_search_by_key(&action_id, |a| a.old)
                .ok()
                .map(|i| &actions[i])
                .or_else(|| actions.iter().find(|a| a.old == action_id))
        } else {
            actions.iter().find(|a| a.old == action_id)
        };
        return found.is_some_and(|action| {
            action
                .all_fcurves()
                .any(|curve| needs_object_patch(curve.path()))
        });
    }
    file.id_block_meta(action_id).is_some_and(|block| block.code == *b"AC\0\0")
        && file.get(action_id).is_some_and(|action| ba_blend::rig::action_has_path(action, needs_object_patch))
}

/// The object's address, the byte of its visibility flags that holds `bit` and whether to
/// set it, when sampled `value` differs from what is stored.
fn visibility_patch(
    id: ba_blend::Value<'_>,
    bit: u8,
    value: f32,
    endian: ba_blend::Endian,
) -> Option<(u64, usize, u8, bool)> {
    let dna = id.file().dna();
    let record = dna.find(id.ty())?;
    let (flags, pointer) = ["visibility_flag", "restrictflag"]
        .into_iter()
        .find_map(|name| Some((id.field(name)?, dna.field(record, name)?.pointer)))?;
    let low = low_byte(
        flags.offset(),
        flags.bytes().len(),
        pointer,
        id.bytes().len(),
        endian,
    )?;
    let hidden = value.is_finite() && value > 1.0 - f32::EPSILON;
    if (id.bytes()[low] & bit != 0) == hidden {
        return None;
    }
    Some((id.old(), low, bit, hidden))
}

/// The byte that holds the lowest bits of an integer field of `len` bytes at `offset` in a
/// record of `record` bytes. None for a pointer, for a field of no bytes, as a file's schema
/// can declare one, and for a field that does not lie within the record.
/// The address, byte and bit of a boolean field packed into an integer flag,
/// when sampled `value` differs from what is stored.
fn field_bit_patch(
    id: ba_blend::Value<'_>,
    path: &str,
    bit: u8,
    value: f32,
    endian: ba_blend::Endian,
) -> Option<(u64, usize, u8, bool)> {
    let field = id.field(path)?;
    let low = low_byte(
        field.offset(),
        field.bytes().len(),
        false,
        id.bytes().len(),
        endian,
    )?;
    let on = value.is_finite() && value > 1.0 - f32::EPSILON;
    if (id.bytes()[low] & bit != 0) == on {
        return None;
    }
    Some((id.old(), low, bit, on))
}

fn low_byte(
    offset: usize,
    len: usize,
    pointer: bool,
    record: usize,
    endian: ba_blend::Endian,
) -> Option<usize> {
    let last = len.checked_sub(1)?;
    if pointer || offset.checked_add(last)? >= record {
        return None;
    }
    Some(match endian {
        ba_blend::Endian::Little => offset,
        ba_blend::Endian::Big => offset + last,
    })
}

/// Hooks are host-side evaluators, never executable data from the blend.
pub type StackHook = Arc<dyn GpuStackEvaluator + Send + Sync>;

/// Sample animated channels and drivers on the authored stream and return
/// an owned patched `Blend<'static>` sharing the base buffer and parsed indexes/DNA
/// in O(1) via per-block overrides when any channel differs from the authored value.
/// When `adt_owners` / `preloaded_actions` are provided from a verified `DependencyPlan`,
/// only IDs that actually carry `adt` are visited and actions are not re-decoded.
pub(super) fn compute_channel_patches_blend(
    file: &ba_blend::Blend<'static>,
    adt_owners: Option<&[([u8; 2], u64)]>,
    driver_state: Option<&super::drivers::DriverState>,
    preloaded_actions: Option<(&[ba_blend::rig::Action], &ba_anim::fmodifier::Stacks)>,
) -> Result<Option<ba_blend::Blend<'static>>> {
    let Some((flags, patches)) = collect_channel_patches(file, adt_owners, driver_state, preloaded_actions) else {
        return Ok(None);
    };
    let mut block_patches: std::collections::HashMap<usize, Vec<u8>> =
        std::collections::HashMap::new();
    for (old, offset, bit, hidden) in flags {
        let block = file
            .block(old)
            .ok_or_else(|| ShimError::missing("missing visibility block"))?;
        if offset >= block.len {
            return Err(ShimError::range("visibility flags outside the object"));
        }
        let buf = block_patches
            .entry(block.start)
            .or_insert_with(|| file.payload(block).to_vec());
        let byte = buf
            .get_mut(offset)
            .ok_or_else(|| ShimError::range("visibility flags outside blend"))?;
        *byte = if hidden { *byte | bit } else { *byte & !bit };
    }
    for (key, offset, patch_bytes) in patches {
        let block = if key.is_data() {
            file.get(key.owner)
                .and_then(|owner| owner.block(key.old()))
                .ok_or_else(|| ShimError::missing("missing channel patch data block"))?
        } else {
            file.block(key.old())
                .ok_or_else(|| ShimError::missing("missing channel patch block"))?
        };
        let end = offset
            .checked_add(patch_bytes.len())
            .filter(|&e| e <= block.len)
            .ok_or_else(|| ShimError::range("channel patch outside block"))?;
        let buf = block_patches
            .entry(block.start)
            .or_insert_with(|| file.payload(block).to_vec());
        buf[offset..end].copy_from_slice(&patch_bytes);
    }
    Ok(Some(file.with_block_overrides(block_patches)?))
}

type ChannelPatchSet = (Vec<(u64, usize, u8, bool)>, Vec<(super::Key, usize, Vec<u8>)>);

fn modifier_input_patch(
    owner: u64,
    modifier: ba_blend::Value<'_>,
    id: &str,
    index: i32,
    value: f32,
    endian: ba_blend::Endian,
) -> Option<(Key, usize, Vec<u8>)> {
    use super::nested::geometry::modifier::{group_input, member};
    let prop = member(group_input(modifier, id)?, "value")?;
    let encode_f64 = |value: f64| match endian {
        ba_blend::Endian::Little => value.to_le_bytes().to_vec(),
        ba_blend::Endian::Big => {
            let b = value.to_be_bytes();
            [&b[4..], &b[..4]].concat()
        }
    };
    let tag = prop.int("type");
    let (key, offset, bytes) = if tag == 5 {
        let index = usize::try_from(index).ok()?;
        if index >= prop.int("len") as usize { return None; }
        let (width, bytes) = match prop.int("subtype") {
            2 => (4, float_bytes(value, endian).to_vec()),
            8 => (8, match endian {
                ba_blend::Endian::Little => f64::from(value).to_le_bytes().to_vec(),
                ba_blend::Endian::Big => f64::from(value).to_be_bytes().to_vec(),
            }),
            _ => return None,
        };
        let offset = index.checked_mul(width)?;
        let current = prop.data("data.pointer")?.get(offset..offset.checked_add(width)?)?;
        if current == bytes {
            return None;
        }
        (Key::data(owner, prop.ptr("data.pointer")), offset, bytes)
    } else {
        if index > 0 { return None; }
        let bytes = match tag {
            1 => int_bytes(value as i32, 4, endian)?,
            2 => float_bytes(value, endian).to_vec(),
            8 => encode_f64(f64::from(value)),
            10 => int_bytes(i32::from(value != 0.0), 4, endian)?,
            _ => return None,
        };
        let offset = prop.field("data.val")?.offset();
        if prop.bytes().get(offset..offset.checked_add(bytes.len())?)? == bytes {
            return None;
        }
        (Key::data(owner, prop.old()), offset, bytes)
    };
    Some((key, offset, bytes))
}

const CHANNEL_OWNER_CODES: [&str; 7] = ["SC", "OB", "CA", "LA", "MA", "WO", "NT"];

pub(super) fn is_channel_owner(code: &str, id: ba_blend::Value<'_>) -> bool {
    id.ptr("adt") != 0 || matches!(code, "MA" | "WO" | "LA")
        && id.follow("nodetree").is_some_and(|tree| tree.ty() == "bNodeTree" && tree.ptr("adt") != 0)
}

fn visit_channel_owners(file: &ba_blend::Blend<'_>, mut visit: impl FnMut(&str, ba_blend::Value<'_>)) {
    for code in CHANNEL_OWNER_CODES {
        if code == "OB" {
            for id in file.objects_with_any_pointer(["adt"]) {
                visit(code, id);
            }
        } else {
            for id in file.ids(code).filter(|&id| is_channel_owner(code, id)) {
                visit(code, id);
            }
        }
    }
}

pub(super) fn channel_owners(file: &ba_blend::Blend<'_>) -> Vec<([u8; 2], u64)> {
    let mut owners = Vec::new();
    visit_channel_owners(file, |code, id| {
        owners.push(([code.as_bytes()[0], code.as_bytes()[1]], id.old()));
    });
    owners
}

pub(super) fn channel_owner_at(file: &ba_blend::Blend<'_>, old: u64) -> Option<[u8; 2]> {
    let block = file.id_block_meta(old)?;
    let code = CHANNEL_OWNER_CODES.into_iter().find(|code| block.code[..2] == *code.as_bytes())?;
    is_channel_owner(code, file.get_id(old)?).then(|| [block.code[0], block.code[1]])
}

fn collect_channel_patches(
    file: &ba_blend::Blend<'static>,
    adt_owners: Option<&[([u8; 2], u64)]>,
    driver_state: Option<&super::drivers::DriverState>,
    preloaded_actions: Option<(&[ba_blend::rig::Action], &ba_anim::fmodifier::Stacks)>,
) -> Option<ChannelPatchSet> {
    if let Some(owners) = adt_owners
        && owners.is_empty()
    {
        return None;
    }
    let endian = file.header().endian;
    let frame = super::scene(file).map_or(1f32, |s| s.int("r.cfra") as f32 + s.float("r.subframe"));
    let actions = ba_anim::action::ActionSampler::new(file, preloaded_actions.map(|(actions, _)| actions));
    let mut patching_actions = std::collections::HashMap::new();
    let mut patches: Vec<(super::Key, usize, Vec<u8>)> = Vec::new();
    let mut flags = Vec::new();

    let transient_drivers = super::drivers::DriverState::default();
    let driver_state = driver_state.unwrap_or(&transient_drivers);
    let mut eval_adt =
        |owner: ba_blend::Value<'_>, only_object_patches: bool|
         -> Option<(ba_anim::action::Values, Option<Arc<ba_anim::action::Values>>)> {
            let adt = owner.follow("adt")?;
            let mut action_vals = ba_anim::action::Values::new();
            if let Some(data) = ba_anim::action::anim_data(owner)
                && (!data.tracks.is_empty()
                    || data.action != 0 && (!only_object_patches
                        || *patching_actions.entry(data.action).or_insert_with(|| {
                            keys_object_patch(file, data.action, preloaded_actions.map(|(actions, _)| actions))
                        })))
            {
                if let Ok(mut sampled) = actions.sample(&data, frame, &ba_anim::action::Values::new(), None) {
                    if only_object_patches {
                        sampled.retain(|(path, _), _| needs_object_patch(path));
                    }
                    action_vals = sampled;
                }
            }
            let driver_vals = (adt.ptr("drivers.first") != 0)
                .then(|| driver_state.sample(owner, frame, &action_vals));
            Some((action_vals, driver_vals))
        };

    let mut process_id = |code: &str, id: ba_blend::Value<'_>| {
            if code == "NT" {
                if let Some((action_vals, driver_vals)) =
                    eval_adt(id, false)
                {
                    for ((path, index), &value) in action_vals.iter().chain(driver_vals.iter().flat_map(|v| v.iter())) {
                        if let Some(patch) = node_socket_patch(id.old(), id, path, *index, value, endian) {
                            patches.push(patch);
                        }
                    }
                }
                return;
            }
            if let Some((action_vals, driver_vals)) = eval_adt(id, code == "OB")
            {
                let embedded_tree = matches!(code, "MA" | "WO" | "LA")
                    .then(|| id.follow("nodetree").filter(|t| t.ty() == "bNodeTree"))
                    .flatten();
                for ((path, index), &value) in action_vals.iter().chain(driver_vals.iter().flat_map(|v| v.iter())) {
                        if code == "OB"
                            && let Some(bit) = visibility_bit(path)
                        {
                            flags.extend(visibility_patch(id, bit, value, endian));
                            continue;
                        }
                        if code == "OB"
                            && let Some(patch) = object_modifier_patch(id, path, *index, value, endian)
                        {
                            patches.push(patch);
                            continue;
                        }
                        if code == "CA" && path == "dof.use_dof" {
                            flags.extend(field_bit_patch(id, "dof.flag", 1, value, endian));
                            continue;
                        }
                        if let Some(tree) = embedded_tree
                            && let Some(patch) =
                                node_socket_patch(id.old(), tree, path, *index, value, endian)
                        {
                            patches.push(patch);
                            continue;
                        }
                        if code == "SC" && path == "cycles.samples" {
                            if let Some(prop) = super::properties::scene_cycles_member(id, "samples")
                                && prop.int("type") == 1
                                && let Some(slot) = prop.field("data.val")
                                && value.is_finite()
                                && let Some(bytes) = int_bytes(value.max(1.) as i32, slot.bytes().len(), endian)
                                && slot.bytes() != bytes.as_slice()
                            {
                                patches.push((super::Key::data(id.old(), prop.old()), slot.offset(), bytes));
                            }
                            continue;
                        }
                        let Some(field) = channel_field(id, path, *index) else {
                            continue;
                        };
                        let Some(slot) = id.field(field.0).and_then(|v| v.at(field.1)) else {
                            continue;
                        };
                        let [min, max] = field.2;
                        if slot.bytes().len() == 4 && slot.ty() == "float" && value.is_finite() {
                            let bytes = float_bytes(value.clamp(min, max), endian);
                            if slot.bytes() != bytes.as_slice() {
                                patches.push((
                                    super::Key::id(id.old()),
                                    slot.offset(),
                                    bytes.to_vec(),
                                ));
                            }
                        } else if value.is_finite()
                            && matches!(
                                slot.ty(),
                                "int" | "short" | "ushort" | "char" | "uchar" | "bool"
                            )
                            && let Some(bytes) = int_bytes(
                                value.clamp(min, max) as i32,
                                slot.bytes().len(),
                                endian,
                            )
                            && slot.bytes() != bytes.as_slice()
                        {
                            patches.push((
                                super::Key::id(id.old()),
                                slot.offset(),
                                bytes,
                            ));
                        }
                    }
            }
            if matches!(code, "MA" | "WO" | "LA")
                && let Some(tree) = id.follow("nodetree").filter(|t| t.ty() == "bNodeTree")
                && let Some((action_vals, driver_vals)) =
                    eval_adt(tree, false)
            {
                for ((path, index), &value) in action_vals.iter().chain(driver_vals.iter().flat_map(|v| v.iter())) {
                    if let Some(patch) = node_socket_patch(id.old(), tree, path, *index, value, endian) {
                        patches.push(patch);
                    }
                }
            }
    };
    if let Some(owners) = adt_owners {
        for &(pair, old) in owners {
            let Some(val) = file.get(old) else {
                continue;
            };
            if let Ok(code) = std::str::from_utf8(&pair) {
                process_id(code, val);
            }
        }
    } else {
        visit_channel_owners(file, process_id);
    }
    if patches.is_empty() && flags.is_empty() {
        return None;
    }
    Some((flags, patches))
}

impl super::Document {
    /// Lower the authored bytes again and reapply sampled channels and stacks.
    pub(super) fn reevaluated(&self) -> Result<Self> {
        if !self.dirty && self.stacks.is_empty()
            && self.eval_cache.can_reuse_static_snapshot(self.plan_rev, &self.graph)
        {
            return Ok(self.clone());
        }
        blend_bridge::with_fresh_cache_archives(|| self.lower_document(true))
    }

    pub(super) fn evaluated(&self) -> &BlendSidecar {
        self.evaluated.as_deref().unwrap_or(&self.file)
    }

    pub(super) fn apply_stacks_only(&mut self) -> Result<()> {
        let removed: Vec<_> = self.stacks.keys().copied()
            .filter(|key| self.lifetimes.get(self.file.blend(), key).is_none())
            .collect();
        for key in removed {
            self.stacks.remove(&key);
        }
        for (&key, hook) in &self.stacks {
            let name = key.value(self.file.blend())?.id_name();
            // An object outside the scene, or one whose data was detached,
            // has nothing to evaluate until it returns.
            let Some(id) = self.evaluated().object_id(name).filter(|id| {
                self.graph
                    .entity(*id)
                    .is_some_and(|entity| self.graph.mesh(entity.geometry).is_some())
            }) else {
                continue;
            };
            self.graph = Arc::new(evaluate_mesh_with_hook(
                &self.graph,
                id,
                hook.as_ref(),
                self.frame(),
            )?);
        }
        Ok(())
    }
}

impl NativeEngine {
    /// Attach or detach a resident mesh evaluator. A failing candidate leaves
    /// both the old evaluator and the published snapshot in place.
    pub fn set_gpu_stack(&mut self, object: super::Handle, hook: Option<StackHook>) -> Result<()> {
        if self.kind(object)? != super::Kind::Object {
            return Err(ShimError::value("expected a mesh object"));
        }
        let mut doc = self.doc.clone();
        doc.authored_rev = super::next_authored_rev();
        doc.plan_rev = super::next_authored_rev();
        match hook {
            Some(hook) => {
                doc.stacks.insert(object.key, hook);
            }
            None => {
                doc.stacks.remove(&object.key);
            }
        }
        self.publish_evaluation(doc.reevaluated()?)
    }
}

#[cfg(test)]
mod deferral_tests;

#[cfg(test)]
pub(super) fn missing_dynamic_paint_cache(
    engine: &mut NativeEngine,
    object: Handle,
    directory: &Path,
) -> Result<Handle> {
    engine.create_modifier(object, "DYNAMIC_PAINT", "Paint")?;
    engine.dynamic_paint_type_toggle(object, "CANVAS")?;
    let canvas = engine.dynamic_paint_canvas(object)?.ok_or_else(|| anyhow!("missing canvas"))?;
    let surface = engine.dynamic_paint_active_surface(canvas)?
        .ok_or_else(|| anyhow!("missing active surface"))?;
    let cache = engine.ptr(surface, "pointcache")?.ok_or_else(|| anyhow!("missing point cache"))?;
    engine.set_json(cache, "filepath", serde_json::json!(directory))?;
    engine.set_json(cache, "use_external", true.into())?;
    Ok(cache)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::ResetSpec;

    fn material_edit_scene() -> Result<(NativeEngine, Handle, Handle, Handle, Handle)> {
        use crate::dom::Kind;
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec { factory: true, ..Default::default() }.encode()?,
        )?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let mesh = engine.ptr(cube, "data")?.unwrap();
        let material = engine.defer_evaluation(|engine| {
            let material = engine.create(Kind::Material, "Surface")?;
            engine.enable_nodes(material)?;
            engine.clear_materials(mesh)?;
            engine.append_material(mesh, material)?;
            Ok(material)
        })?;
        let tree = engine.node_tree(material)?.unwrap();
        Ok((engine, cube, mesh, material, tree))
    }

    fn material_snapshot(
        engine: &NativeEngine,
        name: &str,
    ) -> Result<(Arc<Snapshot>, Id, ba_scene_graph::MaterialGraph)> {
        let snapshot = engine.snapshot();
        let id = engine.doc.evaluated().material_id(name).ok_or_else(|| ShimError::missing("material"))?;
        let graph = snapshot.material(id).ok_or_else(|| ShimError::missing("material graph"))?;
        Ok((snapshot, id, graph))
    }

    #[test]
    fn isolated_rename_changes_only_the_evaluated_object_name() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec { factory: true, ..Default::default() }.encode()?,
        )?;
        let cube = engine.find(crate::dom::Kind::Object, "Cube")?;
        let (before, id) = (engine.snapshot(), engine.object_entity_id("Cube").unwrap());
        let (_, counts) = count_eval(|| {
            let checkpoint = engine.checkpoint();
            engine.defer_edit_no_flush(|engine| engine.set_json(cube, "name", "Renamed".into()))?;
            engine.validate_command_edits(&checkpoint)
        })?;
        let after = engine.snapshot();
        assert_eq!(engine.object_entity_id("Renamed"), Some(id));
        assert_eq!(engine.object_entity_id("Cube"), None);
        assert_ne!(before.entity(id).unwrap().name, after.entity(id).unwrap().name);
        assert_eq!(before.root_record().geometry, after.root_record().geometry);
        assert_eq!(counts.full_lowers, 0);
        assert_eq!(engine.doc.lower_document(true)?.graph.root(), after.root());
        Ok(())
    }

    #[test]
    fn a_render_copy_reuses_the_authors_evaluation_and_leaves_it_alone() -> Result<()> {
        use crate::dom::render::RenderCache;
        let (mut engine, cube, _, _, _) = material_edit_scene()?;
        let mut cache = RenderCache::default();
        for (round, samples) in [(0, 7), (1, 9)] {
            // The second round starts from an edit the author has not evaluated.
            let checkpoint = engine.checkpoint();
            engine.defer_edit_no_flush(|engine| {
                engine.set_json(cube, "location", serde_json::json!([1.0 + samples as f32, 0.0, 0.0]))
            })?;
            if round == 0 {
                engine.validate_command_edits(&checkpoint)?;
                engine.snapshot();
            }
            let (revision, frame, root) =
                (engine.authored_rev(), engine.frame(), engine.store.head().root());
            let (snapshots, counts) = count_eval(|| {
                let mut copy = engine.render_candidate(&mut cache)?;
                let first = copy.snapshot();
                let scene = copy.active_scene()?;
                copy.set_json(scene, "render.resolution_x", serde_json::json!(100 + samples))?;
                let second = copy.snapshot();
                copy.frame_set(frame + 3)?;
                Ok([(first, None), (second, Some(copy.doc.clone())), (copy.snapshot(), Some(copy.doc))])
            })?;
            assert_eq!(counts.mesh_lowers, 0, "round {round}");
            assert_ne!(snapshots[0].0.root(), snapshots[1].0.root());
            for (snapshot, doc) in snapshots {
                if let Some(doc) = doc.filter(|doc| doc.graph.root() == snapshot.root()) {
                    assert_eq!(doc.lower_document(true)?.graph.root(), snapshot.root());
                }
            }
            assert_eq!(engine.authored_rev(), revision);
            assert_eq!(engine.frame(), frame);
            assert_eq!(engine.store.head().root(), root);
            // The author's next edit still patches its own evaluation.
            let (_, counts) = count_eval(|| {
                engine.set_json(cube, "location", serde_json::json!([0.0, samples as f32, 0.0]))?;
                Ok(engine.snapshot())
            })?;
            assert_eq!(counts.full_lowers, 0, "round {round}");
            assert_eq!(engine.doc.lower_document(true)?.graph.root(), engine.snapshot().root());
        }
        Ok(())
    }

    #[test]
    fn objects_with_equal_object_linked_slots_share_one_geometry() -> Result<()> {
        use crate::dom::Kind;
        let (mut engine, cube, mesh, red, _) = material_edit_scene()?;
        let blue = engine.create(Kind::Material, "Blue")?;
        engine.enable_nodes(blue)?;
        let twin = engine.create_object("Twin", Some(mesh))?;
        let other = engine.create_object("Other", Some(mesh))?;
        let paint = |engine: &mut NativeEngine, object: Handle, material: Handle| {
            let (matbits, slots) = {
                let value = engine.value(object)?;
                (value.ptr("matbits"), value.ptr("mat"))
            };
            engine.edit(|edit| {
                edit.bytes_mut(Key::data(object.old(), matbits))?[0] = 1;
                edit.bytes_mut(Key::data(object.old(), slots))?[..8]
                    .copy_from_slice(&material.old().to_le_bytes());
                Ok(())
            })
        };
        paint(&mut engine, cube, red)?;
        paint(&mut engine, twin, red)?;
        paint(&mut engine, other, blue)?;
        let geometry = |engine: &NativeEngine, name: &str| {
            let id = engine.object_entity_id(name).unwrap();
            engine.snapshot().entity(id).unwrap().geometry
        };
        let shared = geometry(&engine, "Cube");
        assert_eq!(geometry(&engine, "Twin"), shared);
        assert_ne!(geometry(&engine, "Other"), shared);
        assert_eq!(engine.doc.lower_document(true)?.graph.root(), engine.snapshot().root());

        // Repainting one user must not repaint the others.
        paint(&mut engine, twin, blue)?;
        assert_eq!(geometry(&engine, "Cube"), shared);
        assert_eq!(geometry(&engine, "Twin"), geometry(&engine, "Other"));
        assert_ne!(geometry(&engine, "Twin"), shared);
        let snapshot = engine.snapshot();
        let first_slot = |id| snapshot.mesh_view(id).unwrap().slots[0];
        assert_ne!(first_slot(shared), first_slot(geometry(&engine, "Twin")));
        assert_eq!(engine.doc.lower_document(true)?.graph.root(), snapshot.root());

        // Deforming, moving, deleting and seeking agree with a full evaluation.
        engine.set_json(cube, "location", serde_json::json!([2.0, 0.0, 1.0]))?;
        assert_eq!(engine.doc.lower_document(true)?.graph.root(), engine.snapshot().root());
        engine.add_object_modifier(twin, "SUBSURF", Some("Sub"))?;
        assert_ne!(geometry(&engine, "Twin"), geometry(&engine, "Other"));
        assert_eq!(engine.doc.lower_document(true)?.graph.root(), engine.snapshot().root());
        engine.frame_set(5)?;
        assert_eq!(geometry(&engine, "Cube"), shared);
        assert_eq!(engine.doc.lower_document(true)?.graph.root(), engine.snapshot().root());
        Ok(())
    }

    #[test]
    fn first_subdivision_matches_a_full_scene_lower_with_shared_mesh_users() -> Result<()> {
        let (mut engine, cube, _, _, _) = material_edit_scene()?;
        let mesh = engine.ptr(cube, "data")?.unwrap();
        engine.create_object("Twin", Some(mesh))?;
        let before = engine.snapshot();
        let cube_id = engine.object_entity_id("Cube").unwrap();
        let twin_id = engine.object_entity_id("Twin").unwrap();
        let geometry = before.entity(twin_id).unwrap().geometry;
        let (_, counts) = count_eval(|| {
            let checkpoint = engine.checkpoint();
            engine.defer_edit_no_flush(|engine| engine.add_object_modifier(cube, "SUBSURF", Some("Sub")))?;
            engine.validate_command_edits(&checkpoint)
        })?;
        let after = engine.snapshot();
        assert_eq!(after.entity(twin_id).unwrap().geometry, geometry);
        assert_ne!(after.entity(cube_id).unwrap().geometry, geometry);
        assert_eq!(counts.full_lowers, 0);
        let modifier = engine.value(cube)?.list("modifiers").next().unwrap().old();
        let modifier = engine.handle(Key::data(cube.old(), modifier))?;
        for level in [2, 3] {
            let (_, counts) = count_eval(|| {
                let checkpoint = engine.checkpoint();
                engine.defer_edit_no_flush(|engine| engine.set_json(modifier, "levels", level.into()))?;
                engine.validate_command_edits(&checkpoint)
            })?;
            assert_eq!(counts.full_lowers, 0, "subdivision level {level}");
            let mut full = engine.doc.clone();
            full.local_edits = None;
            full.eval_cache = Default::default();
            assert_eq!(engine.snapshot().root(), full.lower_document(true)?.graph.root());
        }

        let cube_before = engine.evaluated_mesh_named("Cube")?;
        let twin_before = engine.evaluated_mesh_named("Twin")?;
        let checkpoint = engine.checkpoint();
        engine.defer_edit_no_flush(|engine| {
            let mut co = engine.foreach_get_floats(mesh, "vertices", "co", 3)?;
            for z in co.iter_mut().skip(2).step_by(3) {
                *z += 10.0;
            }
            engine.foreach_set_floats(mesh, "vertices", "co", &co)
        })?;
        engine.validate_command_edits(&checkpoint)?;
        for (name, before) in [("Cube", cube_before), ("Twin", twin_before)] {
            let after = engine.evaluated_mesh_named(name)?;
            assert_eq!(after.positions.len(), before.positions.len());
            for (a, b) in after.positions.iter().zip(before.positions) {
                assert!((a[2] - b[2] - 10.0).abs() < 1e-5, "{name}: {a:?}, {b:?}");
            }
        }
        let mut full = engine.doc.clone();
        full.eval_cache = Default::default();
        assert_eq!(engine.snapshot().root(), full.lower_document(true)?.graph.root());
        Ok(())
    }

    #[test]
    fn undo_modifier_application_does_not_reuse_the_applied_mesh() -> Result<()> {
        use crate::dom::Kind;
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec { factory: true, ..Default::default() }.encode()?,
        )?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let light = engine.find(Kind::Object, "Light")?;
        let subdivision = engine.defer_evaluation(|engine| {
            let sub = engine.create_modifier(cube, "SUBSURF", "Sub")?;
            engine.set_json(sub, "levels", 1.into())?;
            engine.set_json(sub, "render_levels", 3.into())?;
            engine.create_modifier(cube, "SOLIDIFY", "Shell")?;
            Ok(sub)
        })?;
        let before = engine.evaluated_mesh_named("Cube")?;
        engine.editor_undo_push()?;
        let (applied, counts) = count_eval(|| {
            let checkpoint = engine.checkpoint();
            engine.defer_edit_no_flush(|engine| engine.apply_modifier(cube, subdivision, false, true))?;
            engine.validate_command_edits(&checkpoint)?;
            engine.evaluated_mesh_named("Cube")
        })?;
        assert_eq!(counts.full_lowers, 0);
        assert_ne!(applied.triangles.len(), before.triangles.len());
        engine.editor_undo_push()?;
        assert!(engine.editor_undo_step(false)?);
        let checkpoint = engine.checkpoint();
        engine.defer_edit_no_flush(|engine| engine.set_vec(light, "location", &[3., 4., 5.]))?;
        engine.validate_command_edits(&checkpoint)?;
        let after = engine.evaluated_mesh_named("Cube")?;
        assert_eq!(after.triangles, before.triangles);
        assert_eq!(after.positions, before.positions);
        let mut full = engine.doc.clone();
        full.eval_cache = Default::default();
        assert_eq!(engine.snapshot().root(), full.lower_document(true)?.graph.root());
        Ok(())
    }

    #[test]
    fn authored_open_samples_matrices_and_one_mesh_before_full_lowering() -> Result<()> {
        use crate::dom::{Document, Kind};

        let mut setup = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
        let cube = setup.find(Kind::Object, "Cube")?;
        setup.defer_edit_no_flush(|e| {
            e.create_modifier(cube, "SUBSURF", "Sub")?;
            let parent = e.create_object("Parent", None)?;
            e.set_vec(parent, "location", &[3., 5., 7.])?;
            e.set_ptr(cube, "parent", Some(parent))
        })?;
        let bytes = setup.exact_save().to_vec();
        let doc = Document::parse_input(None, Default::default(), None, None, None, None, true, || {
            Ok(ba_blend::Blend::from_reader(bytes.as_slice(), usize::MAX)?)
        })?;
        let mut engine = NativeEngine::from_document(doc);
        let cube = engine.find(Kind::Object, "Cube")?;
        let ((world, mesh), counts) = count_eval(|| {
            let world = engine.object_world_matrix(cube)?;
            let mesh = engine.object_polygon_columns(cube, true, &mut Vec::new(), None)?.unwrap();
            Ok((world, mesh))
        })?;
        assert_eq!(counts.full_lowers, 0);
        assert_eq!(&world[12..15], &[3., 5., 7.]);
        assert!(!mesh.mesh.positions.is_empty());
        assert!(engine.has_deferred_eval());
        engine.flush_deferred_eval()?;
        let eager = NativeEngine::from_bytes(&bytes)?;
        assert_eq!(world, engine.object_world_matrix(cube)?);
        assert_eq!(engine.snapshot().root(), eager.snapshot().root());
        Ok(())
    }

    #[test]
    fn pending_matrix_reads_match_the_published_translation() -> Result<()> {
        let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
        drop(NativeEngine::from_bytes(&bytes)?);
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let cube = engine.find(crate::dom::Kind::Object, "Cube")?;
        let checkpoint = engine.checkpoint();
        let observed = engine.defer_edit_no_flush(|engine| {
            engine.set_vec(cube, "location", &[3., 4., -0.])?;
            let first = engine.object_world_matrix(cube)?;
            assert_eq!(first[12], 3.);
            assert!(engine.doc.lazy.flushed.get().is_none());
            engine.set_vec(cube, "location", &[7., 4., -0.])?;
            engine.object_world_matrix(cube)
        })?;
        engine.validate_command_edits(&checkpoint)?;
        assert_eq!(observed.map(f32::to_bits), engine.object_world_matrix(cube)?.map(f32::to_bits));
        assert_eq!(observed[12], 7.);
        Ok(())
    }

    #[test]
    fn moving_an_object_with_an_unrelated_ngon_reuses_geometry() -> Result<()> {
        let (mut engine, cube, _, _, _) = material_edit_scene()?;
        engine.defer_evaluation(|e| {
            e.mesh_upload(
                "Cap",
                &[0., 0., 0., 2., 0., 0., 3., 1., 0., 1., 2., 0., 0., 1., 0.],
                &[0, 1, 2, 3, 4], &[5], false,
            )
        })?;
        let before = engine.snapshot();
        for x in [1., 2.] {
            let (_, counts) = count_eval(|| {
                let checkpoint = engine.checkpoint();
                engine.defer_edit_no_flush(|e| e.set_vec(cube, "location", &[x, 0., 0.]))?;
                engine.validate_command_edits(&checkpoint)
            })?;
            let after = engine.snapshot();
            assert_eq!(counts.full_lowers, 0);
            assert_eq!(engine.object_world_matrix(cube)?[12], x);
            assert_eq!(before.root_record().geometry, after.root_record().geometry);
            let mut cold = engine.doc.clone();
            cold.local_edits = None;
            cold.eval_cache = Default::default();
            assert_eq!(after.root(), cold.lower_document(true)?.graph.root());
        }
        Ok(())
    }

    #[test]
    fn unrelated_edits_preserve_local_modifier_warnings() -> Result<()> {
        let (mut engine, cube, _, material, tree) = material_edit_scene()?;
        let decimate = engine.defer_evaluation(|e| {
            e.mesh_upload(
                "Open",
                &[0., 0., 0., 1., 0., 0., 1., 1., 0., 0., 1., 0.1],
                &[0, 1, 2, 3], &[4], true,
            )?;
            let open = e.find(crate::dom::Kind::Object, "Open")?;
            // A modifier that reads files or time is lowered again on every edit.
            let decimate = e.create_modifier(open, "DECIMATE", "Decimate")?;
            e.set_json(decimate, "ratio", 0.5.into())?;
            Ok(decimate)
        })?;
        let warnings = engine.warnings().to_vec();
        assert!(warnings.iter().any(|warning| warning.contains("Open")
            && warning.contains("Decimate requires more than three")), "{warnings:?}");
        let open = engine.find(crate::dom::Kind::Object, "Open")?;
        let scene = engine.active_scene()?;
        let (_, counts) = count_eval(|| {
            let checkpoint = engine.checkpoint();
            engine.defer_edit_no_flush(|e| {
                e.set_json(open, "hide_render", true.into())?;
                e.set_json(scene, "render.resolution_x", 720.into())
            })?;
            engine.validate_command_edits(&checkpoint)
        })?;
        assert_eq!(counts.mesh_lowers, 0);
        assert_eq!(engine.warnings(), warnings);
        for symmetry in [false, true] {
            let checkpoint = engine.checkpoint();
            engine.defer_edit_no_flush(|e| e.set_json(decimate, "use_symmetry", symmetry.into()))?;
            engine.validate_command_edits(&checkpoint)?;
            let mut cold = engine.doc.clone();
            cold.local_edits = None;
            cold.eval_cache = Default::default();
            let cold = cold.lower_document(true)?;
            assert_eq!(engine.snapshot().root(), cold.graph.root());
            assert_eq!(engine.warnings(), cold.file.warnings());
        }
        let shader = engine.find_node(tree, "Principled BSDF")?;
        let roughness = engine.find_socket(shader, "Roughness")?;
        for edit in 0..=1 {
            let (_, counts) = count_eval(|| {
                let checkpoint = engine.checkpoint();
                engine.defer_edit_no_flush(|e| match edit {
                    0 => e.set_vec(cube, "location", &[4., 1., 0.]),
                    _ => e.set_socket_float(roughness, 0.25),
                })?;
                engine.validate_command_edits(&checkpoint)
            })?;
            assert_eq!(counts.full_lowers, 0, "edit {edit}: {warnings:?}");
            assert_eq!(engine.warnings(), warnings);
            let mut cold = engine.doc.clone();
            cold.local_edits = None;
            cold.eval_cache = Default::default();
            let cold = cold.lower_document(true)?;
            assert_eq!(engine.snapshot().root(), cold.graph.root());
            assert_eq!(warnings, cold.file.warnings());
        }
        let mesh = engine.ptr(open, "data")?.unwrap();
        let collection = engine.ptr(scene, "collection")?.unwrap();
        for edit in 0..3 {
            let (_, counts) = count_eval(|| {
                let checkpoint = engine.checkpoint();
                engine.defer_edit_no_flush(|e| {
                    match edit {
                        0 => e.append_material(mesh, material)?,
                        1 => {
                            let copy = e.copy_id(open)?;
                            e.link_object(collection, copy)?;
                        }
                        _ => e.set_json(mesh, "name", "Renamed cage".into())?,
                    }
                    Ok(())
                })?;
                engine.validate_command_edits(&checkpoint)
            })?;
            assert_eq!(counts.full_lowers, 0, "failed stack edit {edit}");
            let mut cold = engine.doc.clone();
            cold.local_edits = None;
            cold.eval_cache = Default::default();
            let cold = cold.lower_document(true)?;
            assert_eq!(engine.snapshot().root(), cold.graph.root());
            assert_eq!(engine.warnings(), cold.file.warnings());
        }
        assert!(engine.warnings().iter().any(|warning| warning.contains("Open.001")));
        Ok(())
    }

    #[test]
    fn failed_bevel_stack_keeps_the_authored_mesh_until_repaired() -> Result<()> {
        let (mut engine, cube, mesh, material, _) = material_edit_scene()?;
        let authored = evaluated_mesh_named(&engine.snapshot(), "Cube")?;
        engine.defer_evaluation(|e| {
            for _ in 0..6 {
                e.create_modifier(cube, "BEVEL", "Bevel")?;
            }
            Ok(())
        })?;
        assert!(engine.warnings().iter().any(|warning| {
            warning.contains("Object 'Cube': modifier stack failed:")
        }), "{:?}", engine.warnings());

        for step in 0..4 {
            let (_, counts) = count_eval(|| {
                let checkpoint = engine.checkpoint();
                engine.defer_edit_no_flush(|e| {
                    match step {
                        0 => { e.add_object_modifier(cube, "BEVEL", None)?; }
                        1 => {
                            e.clear_materials(mesh)?;
                            e.append_material(mesh, material)?;
                        }
                        2 => e.set_json(mesh, "name", "Renamed cage".into())?,
                        _ => {
                            for modifier in e.modifiers(cube)? {
                                e.remove_modifier(cube, modifier)?;
                            }
                        }
                    }
                    Ok(())
                })?;
                engine.validate_command_edits(&checkpoint)
            })?;
            if step < 3 {
                assert_eq!(counts.full_lowers, 0, "step {step}");
            }
            let mut cold = engine.doc.clone();
            cold.local_edits = None;
            cold.eval_cache = Default::default();
            let cold = cold.lower_document(true)?;
            let current = engine.snapshot();
            assert_eq!(current.root(), cold.graph.root(), "step {step}");
            assert_eq!(engine.warnings(), cold.file.warnings(), "step {step}");
            let actual = evaluated_mesh_named(&current, "Cube")?;
            assert_eq!(actual.geometry, authored.geometry);
            assert_eq!(actual.positions, authored.positions);
            assert_eq!(actual.triangles, authored.triangles);
            assert_eq!(engine.warnings().is_empty(), step == 3);
        }
        Ok(())
    }

    #[test]
    fn local_scene_object_structure_matches_full_evaluation() -> Result<()> {
        use crate::dom::Kind;
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec { factory: true, ..Default::default() }.encode()?,
        )?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let mesh = engine.ptr(cube, "data")?.unwrap();
        let root = engine.ptr(engine.active_scene()?, "collection")?.unwrap();
        let other = engine.create(Kind::Collection, "Other")?;
        engine.link_child(root, other)?;
        engine.flush_deferred_eval()?;
        let mut child = None;
        for edit in 0..7 {
            engine.reclaim_idle_caches();
            let (after, counts) = count_eval(|| {
                let checkpoint = engine.checkpoint();
                engine.defer_edit_no_flush(|engine| -> Result<()> {
                    match edit {
                        0 => {
                            let new = engine.create_unlinked_object("Child", Some(mesh))?;
                            engine.link_object(root, new)?;
                            engine.set_vec(new, "location", &[3., 0., 0.])?;
                            child = Some(new);
                        }
                        1 => engine.set_ptr(child.unwrap(), "parent", Some(cube))?,
                        2 => engine.set_vec(cube, "location", &[4., 1., -2.])?,
                        3 => {
                            engine.link_object(other, child.unwrap())?;
                            engine.unlink_object(root, child.unwrap())?;
                        }
                        4 => engine.remove(child.unwrap())?,
                        5 => {
                            // Relinking moves the object to the end of the order.
                            engine.unlink_object(root, cube)?;
                            engine.link_object(root, cube)?;
                        }
                        _ => {
                            let copy = engine.copy_id(cube)?;
                            engine.set_json(copy, "name", "Twin".into())?;
                            engine.link_object(root, copy)?;
                        }
                    }
                    Ok(())
                })?;
                engine.validate_command_edits(&checkpoint)?;
                Ok(engine.snapshot())
            })?;
            assert_eq!(counts.full_lowers, 0, "structure edit {edit}");
            let mut full = engine.doc.clone();
            full.local_edits = None;
            full.eval_cache = Default::default();
            assert_eq!(after.root(), full.lower_document(true)?.graph.root(), "structure edit {edit}");
        }
        Ok(())
    }

    #[test]
    fn mixed_objects_update_world_and_frame_without_relowering_the_scene() -> Result<()> {
        use crate::dom::Kind;
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec { factory: true, ..Default::default() }.encode()?,
        )?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let camera = engine.find(Kind::Object, "Camera")?;
        let camera_data = engine.ptr(camera, "data")?.unwrap();
        let root = engine.ptr(engine.active_scene()?, "collection")?.unwrap();
        let (child, animated, light) = engine.defer_edit_no_flush(|e| {
            let light_data = e.create(Kind::Light, "Node light")?;
            let light = e.create_object("Node light", Some(light_data))?;
            e.set_json(light, "pass_index", 3.into())?;
            e.set_json(camera_data, "dof.use_dof", true.into())?;
            e.set_ptr(camera_data, "dof.focus_object", Some(cube))?;
            let child = e.create_object("Matrix child", None)?;
            let animated = e.copy_id(cube)?;
            e.link_object(root, animated)?;
            e.keyframe_insert(animated, "location", -1, Some(1.))?;
            e.set_vec(animated, "location", &[0., 0., 3.])?;
            e.keyframe_insert(animated, "location", -1, Some(12.))?;
            e.set_ptr(child, "parent", Some(cube))?;
            e.set_vec(child, "location", &[2., 0., 0.])?;
            Ok((child, animated, light))
        })?;
        engine.flush_deferred_eval()?;

        for step in 0..7 {
            let (actual, counts) = count_eval(|| {
                let checkpoint = engine.checkpoint();
                engine.defer_edit_no_flush(|e| {
                    match step {
                        0 => {
                            e.set_vec(camera, "location", &[3., 1., 6.])?;
                            e.set_vec(light, "location", &[3., 1., 3.])?;
                            e.set_vec(cube, "location", &[5., 0., 0.])?;
                            assert_eq!(e.edit_object_world_matrix(child)?[12], 7.);
                        }
                        1 => {
                            e.set_ptr(child, "parent", None)?;
                            assert_eq!(e.edit_object_world_matrix(child)?[12], 2.);
                        }
                        2 => e.set_json(animated, "name", "Animated copy".into())?,
                        3 => {
                            e.set_vec(light, "location", &[4., 1., 3.])?;
                            e.create_modifier(cube, "SOLIDIFY", "Shell")?;
                        }
                        4 => e.set_vec(cube, "location", &[4., 1., 0.])?,
                        5 => {
                            let layer = e.view_layer()?;
                            let base = e.value(layer)?.list("object_bases")
                                .find(|base| base.ptr("object") == child.old()).unwrap();
                            let (old, flag) = (base.old(), base.int("flag") | (1 << 8));
                            // The observer path uses this general authoring edit, not the
                            // indexed view-state update for a session without subscribers.
                            e.edit(|edit| edit.word_column(layer.owner(), &[(old, flag)], "flag"))?;
                            assert!(e.object_base_hidden(child, layer, None)?);
                        }
                        _ => {
                            e.frame_set(6)?;
                            let z = e.edit_object_world_matrix(animated)?[14];
                            assert!(z > 0. && z < 3.);
                            assert!(e.doc.lazy.flushed.get().is_none(), "matrix query lowered the scene");
                        }
                    }
                    Ok(())
                })?;
                engine.validate_command_edits(&checkpoint)?;
                Ok(engine.snapshot())
            })?;
            assert_eq!(counts.full_lowers, 0, "mixed edit {step}");
            if step != 3 {
                assert_eq!(counts.mesh_lowers, 0, "mixed edit {step}");
            }
            let (_, reopened) = lower_in_memory(
                engine.exact_save(), &engine.doc.path, Some(engine.doc.file.namespace()),
                Some(engine.doc.file.document_id()), None,
            )?;
            assert_eq!(actual.root(), reopened.root(), "mixed edit {step}");
            assert!(actual.slabs().map(ba_scene_graph::Slab::bytes).eq(reopened.slabs().map(ba_scene_graph::Slab::bytes)),
                "mixed edit {step}: live slabs differ");
        }

        let before = engine.checkpoint();
        let error = engine.transaction(|e| {
            e.set_vec(cube, "location", &[8., 0., 0.])?;
            e.set_ptr(child, "parent", Some(cube))?;
            assert_eq!(e.edit_object_world_matrix(child)?[12], 10.);
            Err::<(), _>(ShimError::value("abort mixed edit"))
        });
        assert!(error.is_err());
        assert_eq!(engine.exact_save(), before.exact_save());
        assert_eq!(engine.snapshot().root(), before.snapshot_arc().root());
        Ok(())
    }

    #[test]
    fn local_scale_apply_preserves_child_world_and_matches_full_evaluation() -> Result<()> {
        use crate::dom::Kind;
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec { factory: true, ..Default::default() }.encode()?,
        )?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let child = engine.defer_edit_no_flush(|e| {
            let child = e.create_object("Scaled child", None)?;
            e.set_ptr(child, "parent", Some(cube))?;
            e.set_vec(child, "location", &[1., 2., 3.])?;
            e.set_vec(cube, "scale", &[2., 3., 4.])?;
            Ok(child)
        })?;
        engine.flush_deferred_eval()?;
        let child_world = engine.object_world_matrix(child)?;
        let (actual, counts) = count_eval(|| {
            let checkpoint = engine.checkpoint();
            engine.defer_edit_no_flush(|e| {
                assert!(e.apply_mesh_object_transforms(&[cube], Some(cube), [false, false, true], true, false)?);
                Ok(())
            })?;
            engine.validate_command_edits(&checkpoint)?;
            Ok(engine.snapshot())
        })?;
        assert_eq!(counts.full_lowers, 0);
        assert_eq!(engine.object_world_matrix(child)?, child_world);
        let mut cold = engine.doc.clone();
        cold.eval_cache = Default::default();
        assert_eq!(actual.root(), cold.lower_document(true)?.graph.root());
        Ok(())
    }

    fn count_eval<T>(run: impl FnOnce() -> Result<T>) -> Result<(T, blend_bridge::EvalCounts)> {
        blend_bridge::EVAL_COUNTS.with(|counts| *counts.borrow_mut() = Default::default());
        let result = run()?;
        Ok((result, blend_bridge::EVAL_COUNTS.with(|counts| std::mem::take(&mut *counts.borrow_mut()))))
    }

    fn patch_eval_scene() -> Result<NativeEngine> {
        use ba_blend::writer::{Geometry, MeshObject, Scene};
        let data = Scene {
            meshes: vec![MeshObject {
                name: "Patch".into(),
                geometry: Geometry {
                    positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [1., 1., 0.]],
                    corner_verts: vec![0, 1, 2, 2, 1, 3],
                    face_offsets: vec![0, 3, 6],
                    uvs: vec![[0., 0.], [1., 0.], [0., 1.], [0., 1.], [1., 0.], [1., 1.]],
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        }.encode(ba_blend::Compression::Raw)?;
        NativeEngine::from_bytes(&data)
    }

    #[test]
    fn evaluated_count_columns_do_not_lower_geometry() -> Result<()> {
        let mut engine = patch_eval_scene()?;
        let mesh = engine.find(crate::dom::Kind::Object, "Patch")?;
        let data = engine.handle(Key::id(engine.value(mesh)?.ptr("data")))?;
        engine.mesh_set_packed_corner_normals(data, &[[512, -256]; 6])?;
        engine.add_object_modifier(mesh, "ARMATURE", None)?;
        let data = engine.exact_save().to_vec();
        let engine = NativeEngine::from_bytes(&data)?;
        let mesh = engine.find(crate::dom::Kind::Object, "Patch")?;
        let (counts, work) = count_eval(|| engine.object_polygon_count_columns(mesh))?;
        let counts = counts.unwrap();
        assert_eq!(counts.columns, [4, 5, 3, 6]);
        assert_eq!(counts.triangles, Some(2));
        assert_eq!((work.full_lowers, work.mesh_lowers, work.mesh_count_validations), (0, 0, 1));
        let (second, work) = count_eval(|| engine.object_polygon_count_columns(mesh))?;
        assert_eq!(second.unwrap().columns, counts.columns);
        assert_eq!(work.mesh_count_validations, 0);
        let (actual, work) = count_eval(|| engine.object_polygon_mesh(mesh, true, &mut Vec::new()))?;
        let actual = actual.unwrap();
        assert_eq!(work.mesh_lowers, 1);
        assert_eq!([actual.positions.len(), actual.edges.len(), actual.face_offsets.len(),
            actual.corner_verts.len()], counts.columns);
        Ok(())
    }

    #[test]
    fn animated_shape_counts_keep_encoded_corner_normals_lazy() -> Result<()> {
        let mut engine = patch_eval_scene()?;
        let object = engine.find(crate::dom::Kind::Object, "Patch")?;
        let mesh = engine.ptr(object, "data")?.unwrap();
        engine.mesh_set_packed_corner_normals(mesh, &[[512, -256]; 6])?;
        engine.shape_key_add(object, "Basis", false)?;
        let lift = engine.shape_key_add(object, "Lift", false)?;
        let mut points = engine.key_block_points(lift)?;
        points[0][2] += 0.5;
        engine.key_block_set_points_flat(lift, points.as_flattened())?;
        engine.keyframes_insert(lift, "value", &[(1., vec![0.]), (10., vec![1.])])?;
        engine.defer_edit_no_flush(|engine| engine.frame_set(10))?;

        let (counts, work) = count_eval(|| engine.object_polygon_count_columns(object))?;
        assert_eq!(work.mesh_lowers, 0);
        let counts = counts.unwrap();
        let mut warnings = Vec::new();
        let cage = engine.object_polygon_mesh(object, true, &mut warnings)?.unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(cage.positions[0][2], points[0][2]);
        assert_eq!(counts.columns, [cage.positions.len(), cage.edges.len(),
            cage.face_offsets.len(), cage.corner_verts.len()]);
        Ok(())
    }

    #[test]
    fn skinned_frame_validation_defers_geometry_and_matches_full_sample() -> Result<()> {
        use crate::dom::Kind;
        let mut engine = patch_eval_scene()?;
        let mesh = engine.find(Kind::Object, "Patch")?;
        let data = engine.create(Kind::Armature, "Rig")?;
        let rig = engine.create_object("Rig", Some(data))?;
        engine.create_bone(data, "Bone", [0.; 3], [0., 1., 0.], None)?;
        engine.ensure_object_pose(rig)?;
        engine.vertex_group_assign(mesh, "Bone", &[], &[1.; 4], 0)?;
        let skin = engine.create_modifier(mesh, "ARMATURE", "Skin")?;
        engine.set_ptr(skin, "object", Some(rig))?;
        engine.keyframes_insert(rig, "pose.bones[\"Bone\"].location",
            &[(1., vec![0.; 3]), (10., vec![0., 0., 2.])])?;

        let old = engine.evaluated_mesh_named("Patch")?.positions;
        let authored = ba_blend::Blend::from_reader(engine.exact_save(), usize::MAX)?;
        let mut engine = NativeEngine::open_blend(authored, std::path::Path::new(""), None, None, true)?;
        let checkpoint = engine.checkpoint();
        engine.defer_edit_no_flush(|engine| engine.frame_set(10))?;
        engine.validate_command_edits(&checkpoint)?;
        assert!(engine.has_deferred_eval(), "the frame validation must not publish render geometry");
        let mut cold = engine.doc.clone();
        cold.eval_cache = Default::default();
        cold.local_edits = None;
        let expected = cold.lower_document(true)?;
        engine.flush_deferred_eval()?;
        assert_eq!(engine.snapshot().root(), expected.graph.root());
        assert_ne!(engine.evaluated_mesh_named("Patch")?.positions, old);
        Ok(())
    }

    #[test]
    fn authored_polygon_count_batch_matches_scalar_without_lowering() -> Result<()> {
        let mut engine = patch_eval_scene()?;
        let object = engine.find(crate::dom::Kind::Object, "Patch")?;
        let data = engine.handle(Key::id(engine.value(object)?.ptr("data")))?;
        engine.mesh_set_packed_corner_normals(data, &[[512, -256]; 6])?;
        let engine = NativeEngine::from_bytes(engine.exact_save())?;
        let object = engine.find(crate::dom::Kind::Object, "Patch")?;
        let (batch, work) = count_eval(|| Ok(engine.prevalidate_polygon_count_columns()))?;
        let bulk = batch.get(&object).expect("the authored mesh has packed columns");
        let (scalar, warmed) = count_eval(|| engine.object_polygon_count_columns(object))?;
        let scalar = scalar.unwrap();
        assert_eq!((bulk.columns, bulk.triangles), (scalar.columns, scalar.triangles));
        assert_eq!((work.full_lowers, work.mesh_lowers, warmed.mesh_count_validations), (0, 0, 0));
        Ok(())
    }

    #[test]
    fn parallel_polygon_reads_match_cold_single_reads() -> Result<()> {
        use ba_blend::writer::{Geometry, MeshObject, Scene};
        let geometry = || Geometry {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]],
            corner_verts: vec![0, 1, 2, 3],
            face_offsets: vec![0, 4],
            ..Default::default()
        };
        let bytes = Scene {
            meshes: ["A", "B", "C"].into_iter().map(|name| MeshObject {
                name: name.into(), geometry: geometry(), ..Default::default()
            }).collect(),
            ..Default::default()
        }.encode(ba_blend::Compression::Raw)?;
        let mut source = NativeEngine::from_bytes(&bytes)?;
        for name in ["A", "B", "C"] {
            let object = source.find(crate::dom::Kind::Object, name)?;
            source.add_object_modifier(object, "SUBSURF", None)?;
        }
        let bytes = source.exact_save();
        let a = NativeEngine::from_bytes(bytes)?;
        let b = NativeEngine::from_bytes(bytes)?;
        let _ = a.doc.lazy.polygon_scope_owner.set(None);
        let layer = b.view_layer()?;
        let mut batch = PolygonReadBatch::default();
        for name in ["A", "B", "C"] {
            let mut single_warnings = Vec::new();
            let mut single_slots = Vec::new();
            let mut batch_warnings = Vec::new();
            let mut batch_slots = Vec::new();
            let single = a.object_polygon_columns(
                a.find(crate::dom::Kind::Object, name)?, true, &mut single_warnings, Some(&mut single_slots),
            )?.unwrap();
            let concurrent = b.object_polygon_columns_batched(
                b.find(crate::dom::Kind::Object, name)?, &mut batch_warnings, &mut batch_slots, layer, &mut batch,
            )?.unwrap();
            if name == "A" {
                assert!(a.doc.lazy.polygon_frame.get().is_some());
                assert!(b.doc.lazy.polygon_frame.get().is_none());
            } else if name == "B" {
                assert_eq!(batch.ready.len(), 1, "C is ready before it has been requested");
            }
            assert_eq!(batch_warnings, single_warnings);
            assert_eq!(batch_slots.iter().map(|h| h.map(Handle::old)).collect::<Vec<_>>(),
                single_slots.iter().map(|h| h.map(Handle::old)).collect::<Vec<_>>());
            assert_eq!(concurrent.mesh.positions.as_flattened().iter().map(|n| n.to_bits()).collect::<Vec<_>>(),
                single.mesh.positions.as_flattened().iter().map(|n| n.to_bits()).collect::<Vec<_>>());
            assert_eq!(concurrent.mesh.corner_verts, single.mesh.corner_verts);
            assert_eq!(concurrent.mesh.face_offsets, single.mesh.face_offsets);
        }
        Ok(())
    }

    #[test]
    fn checked_mesh_rows_defer_and_reuse_unchanged_render_streams() -> Result<()> {
        let mut engine = patch_eval_scene()?;
        let object = engine.find(crate::dom::Kind::Object, "Patch")?;
        let checkpoint = engine.checkpoint();
        let before = engine.evaluated_mesh_named("Patch")?;
        let (_, counts) = count_eval(|| {
            engine.defer_edit_no_flush(|engine| {
                engine.mesh_set_float_row(object, "vertices", "co", 0, &[0., 0., 0.125])
            })?;
            engine.validate_command_edits(&checkpoint)
        })?;
        assert_eq!((counts.full_lowers, counts.mesh_lowers), (0, 0));
        assert!(engine.has_deferred_eval());
        engine.idprop_set(object, "annotation", serde_json::json!(12))?;
        engine.validate_command_edits(&checkpoint)?;
        assert!(engine.has_deferred_eval());
        let (source, columns) = engine.object_authored_mesh_columns(object, true)?.unwrap();
        let normals = engine.document().mesh(source.old())?.normals;
        assert_eq!(columns.read_words("normals", Some((2, 5))).unwrap(),
            normals.as_flattened()[2..7].iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<_>>());
        let (edit, counts) = count_eval(|| engine.evaluated_mesh_named("Patch"))?;
        assert_eq!((counts.full_lowers, counts.mesh_lowers), (0, 0));
        let fresh = NativeEngine::from_bytes(engine.exact_save())?.evaluated_mesh_named("Patch")?;
        assert_eq!(edit.positions, fresh.positions);
        assert_eq!(edit.normals.iter().map(|v| v.map(f32::to_bits)).collect::<Vec<_>>(),
            fresh.normals.iter().map(|v| v.map(f32::to_bits)).collect::<Vec<_>>());
        assert_ne!(edit.normals[0], before.normals[0]);
        assert_eq!(edit.triangles, before.triangles);
        assert_eq!(edit.uvs, before.uvs);
        engine.restore(&checkpoint)?;
        assert_eq!(engine.evaluated_mesh_named("Patch")?.positions, before.positions);
        Ok(())
    }

    #[test]
    fn position_page_reads_keep_old_bounds_and_cover_page_boundaries() -> Result<()> {
        use ba_blend::writer::{Geometry, MeshObject, Scene};
        let mut positions = vec![[0., 0., 0.]; 700];
        positions[341] = [2., 3., 4.];
        positions[699] = [1., 1., 1.];
        let bytes = Scene {
            meshes: vec![MeshObject {
                name: "Points".into(),
                geometry: Geometry { positions, ..Default::default() },
                ..Default::default()
            }],
            ..Default::default()
        }.encode(ba_blend::Compression::Raw)?;
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let object = engine.find(crate::dom::Kind::Object, "Points")?;
        let (_, before) = engine.object_authored_mesh_columns(object, true)?.unwrap();
        let old_bounds = engine.object_bound_box(object, true)?;
        assert_eq!(old_bounds[6], [2., 3., 4.]);
        let checkpoint = engine.checkpoint();
        engine.defer_edit_no_flush(|engine| {
            engine.mesh_set_float_row(object, "vertices", "co", 341, &[-5., 0., 0.])
        })?;
        engine.validate_command_edits(&checkpoint)?;
        let (_, current) = engine.object_authored_mesh_columns(object, true)?.unwrap();
        let old_row = before.read_words("positions", Some((3 * 341, 3))).unwrap();
        let current_row = current.read_words("positions", Some((3 * 341, 3))).unwrap();
        assert_eq!(old_row, [2.0_f32, 3., 4.].map(f32::to_le_bytes).concat());
        assert_eq!(current_row, [-5.0_f32, 0., 0.].map(f32::to_le_bytes).concat());
        let actual = engine.object_bound_box(object, true)?;
        let rebuilt = NativeEngine::from_bytes(engine.exact_save())?;
        let rebuilt_object = rebuilt.find(crate::dom::Kind::Object, "Points")?;
        assert_eq!(actual, rebuilt.object_bound_box(rebuilt_object, true)?);
        assert_eq!(actual[0], [-5., 0., 0.]);
        assert_eq!(actual[6], [1., 1., 1.]);
        engine.restore(&checkpoint)?;
        assert_eq!(engine.object_bound_box(object, true)?, old_bounds);
        Ok(())
    }

    #[test]
    fn isolated_surface_and_weight_edits_match_fresh_evaluation() -> Result<()> {
        use crate::dom::{Kind, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
        let mut engine = patch_eval_scene()?;
        let object = engine.find(Kind::Object, "Patch")?;
        engine.mesh_attribute_set(object, "Tint", MeshAttributeDomain::Corner, MeshAttributeType::FloatColor,
            MeshAttributeValues::Floats(&[0.25; 24]))?;
        engine.mesh_set_smooth_by_handle(object, true)?;
        let before = engine.evaluated_mesh_named("Patch")?;
        let checkpoint = engine.checkpoint();
        let (_, counts) = count_eval(|| {
            engine.defer_edit_no_flush(|engine| {
                engine.mesh_set_float_row(object, "color_attributes.Tint", "color", 0, &[0.625, 0.25, 0.25, 1.])?;
                engine.mesh_set_smooth_by_handle(object, false)?;
                engine.vertex_group_assign(object, "Weights", &[1, 3], &[0.25], 0)?;
                Ok(())
            })?;
            engine.validate_command_edits(&checkpoint)
        })?;
        assert_eq!((counts.full_lowers, counts.mesh_lowers), (0, 0));
        let actual = engine.evaluated_mesh_named("Patch")?;
        let rebuilt = NativeEngine::from_bytes(engine.exact_save())?;
        let fresh = rebuilt.evaluated_mesh_named("Patch")?;
        let mut color = [0.; 4];
        let reopened = rebuilt.find(Kind::Object, "Patch")?;
        rebuilt.mesh_float_row(reopened, "color_attributes.Tint", "color", 0, &mut color)?;
        assert_eq!(color, [0.625, 0.25, 0.25, 1.]);
        assert_ne!(actual.tri_flags, before.tri_flags);
        assert_eq!(actual.tri_flags, fresh.tri_flags);
        assert_eq!(actual.normals, fresh.normals);
        assert_eq!(rebuilt.mesh_vertex_group_weight(reopened, 0, 3)?, 0.25);
        Ok(())
    }

    #[test]
    fn renamed_unlinked_mesh_copy_retains_geometry_without_lowering_the_scene() -> Result<()> {
        use crate::dom::Kind;
        let initial = patch_eval_scene()?;
        let mut engine = NativeEngine::from_bytes(initial.exact_save())?;
        let object = engine.find(Kind::Object, "Patch")?;
        let mesh = engine.ptr(object, "data")?.unwrap();
        let expected = engine.mesh_read(mesh)?;
        let checkpoint = engine.checkpoint();
        let (_, counts) = count_eval(|| {
            engine.defer_edit_no_flush(|engine| {
                let copy = engine.copy_id(mesh)?;
                engine.set_str(copy, "name", "PatchCopy")
            })?;
            engine.validate_command_edits(&checkpoint)
        })?;
        assert_eq!((counts.full_lowers, counts.mesh_lowers), (0, 0));
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let copy = reopened.mesh_read(reopened.find(Kind::Mesh, "PatchCopy")?)?;
        assert_eq!(copy.positions, expected.positions);
        assert_eq!(copy.face_offsets, expected.face_offsets);
        assert_eq!(copy.uvs, expected.uvs);
        Ok(())
    }

    #[test]
    fn incremental_edits_match_a_fresh_blend_evaluation() -> Result<()> {
        use crate::dom::Kind;
        use serde_json::json;

        let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let camera = engine.find(Kind::Object, "Camera")?;
        let mesh = engine.ptr(cube, "data")?.unwrap();
        let shader = engine.create(Kind::Material, "Changed")?;
        let other_shader = engine.create(Kind::Material, "Other")?;
        engine.append_material(mesh, shader)?;
        engine.append_material(mesh, other_shader)?;
        let smooth = engine.create_modifier(cube, "SUBSURF", "Smooth")?;
        let mut undo = engine.checkpoint();

        let mut seed = 0x3e680046u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for round in 0..3 {
            let mut edits = [0, 1, 2, 3, 4, 5, 6, 7];
            for i in (1..edits.len()).rev() {
                edits.swap(i, next() as usize % (i + 1));
            }
            for kind in edits {
                let checkpoint = engine.checkpoint();
                engine.defer_edit_no_flush(|engine| {
                    let value = next() as usize;
                    match kind {
                        0 => {
                            let mut co = engine.foreach_get_floats(mesh, "vertices", "co", 3)?;
                            let i = value % co.len();
                            co[i] += ((value % 7) as f32 - 3.0) / 32.0;
                            engine.foreach_set_floats(mesh, "vertices", "co", &co)
                        }
                        1 => {
                            let mut uv = engine.foreach_get_floats(mesh, "uv_layers.UVMap", "uv", 2)?;
                            let i = value % uv.len();
                            uv[i] -= ((value % 5) + 1) as f32 / 32.0;
                            engine.foreach_set_floats(mesh, "uv_layers.UVMap", "uv", &uv)
                        }
                        2 => engine.set_material_index(mesh, value % 6, value % 2),
                        3 => engine.set_json(smooth, "levels", json!(value % 3)),
                        4 => engine.set_ptr(cube, "parent", (value % 2 == 0).then_some(camera)),
                        5 => engine.frame_set(1 + (value % 33) as i32),
                        6 => {
                            let temporary = engine.create_object("Transient", Some(mesh))?;
                            // Evaluate the new user before removing it again.
                            let _ = engine.snapshot();
                            engine.remove(temporary)
                        }
                        _ => engine.restore(&undo),
                    }
                })?;
                engine.validate_command_edits(&checkpoint)?;
                undo = checkpoint;
                let fresh = NativeEngine::from_bytes(engine.exact_save())?;
                assert_eq!(engine.frame(), fresh.frame());
                let a = engine.evaluated_mesh_named("Cube")?;
                let b = fresh.evaluated_mesh_named("Cube")?;
                let case = (round, kind);
                assert_eq!(a.transform.map(f32::to_bits), b.transform.map(f32::to_bits), "{case:?}");
                assert_eq!(a.triangles, b.triangles, "{case:?}");
                assert_eq!(a.tri_material, b.tri_material, "{case:?}");
                assert_eq!(a.tri_flags, b.tri_flags, "{case:?}");
                assert_eq!(a.corner_normals, b.corner_normals, "{case:?}");
                assert_eq!(a.positions.iter().flatten().map(|x| x.to_bits()).collect::<Vec<_>>(),
                    b.positions.iter().flatten().map(|x| x.to_bits()).collect::<Vec<_>>(), "{case:?}");
                assert_eq!(a.normals.iter().flatten().map(|x| x.to_bits()).collect::<Vec<_>>(),
                    b.normals.iter().flatten().map(|x| x.to_bits()).collect::<Vec<_>>(), "{case:?}");
                assert_eq!(a.uvs.iter().flatten().map(|x| x.to_bits()).collect::<Vec<_>>(),
                    b.uvs.iter().flatten().map(|x| x.to_bits()).collect::<Vec<_>>(), "{case:?}");
                assert!(engine.find(Kind::Object, "Transient").is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn material_socket_edits_patch_only_the_shader() -> Result<()> {
        let (mut engine, cube, _, _, tree) = material_edit_scene()?;
        engine.create_modifier(cube, "SUBSURF", "Sub")?;
        assert!(engine.evaluated_mesh_named("Cube")?.positions.len() > 8);
        let node = engine.find_node(tree, "Principled BSDF")?;
        let roughness = engine.find_socket(node, "Roughness")?;
        let (prior, id, _) = material_snapshot(&engine, "Surface")?;
        let cube_id = engine.object_entity_id("Cube").unwrap();
        let checkpoint = engine.checkpoint();
        let (_, counts) = count_eval(|| {
            engine.defer_edit_no_flush(|engine| engine.set_socket_float(roughness, 0.25))?;
            engine.validate_command_edits(&checkpoint)
        })?;
        let (patched, _, graph) = material_snapshot(&engine, "Surface")?;
        assert_ne!(patched.material(id), prior.material(id));
        assert!(graph.nodes.values().any(|node| {
            node.params.get("roughness") == Some(&ba_scene_graph::shader::Value::F32(0.25))
        }));
        assert_eq!(patched.entity(cube_id), prior.entity(cube_id));
        assert_eq!(patched.root_record().geometry, prior.root_record().geometry);
        assert_eq!((counts.material_patches, counts.full_lowers, counts.mesh_lowers), (1, 0, 0));
        assert_eq!(engine.doc.lower_document(true)?.graph.root(), patched.root());
        engine.restore(&checkpoint)?;
        assert_eq!(engine.snapshot().root(), prior.root());
        assert_eq!(engine.evaluated_mesh_named("Cube")?.entity, cube_id);
        Ok(())
    }

    #[test]
    fn material_node_links_patch_only_the_shader() -> Result<()> {
        let (mut engine, _, _, _, tree) = material_edit_scene()?;
        let shader = engine.find_node(tree, "Principled BSDF")?;
        let roughness = engine.find_socket(shader, "Roughness")?;
        let (before, _, _) = material_snapshot(&engine, "Surface")?;
        let (_, counts) = count_eval(|| engine.defer_evaluation(|engine| {
            let math = engine.create_node(tree, "ShaderNodeMath", "Roughness Math")?;
            let output = match engine.outputs(math)?.first() {
                Some(&output) => output,
                None => engine.create_output_socket(math, "NodeSocketFloat", "Value", "Value")?,
            };
            engine.create_link(tree, math, output, shader, roughness)?;
            Ok(())
        }))?;
        let (after, _, graph) = material_snapshot(&engine, "Surface")?;
        assert!(graph.links.iter().any(|link| {
            link.inlet == "roughness" && graph.nodes[&link.src].ty == "math"
        }));
        assert_eq!(before.root_record().geometry, after.root_record().geometry);
        assert_eq!((counts.material_patches, counts.full_lowers, counts.mesh_lowers), (1, 0, 0));
        assert_eq!(engine.doc.lower_document(true)?.graph.root(), after.root());
        Ok(())
    }

    #[test]
    fn mixed_material_edit_validates_the_mesh_before_publishing() -> Result<()> {
        let (mut engine, _, mesh, _, tree) = material_edit_scene()?;
        let node = engine.find_node(tree, "Principled BSDF")?;
        let roughness = engine.find_socket(node, "Roughness")?;
        let checkpoint = engine.checkpoint();
        engine.defer_edit_no_flush(|engine| {
            engine.set_socket_float(roughness, 0.25)?;
            let key = Key::id(mesh.old());
            let mesh = engine.value(mesh)?;
            let count = if mesh.field("verts_num").is_some() { "verts_num" } else { "totvert" };
            let vertices = mesh.int(count);
            engine.edit(|edit| edit.int(key, count, vertices + 1))
        })?;
        let (_, counts) = count_eval(|| Ok(engine.validate_command_edits(&checkpoint).unwrap_err()))?;
        assert!(counts.full_lowers > 0);
        assert_eq!(counts.material_patches, 0);
        engine.restore(&checkpoint)?;
        assert_eq!(engine.snapshot().root(), checkpoint.snapshot().root());
        assert_eq!(engine.exact_save(), checkpoint.exact_save());
        Ok(())
    }

    #[test]
    fn material_displacement_edits_keep_the_rendered_displacement_graph() -> Result<()> {
        let (mut engine, _, _, material, tree) = material_edit_scene()?;
        let height = engine.defer_evaluation(|engine| {
            engine.set_json(material, "displacement_method", serde_json::json!("DISPLACEMENT"))?;
            let node = engine.create_node(tree, "ShaderNodeDisplacement", "Relief")?;
            let height = engine.create_input_socket(node, "NodeSocketFloat", "Height", "Height")?;
            let scale = engine.create_input_socket(node, "NodeSocketFloat", "Scale", "Scale")?;
            engine.set_socket_float(scale, 1.0)?;
            engine.create_input_socket(node, "NodeSocketFloat", "Midlevel", "Midlevel")?;
            let displacement = engine.create_output_socket(node, "NodeSocketVector", "Displacement", "Displacement")?;
            let output = engine.find_node(tree, "Material Output")?;
            let input = engine.find_socket(output, "Displacement")?;
            engine.create_link(tree, node, displacement, output, input)?;
            Ok(height)
        })?;
        let (_, _, before) = material_snapshot(&engine, "Surface")?;
        let (_, counts) = count_eval(|| engine.defer_evaluation(|engine| engine.set_socket_float(height, 0.75)))?;
        let (snapshot, _, after) = material_snapshot(&engine, "Surface")?;
        assert_ne!(before, after);
        assert!(after.links.iter().any(|link| link.dst == 0 && link.inlet == "displacement"));
        assert_eq!(engine.doc.lower_document(true)?.graph.root(), snapshot.root());
        assert_eq!(counts.material_patches, 0);
        assert!(counts.full_lowers > 0);
        Ok(())
    }

    #[test]
    fn material_edits_keep_geometry_node_material_assignment() -> Result<()> {
        let (mut engine, cube, mesh, material, tree) = material_edit_scene()?;
        let selection = engine.defer_evaluation(|engine| {
            engine.clear_materials(mesh)?;
            let group = engine.create_node_group("Assign from geometry", "GeometryNodeTree")?;
            let (id, ..) = engine.tree_interface_new_socket(group, "Geometry", "OUTPUT", "NodeSocketGeometry", "")?;
            let model = engine.create_node(group, "GeometryNodeMeshCube", "Cube Geometry")?;
            let set = engine.create_node(group, "GeometryNodeSetMaterial", "Assign")?;
            let output = engine.create_node(group, "NodeGroupOutput", "Group Output")?;
            let cube_output = engine.outputs(model)?[0];
            let set_input = engine.inputs(set)?[0];
            let set_output = engine.outputs(set)?[0];
            let group_input = engine.create_input_socket(output, "NodeSocketGeometry", &id, "Geometry")?;
            engine.set_bool(output, "is_active_output", true)?;
            engine.create_link(group, model, cube_output, set, set_input)?;
            engine.create_link(group, set, set_output, output, group_input)?;
            let socket = engine.find_socket(set, "Material")?;
            let value = engine.value(socket)?.ptr("default_value");
            engine.edit(|edit| edit.ptr(Key::data(group.old(), value), "value", material.old()))?;
            let modifier = engine.create_modifier(cube, "NODES", "Assign")?;
            engine.set_ptr(modifier, "node_group", Some(group))?;
            engine.find_socket(set, "Selection")
        })?;
        let (_, material_id, before) = material_snapshot(&engine, "Surface")?;
        let assigned = engine.evaluated_mesh_named("Cube")?;
        assert!(!assigned.tri_material.is_empty());
        assert!(assigned.tri_material.iter().all(|&slot| assigned.slots[slot as usize] == material_id));
        let node = engine.find_node(tree, "Principled BSDF")?;
        let roughness = engine.find_socket(node, "Roughness")?;
        let (_, counts) = count_eval(|| engine.defer_evaluation(|engine| engine.set_socket_float(roughness, 0.25)))?;
        let (snapshot, _, after) = material_snapshot(&engine, "Surface")?;
        assert_ne!(before, after);
        let evaluated = engine.evaluated_mesh_named("Cube")?;
        assert_eq!(assigned.slots, evaluated.slots);
        assert_eq!(assigned.tri_material, evaluated.tri_material);
        assert_eq!(engine.doc.lower_document(true)?.graph.root(), snapshot.root());
        assert_eq!(counts.material_patches, 0);
        assert!(counts.full_lowers > 0);

        engine.defer_evaluation(|engine| engine.set_bool(selection, "default_value", false))?;
        let unselected = engine.evaluated_mesh_named("Cube")?;
        assert!(!unselected.tri_material.is_empty());
        assert!(unselected.tri_material.iter().all(|&slot| unselected.slots[slot as usize] != material_id));
        Ok(())
    }

    #[test]
    fn material_slot_count_edits_remap_face_bindings() -> Result<()> {
        let (mut engine, _, mesh, _, _) = material_edit_scene()?;
        let second = engine.create(crate::dom::Kind::Material, "Second")?;
        engine.append_material(mesh, second)?;
        engine.set_material_index(mesh, 0, 1)?;
        let before = engine.evaluated_mesh_named("Cube")?;
        assert_eq!(before.slots.len(), 2);
        assert!(before.tri_material.contains(&1));
        let (_, counts) = count_eval(|| engine.defer_evaluation(|engine| engine.remove_material_slot(mesh, 0)))?;
        let after = engine.evaluated_mesh_named("Cube")?;
        assert_eq!(after.slots, [before.slots[1]]);
        assert!(after.tri_material.iter().all(|&i| i == 0));
        assert_eq!(before.positions, after.positions);
        assert_eq!(counts.material_patches, 0);
        assert_eq!(counts.full_lowers, 0);
        Ok(())
    }

    #[test]
    fn material_edits_are_visible_to_object_drivers() -> Result<()> {
        let (mut engine, cube, _, material, _) = material_edit_scene()?;
        engine.idprop_set(material, "travel", serde_json::json!(1.0))?;
        let driver = engine.driver_add(cube, "location", 0)?[0];
        let channel = engine.ptr(driver, "driver")?.unwrap();
        let variable = engine.driver_variable_add(channel, "travel")?;
        engine.driver_set_variable_type_name(variable, "SINGLE_PROP")?;
        engine.driver_set_target(variable, 0, Some(material), "[\"travel\"]")?;
        engine.driver_set_expression(driver, "travel")?;
        assert_eq!(engine.evaluated_mesh_named("Cube")?.transform[3], 1.);
        let (_, counts) = count_eval(|| engine.defer_evaluation(|engine| {
            engine.idprop_set(material, "travel", serde_json::json!(3.0))
        }))?;
        assert_eq!(engine.evaluated_mesh_named("Cube")?.transform[3], 3.);
        assert_eq!(counts.material_patches, 0);
        assert!(counts.full_lowers > 0);
        Ok(())
    }

    #[test]
    fn keyframe_insert_at_same_pose_reuses_mesh_streams() -> Result<()> {
        let (mut engine, cube, _, _, tree) = material_edit_scene()?;
        engine.create_modifier(cube, "SUBSURF", "Sub")?;
        assert!(engine.evaluated_mesh_named("Cube")?.positions.len() > 8);
        let shader = engine.find_node(tree, "Principled BSDF")?;
        let roughness = engine.find_socket(shader, "Roughness")?;
        let (_, patch) = count_eval(|| {
            engine.defer_evaluation(|engine| engine.set_socket_float(roughness, 0.25))
        })?;
        assert_eq!(patch.material_patches, 1);
        let before = engine.snapshot();
        let checkpoint = engine.checkpoint();
        let (_, counts) = count_eval(|| {
            engine.defer_edit_no_flush(|engine| {
                engine.keyframe_insert(cube, "location", 0, Some(20.0))?;
                Ok(())
            })?;
            engine.validate_command_edits(&checkpoint)
        })?;
        let after = engine.snapshot();
        assert_eq!(before.root_record().geometry, after.root_record().geometry);
        assert_eq!(counts.mesh_lowers, 0);
        assert_ne!(engine.exact_save(), checkpoint.exact_save());
        Ok(())
    }

    #[test]
    fn transform_export_samples_match_frame_evaluation_with_subsurf() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
        let cube = engine.find(crate::dom::Kind::Object, "Cube")?;
        engine.create_modifier(cube, "SUBSURF", "Sub")?;
        for (frame, x) in [(1., 0.), (3., 2.)] {
            engine.set_vec(cube, "location", &[x, 0., 0.])?;
            engine.keyframe_insert(cube, "location", -1, Some(frame))?;
        }
        engine.frame_set(2)?;
        engine.depsgraph_update()?;
        let before = engine.exact_save().to_vec();
        let (samples, warnings) = engine.sample_export_transforms(1..=3)?.expect("transform-only scene");
        assert!(warnings.is_empty());
        assert_eq!(engine.exact_save(), before);
        for (frame, transforms) in (1..=3).zip(samples) {
            engine.frame_set(frame)?;
            for entity in crate::scene::entities(&engine.snapshot()) {
                assert_eq!(transforms[&entity.id], entity.transform, "frame {frame}");
            }
        }
        Ok(())
    }

    #[test]
    fn a_prepared_modifier_cage_matches_render_with_and_without_shared_modes() -> Result<()> {
        use crate::dom::Kind;
        use serde_json::json;
        let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
        for (kind, property, value) in [
            ("DISPLACE", "strength", json!(0.25)),
            ("ARRAY", "count", json!(3)),
            ("MIRROR", "merge_threshold", json!(0.01)),
            ("SOLIDIFY", "thickness", json!(0.25)),
            ("WELD", "merge_threshold", json!(0.25)),
            ("SUBSURF", "levels", json!(1)),
        ] {
            let mut engine = NativeEngine::from_bytes(&bytes)?;
            let cube = engine.find(Kind::Object, "Cube")?;
            let modifier = engine.defer_edit_no_flush(|engine| {
                let modifier = engine.create_modifier(cube, kind, "Test")?;
                engine.set_json(modifier, property, value)?;
                if kind == "SUBSURF" {
                    engine.set_json(modifier, "render_levels", json!(1))?;
                }
                Ok(modifier)
            })?;
            for visible in [true, false] {
                engine.defer_edit_no_flush(|engine| engine.set_json(modifier, "show_render", json!(visible)))?;
                let mut warnings = Vec::new();
                let viewport = engine.evaluated_polygon_mesh(cube, &mut warnings)?.unwrap();
                assert!(warnings.is_empty(), "{kind}: {warnings:?}");
                let actual = engine.evaluated_mesh_named("Cube")?;
                let expected = NativeEngine::from_bytes(engine.exact_save())?.evaluated_mesh_named("Cube")?;
                assert_eq!(actual.positions, expected.positions, "{kind}, {visible}");
                assert_eq!(actual.normals, expected.normals, "{kind}, {visible}");
                assert_eq!(actual.triangles, expected.triangles, "{kind}, {visible}");
                assert_eq!(actual.uvs, expected.uvs, "{kind}, {visible}");
                if visible {
                    assert_eq!(viewport.positions, actual.positions, "{kind}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn consecutive_mesh_rows_validate_a_local_modifier_without_a_render_graph() -> Result<()> {
        use crate::dom::Kind;
        use serde_json::json;
        let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let modifier = engine.create_modifier(cube, "DISPLACE", "Displace")?;
        engine.set_json(modifier, "strength", json!(0.25))?;
        engine.set_json(modifier, "direction", json!("Z"))?;
        let parent = engine.create_object("Parent", None)?;
        engine.set_ptr(cube, "parent", Some(parent))?;
        engine.set_vec(parent, "location", &[1., 2., 3.])?;
        engine.flush_deferred_eval()?;
        let first = engine.evaluated_mesh_named("Cube")?;
        let (_, counts) = count_eval(|| {
            for i in 0..100 {
                let before = engine.checkpoint();
                engine.defer_edit_no_flush(|engine| {
                    engine.mesh_set_float_row(cube, "vertices", "co", i % 8, &[1., 1., i as f32 / 100.])
                })?;
                assert!(engine.can_defer_graph_render(), "edit {i}");
                let mut warnings = Vec::new();
                assert_eq!(engine.object_polygon_columns(cube, true, &mut warnings, None)?.unwrap().mesh.positions.len(), 8);
                assert!(warnings.is_empty());
                engine.idprop_set(cube, "annotation", json!(i))?;
                engine.validate_command_edits(&before)?;
                assert!(engine.has_deferred_eval(), "edit {i}");
            }
            Ok(())
        })?;
        // Each new geometry needs one local cage read, reused by validation.
        // Neither path constructs the render graph.
        assert_eq!((counts.full_lowers, counts.mesh_lowers), (0, 100));
        let actual = engine.evaluated_mesh_named("Cube")?;
        let expected = NativeEngine::from_bytes(engine.exact_save())?.evaluated_mesh_named("Cube")?;
        assert_ne!(actual.positions, first.positions);
        assert_eq!(actual.positions, expected.positions);
        assert_eq!(actual.normals, expected.normals);
        assert_eq!(actual.triangles, expected.triangles);
        assert_eq!(actual.uvs, expected.uvs);

        engine.set_json(modifier, "show_render", json!(false))?;
        engine.flush_deferred_eval()?;
        let before = engine.checkpoint();
        engine.defer_edit_no_flush(|engine| {
            engine.mesh_set_float_row(cube, "vertices", "co", 0, &[1., 1., 0.5])
        })?;
        assert!(!engine.can_defer_graph_render());
        engine.validate_command_edits(&before)?;
        assert!(!engine.has_deferred_eval());
        Ok(())
    }

    #[test]
    fn shape_key_rows_validate_the_cage_before_render_consumes_it() -> Result<()> {
        use crate::dom::Kind;
        use serde_json::json;
        let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        engine.shape_key_add(cube, "Basis", false)?;
        let shape = engine.shape_key_add(cube, "Raise", false)?;
        let mut points = engine.key_block_points(shape)?;
        points[0][2] += 0.5;
        engine.key_block_set_points_flat(shape, points.as_flattened())?;
        engine.set_json(shape, "value", json!(0.5))?;
        engine.flush_deferred_eval()?;
        let before = engine.checkpoint();
        engine.defer_edit_no_flush(|engine| engine.mesh_set_float_row(cube, "vertices", "co", 0, &[1., 1., 3.]))?;
        engine.validate_command_edits(&before)?;
        assert!(engine.has_deferred_eval());
        let actual = engine.evaluated_mesh_named("Cube")?;
        let expected = NativeEngine::from_bytes(engine.exact_save())?.evaluated_mesh_named("Cube")?;
        assert_eq!(actual.positions, expected.positions);
        assert_eq!(actual.normals, expected.normals);
        Ok(())
    }

    #[test]
    fn geometry_cache_tracks_mesh_settings_shape_driver_and_target() -> Result<()> {
        use crate::dom::{Kind, mesh::MeshGeometry};
        use serde_json::json;

        let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let positions = |engine: &NativeEngine, object| -> Result<Vec<[f32; 3]>> {
            Ok(engine.evaluated_polygon_mesh(object, &mut Vec::new())?.unwrap().positions.into_vec())
        };
        let subdivision = engine.create_modifier(cube, "SUBSURF", "Sub")?;
        engine.set_json(subdivision, "levels", json!(1))?;
        let moved = positions(&engine, cube)?;
        engine.set_vec(cube, "location", &[1., 2., 3.])?;
        assert_eq!(positions(&engine, cube)?, moved);
        engine.set_json(subdivision, "levels", json!(2))?;
        let detailed = positions(&engine, cube)?;
        assert!(detailed.len() > moved.len());

        let data = engine.ptr(cube, "data")?.unwrap();
        let shared = engine.create_object("Shared", Some(data))?;
        let modifier = engine.create_modifier(shared, "SUBSURF", "Sub")?;
        engine.set_json(modifier, "levels", json!(1))?;
        assert_eq!(positions(&engine, shared)?, moved);
        assert_eq!(positions(&engine, cube)?, detailed);

        let original = engine.mesh_read(cube)?;
        let mut geometry = MeshGeometry {
            positions: original.positions.into_vec(),
            edges: original.edges.into_vec(),
            face_offsets: original.face_offsets.into_vec(),
            corner_verts: original.corner_verts.into_vec(),
            uvs: original.uvs.to_vec(),
            material_indices: original.material_indices.into_vec(),
            sharp_face: original.sharp_face.into_vec(),
            sharp_edge: original.sharp_edge.into_vec(),
        };
        geometry.positions[0][2] += 0.5;
        engine.mesh_replace(cube, &geometry)?;
        let edited = positions(&engine, cube)?;
        assert_eq!(edited.len(), detailed.len());
        assert_ne!(edited, detailed);
        assert_ne!(positions(&engine, shared)?, moved);

        let lift = engine.shape_key_add(cube, "Lift", false)?;
        let mut points = engine.key_block_points(lift)?;
        points[0][2] += 0.5;
        engine.key_block_set_points_flat(lift, points.as_flattened())?;
        engine.set_json(lift, "value", json!(0.5))?;
        assert_ne!(positions(&engine, cube)?, edited);

        let driver = engine.driver_add(subdivision, "levels", 0)?[0];
        engine.driver_set_expression(driver, "max(1, min(2, frame))")?;
        engine.frame_set(1)?;
        assert_eq!(positions(&engine, cube)?.len(), moved.len());
        engine.frame_set(2)?;
        assert_eq!(positions(&engine, cube)?.len(), detailed.len());

        let mirror = engine.create_modifier(shared, "MIRROR", "Mirror")?;
        let target = engine.create_object("Mirror axis", None)?;
        engine.set_ptr(mirror, "mirror_object", Some(target))?;
        let reflected = positions(&engine, shared)?;
        engine.set_vec(target, "location", &[3., 0., 0.])?;
        assert_ne!(positions(&engine, shared)?, reflected);
        Ok(())
    }

    #[test]
    fn geometry_cache_does_not_hide_external_image_changes() -> Result<()> {
        use crate::dom::Kind;
        use image::{Rgba, RgbaImage};

        let folder = tempfile::tempdir()?;
        let image_path = folder.path().join("external.png");
        let write = |red| -> Result<()> {
            RgbaImage::from_pixel(2, 2, Rgba([red, 128, 64, 255])).save(&image_path)
                .map_err(|error| ShimError::invalid(error.to_string()))
        };
        write(16)?;
        let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
        let mut engine = NativeEngine::from_bytes_at(&bytes, folder.path().join("scene.blend"), false)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        engine.create_modifier(cube, "SUBSURF", "Sub")?;
        let material = engine.create(Kind::Material, "External")?;
        engine.append_material(cube, material)?;
        engine.enable_nodes(material)?;
        let tree = engine.node_tree(material)?.unwrap();
        let bsdf = engine.nodes(tree)?.into_iter().find(|&node|
            engine.value(node).is_ok_and(|value| value.string("idname") == "ShaderNodeBsdfPrincipled")
        ).unwrap();
        let texture = engine.create_node(tree, "ShaderNodeTexImage", "Texture")?;
        let image = engine.create(Kind::Image, "External.png")?;
        engine.set_image_external_meta(image, "//external.png", 2, 2)?;
        engine.set_ptr(texture, "image", Some(image))?;
        let color = engine.create_output_socket(texture, "NodeSocketColor", "Color", "Color")?;
        let base = engine.find_socket(bsdf, "Base Color")?;
        engine.create_link(tree, texture, color, bsdf, base)?;
        engine.depsgraph_update()?;
        let before = engine.snapshot().root();
        let positions = engine.evaluated_mesh_named("Cube")?.positions;
        write(240)?;
        engine.depsgraph_update()?;
        assert_ne!(engine.snapshot().root(), before);
        assert_eq!(engine.evaluated_mesh_named("Cube")?.positions, positions);
        Ok(())
    }

    #[test]
    fn explicit_depsgraph_updates_reread_external_ies_files() -> Result<()> {
        use crate::dom::Kind;

        let folder = tempfile::tempdir()?;
        let profile = folder.path().join("external.ies");
        std::fs::write(&profile, b"IES profile A")?;
        let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
        let mut engine = NativeEngine::from_bytes_at(&bytes, folder.path().join("scene.blend"), false)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let material = engine.create(Kind::Material, "External")?;
        engine.append_material(cube, material)?;
        let tree = engine.node_tree(material)?.unwrap();
        let bsdf = engine.nodes(tree)?.into_iter().find(|&node|
            engine.value(node).is_ok_and(|value| value.string("idname") == "ShaderNodeBsdfPrincipled")
        ).unwrap();
        let node = engine.create_node(tree, "ShaderNodeTexIES", "External IES")?;
        engine.set_json(node, "mode", serde_json::json!("EXTERNAL"))?;
        engine.set_json(node, "filepath", serde_json::json!("//external.ies"))?;
        let factor = engine.create_output_socket(node, "NodeSocketFloat", "Fac", "Factor")?;
        let roughness = engine.find_socket(bsdf, "Roughness")?;
        engine.create_link(tree, node, factor, bsdf, roughness)?;

        let contains_profile = |engine: &NativeEngine, encoded: &[u8]| {
            engine.snapshot().slabs().any(|slab| slab.bytes() == encoded)
        };
        engine.depsgraph_update()?;
        assert!(contains_profile(&engine, b"BAIES001IES profile A"));
        std::fs::write(&profile, b"IES profile B")?;
        engine.depsgraph_update()?;
        assert!(contains_profile(&engine, b"BAIES001IES profile B"));
        std::fs::write(&profile, b"IES profile C")?;
        engine.set_vec(cube, "location", &[1.0, 0.0, 0.0])?;
        engine.depsgraph_update()?;
        assert!(contains_profile(&engine, b"BAIES001IES profile C"));
        Ok(())
    }

    #[test]
    fn sampled_driver_updates_graph_without_baking_channels() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let cube = engine.find(crate::dom::Kind::Object, "Cube")?;
        let curve = engine.driver_add(cube, "location", 0)?[0];
        engine.driver_set_expression(curve, "frame * 2")?;
        engine.frame_set(7)?;
        assert_eq!(engine.evaluated_mesh_named("Cube")?.transform[3], 14.);
        assert_eq!(engine.value(cube)?.float("loc"), 0.);
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        assert_eq!(reopened.frame(), 7);
        assert_eq!(reopened.evaluated_mesh_named("Cube")?.transform[3], 14.);
        Ok(())
    }
    #[test]
    fn keyed_visibility_shows_and_hides_as_the_scene_seeks() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let cube = engine.find(crate::dom::Kind::Object, "Cube")?;
        // Hidden up to frame 2, shown on frames 3 and 4, hidden again from frame 5.
        for (hidden, frame) in [(true, 2.), (false, 3.), (true, 5.)] {
            for property in ["hide_render", "hide_viewport"] {
                engine.set_json(cube, property, serde_json::json!(hidden))?;
                engine.keyframe_insert(cube, property, -1, Some(frame))?;
            }
        }
        let stored = engine.exact_save().len();
        for (frame, shown) in [(1, false), (2, false), (3, true), (5, false), (9, false)] {
            engine.frame_set(frame)?;
            let mesh = engine.evaluated_mesh_named("Cube")?;
            assert_eq!(mesh.visibility != 0, shown, "frame {frame}");
            // The flags the document stores are the author's, whatever the frame.
            assert_eq!(
                engine.get_json(cube, "hide_render")?,
                serde_json::json!(true)
            );
            assert_eq!(engine.exact_save().len(), stored);
        }
        // Renders and viewports are keyed apart: a render shows what only viewports hide.
        engine.keyframe_delete(cube, "hide_render", -1, Some(5.))?;
        engine.frame_set(6)?;
        assert_ne!(engine.evaluated_mesh_named("Cube")?.visibility, 0);
        // A driver decides alike.
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let cube = engine.find(crate::dom::Kind::Object, "Cube")?;
        let curve = engine.driver_add(cube, "hide_render", 0)?[0];
        engine.driver_set_expression(curve, "frame > 3")?;
        for (frame, shown) in [(2, true), (4, false), (3, true)] {
            engine.frame_set(frame)?;
            let mesh = engine.evaluated_mesh_named("Cube")?;
            assert_eq!(mesh.visibility != 0, shown, "frame {frame}");
        }
        Ok(())
    }
    #[test]
    fn a_visibility_flag_is_patched_only_inside_its_record() -> Result<()> {
        use ba_blend::Endian::{Big, Little};
        // The low byte of a two-byte field, first or last by byte order.
        assert_eq!(low_byte(10, 2, false, 64, Little), Some(10));
        assert_eq!(low_byte(10, 2, false, 64, Big), Some(11));
        assert_eq!(low_byte(63, 1, false, 64, Big), Some(63));
        for endian in [Little, Big] {
            // A field a schema declares with no bytes, also as the record's last member.
            assert_eq!(low_byte(10, 0, false, 64, endian), None);
            assert_eq!(low_byte(64, 0, false, 64, endian), None);
            // A pointer, a field that leaves the record, an offset that overflows.
            assert_eq!(low_byte(10, 8, true, 64, endian), None);
            assert_eq!(low_byte(63, 2, false, 64, endian), None);
            assert_eq!(low_byte(64, 1, false, 64, endian), None);
            assert_eq!(low_byte(usize::MAX, 2, false, 64, endian), None);
        }
        // The flags of a real object are an integer inside it, and are patched.
        let engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let cube = engine.find(crate::dom::Kind::Object, "Cube")?;
        let id = engine.value(cube)?;
        let endian = engine.document().header().endian;
        let flags = id
            .field("visibility_flag")
            .or_else(|| id.field("restrictflag"))
            .unwrap();
        assert_eq!(
            visibility_patch(id, 1 << 2, 1., endian),
            Some((cube.old(), flags.offset(), 1 << 2, true))
        );
        assert_eq!(visibility_patch(id, 1 << 2, 0., endian), None);
        Ok(())
    }
    #[test]
    fn evaluated_mesh_and_stack_keep_the_pinned_input() -> Result<()> {
        let bytes = ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()?;
        let engine = NativeEngine::from_bytes(&bytes)?;
        let original = engine.evaluated_mesh_named("Cube")?;
        let gpu = |input: &GpuMesh, frame: i32| -> Result<GpuMeshOutput> {
            assert_eq!(frame, engine.frame());
            Ok(GpuMeshOutput {
                positions: input
                    .positions
                    .iter()
                    .map(|p| [p[0] + 2., p[1], p[2]])
                    .collect(),
                normals: vec![[0., 0., 1.]; input.positions.len()],
                faces: input.faces.clone(),
                adapter: "test".into(),
            })
        };
        let derived = engine.evaluate_mesh_with_gpu(original.entity, &gpu)?;
        let moved = evaluated_mesh(&derived, original.entity)?;
        assert_eq!(moved.positions[0][0], original.positions[0][0] + 2.);
        assert_eq!(moved.triangles, original.triangles);
        assert_eq!(
            engine.evaluated_mesh(original.entity)?.positions,
            original.positions
        );
        let geo = engine.evaluate_mesh_stack(original.entity, &Engine::cpu(), &[])?;
        assert_eq!(evaluated_mesh(&geo, original.entity)?.triangles.len(), 12);
        Ok(())
    }

    #[test]
    fn material_and_world_node_tree_keyframes_and_drivers_evaluate_bsg1() -> Result<()> {
        use crate::dom::Kind;
        use ba_scene_graph::shader::Value as ShaderValue;

        let mut engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let ctl = engine.create_object("Ctl", None)?;
        let scene = engine.active_scene()?;
        engine.set_vec(ctl, "location", &[0.4, 0.0, 0.0])?;
        engine.keyframe_insert(ctl, "location", 0, Some(1.0))?;
        engine.set_vec(ctl, "location", &[1.6, 0.0, 0.0])?;
        engine.keyframe_insert(ctl, "location", 0, Some(50.0))?;
        engine.idprop_set(ctl, "gain", serde_json::json!(0.5))?;

        // 1. Material with Emission Strength keyed via numeric socket index inputs[1] (0.1 @ f1 -> 0.8 @ f50).
        let mat_emit = engine.create(Kind::Material, "EmitMat")?;
        engine.set_bool(mat_emit, "use_nodes", true)?;
        let nt_emit = engine.node_tree(mat_emit)?.unwrap();
        for node in engine.collection_items(nt_emit, "nodes")? {
            if engine.value(node)?.string("idname") != "ShaderNodeOutputMaterial" {
                engine.remove_node(nt_emit, node)?;
            }
        }
        let out_emit = engine.collection_items(nt_emit, "nodes")?[0];
        let emit_node = engine.create_node(nt_emit, "ShaderNodeEmission", "Emission")?;
        let _col_sock =
            engine.create_input_socket(emit_node, "NodeSocketColor", "Color", "Color")?;
        let str_sock =
            engine.create_input_socket(emit_node, "NodeSocketFloat", "Strength", "Strength")?;
        let emit_out =
            engine.create_output_socket(emit_node, "NodeSocketShader", "Emission", "Emission")?;
        let surface_in = engine.collection_items(out_emit, "inputs")?[0];
        engine.create_link(nt_emit, emit_node, emit_out, out_emit, surface_in)?;
        engine.set_socket_float(str_sock, 0.1)?;
        engine.keyframe_insert(
            nt_emit,
            "nodes[\"Emission\"].inputs[1].default_value",
            0,
            Some(1.0),
        )?;
        engine.set_socket_float(str_sock, 0.8)?;
        engine.keyframe_insert(
            nt_emit,
            "nodes[\"Emission\"].inputs[1].default_value",
            0,
            Some(50.0),
        )?;
        let cube_mesh = engine.ptr(cube, "data")?.unwrap();
        engine.clear_materials(cube_mesh)?;
        engine.append_material(cube_mesh, mat_emit)?;

        // 2. Material with keyed ShaderNodeValue, keyed Base Color RGBA, frame/60 driver, and TRANSFORMS*SINGLE_PROP driver.
        let mat_multi = engine.create(Kind::Material, "MultiMat")?;
        engine.set_bool(mat_multi, "use_nodes", true)?;
        let nt_multi = engine.node_tree(mat_multi)?.unwrap();
        let bsdf = engine
            .collection_items(nt_multi, "nodes")?
            .into_iter()
            .find(|&n| engine.value(n).unwrap().string("idname") == "ShaderNodeBsdfPrincipled")
            .unwrap();
        let bsdf_inputs = engine.collection_items(bsdf, "inputs")?;
        let base_color = bsdf_inputs
            .iter()
            .copied()
            .find(|&s| engine.value(s).unwrap().string("name") == "Base Color")
            .unwrap();
        let roughness = bsdf_inputs
            .iter()
            .copied()
            .find(|&s| engine.value(s).unwrap().string("name") == "Roughness")
            .unwrap();
        let emit_str = bsdf_inputs
            .iter()
            .copied()
            .find(|&s| engine.value(s).unwrap().string("name") == "Emission Strength")
            .unwrap();

        engine.set_vec(base_color, "default_value", &[0.1, 0.2, 0.9, 1.0])?;
        engine.keyframe_insert(base_color, "default_value", -1, Some(1.0))?;
        engine.set_vec(base_color, "default_value", &[0.9, 0.4, 0.1, 1.0])?;
        engine.keyframe_insert(base_color, "default_value", -1, Some(50.0))?;

        let val_node = engine.create_node(nt_multi, "ShaderNodeValue", "Value")?;
        let val_out = engine.create_output_socket(val_node, "NodeSocketFloat", "Value", "Value")?;
        engine.set_socket_float(val_out, 0.25)?;
        engine.keyframe_insert(
            nt_multi,
            "nodes[\"Value\"].outputs[0].default_value",
            0,
            Some(1.0),
        )?;
        engine.set_socket_float(val_out, 1.75)?;
        engine.keyframe_insert(val_out, "default_value", -1, Some(50.0))?;

        let drv_frame = engine.driver_add(emit_str, "default_value", 0)?[0];
        engine.driver_set_expression(drv_frame, "frame / 60")?;

        let drv_tx = engine.driver_add(roughness, "default_value", 0)?[0];
        let ch = engine.ptr(drv_tx, "driver")?.unwrap();
        let v_tx = engine.driver_variable_add(ch, "tx")?;
        engine.driver_set_variable_type_name(v_tx, "TRANSFORMS")?;
        engine.driver_set_target_id(v_tx, 0, Some(ctl))?;
        engine.driver_set_target_transform_type(v_tx, 0, "LOC_X")?;
        engine.driver_set_target_transform_space(v_tx, 0, "WORLD_SPACE")?;
        let v_g = engine.driver_variable_add(ch, "g")?;
        engine.driver_set_variable_type_name(v_g, "SINGLE_PROP")?;
        engine.driver_set_target(v_g, 0, Some(ctl), "[\"gain\"]")?;
        engine.driver_set_expression(drv_tx, "tx * g")?;

        // 3. World.node_tree Background Strength keyed 0.05 @ f1 -> 1.25 @ f50.
        let world = engine.create(Kind::World, "AnimWorld")?;
        engine.set_bool(world, "use_nodes", true)?;
        engine.set_ptr(scene, "world", Some(world))?;
        let wnt = engine.node_tree(world)?.unwrap();
        let bg = engine
            .collection_items(wnt, "nodes")?
            .into_iter()
            .find(|&n| engine.value(n).unwrap().string("idname") == "ShaderNodeBackground")
            .unwrap();
        let bg_strength = engine
            .collection_items(bg, "inputs")?
            .into_iter()
            .find(|&s| engine.value(s).unwrap().string("name") == "Strength")
            .unwrap();
        engine.set_f64(bg_strength, "default_value", 0.05)?;
        engine.keyframe_insert(bg_strength, "default_value", -1, Some(1.0))?;
        engine.set_f64(bg_strength, "default_value", 1.25)?;
        engine.keyframe_insert(bg_strength, "default_value", -1, Some(50.0))?;

        // Save and reopen to verify full .blend persistence.
        let saved = engine.exact_save().to_vec();
        let mut reopened = NativeEngine::from_bytes(&saved)?;

        for (f, exp_emit, exp_val, exp_col, exp_drv, exp_rough, exp_world) in [
            (
                1,
                0.1_f32,
                0.25_f32,
                [0.1_f32, 0.2, 0.9, 1.0],
                1.0 / 60.0,
                0.2_f32,
                0.05_f32,
            ),
            (
                30,
                0.543_f32,
                1.19_f32,
                [0.5_f32, 0.3, 0.4, 1.0],
                0.5_f32,
                0.555_f32,
                0.76_f32,
            ),
            (
                50,
                0.8_f32,
                1.75_f32,
                [0.9_f32, 0.4, 0.1, 1.0],
                50.0 / 60.0,
                0.8_f32,
                1.25_f32,
            ),
            (
                60,
                0.8_f32,
                1.75_f32,
                [0.9_f32, 0.4, 0.1, 1.0],
                1.0_f32,
                0.8_f32,
                1.25_f32,
            ),
        ] {
            reopened.frame_set(f)?;
            let m1 = reopened.find(Kind::Material, "EmitMat")?;
            let t1 = reopened.node_tree(m1)?.unwrap();
            let s1 = reopened
                .animated_values(
                    t1,
                    "nodes[\"Emission\"].inputs[\"Strength\"].default_value",
                    1,
                )?
                .unwrap()[0]
                .unwrap();
            let s1_idx = reopened
                .animated_values(t1, "nodes[\"Emission\"].inputs[1].default_value", 1)?
                .unwrap()[0]
                .unwrap();
            assert!((s1 - s1_idx).abs() < 1e-6);
            if matches!(f, 1 | 50 | 60) {
                assert!((s1 - exp_emit).abs() < 1e-5, "f={f} emit={s1}");
            } else {
                assert!(s1 > 0.15 && s1 < 0.75, "f={f} interpolated emit={s1}");
            }

            let m2 = reopened.find(Kind::Material, "MultiMat")?;
            let t2 = reopened.node_tree(m2)?.unwrap();
            let v_read = reopened
                .animated_values(t2, "nodes[\"Value\"].outputs[\"Value\"].default_value", 1)?
                .unwrap()[0]
                .unwrap();
            let c_read: Vec<f32> = reopened
                .animated_values(
                    t2,
                    "nodes[\"Principled BSDF\"].inputs[\"Base Color\"].default_value",
                    4,
                )?
                .unwrap()
                .into_iter()
                .map(Option::unwrap)
                .collect();
            let d_read = reopened
                .animated_values(
                    t2,
                    "nodes[\"Principled BSDF\"].inputs[\"Emission Strength\"].default_value",
                    1,
                )?
                .unwrap()[0]
                .unwrap();
            let r_read = reopened
                .animated_values(
                    t2,
                    "nodes[\"Principled BSDF\"].inputs[\"Roughness\"].default_value",
                    1,
                )?
                .unwrap()[0]
                .unwrap();
            assert!((d_read - exp_drv).abs() < 1e-5, "f={f} drv={d_read}");
            if matches!(f, 1 | 50 | 60) {
                assert!((v_read - exp_val).abs() < 1e-5, "f={f} val={v_read}");
                assert!((r_read - exp_rough).abs() < 1e-5, "f={f} rough={r_read}");
                for i in 0..4 {
                    assert!(
                        (c_read[i] - exp_col[i]).abs() < 1e-5,
                        "f={f} col[{i}]={}",
                        c_read[i]
                    );
                }
            } else {
                let _ = (exp_val, exp_col, exp_rough, exp_world);
                assert!(v_read > 0.3 && v_read < 1.7);
                assert!(r_read > 0.22 && r_read < 0.78);
            }

            // Verify BSG1 evaluated MaterialGraph and World shader hashes & parameters update per frame!
            let bsg = crate::scene::rebuild(&reopened.snapshot()).unwrap();
            let emit_graph = bsg
                .materials
                .values()
                .find(|g| g.nodes.values().any(|n| n.ty == "emission"))
                .expect("emission material in BSG1");
            let emit_node_bsg = emit_graph
                .nodes
                .values()
                .find(|n| n.ty == "emission")
                .unwrap();
            assert_eq!(
                emit_node_bsg.params.get("strength"),
                Some(&ShaderValue::F32(s1))
            );
            let world_bytes = bsg
                .resources
                .bytes(bsg.world.shader)
                .expect("world shader slab");
            let strings_h: [u8; 32] = world_bytes[32..64].try_into().unwrap();
            let strings_bytes = bsg.resources.bytes(strings_h).expect("world strings slab");
            let world_graph =
                ba_scene_graph::MaterialGraph::decode(world_bytes, strings_bytes).unwrap();
            let bg_node = world_graph
                .nodes
                .values()
                .find(|n| n.ty == "background_shader")
                .unwrap();
            if matches!(f, 1 | 50 | 60) {
                assert_eq!(
                    bg_node.params.get("strength"),
                    Some(&ShaderValue::F32(exp_world))
                );
            }
        }
        Ok(())
    }

    #[test]
    fn keyed_render_time_preserves_authored_shutter_and_samples_evaluated_scene() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(
            &ResetSpec { factory: true, ..Default::default() }.encode()?,
        )?;
        let scene = engine.active_scene()?;
        for (frame, shutter, position, samples) in [(1., 0.05, "START", 1), (5., 1.5, "END", 16)] {
            engine.set_json(scene, "render.motion_blur_shutter", serde_json::json!(shutter))?;
            engine.set_json(scene, "render.motion_blur_position", serde_json::json!(position))?;
            engine.set_json(scene, "cycles.samples", serde_json::json!(samples))?;
            for path in ["render.motion_blur_shutter", "render.motion_blur_position", "cycles.samples"] {
                engine.keyframe_insert(scene, path, -1, Some(frame))?;
            }
        }
        let shutter = |engine: &NativeEngine| -> Result<(f32, i64)> {
            let value = engine.value(scene)?;
            Ok((value.float("r.blurfac"), value.int("r.motion_blur_position")))
        };
        engine.frame_set(1)?;
        assert_eq!(shutter(&engine)?, (0.05, 1));
        assert_eq!(engine.render_cycles_samples(scene)?, 1);

        engine.frame_set_for_render(5)?;
        assert_eq!(shutter(&engine)?, (0.05, 1));
        assert_eq!(engine.render_cycles_samples(scene)?, 16);

        engine.frame_set(5)?;
        assert_eq!(shutter(&engine)?, (1.5, 2));
        engine.frame_set(3)?;
        let (width, position) = shutter(&engine)?;
        assert!((width - 0.775).abs() < 1e-6);
        assert_eq!(position, 1);
        assert_eq!(engine.render_cycles_samples(scene)?, 9);
        Ok(())
    }

    #[test]
    fn adaptive_sampling_and_dither_roundtrip_blend_to_cycles_profile() -> Result<()> {
        use std::process::Command;

        let mut engine = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()?,
        )?;
        let scene = engine.active_scene()?;
        assert_eq!(
            engine.get_json(scene, "cycles.use_adaptive_sampling")?,
            serde_json::json!(true)
        );
        assert_eq!(
            engine.get_json(scene, "cycles.adaptive_threshold")?,
            serde_json::json!(0.01)
        );
        assert_eq!(
            engine.get_json(scene, "cycles.adaptive_min_samples")?,
            serde_json::json!(0)
        );
        engine.set_json(
            scene,
            "cycles.use_adaptive_sampling",
            serde_json::json!(true),
        )?;
        engine.set_json(scene, "cycles.adaptive_threshold", serde_json::json!(0.02))?;
        engine.set_json(scene, "cycles.adaptive_min_samples", serde_json::json!(16))?;
        engine.set_json(scene, "render.dither_intensity", serde_json::json!(1.25))?;

        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let sc_re = reopened.active_scene()?;
        assert_eq!(
            reopened.get_json(sc_re, "cycles.use_adaptive_sampling")?,
            serde_json::json!(true)
        );
        assert_eq!(
            reopened.get_json(sc_re, "cycles.adaptive_threshold")?,
            serde_json::json!(f64::from(0.02_f32))
        );
        assert_eq!(
            reopened.get_json(sc_re, "cycles.adaptive_min_samples")?,
            serde_json::json!(16)
        );
        let bsg_on = crate::scene::rebuild(&reopened.snapshot()).unwrap();
        assert!(
            bsg_on.provenance.contains("\ncycles-v2 1 0.02 16 1.25"),
            "provenance={:?}",
            bsg_on.provenance
        );

        let mut off_engine = NativeEngine::from_bytes(reopened.exact_save())?;
        let sc_off = off_engine.active_scene()?;
        off_engine.set_json(
            sc_off,
            "cycles.use_adaptive_sampling",
            serde_json::json!(false),
        )?;
        off_engine.set_json(sc_off, "cycles.adaptive_threshold", serde_json::json!(0.01))?;
        off_engine.set_json(sc_off, "cycles.adaptive_min_samples", serde_json::json!(0))?;
        off_engine.set_json(sc_off, "render.dither_intensity", serde_json::json!(0.0))?;
        let bsg_off = crate::scene::rebuild(&off_engine.snapshot()).unwrap();
        assert!(
            !bsg_off.provenance.contains("\ncycles-v2 "),
            "provenance={:?}",
            bsg_off.provenance
        );

        // Compile and run the C++ CyclesProfile::read against both provenances and a legacy BSG1 header.
        let dir = tempfile::tempdir()?;
        let cpp = dir.path().join("check_profile.cpp");
        let bin = dir
            .path()
            .join(format!("check_profile{}", std::env::consts::EXE_SUFFIX));
        let worker_dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../native/ba-cycles-worker");
        std::fs::write(
            &cpp,
            r#"#include "cycles_profile.h"
#include <cassert>
#include <cmath>
#include <string>

int main(int argc, char **argv) {
  assert(argc == 3);
  const auto p_raw = ba::CyclesProfile::read("ba-core native");
  assert(!p_raw.adaptive_sampling);
  assert(std::fabs(p_raw.adaptive_threshold - 0.01f) < 1e-6f);
  assert(p_raw.adaptive_min_samples == 0);
  assert(p_raw.dither == 0.0f);

  const auto p_on = ba::CyclesProfile::read(argv[1]);
  assert(p_on.adaptive_sampling);
  assert(std::fabs(p_on.adaptive_threshold - 0.02f) < 1e-6f);
  assert(p_on.adaptive_min_samples == 16);
  assert(std::fabs(p_on.dither - 1.25f) < 1e-6f);

  const auto p_off = ba::CyclesProfile::read(argv[2]);
  assert(!p_off.adaptive_sampling);
  assert(std::fabs(p_off.adaptive_threshold - 0.01f) < 1e-6f);
  assert(p_off.adaptive_min_samples == 0);
  assert(p_off.dither == 0.0f);
  return 0;
}
"#,
        )?;
        let cxx = std::env::var_os("CXX").unwrap_or_else(|| {
            if cfg!(target_env = "msvc") {
                "cl".into()
            } else {
                "c++".into()
            }
        });
        let mut cmd = Command::new(cxx);
        cmd.current_dir(dir.path());
        if cfg!(target_env = "msvc") {
            cmd.args(["/EHsc", "/std:c++20"])
                .arg(format!("/I{}", worker_dir.display()))
                .arg(format!("/Fe:{}", bin.display()))
                .arg(&cpp);
        } else {
            cmd.args(["-std=c++20"])
                .arg(format!("-I{}", worker_dir.display()))
                .arg(&cpp)
                .arg("-o")
                .arg(&bin);
        }
        assert!(
            cmd.status()?.success(),
            "failed to compile CyclesProfile C++ roundtrip check"
        );
        assert!(
            Command::new(&bin)
                .arg(&bsg_on.provenance)
                .arg(&bsg_off.provenance)
                .status()?
                .success(),
            "CyclesProfile::read C++ roundtrip assertion failed"
        );
        Ok(())
    }
}
