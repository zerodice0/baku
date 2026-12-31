//! Saved-frame simulation and mesh cache application to authored geometry.
//!
//! Supports fixed-topology point/mesh caches (`.bphys`, MDD, PC2) as well as
//! fixed- and varying-topology `MESH_SEQUENCE_CACHE` archives in Alembic Ogawa
//! (`.abc`) and OpenUSD (`.usd`, `.usda`, `.usdc`). Archive handles are
//! memory-mapped and cached across frame evaluations, invalidated automatically
//! when a file's metadata changes.

use ba_blend::{
    Blend, Value,
    mesh::{
        AttributeValues, GenericAttribute, Mesh, MeshDomain,
        cache::{
            self, AlembicArchive, MeshCacheFormat, MeshSeqReadOptions, PointCacheKind,
        },
        usd::{self, UsdStage},
    },
    scene::Object,
};
use glam::Vec3;
use memmap2::Mmap;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use crate::blend_bridge::{external_metadata, external_open, external_path};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

#[path = "cache_geometry/live.rs"]
mod live;
pub(in crate::blend_bridge) use live::LivePhysics;

pub(super) fn bake_deformable(
    file: &Blend<'_>, dir: &Path, scene: Value<'_>, object: &Object, modifier: Value<'_>,
    range: [i32;3], cancelled: impl FnMut() -> bool,
    write: impl FnMut(i32, &[Vec3], &[Vec3], &[[f32;3]]),
) -> anyhow::Result<()> {
    LivePhysics::bake(file, dir, scene, object, modifier, range, cancelled, write)
}

const PTCACHE_BAKED: i64 = 1;
const PTCACHE_DISK: i64 = 1 << 6;
const PTCACHE_EXTERNAL: i64 = 1 << 9;

// Blender `MeshSeqCacheModifierData.read_flag` bits (DNA_modifier_types.h).
const MOD_MESHSEQ_READ_VERT: i64 = 1 << 0;
const MOD_MESHSEQ_READ_POLY: i64 = 1 << 1;
const MOD_MESHSEQ_READ_UV: i64 = 1 << 2;
const MOD_MESHSEQ_READ_COLOR: i64 = 1 << 3;
const MOD_MESHSEQ_INTERPOLATE_VERTICES: i64 = 1 << 4;
const MOD_MESHSEQ_READ_ATTRIBUTES: i64 = 1 << 5;

// Blender `CacheFile.velocity_unit` enum values (DNA_cachefile_types.h).
const CACHEFILE_VELOCITY_UNIT_FRAME: i64 = 0;

/// Number of recently used archive handles kept open in the process-wide LRU
/// pool (bounds open mappings during long `is_sequence` scrubs without ever
/// rejecting a file of any size).
const ARCHIVE_CACHE_SLOTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn from_meta(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
        }
    }
}

#[derive(Clone, Default)]
pub(in crate::blend_bridge) struct ExternalCacheInputs(HashMap<PathBuf, Option<FileStamp>>);

impl ExternalCacheInputs {
    pub(in crate::blend_bridge) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(in crate::blend_bridge) fn replay_if_current(&self) -> bool {
        if self.is_empty() { return true; }
        if !super::external_reads_allowed() { return false; }
        let same = self.0.iter().all(|(path, expected)| {
            let stamp = external_metadata(path).ok().filter(|m| m.is_file()).as_ref().map(FileStamp::from_meta);
            stamp == *expected
        });
        if same { self.replay(); }
        same
    }

    pub(in crate::blend_bridge) fn extend(&mut self, new: Self) {
        self.0.extend(new.0);
    }

    fn replay(&self) {
        CACHE_INPUTS.with_borrow_mut(|capture| {
            if let Some(parent) = capture {
                for (path, stamp) in &self.0 {
                    if !parent.0.contains_key(path) {
                        parent.0.insert(path.clone(), *stamp);
                    }
                }
            }
        });
    }

    pub(in crate::blend_bridge) fn unchanged(&self) -> bool {
        self.0.iter().all(|(path, expected)| {
            expected.as_ref().is_some_and(|expected| {
                external_metadata(path).is_ok_and(|meta| {
                    meta.is_file() && FileStamp::from_meta(&meta) == *expected
                })
            })
        })
    }
}

thread_local! {
    static CACHE_INPUTS: RefCell<Option<ExternalCacheInputs>> = const { RefCell::new(None) };
    static FRESH_ARCHIVES: Cell<bool> = const { Cell::new(false) };
}

pub(in crate::blend_bridge) struct CacheInputCapture {
    previous: Option<ExternalCacheInputs>,
    active: bool,
}

impl CacheInputCapture {
    pub(in crate::blend_bridge) fn begin(active: bool) -> Self {
        let previous = active.then(|| CACHE_INPUTS.replace(Some(ExternalCacheInputs::default()))).flatten();
        Self { previous, active }
    }

    pub(in crate::blend_bridge) fn finish(mut self) -> ExternalCacheInputs {
        let inputs = self.take();
        if let Some(inputs) = inputs {
            // A nested scene evaluation contributes to the enclosing scene.
            inputs.replay();
            inputs
        } else {
            ExternalCacheInputs::default()
        }
    }

    fn take(&mut self) -> Option<ExternalCacheInputs> {
        std::mem::take(&mut self.active).then(|| CACHE_INPUTS.replace(self.previous.take())).flatten()
    }
}

impl Drop for CacheInputCapture {
    fn drop(&mut self) {
        self.take();
    }
}

pub(crate) fn with_fresh_cache_archives<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) { FRESH_ARCHIVES.set(self.0); }
    }
    let _reset = Reset(FRESH_ARCHIVES.replace(true));
    f()
}

fn record_cache_input(path: &Path, metadata: impl FnOnce() -> Option<FileStamp>) {
    CACHE_INPUTS.with_borrow_mut(|capture| {
        if let Some(inputs) = capture
            && !inputs.0.contains_key(path)
        {
            inputs.0.insert(path.to_path_buf(), metadata());
        }
    });
}

pub(in crate::blend_bridge) fn note_external_cache(path: &Path) {
    record_cache_input(path, || external_metadata(path).ok().filter(|m| m.is_file()).as_ref().map(FileStamp::from_meta));
}

pub(in crate::blend_bridge) fn read_external_cache(path: &Path) -> Option<Vec<u8>> {
    note_external_cache(path);
    let path = external_path(path).ok()?;
    cache::read_file_bounded(path.as_ref())
}

pub(in crate::blend_bridge) enum MappedBytes {
    Mmap(Mmap),
    Owned(Vec<u8>),
}

impl MappedBytes {
    fn open(path: &Path, len: u64) -> Option<Self> {
        if len == 0 {
            return Some(Self::Owned(Vec::new()));
        }
        if let Ok(file) = external_open(path) {
            // SAFETY: Read-only mapping of a regular cache file; callers treat
            // the bytes as immutable and validate every offset/span.
            if let Ok(mmap) = unsafe { Mmap::map(&file) } {
                return Some(Self::Mmap(mmap));
            }
        }
        read_external_cache(path).map(Self::Owned)
    }

    #[inline]
    pub(in crate::blend_bridge) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Mmap(m) => m,
            Self::Owned(v) => v,
        }
    }
}

#[derive(Clone)]
enum CachedArchive {
    Alembic {
        bytes: Arc<MappedBytes>,
        index: Arc<AlembicArchive>,
    },
    Usd {
        stage: Arc<UsdStage>,
    },
}

struct ArchiveEntry {
    stamp: FileStamp,
    last_used: u64,
    archive: CachedArchive,
}

#[derive(Default)]
struct ArchivePool {
    tick: u64,
    entries: HashMap<PathBuf, ArchiveEntry>,
}

impl ArchivePool {
    fn get(&mut self, path: &Path, stamp: FileStamp) -> Option<CachedArchive> {
        let entry = self.entries.get_mut(path)?;
        if entry.stamp != stamp {
            self.entries.remove(path);
            return None;
        }
        self.tick = self.tick.wrapping_add(1);
        entry.last_used = self.tick;
        Some(entry.archive.clone())
    }

    fn insert(&mut self, path: PathBuf, stamp: FileStamp, archive: CachedArchive) {
        if self.entries.len() >= ARCHIVE_CACHE_SLOTS
            && !self.entries.contains_key(&path)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(
            path,
            ArchiveEntry {
                stamp,
                last_used: self.tick,
                archive,
            },
        );
    }
}

fn archive_pool() -> &'static Mutex<ArchivePool> {
    static POOL: OnceLock<Mutex<ArchivePool>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(ArchivePool::default()))
}

pub(in crate::blend_bridge) fn mapped_ogawa(path: &Path) -> anyhow::Result<Arc<MappedBytes>> {
    if let Ok((bytes, _)) = open_alembic_cached(path) { return Ok(bytes); }
    let info = external_metadata(path)?;
    anyhow::ensure!(info.is_file() && info.len() <= ba_alembic::MAX_FILE_BYTES, "invalid Alembic layer file size");
    MappedBytes::open(path, info.len()).map(Arc::new).ok_or_else(|| anyhow::anyhow!("could not map Alembic layer"))
}

fn open_alembic_cached(
    path: &Path,
) -> std::result::Result<(Arc<MappedBytes>, Arc<AlembicArchive>), String> {
    let meta = external_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .ok_or_else(|| "could not stat cache file".to_owned())?;
    let stamp = FileStamp::from_meta(&meta);
    if !FRESH_ARCHIVES.get() && let Ok(mut pool) = archive_pool().lock()
        && let Some(CachedArchive::Alembic { bytes, index }) = pool.get(path, stamp)
    {
        return Ok((bytes, index));
    }
    let bytes = Arc::new(
        MappedBytes::open(path, meta.len())
            .ok_or_else(|| "could not read cache file".to_owned())?,
    );
    let index = Arc::new(AlembicArchive::parse(bytes.as_slice())?);
    if let Ok(mut pool) = archive_pool().lock() {
        pool.insert(
            path.to_path_buf(),
            stamp,
            CachedArchive::Alembic {
                bytes: Arc::clone(&bytes),
                index: Arc::clone(&index),
            },
        );
    }
    Ok((bytes, index))
}

fn open_usd_cached(path: &Path) -> std::result::Result<Option<Arc<UsdStage>>, String> {
    let meta = external_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .ok_or_else(|| "could not stat cache file".to_owned())?;
    let stamp = FileStamp::from_meta(&meta);
    if !FRESH_ARCHIVES.get() && let Ok(mut pool) = archive_pool().lock()
        && let Some(CachedArchive::Usd { stage }) = pool.get(path, stamp)
    {
        return Ok(Some(stage));
    }
    let bytes = MappedBytes::open(path, meta.len())
        .ok_or_else(|| "could not read cache file".to_owned())?;
    let Some(stage) = usd::parse_usd_stage(bytes.as_slice())?.into_cache_stage() else { return Ok(None); };
    let stage = Arc::new(stage);
    if let Ok(mut pool) = archive_pool().lock() {
        pool.insert(
            path.to_path_buf(),
            stamp,
            CachedArchive::Usd {
                stage: Arc::clone(&stage),
            },
        );
    }
    Ok(Some(stage))
}

/// Full per-frame evaluated mesh from a `MESH_SEQUENCE_CACHE` modifier
/// (Alembic Ogawa or USD), together with generic attributes and optional
/// per-vertex velocities in Z-up object-local units/second.
#[derive(Clone, Debug)]
pub(in crate::blend_bridge) struct StagedCache {
    pub mesh: Mesh,
    pub generic_attributes: Vec<GenericAttribute>,
    pub velocities: Option<Vec<[f32; 3]>>,
    pub topology_varying: bool,
    pub warnings: Vec<String>,
}

impl StagedCache {
    pub(in crate::blend_bridge) fn motion_velocities(&self) -> Option<&[[f32; 3]]> {
        self.velocities.as_deref().or_else(|| {
            self.generic_attributes.iter().find_map(|attr| {
                if attr.name == "velocity" && attr.domain == MeshDomain::Point
                    && let AttributeValues::Vector(values) = &attr.values
                {
                    Some(values.as_slice())
                } else {
                    None
                }
            })
        }).filter(|values| {
            values.len() == self.mesh.positions.len() && values.iter().flatten().all(|x| x.is_finite())
        })
    }
}

pub(super) fn is_cache_modifier(kind: &str) -> bool {
    matches!(
        kind,
        "CLOTH" | "SOFT_BODY" | "MESH_CACHE" | "MESH_SEQUENCE_CACHE"
    )
}

pub(super) fn apply_paint(
    file: &Blend<'_>, nodes: &super::NodesContext<'_>, object: &Object, modifier: Value<'_>, mesh: &mut Mesh,
) -> anyhow::Result<()> {
    thread_local! { static PAINT_STACK: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) }; }
    struct Visit;
    impl Drop for Visit {
        fn drop(&mut self) { PAINT_STACK.with(|stack| { stack.borrow_mut().pop(); }); }
    }

    let Some(scene) = scene(file) else { return Ok(()); };
    let dir = nodes.simzone_dir.unwrap_or_else(|| Path::new("."));
    let frame = nodes.paint_frame.unwrap_or_else(|| scene.int("r.cfra") as f32 + scene.float("r.subframe"));
    anyhow::ensure!(
        PAINT_STACK.with(|stack| {
            let mut stack = stack.borrow_mut();
            if stack.contains(&modifier.old()) { return false; }
            stack.push(modifier.old());
            true
        }),
        "cyclic Dynamic Paint brush dependency"
    );
    let _visit = Visit;
    if let Some((revision, programs)) = nodes.paint_programs {
        let mut physics = programs.lock().unwrap_or_else(|error| error.into_inner());
        physics.revise(revision, file.evaluation());
        physics.paint(file, dir, nodes.point_cache_stem, scene, object, modifier, mesh, f64::from(frame))
    } else {
        LivePhysics::default().paint(file, dir, nodes.point_cache_stem, scene, object, modifier, mesh, f64::from(frame))
    }
}

/// Non-leading cloth and soft-body stages consume the polygon cage made by earlier modifiers.
pub(super) fn apply_deformable(
    file: &Blend<'_>, nodes: &super::NodesContext<'_>, object: &Object,
    summary: &ba_blend::scene::ModifierSummary, modifier: Value<'_>, mesh: &mut Mesh,
    warnings: &mut Vec<String>,
) -> anyhow::Result<bool> {
    let Some(scene) = scene(file) else { return Ok(false); };
    let dir = nodes.simzone_dir.unwrap_or_else(|| Path::new("."));
    let frame = f64::from(nodes.paint_frame.unwrap_or_else(|| scene.int("r.cfra") as f32 + scene.float("r.subframe")));
    let cache = point_cache_value(file, object, &summary.kind, modifier);
    let start = cache.map_or_else(|| scene.int("r.sfra"), |cache| cache.int("startframe"));
    if mesh.positions.is_empty() || frame.trunc() < start as f64
        || (frame.trunc() == start as f64 && cache.is_none_or(|c| c.int("flag") & (PTCACHE_BAKED | PTCACHE_EXTERNAL) == 0))
    {
        return Ok(false);
    }
    let world = nodes.worlds.get(&object.old).copied()
        .unwrap_or_else(|| glam::Mat4::from_cols_array_2d(&object.matrix_world));
    let mut sample = point_cache_positions(file, object, &summary.kind, modifier, mesh, dir, nodes.point_cache_stem, frame);
    if let Some(points) = &mut sample {
        let inverse = world.inverse();
        anyhow::ensure!(inverse.is_finite(), "non-invertible deformable object transform");
        for point in points { *point = inverse.transform_point3((*point).into()).to_array(); }
    } else if cache.is_none_or(|c| c.int("flag") & (PTCACHE_BAKED | PTCACHE_EXTERNAL) == 0) {
        let members = crate::blend_bridge::members(scene);
        let evaluate = |physics: &mut LivePhysics, warnings: &mut Vec<String>| {
            physics.deform(file, dir, scene, members.as_ref(), object, modifier, cache, frame, world, warnings)
        };
        sample = if let Some((revision, program)) = nodes.paint_programs {
            let mut physics = program.lock().unwrap_or_else(|error| error.into_inner());
            physics.revise(revision, file.evaluation());
            evaluate(&mut physics, warnings)?
        } else {
            evaluate(&mut LivePhysics::default(), warnings)?
        };
    }
    let Some(positions) = sample else { return Ok(false); };
    anyhow::ensure!(positions.len() == mesh.positions.len() && positions.iter().flatten().all(|p| p.is_finite()),
        "deformable solver output does not match the modifier cage");
    mesh.positions = positions.into();
    mesh.normals.clear();
    mesh.custom_normals = None;
    Ok(true)
}

/// Saved scene FPS (frs_sec / frs_sec_base), fallback 24.
pub(in crate::blend_bridge) fn saved_fps(file: &Blend<'_>) -> f64 {
    let Some(scene) = scene(file) else {
        return 24.0;
    };
    let Some(r) = scene.field("r") else {
        return 24.0;
    };
    let sec = r.int("frs_sec");
    let base = f64::from(r.float("frs_sec_base"));
    if sec > 0 && base.is_finite() && base > 0.0 {
        sec as f64 / base
    } else {
        24.0
    }
}

fn scene<'a>(file: &'a Blend<'_>) -> Option<Value<'a>> {
    file.ids("GLOB")
        .next()
        .and_then(|v| v.follow("curscene"))
        .filter(|v| v.ty() == "Scene")
        .or_else(|| file.ids("SC").next())
}

pub(in crate::blend_bridge) fn c_string(v: Value<'_>, name: &str) -> String {
    let Some(field) = v.field(name) else {
        return String::new();
    };
    let bytes = field.bytes();
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn resolve_path(raw: &str, dir: &Path) -> Option<PathBuf> {
    let relative = Path::new(raw.strip_prefix("//").unwrap_or(raw));
    if raw.is_empty()
        || relative.components().any(|c| {
            !matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        return None;
    }
    crate::blend_bridge::note_external_lookup();
    let root = dir.canonicalize().ok()?;
    let resolved = root.join(relative).canonicalize().ok()?;
    resolved.starts_with(root).then_some(resolved)
}

fn hex_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len() * 2);
    for byte in name.bytes() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02X}");
    }
    out
}

/// Resolve a `CacheFile.filepath` against the document directory (for `//...`
/// Blender-relative paths) or as an absolute path on disk.
pub(in crate::blend_bridge) fn resolve_cache_file_path(raw: &str, dir: &Path) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    let path = dir.join(raw.strip_prefix("//").unwrap_or(raw));
    let meta = external_metadata(&path).ok().filter(|m| m.is_file());
    record_cache_input(&path, || meta.as_ref().map(FileStamp::from_meta));
    meta.map(|_| path)
}

/// Substitute an integer frame number into a file-sequence path such as
/// `sim_####.usd` or `sim_0001.usd`.
pub(in crate::blend_bridge) fn substitute_sequence_frame(raw: &str, frame: i32) -> String {
    let Some(slash) = raw.rfind(['/', '\\']).map(|i| i + 1).or(Some(0)) else {
        return raw.to_owned();
    };
    let (prefix, filename) = raw.split_at(slash);
    let (stem, ext) = match filename.rsplit_once('.') {
        Some((s, e)) => (s, format!(".{e}")),
        None => (filename, String::new()),
    };
    if let Some(hash_end) = stem.rfind('#') {
        let hash_start = stem[..=hash_end]
            .rfind(|c| c != '#')
            .map_or(0, |i| i + 1);
        let width = hash_end - hash_start + 1;
        return format!(
            "{prefix}{}{frame:0width$}{}{ext}",
            &stem[..hash_start],
            &stem[hash_end + 1..]
        );
    }
    if let Some(digit_end) = stem.rfind(|c: char| c.is_ascii_digit()) {
        let digit_start = stem[..=digit_end]
            .rfind(|c: char| !c.is_ascii_digit())
            .map_or(0, |i| i + 1);
        let width = digit_end - digit_start + 1;
        return format!(
            "{prefix}{}{frame:0width$}{}{ext}",
            &stem[..digit_start],
            &stem[digit_end + 1..]
        );
    }
    raw.to_owned()
}

/// Stage leading cache deformations alongside saved-frame armature
/// samples. The document directory is available here, before mesh users
/// share cages. Never resolve paths relative to the process working directory.
pub(in crate::blend_bridge) fn stage(
    file: &Blend<'_>,
    dir: &Path,
    stem: Option<&std::ffi::OsStr>,
    objects: &[Object],
    frame: f32,
    positions: &mut HashMap<u64, ba_scene_graph::MeshArray<[f32; 3]>>,
    cache_meshes: &mut HashMap<u64, StagedCache>,
    warnings: &mut Vec<String>,
    live: Option<(u64, &Mutex<LivePhysics>)>,
    owners: Option<&std::collections::HashSet<u64>>,
) {
    let active = |modifier| super::modifier_visible(file, modifier);
    let requested = |o: &Object| owners.is_none_or(|ids| ids.contains(&o.old));
    if !objects.iter().filter(|o| requested(o)).any(|o| {
        o.modifiers
            .iter()
            .any(|m| active(m) && is_cache_modifier(&m.kind))
    }) {
        return;
    }
    let source_scene = scene(file);
    let members = source_scene.and_then(crate::blend_bridge::members);
    let mut local = LivePhysics::default();
    let mut retained = live.map(|(revision, cache)| {
        let mut guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        guard.revise(revision, file.evaluation());
        guard
    });
    let live = retained.as_deref_mut().unwrap_or(&mut local);
    let fps = saved_fps(file);
    let frame = f64::from(frame);
    for object in objects.iter().filter(|o| requested(o)) {
        if members
            .as_ref()
            .is_some_and(|set| !set.contains(&object.old))
        {
            continue;
        }
        let Some(m) = object
            .modifiers
            .iter()
            .find(|m| active(m) && !super::skip_in_stack(&m.kind))
        else {
            continue;
        };
        if !is_cache_modifier(&m.kind) {
            continue;
        }
        let Some(value) = file.get(m.old) else {
            continue;
        };
        if m.kind == "MESH_SEQUENCE_CACHE" {
            match stage_sequence_cache(object, &m.name, value, file, dir, frame, fps) {
                SeqCacheOutcome::FullMesh(staged) => {
                    let mut staged = *staged;
                    warnings.append(&mut staged.warnings);
                    cache_meshes.insert(object.old, staged);
                }
                SeqCacheOutcome::Positions(sample) => {
                    positions.insert(object.old, sample.into());
                }
                SeqCacheOutcome::Warn(msg) => {
                    warnings.push(msg);
                }
                SeqCacheOutcome::Disabled => {}
            }
            continue;
        }
        let Some(raw) = file.get(object.data).filter(|x| x.ty() == "Mesh") else {
            continue;
        };
        let cost = raw
            .int("verts_num")
            .max(raw.int("totvert"))
            .max(raw.int("corners_num"))
            .max(raw.int("totloop"));
        if cost <= 0 {
            continue;
        }
        let Ok(mut mesh) = file.mesh(object.data) else {
            continue;
        };
        let vertex_count = mesh.positions.len();
        let point_cache = point_cache_value(file, object, &m.kind, value);
        let first = point_cache.map(|cache| cache.int("startframe"))
            .or_else(|| source_scene.map(|scene| scene.int("r.sfra")));
        if matches!(m.kind.as_str(), "CLOTH" | "SOFT_BODY") && first.is_some_and(|first| {
            frame.floor() < first as f64 || (frame.floor() == first as f64
                && point_cache.is_none_or(|c| c.int("flag") & (PTCACHE_BAKED | PTCACHE_EXTERNAL) == 0))
        }) {
            let authored = if raw.ptr("key") != 0 {
                crate::blend_bridge::shapes::positions_for_object(file, object.old, &mesh, frame as f32).ok()
            } else { None };
            positions.insert(object.old, authored.unwrap_or_else(|| std::mem::take(mesh.positions.make_mut())).into());
            continue;
        }
        let sample = match m.kind.as_str() {
            "CLOTH" | "SOFT_BODY" => point_cache_positions(
                file, object, &m.kind, value, &mesh, dir, stem, frame,
            )
            .and_then(|mut points| {
                // Soft-body and cloth caches store simulated world positions.
                let inverse = glam::Mat4::from_cols_array_2d(&object.matrix_world).inverse();
                if !inverse.is_finite() {
                    return None;
                }
                for p in &mut points {
                    *p = inverse.transform_point3((*p).into()).to_array();
                }
                Some(points)
            })
            .or_else(|| {
                if point_cache.is_some_and(|cache| cache.int("flag") & (PTCACHE_BAKED | PTCACHE_EXTERNAL) != 0) {
                    let authored = if raw.ptr("key") != 0 {
                        crate::blend_bridge::shapes::positions_for_object(file, object.old, &mesh, frame as f32).ok()
                    } else { None };
                    return Some(authored.unwrap_or_else(|| std::mem::take(mesh.positions.make_mut())));
                }
                let offset = if m.kind == "CLOTH" {
                    free_cloth_offset(file, objects, members.as_ref(), object, value, raw, frame)
                } else {
                    uniform_soft_body_offset(file, objects, members.as_ref(), object, value, raw, frame)
                };
                match offset {
                    Some(offset) => {
                        if offset != glam::Vec3::ZERO {
                            for point in &mut mesh.positions {
                                *point = (glam::Vec3::from_array(*point) + offset).to_array();
                            }
                        }
                        Some(std::mem::take(mesh.positions.make_mut()))
                    }
                    None => {
                        let scene = source_scene?;
                        let world = glam::Mat4::from_cols_array_2d(&object.matrix_world);
                        match live.deform(file, dir, scene, members.as_ref(), object, value, point_cache, frame, world, warnings) {
                            Ok(positions) => positions,
                            Err(error) => {
                                warnings.push(format!("Object '{}': {} '{}': {error:#}", object.name, m.kind, m.name));
                                None
                            }
                        }
                    }
                }
            }),
            "MESH_CACHE" => mesh_cache_positions(value, &mesh, &mesh, dir, frame, fps),
            _ => None,
        };
        if let Some(sample) = sample
            && sample.len() == vertex_count
            && sample.iter().flatten().all(|c| c.is_finite())
        {
            positions.insert(object.old, sample.into());
        } else if m.kind == "MESH_CACHE" {
            let raw_path = c_string(value, "filepath");
            warnings.push(format!(
                "Object '{}': MESH_CACHE '{}' could not load cache file '{}' — geometry will hold authored mesh",
                object.name, m.name, raw_path
            ));
        }
    }
}

/// With no constraints, contact, prestrain or nonuniform loads, all vertices
/// have the same acceleration and drag. The spring forces are exactly zero;
/// solve the translational mode of Blender's implicit mass-spring step.
fn free_cloth_offset(
    file: &Blend<'_>,
    objects: &[Object],
    members: Option<&std::collections::HashSet<u64>>,
    object: &Object,
    modifier: Value<'_>,
    raw_mesh: Value<'_>,
    frame: f64,
) -> Option<glam::Vec3> {
    let cache = point_cache_value(file, object, "CLOTH", modifier)?;
    let start = cache.int("startframe") as f64;
    let end = cache.int("endframe") as f64;
    if !frame.is_finite() || end < start {
        return None;
    }
    if frame < start + 1.0 {
        return Some(glam::Vec3::ZERO);
    }
    let sim = modifier.follow("sim_parms")?;
    let collisions = modifier.follow("coll_parms")?.int("flags");
    const NONUNIFORM: i64 = (1 << 4) | (1 << 5) | (1 << 14) | (1 << 15);
    if cache.int("flag") & (PTCACHE_BAKED | PTCACHE_DISK | PTCACHE_EXTERNAL) != 0
        || cache.list("mem_cache").next().is_some()
        || sim.int("flags") & NONUNIFORM != 0
        || sim.int("vgroup_mass") != 0
        || sim.int("shapekey_rest") != 0
        || sim.float("shrink_min") != 0.0
        || (sim.int("vgroup_shrink") != 0 && sim.float("shrink_max") != 0.0)
        || collisions & (1 << 2) != 0
        || raw_mesh.ptr("key") != 0
    {
        return None;
    }
    let mut ancestor = file.get(object.old);
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = ancestor {
        if !seen.insert(id.old()) || id.ptr("adt") != 0 || id.ptr("constraints.first") != 0
            || id.ptr("rigidbody_object") != 0
        {
            return None;
        }
        ancestor = id.follow("parent");
    }
    if objects.iter().any(|ob| {
        members.is_none_or(|members| members.contains(&ob.old))
            && (file.get(ob.old).and_then(|v| v.follow("pd")).is_some_and(|p| p.int("forcefield") != 0)
                || (collisions & (1 << 1) != 0 && ob.old != object.old
                    && ob.modifiers.iter().any(|m| m.kind == "COLLISION"
                        && super::modifier_visible(file, m))))
    }) {
        return None;
    }
    let scene = scene(file)?;
    let gravity = if scene.int("physics_settings.flag") & 1 != 0 {
        let weight = sim.follow("effector_weights")?.float("global_gravity");
        glam::Vec3::from_array(scene.floats("physics_settings.gravity")) * (weight * 0.001)
    } else {
        glam::Vec3::ZERO
    };
    let seconds = sim.float("time_scale") * scene.float("r.framelen");
    let steps = sim.int("stepsPerFrame");
    let mass = sim.float("mass");
    let drag = sim.float("Cvi") * 0.01;
    let active_frames = frame.min(end) - start;
    if steps < 1
        || (active_frames.ceil() as i64).checked_mul(steps)? > 50_000
        || !mass.is_finite()
        || mass <= 0.0
        || !gravity.is_finite()
        || !seconds.is_finite()
        || seconds < 0.0
        || !drag.is_finite()
        || drag < 0.0
    {
        return None;
    }
    let dt = (1.0 / steps as f32) * seconds;
    if dt == 0.0 || active_frames == 0.0 || gravity == glam::Vec3::ZERO {
        return Some(glam::Vec3::ZERO);
    }
    let factor = 1.0 + dt * drag / mass;
    let advance = |offset: &mut glam::Vec3, velocity: &mut glam::Vec3| {
        let mut time = 0.0;
        while time < seconds {
            *velocity = (*velocity + gravity * dt) / factor;
            *offset += *velocity * dt;
            time += dt;
        }
    };
    let mut velocity = glam::Vec3::ZERO;
    let mut offset = glam::Vec3::ZERO;
    for _ in 0..active_frames.floor() as i64 {
        advance(&mut offset, &mut velocity);
    }
    let u = active_frames.fract() as f32;
    if u != 0.0 {
        let mut next = offset;
        let tangent = velocity;
        advance(&mut next, &mut velocity);
        let u2 = u * u;
        let u3 = u2 * u;
        offset = offset * (2.0 * u3 - 3.0 * u2 + 1.0)
            + tangent * (u3 - 2.0 * u2 + u)
            + next * (3.0 * u2 - 2.0 * u3)
            + velocity * (u3 - u2);
    }
    let local = glam::Mat4::from_cols_array_2d(&object.matrix_world)
        .inverse()
        .transform_vector3(offset);
    local.is_finite().then_some(local)
}

/// Translation mode of Blender's adaptive two-stage soft-body integration.
/// Uniform mass, static goal weights and homogeneous loads move every point
/// equally, so the inter-point springs are at rest throughout the solve.
fn uniform_soft_body_offset(
    file: &Blend<'_>,
    objects: &[Object],
    members: Option<&std::collections::HashSet<u64>>,
    object: &Object,
    modifier: Value<'_>,
    mesh: Value<'_>,
    frame: f64,
) -> Option<glam::Vec3> {
    use glam::Vec3;
    let cache = point_cache_value(file, object, "SOFT_BODY", modifier)?;
    let start = cache.int("startframe") as f64;
    let end = cache.int("endframe") as f64;
    if !frame.is_finite() || end < start {
        return None;
    }
    if frame <= start {
        return Some(Vec3::ZERO);
    }
    let owner = file.get(object.old)?;
    let soft = owner.follow("soft")?;
    let flags = owner.int("softflag");
    let use_goal = flags & (1 << 1) != 0;
    if cache.int("flag") & (PTCACHE_BAKED | PTCACHE_DISK | PTCACHE_EXTERNAL) != 0
        || cache.list("mem_cache").next().is_some()
        || mesh.ptr("key") != 0
        || flags & (1 << 9) != 0
        || !soft.string("namedVG_Mass").is_empty()
        || (use_goal && soft.int("vertgroup") != 0)
    {
        return None;
    }
    let mut ancestor = Some(owner);
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = ancestor {
        if !seen.insert(id.old()) || id.ptr("adt") != 0 || id.ptr("constraints.first") != 0
            || id.ptr("rigidbody_object") != 0
        {
            return None;
        }
        ancestor = id.follow("parent");
    }
    if objects.iter().any(|ob| {
        members.is_none_or(|members| members.contains(&ob.old))
            && (file.get(ob.old).and_then(|v| v.follow("pd")).is_some_and(|p| p.int("forcefield") != 0)
                || (ob.old != object.old && ob.modifiers.iter().any(|m| {
                    m.kind == "COLLISION" && super::modifier_visible(file, m)
                })))
    }) {
        return None;
    }
    let scene = scene(file)?;
    let mass = soft.float("nodemass");
    let gravity = if scene.int("physics_settings.flag") & 1 != 0 {
        let weight = soft.follow("effector_weights")?.float("global_gravity");
        Vec3::from_array(scene.floats("physics_settings.gravity")) * (0.001 * mass * weight)
    } else {
        Vec3::ZERO
    };
    let speed = soft.float("physics_speed");
    let timestep = scene.float("r.framelen");
    let tolerance = soft.float("rklimit");
    let solver = soft.int("solver_ID");
    if !(0..=1).contains(&solver)
        || !gravity.is_finite() || !mass.is_finite() || !speed.is_finite()
        || !timestep.is_finite() || timestep <= 0. || timestep > 10.5
        || !tolerance.is_finite() || tolerance <= 0.
    {
        return None;
    }
    if gravity == Vec3::ZERO || speed == 0. {
        return Some(Vec3::ZERO);
    }
    let goal = if use_goal {
        let minimum = soft.float("mingoal");
        (minimum + soft.float("defgoal") * (soft.float("maxgoal") - minimum).abs()).powi(4)
    } else {
        0.
    };
    if goal >= 0.999 {
        return Some(Vec3::ZERO);
    }
    let stiffness = 1.0 / (1. - goal * soft.float("goalspring")) - 1.;
    let media_drag = soft.float("mediafrict") * 0.01;
    let goal_drag = if use_goal { soft.float("goalfrict") * 0.01 } else { 0. };
    let force = |position: Vec3, velocity: Vec3| {
        -position * stiffness - velocity * goal_drag + gravity - velocity * media_drag
    };
    let step_min = if soft.int("maxloops") > 0 { timestep / soft.int("maxloops") as f32 } else { 0.01 };
    let step_max = if soft.int("minloops") > 0 { timestep / soft.int("minloops") as f32 } else { 1. };
    let old_error = soft.int("solverflags") & 2 != 0;
    let advance = |pos: &mut Vec3, vel: &mut Vec3| {
        let mut elapsed = 0.;
        let mut step = step_max;
        // Blender's own limit on adaptive attempts per frame.
        for _ in 0..2000 {
            if elapsed >= timestep {
                break;
            }
            let dt = step * speed;
            let dt_per_mass = dt / mass.max(0.009999);
            let dv0 = force(*pos, *vel) * dt_per_mass;
            let pred_v = *vel + dv0;
            let dx0 = if solver == 1 { *vel } else { pred_v } * dt;
            let dv1 = force(*pos + dx0, pred_v) * dt_per_mass;
            let next_v = *vel + 0.5 * (dv0 + dv1);
            let dx1 = if solver == 1 { pred_v } else { next_v } * dt;
            let mut error = (dx1 - dx0).abs().max_element();
            if old_error {
                error = error.max((dv1 - dv0).abs().max_element());
            }
            if error > tolerance && step > step_min {
                step = (step * 0.5).max(step_min);
                continue;
            }
            *pos += 0.5 * (dx0 + dx1);
            *vel = next_v;
            elapsed += step;
            if error <= tolerance {
                let next = if error > tolerance * 0.5 { step } else { step * 1.1 };
                step = (timestep - elapsed).min(next.max(step_min).min(step_max));
            }
        }
    };
    let frames = frame.min(end) - start;
    let mut position = Vec3::ZERO;
    let mut velocity = Vec3::ZERO;
    for _ in 0..frames.floor() as i64 {
        advance(&mut position, &mut velocity);
    }
    let fraction = frames.fract() as f32;
    if fraction != 0. {
        let mut next = position;
        advance(&mut next, &mut velocity);
        position = position.lerp(next, fraction);
    }
    let local = glam::Mat4::from_cols_array_2d(&object.matrix_world)
        .inverse()
        .transform_vector3(position);
    local.is_finite().then_some(local)
}

fn point_cache_value<'a>(
    file: &'a Blend<'_>,
    object: &Object,
    kind: &str,
    value: Value<'a>,
) -> Option<Value<'a>> {
    match kind {
        "CLOTH" => value
            .follow("point_cache")
            .or_else(|| value.list("ptcaches").next()),
        "SOFT_BODY" => {
            let object_value = file.get(object.old)?;
            let soft = object_value.follow("soft")?;
            let shared = soft.follow("shared");
            if let Some(shared) = shared
                && let Some(cache) = shared
                    .follow("pointcache")
                    .or_else(|| shared.list("ptcaches").next())
            {
                return Some(cache);
            }
            soft.follow("pointcache")
                .or_else(|| soft.list("ptcaches").next())
        }
        _ => None,
    }
}

pub(super) fn candidate_point_cache_paths(
    cache_value: Value<'_>,
    object: &Object,
    dir: &Path,
    stem: Option<&std::ffi::OsStr>,
    frame: i32,
) -> Vec<PathBuf> {
    let flag = cache_value.int("flag");
    let index = cache_value.int("index");
    let name = c_string(cache_value, "name");
    let base = if name.is_empty() {
        hex_name(&object.name)
    } else {
        name
    };
    let external = flag & PTCACHE_EXTERNAL != 0;
    if base.contains(['/', '\\']) {
        return Vec::new();
    }
    let relative = if external {
        c_string(cache_value, "path")
    } else if let Some(stem) = stem.and_then(std::ffi::OsStr::to_str) {
        format!("blendcache_{stem}")
    } else {
        // Normal Blender saves omit FileGlobal.filepath. Read a stored
        // basename only for streams without a current file path.
        let Some(glob) = cache_value.file().ids("GLOB").next() else {
            return Vec::new();
        };
        let name = glob.string("filepath");
        let name = if name.is_empty() {
            glob.string("filename")
        } else {
            name
        };
        let Some(stem) = name
            .rsplit(['/', '\\'])
            .next()
            .and_then(|s| s.strip_suffix(".blend"))
            .filter(|s| !s.is_empty())
        else {
            return Vec::new();
        };
        format!("blendcache_{stem}")
    };
    let Some(folder) = resolve_path(&relative, dir) else {
        return Vec::new();
    };
    let mut suffixes = Vec::new();
    if external && index < 0 {
        suffixes.push(format!("{base}_{frame:06}.bphys"));
    } else if index >= 0 {
        suffixes.push(format!("{base}_{frame:06}_{index:02}.bphys"));
    } else {
        suffixes.push(format!("{base}_{frame:06}_00.bphys"));
        suffixes.push(format!("{base}_{frame:06}.bphys"));
    }
    suffixes
        .into_iter()
        .filter_map(|name| resolve_path(&name, &folder))
        .collect()
}

// BKE_ptcache_blend_write serializes one independently owned float
// array per field. Dense cloth/soft-body caches use channel 1 (location);
// sparse particle caches need an index buffer and are not interchangeable.
type PointFrame = (Vec<[f32; 3]>, Option<Vec<[f32; 3]>>);

fn embedded_motion(entry: Value<'_>, channel: usize, count: usize) -> Option<Vec<[f32; 3]>> {
    let bytes = entry.field("data")?.at(channel)?.data("")?;
    if bytes.len() != count.checked_mul(12)? {
        return None;
    }
    let endian = entry.header().endian;
    let mut points = Vec::with_capacity(count);
    for p in bytes.as_chunks::<12>().0 {
        let [x, y, z] = *p.as_chunks::<4>().0.first_chunk::<3>()?;
        let point = [x, y, z].map(|v| endian.f32(v));
        if !point.iter().all(|c| c.is_finite()) {
            return None;
        }
        points.push(point);
    }
    Some(points)
}

fn read_point_cache_frame(
    cache_value: Value<'_>,
    kind: &str,
    object: &Object,
    dir: &Path,
    stem: Option<&std::ffi::OsStr>,
    frame: i32,
    interpolation: bool,
) -> Option<PointFrame> {
    if cache_value.int("flag") & (PTCACHE_DISK | PTCACHE_EXTERNAL) == 0 {
        let entry = cache_value.list("mem_cache")
            .find(|p| p.ty() == "PTCacheMem" && p.int("frame") == i64::from(frame))?;
        let count = usize::try_from(entry.int("totpoint")).ok()?;
        if count == 0 || entry.int("data_types") & 3 != 2 { return None; }
        let positions = embedded_motion(entry, 1, count)?;
        let velocities = (interpolation && entry.int("data_types") & 4 != 0)
            .then(|| embedded_motion(entry, 2, count)).flatten();
        return Some((positions, velocities));
    }
    let cache_kind = match kind {
        "CLOTH" => PointCacheKind::Cloth,
        "SOFT_BODY" => PointCacheKind::SoftBody,
        _ => return None,
    };
    for path in candidate_point_cache_paths(cache_value, object, dir, stem, frame) {
        let Some(data) = read_external_cache(&path) else {
            continue;
        };
        let sample = if interpolation {
            cache::parse_bphys_motion(&data, cache_kind)
        } else {
            cache::parse_bphys(&data, cache_kind).map(|v| (v, None))
        };
        if sample.is_some() { return sample; }
    }
    None
}

fn point_cache_positions(
    file: &Blend<'_>,
    object: &Object,
    kind: &str,
    value: Value<'_>,
    mesh: &Mesh,
    dir: &Path,
    stem: Option<&std::ffi::OsStr>,
    frame: f64,
) -> Option<Vec<[f32; 3]>> {
    if !frame.is_finite() {
        return None;
    }
    let cache_value = point_cache_value(file, object, kind, value)?;
    let verts = mesh.positions.len();
    let start = cache_value.int("startframe");
    let end = cache_value.int("endframe");
    let flags = cache_value.int("flag");
    if start > end || flags & (PTCACHE_BAKED | 2) == 2 {
        return None;
    }
    let frame = frame.clamp(start as f64, end as f64);
    let floor = frame.floor() as i64;
    let at = |n| -> Option<PointFrame> {
        let sample = read_point_cache_frame(cache_value, kind, object, dir, stem, i32::try_from(n).ok()?, true)?;
        (sample.0.len() == verts).then_some(sample)
    };
    let (lower, upper) = if flags & (PTCACHE_DISK | PTCACHE_EXTERNAL) == 0 {
        let mut lower = None;
        let mut upper = None;
        for entry in cache_value.list("mem_cache") {
            if entry.ty() != "PTCacheMem" || entry.int("totpoint") != verts as i64 { continue; }
            let n = entry.int("frame");
            if !(start..=end).contains(&n) { continue; }
            if n <= floor && lower.is_none_or(|seen| n > seen) { lower = Some(n); }
            if n > floor && upper.is_none_or(|seen| n < seen) { upper = Some(n); }
        }
        if lower == Some(floor) && frame == floor as f64 {
            return read_point_cache_frame(cache_value, kind, object, dir, stem, i32::try_from(floor).ok()?, false)
                .map(|(p, _)| p).filter(|p| p.len() == verts);
        }
        (lower.and_then(|n| Some((n, at(n)?))), upper.and_then(|n| Some((n, at(n)?))))
    } else {
        if !super::external_reads_allowed() { return None; }
        if frame == floor as f64
            && let Some((positions, _)) = read_point_cache_frame(cache_value, kind, object, dir, stem, i32::try_from(floor).ok()?, false)
            && positions.len() == verts
        { return Some(positions); }
        ((start..=floor).rev().find_map(|n| Some((n, at(n)?))),
            (floor.saturating_add(1)..=end).find_map(|n| Some((n, at(n)?))))
    };
    match (lower, upper) {
        (Some((a, (mut points, va))), Some((b, (next, vb)))) => {
            let delta = (b - a) as f32;
            let t = (frame - a as f64) as f32 / delta;
            interpolate_points(&mut points, &next, va.as_deref(), vb.as_deref(), t, delta);
            Some(points)
        }
        (Some((_, (p, _))), None) | (None, Some((_, (p, _)))) => Some(p),
        (None, None) => None,
    }
}

pub(in crate::blend_bridge) fn interpolate_points(
    points: &mut [[f32; 3]], next: &[[f32; 3]], va: Option<&[[f32; 3]]>, vb: Option<&[[f32; 3]]>,
    t: f32, delta: f32,
) {
    if let (Some(va), Some(vb)) = (va, vb) {
        let t2 = t * t;
        let t3 = t2 * t;
        let h = [2. * t3 - 3. * t2 + 1., (t3 - 2. * t2 + t) * delta, -2. * t3 + 3. * t2, (t3 - t2) * delta];
        for (((p, v), q), w) in points.iter_mut().zip(va).zip(next).zip(vb) {
            for d in 0..3 { p[d] = h[0] * p[d] + h[1] * v[d] + h[2] * q[d] + h[3] * w[d]; }
        }
    } else {
        for (p, q) in points.iter_mut().zip(next) {
            for d in 0..3 { p[d] = p[d] * (1. - t) + q[d] * t; }
        }
    }
}

/// `original` is the object's own mesh, which Integrate measures the input against.
pub(in crate::blend_bridge) fn mesh_cache_positions(
    value: Value<'_>,
    mesh: &Mesh,
    original_mesh: &Mesh,
    dir: &Path,
    frame: f64,
    fps: f64,
) -> Option<Vec<[f32; 3]>> {
    if value.ty() != "MeshCacheModifierData" {
        return None;
    }
    let factor = value.float("factor");
    if !factor.is_finite() || factor <= 0.0 {
        return None;
    }
    let raw_path = c_string(value, "filepath");
    let path = resolve_path(&raw_path, dir)?;
    let format = match value.int("type") {
        1 => MeshCacheFormat::Mdd,
        2 => MeshCacheFormat::Pc2,
        _ => return None,
    };
    let time_mode = value.int("time_mode") as i32;
    let play_mode = value.int("play_mode") as i32;
    let time = if play_mode == 0 {
        let base = match time_mode {
            0 => frame,
            1 => frame / fps,
            _ => frame / fps,
        };
        (f64::from(value.float("frame_scale")) * base - f64::from(value.float("frame_start")))
            as f32
    } else {
        match time_mode {
            0 => value.float("eval_frame"),
            1 => value.float("eval_time"),
            _ => value.float("eval_factor"),
        }
    };
    let data = read_external_cache(&path)?;
    let mut positions = cache::mesh_cache_type_positions(
        &data,
        format,
        mesh.positions.len(),
        value.int("interp") as i32,
        time,
        fps as f32,
        time_mode,
    )?;

    if value.int("deform_mode") == 1
        && original_mesh.positions.len() == mesh.positions.len()
        && original_mesh.face_count() != 0
    {
        positions = relative_deform(original_mesh, &mesh.positions, &positions);
    }

    let forward = value.int("forward_axis");
    let up = value.int("up_axis");
    let flip = value.int("flip_axis") as u32;
    let matrix = if forward == 1 && up == 2 {
        None
    } else {
        cache::axis_conversion(forward, up)
    };
    if let Some(m) = matrix {
        for p in &mut positions {
            let x = p[0];
            let y = p[1];
            let z = p[2];
            // `mat3_from_axis_conversion` as `mul_m3_v3` applies it is the
            // inverse of the source-to-destination rotation.
            *p = [
                m[0][0] * x + m[1][0] * y + m[2][0] * z,
                m[0][1] * x + m[1][1] * y + m[2][1] * z,
                m[0][2] * x + m[1][2] * y + m[2][2] * z,
            ];
        }
    }
    if flip != 0 {
        for p in &mut positions {
            if flip & 1 != 0 {
                p[0] = -p[0];
            }
            if flip & 2 != 0 {
                p[1] = -p[1];
            }
            if flip & 4 != 0 {
                p[2] = -p[2];
            }
        }
    }

    let original = &mesh.positions;
    let invert = value.int("flag") & 1 != 0;
    let defgrp = c_string(value, "defgrp_name");
    let group = if defgrp.is_empty() {
        None
    } else {
        mesh.vertex_groups.iter().position(|name| *name == defgrp)
    };
    if let Some(group) = group {
        let global_factor = if invert { -factor } else { factor };
        let global_offset = if invert { factor } else { 0.0 };
        for (i, target) in positions.iter_mut().enumerate() {
            let weight = mesh
                .weights
                .get(i)
                .and_then(|list| {
                    list.iter()
                        .find(|(g, _)| *g == group as u32)
                        .map(|(_, w)| *w)
                })
                .unwrap_or(0.0);
            let local = global_offset + weight * global_factor;
            let source = original[i];
            for k in 0..3 {
                target[k] = source[k] + (target[k] - source[k]) * local;
            }
        }
    } else if factor < 1.0 {
        for (source, target) in original.iter().zip(positions.iter_mut()) {
            for k in 0..3 {
                target[k] = source[k] + (target[k] - source[k]) * factor;
            }
        }
    }
    Some(positions)
}

/// `BKE_mesh_calc_relative_deform`: carry the offsets from `source` to `target`
/// over to the original shape through the triangle at every face corner.
fn relative_deform(original: &Mesh, source: &[[f32; 3]], target: &[[f32; 3]]) -> Vec<[f32; 3]> {
    let mut sum = vec![Vec3::ZERO; original.positions.len()];
    let mut count = vec![0u32; original.positions.len()];
    for face in original.face_offsets.windows(2) {
        let verts = &original.corner_verts[face[0] as usize..face[1] as usize];
        let n = verts.len();
        for j in 0..n {
            let corners = [verts[(n + j - 1) % n], verts[j], verts[(j + 1) % n]].map(|v| v as usize);
            let current = corners[1];
            sum[current] += transform_by_triangle(
                Vec3::from(target[current]),
                corners.map(|v| Vec3::from(original.positions[v])),
                corners.map(|v| Vec3::from(source[v])),
            );
            count[current] += 1;
        }
    }
    sum.iter()
        .zip(&count)
        .zip(&original.positions)
        .map(|((&sum, &count), &position)| {
            if count == 0 { position } else { (sum * (1.0 / count as f32)).to_array() }
        })
        .collect()
}

/// `transform_point_by_tri_v3`.
fn transform_by_triangle(point: Vec3, target: [Vec3; 3], source: [Vec3; 3]) -> Vec3 {
    let normal = |[a, b, c]: [Vec3; 3]| (a - b).cross(b - c).normalize_or_zero();
    let target_normal = normal(target);
    let n = normal(source);
    let flat = n.x * n.x + n.y * n.y;
    let (u, v) = if flat > f32::EPSILON {
        let d = 1.0 / flat.sqrt();
        let u = Vec3::new(n.y * d, -n.x * d, 0.0);
        (u, Vec3::new(-n.z * u.y, n.z * u.x, n.x * u.y - n.y * u.x))
    } else {
        (Vec3::new(if n.z < 0.0 { -1.0 } else { 1.0 }, 0.0, 0.0), Vec3::Y)
    };
    let project = |p: Vec3| Vec3::new(u.dot(p), v.dot(p), n.dot(p));
    let local = project(point);
    let [a, b, c] = source.map(project);
    let cross = |a: Vec3, b: Vec3, c: Vec3| (a.x - b.x) * (b.y - c.y) + (a.y - b.y) * (c.x - b.x);
    let mut w = Vec3::new(cross(b, c, local), cross(c, a, local), cross(a, b, local));
    w *= 1.0 / (w.x + w.y + w.z);
    if !w.is_finite() {
        w = Vec3::splat(1.0 / 3.0);
    }
    let mut out = target[0] * w.x + target[1] * w.y + target[2] * w.z;
    let target_area = ((target[1] - target[0]).cross(target[2] - target[0]).length() * 0.5).sqrt();
    let source_area = (cross(a, b, c).abs() * 0.5).sqrt();
    let offset = local.z - a.z;
    out += target_normal * ((offset / source_area) * target_area);
    out
}

pub(in crate::blend_bridge) enum SeqCacheOutcome {
    FullMesh(Box<StagedCache>),
    Positions(Vec<[f32; 3]>),
    Warn(String),
    Disabled,
}

fn is_usd_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("usd")
                || ext.eq_ignore_ascii_case("usda")
                || ext.eq_ignore_ascii_case("usdc")
                || ext.eq_ignore_ascii_case("usdz")
        })
}

fn base_mesh_counts(file: &Blend<'_>, data_old: u64) -> Option<(usize, usize, usize)> {
    let raw = file.get(data_old).filter(|x| x.ty() == "Mesh")?;
    let verts = usize::try_from(raw.int("verts_num").max(raw.int("totvert"))).ok()?;
    let faces = usize::try_from(raw.int("faces_num").max(raw.int("totpoly"))).ok()?;
    let corners = usize::try_from(raw.int("corners_num").max(raw.int("totloop"))).ok()?;
    Some((verts, faces, corners))
}

fn cache_attribute_names<'a>(file: &'a Blend<'_>, object: &Object) -> Vec<&'a str> {
    let mut trees: Vec<_> = object.material_slots.iter()
        .filter_map(|slot| file.get(slot.material)?.follow("nodetree")).collect();
    trees.extend(object.modifiers.iter().filter(|m| super::modifier_visible(file, m))
        .filter(|m| m.kind == "NODES").filter_map(|m| file.get(m.old)?.follow("node_group")));
    let mut seen = std::collections::HashSet::new();
    let mut names = Vec::new();
    while let Some(tree) = trees.pop() {
        if !seen.insert(tree.old()) { continue; }
        for node in tree.list("nodes") {
            let field = match node.string("idname") {
                "ShaderNodeAttribute" => "name",
                "ShaderNodeVertexColor" => "layer_name",
                "ShaderNodeUVMap" | "ShaderNodeNormalMap" | "ShaderNodeTangent" => "uv_map",
                "ShaderNodeTexImage" | "ShaderNodeTexCoord" => {
                    names.push("");
                    continue;
                }
                "GeometryNodeInputNamedAttribute" => {
                    if let Some(socket) = node.list("inputs").find(|input| input.string("identifier") == "Name") {
                        let linked = tree.list("links").any(|link| link.ptr("tosock") == socket.old());
                        names.push(if linked { "" } else {
                            socket.follow("default_value").map_or("", |storage| storage.string("value"))
                        });
                    }
                    continue;
                }
                "ShaderNodeGroup" | "GeometryNodeGroup" => {
                    trees.extend(node.follow("id"));
                    continue;
                }
                _ => continue,
            };
            names.push(node.follow("storage").map_or("", |storage| storage.string(field)));
        }
    }
    names.sort_unstable();
    names.dedup();
    names
}

pub(in crate::blend_bridge) fn reads_cache_velocity(file: &Blend<'_>) -> bool {
    scene(file).is_some_and(|scene| scene.int("r.mode") & (1 << 14) != 0
        || scene.list("view_layers").any(|layer| layer.int("passflag") & (1 << 9) != 0))
}

pub(in crate::blend_bridge) fn authored_cache_normal_pairs(
    file: &Blend<'_>, mesh: &Mesh,
) -> Option<ba_blend::mesh::CustomNormals> {
    use ba_blend::mesh::CustomNormals;
    if !matches!(mesh.custom_normals, Some(CustomNormals::Float(MeshDomain::Corner, _))) {
        return None;
    }
    let pairs = file.encoded_corner_normals(mesh).ok()??;
    Some(CustomNormals::Encoded(MeshDomain::Corner, pairs))
}

fn stage_cache_vertices(
    file: &Blend<'_>, object: &Object, positions: Vec<[f32; 3]>,
    velocities: Option<Vec<[f32; 3]>>, mut attributes: Vec<GenericAttribute>,
    mut archive_mesh: Option<Mesh>, named: bool,
) -> SeqCacheOutcome {
    if velocities.is_none() && attributes.is_empty() && archive_mesh.is_none() {
        return SeqCacheOutcome::Positions(positions);
    }
    let Ok(mut mesh) = file.mesh(object.data) else { return SeqCacheOutcome::Positions(positions); };
    if mesh.positions.len() != positions.len() { return SeqCacheOutcome::Positions(positions); }
    let same_polygons = archive_mesh.as_ref().is_some_and(|archive| {
        mesh.corner_verts == archive.corner_verts && mesh.face_offsets == archive.face_offsets
    });
    attributes.retain(|a| {
        (named && a.name != "velocity" || a.name == "crease_vert")
            && (a.domain == MeshDomain::Point
                || same_polygons && matches!(a.domain, MeshDomain::Corner | MeshDomain::Face))
    });
    if let Some(crease) = attributes.iter().find(|a| a.name == "crease_vert")
        && let AttributeValues::Float(values) = &crease.values
        && values.len() == positions.len()
    {
        mesh.crease_vertices = values.clone().into();
    }
    if named && let Ok((authored, _)) = file.generic_attributes(&mesh) {
        for attr in authored {
            if (velocities.is_none() || attr.name != "velocity")
                && !attributes.iter().any(|a| a.name == attr.name)
            {
                attributes.push(attr);
            }
        }
    }
    mesh.positions = positions.into();
    mesh.normals.clear();
    if let Some(encoded) = authored_cache_normal_pairs(file, &mesh) {
        mesh.custom_normals = Some(encoded);
    }
    if let Some(archive) = archive_mesh.as_mut() {
        if matches!(archive.custom_normals, Some(ba_blend::mesh::CustomNormals::Float(MeshDomain::Point, _))) {
            mesh.custom_normals = archive.custom_normals.take();
        }
        let available = |domain| domain == MeshDomain::Point ||
            (same_polygons && matches!(domain, MeshDomain::Corner | MeshDomain::Face));
        for color in archive.colors.drain(..).filter(|c| available(c.domain)) {
            mesh.colors.retain(|c| c.name != color.name);
            mesh.colors.push(color);
        }
        for attr in archive.float2_attributes.drain(..).filter(|a| available(a.domain)) {
            mesh.float2_attributes.retain(|a| a.name != attr.name || a.domain != attr.domain);
            mesh.float2_attributes.push(attr);
        }
        if same_polygons && !archive.uvs.is_empty() {
            mesh.uvs = std::mem::take(&mut archive.uvs);
            for uv in archive.uv_maps.drain(..) {
                mesh.uv_maps.retain(|a| a.name != uv.name);
                mesh.uv_maps.push(uv);
            }
        }
    }
    if named && let Some(values) = &velocities {
        attributes.push(GenericAttribute {
            name: "velocity".into(), domain: MeshDomain::Point,
            values: AttributeValues::Vector(values.clone()), single: false,
        });
    }
    SeqCacheOutcome::FullMesh(Box::new(StagedCache {
        mesh, generic_attributes: attributes, velocities, topology_varying: false, warnings: Vec::new(),
    }))
}

/// Evaluate a single object's leading `MESH_SEQUENCE_CACHE` modifier at `frame`
/// (used by `motion_samples` for shutter sampling and velocity motion blur).
pub(in crate::blend_bridge) fn stage_sequence_cache_for_object(
    file: &Blend<'_>,
    dir: &Path,
    object: &Object,
    frame: f64,
) -> Option<SeqCacheOutcome> {
    let m = object
        .modifiers
        .iter()
        .find(|m| super::modifier_visible(file, m) && !super::skip_in_stack(&m.kind))?;
    if m.kind != "MESH_SEQUENCE_CACHE" {
        return None;
    }
    let value = file.get(m.old)?;
    let fps = saved_fps(file);
    Some(stage_sequence_cache(
        object, &m.name, value, file, dir, frame, fps,
    ))
}

fn stage_sequence_cache(
    object: &Object,
    mod_name: &str,
    value: Value<'_>,
    file: &Blend<'_>,
    dir: &Path,
    frame: f64,
    fps: f64,
) -> SeqCacheOutcome {
    if value.ty() != "MeshSeqCacheModifierData" {
        return SeqCacheOutcome::Disabled;
    }
    let read_flag = value.int("read_flag");
    let read_vert = read_flag & MOD_MESHSEQ_READ_VERT != 0;
    if !read_vert {
        return SeqCacheOutcome::Disabled;
    }
    let read_poly = read_flag & MOD_MESHSEQ_READ_POLY != 0;
    let read_uv = read_flag & MOD_MESHSEQ_READ_UV != 0;
    let read_color = read_flag & MOD_MESHSEQ_READ_COLOR != 0;
    let interpolate = read_flag & MOD_MESHSEQ_INTERPOLATE_VERTICES != 0;
    let read_attributes = read_flag & MOD_MESHSEQ_READ_ATTRIBUTES != 0;
    let names = if read_vert && !read_poly { cache_attribute_names(file, object) } else { Vec::new() };
    let named = !names.is_empty();
    let read_named_layers = named && (read_attributes || read_uv || read_color);
    let read_velocity = read_vert && !read_poly
        && (names.contains(&"") || names.contains(&"velocity") || reads_cache_velocity(file));

    let Some(cache_file) = value.follow("cache_file") else {
        return SeqCacheOutcome::Warn(format!(
            "Object '{}': MESH_SEQUENCE_CACHE '{}' has no CacheFile assigned — geometry will hold authored mesh",
            object.name, mod_name
        ));
    };
    let raw_filepath = c_string(cache_file, "filepath");
    if raw_filepath.is_empty() {
        return SeqCacheOutcome::Warn(format!(
            "Object '{}': MESH_SEQUENCE_CACHE '{}' has an empty CacheFile filepath — geometry will hold authored mesh",
            object.name, mod_name
        ));
    }
    let sequence = cache_file.int("is_sequence") != 0;
    let cache_frame = super::super::alembic::time(cache_file, frame, 1.);
    let effective_filepath = if sequence {
        substitute_sequence_frame(&raw_filepath, cache_frame as i32)
    } else {
        raw_filepath
    };
    let Some(path) = resolve_cache_file_path(&effective_filepath, dir) else {
        return SeqCacheOutcome::Warn(format!(
            "Object '{}': MESH_SEQUENCE_CACHE '{}' references missing cache file '{}' — geometry will hold authored mesh",
            object.name, mod_name, effective_filepath
        ));
    };

    let cf_type = cache_file.int("type");
    let object_path = c_string(value, "object_path");
    let velocity_name = c_string(cache_file, "velocity_name");
    let velocity_unit = if cache_file.field("velocity_unit").is_some() {
        cache_file.int("velocity_unit")
    } else {
        1 // SECOND
    };
    let velocity_scale = if value.field("velocity_scale").is_some() {
        value.float("velocity_scale")
    } else {
        1.0
    };
    let velocity_factor = if velocity_scale.is_finite() {
        if velocity_unit == CACHEFILE_VELOCITY_UNIT_FRAME {
            velocity_scale * fps as f32
        } else {
            velocity_scale
        }
    } else {
        0.0
    };
    let material_names: Vec<String> = object
        .material_slots
        .iter()
        .map(|s| s.name.clone())
        .collect();

    // Blender 5.3 applies `CacheFile.scale` to object transforms at import /
    // TransformCache time, never to `MESH_SEQUENCE_CACHE` local vertex coordinates.
    let opts = MeshSeqReadOptions {
        read_vert,
        read_poly,
        read_uv: read_uv && (read_poly || read_named_layers),
        read_color: read_color && (read_poly || read_named_layers),
        read_attributes: read_attributes && (read_poly || read_named_layers),
        read_velocity: read_poly || read_velocity,
        attribute_names: (read_vert && !read_poly && !names.contains(&"")).then_some(names.as_slice()),
        interpolate,
        scale: 1.0,
        velocity_name: &velocity_name,
        velocity_factor,
        material_names: &material_names,
    };

    // USD cache (CACHEFILE_TYPE_USD == 2, or inferred from the USD extension).
    if cf_type == 2 || (cf_type == 0 && is_usd_extension(&path)) {
        let nonmesh = matches!(object.object_type, 27 | 28);
        let composed = || {
            let bytes = read_external_cache(&path).ok_or("could not read USD cache")?;
            let root = path.parent().and_then(|p| p.canonicalize().ok()).ok_or("missing USD cache directory")?;
            let load = |relative: &str| -> Result<Vec<u8>, String> {
                let child = root.join(relative).canonicalize().map_err(|e| e.to_string())?;
                if !child.starts_with(&root) {
                    return Err(format!("USD cache reference '{relative}' escapes the cache directory"));
                }
                read_external_cache(&child).ok_or_else(|| format!("cannot read USD cache reference '{relative}'"))
            };
            if nonmesh {
                let render = file.evaluation() == ba_blend::scene::InstanceMode::Render;
                usd::read_composed_cache_nonmesh(bytes, &path, &load, &object_path, cache_frame, interpolate, render)
            } else {
                usd::read_composed_cache_mesh(bytes, &path, &load, &object_path, cache_frame, &opts)
            }
        };
        let frame = match if nonmesh { Ok(None) } else { open_usd_cached(&path) } {
            Ok(Some(stage)) => {
                if read_vert && !read_poly
                    && let Some((base_verts, _, _)) = base_mesh_counts(file, object.data)
                    && let Some(pts) = stage.positions_at(&object_path, cache_frame, interpolate, 1.0)
                    && pts.len() == base_verts
                {
                    let count = pts.len();
                    if read_named_layers
                        && let Ok(extra) = stage.read_mesh(&object_path, cache_frame, &opts)
                    {
                        return stage_cache_vertices(file, object, pts, extra.velocities,
                            extra.generic_attributes, Some(extra.mesh), named);
                    }
                    let velocities = read_velocity.then(|| {
                        stage.velocities_at(&object_path, cache_frame, &opts, count)
                    }).flatten();
                    let (custom_normals, creases) = stage.point_data_at(&object_path, cache_frame, interpolate, count);
                    let archive = custom_normals.map(|normal| Mesh { custom_normals: Some(normal), ..Default::default() });
                    return stage_cache_vertices(file, object, pts, velocities, creases, archive, named);
                }
                stage.read_mesh(&object_path, cache_frame, &opts)
            }
            Ok(None) | Err(_) => composed(),
        };
        return match frame {
            Ok(mut usd_frame) if read_vert && !read_poly
                && base_mesh_counts(file, object.data).is_some_and(|(v, _, _)| v == usd_frame.mesh.positions.len()) =>
            {
                let points = std::mem::take(&mut usd_frame.mesh.positions);
                let velocities = read_velocity.then_some(usd_frame.velocities).flatten();
                stage_cache_vertices(file, object, points.into_vec(), velocities, usd_frame.generic_attributes,
                    Some(usd_frame.mesh), named)
            }
            Ok(usd_frame) => SeqCacheOutcome::FullMesh(Box::new(StagedCache {
                mesh: usd_frame.mesh,
                generic_attributes: usd_frame.generic_attributes,
                velocities: usd_frame.velocities,
                topology_varying: usd_frame.topology_varying,
                warnings: Vec::new(),
            })),
            Err(err) => SeqCacheOutcome::Warn(format!(
                "Object '{}': MESH_SEQUENCE_CACHE '{}' failed to evaluate USD '{}': {err} — geometry will hold authored mesh",
                object.name,
                mod_name,
                path.display()
            )),
        };
    }

    // Alembic cache (CACHEFILE_TYPE_ALEMBIC == 1, or inferred from .abc extension).
    if cf_type == 1
        || (cf_type == 0
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("abc")))
    {
        if object_path.is_empty() {
            return SeqCacheOutcome::Warn(format!(
                "Object '{}': MESH_SEQUENCE_CACHE '{}' (Alembic '{}') has empty object_path — geometry will hold authored mesh",
                object.name,
                mod_name,
                path.display()
            ));
        }
        let opts = MeshSeqReadOptions {
            read_velocity: opts.read_velocity && !velocity_name.is_empty() && velocity_factor != 0.,
            ..opts
        };
        // A sequence file is sampled at its frame number, as Blender does.
        let time = if sequence { cache_frame } else { cache_frame / fps };
        let fallback = || {
            let render = file.evaluation() == ba_blend::scene::InstanceMode::Render;
            match super::super::alembic::stage_geometry(cache_file, dir, &path, &object_path, time, &opts, render) {
                Ok((mut mesh, mut generic_attributes, warnings)) if read_vert && !read_poly
                    && base_mesh_counts(file, object.data).is_some_and(|(v, _, _)| v == mesh.positions.len()) =>
                {
                    let points = std::mem::take(&mut mesh.positions);
                    let velocities = if read_velocity {
                        generic_attributes.iter().position(|attr| {
                            attr.name == "velocity" && attr.domain == MeshDomain::Point
                                && matches!(&attr.values, AttributeValues::Vector(v) if v.len() == points.len())
                        }).and_then(|i| match generic_attributes.swap_remove(i).values {
                            AttributeValues::Vector(v) => Some(v),
                            _ => None,
                        })
                    } else { None };
                    let mut outcome = stage_cache_vertices(file, object, points.into_vec(), velocities,
                        generic_attributes, Some(mesh), named);
                    if let SeqCacheOutcome::FullMesh(staged) = &mut outcome {
                        staged.warnings = warnings.into_iter().map(|warning| {
                            format!("Object '{}': MESH_SEQUENCE_CACHE '{}': {warning}", object.name, mod_name)
                        }).collect();
                    }
                    outcome
                }
                Ok((mesh, generic_attributes, warnings)) => SeqCacheOutcome::FullMesh(Box::new(StagedCache {
                    mesh, generic_attributes, velocities: None, topology_varying: true,
                    warnings: warnings.into_iter().map(|warning| format!("Object '{}': MESH_SEQUENCE_CACHE '{}': {warning}", object.name, mod_name)).collect(),
                })),
                Err(err) => SeqCacheOutcome::Warn(format!(
                    "Object '{}': MESH_SEQUENCE_CACHE '{}' failed to evaluate Alembic '{}': {err} — geometry will hold authored mesh",
                    object.name, mod_name, path.display()
                )),
            }
        };
        if super::super::alembic::has_visible_layers(cache_file) { return fallback(); }
        let Ok((bytes, index)) = open_alembic_cached(&path) else { return fallback(); };
        let data = bytes.as_slice();

        // Fixed-topology fast path: skip rebuilding edges, faces, and attributes
        // when only vertex positions are requested, or when the archive has
        // constant topology matching the authored mesh and no extra/varying layers.
        if let Some((base_verts, base_faces, base_corners)) = base_mesh_counts(file, object.data) {
            let can_fast_path = if !read_poly {
                read_vert
            } else if let Some(info) = index.fixed_topology_info(data, &object_path) {
                !info.has_varying_extra_layers
                    && !info.has_velocities
                    && !info.has_extra_layers
                    && info.face_count == base_faces
                    && info.corner_count == base_corners
            } else {
                false
            };
            if can_fast_path
                && let Some(positions) = index.positions_at(data, &object_path, time, interpolate)
                && positions.len() == base_verts
            {
                if read_named_layers
                    && let Ok(extra) = index.read_mesh(data, &object_path, time, &opts)
                {
                    return stage_cache_vertices(file, object, positions, extra.velocities,
                        extra.generic_attributes, Some(extra.mesh), named);
                }
                let velocities = read_velocity.then(|| {
                    index.velocities_at(data, &object_path, time, &opts, positions.len())
                }).flatten();
                return stage_cache_vertices(file, object, positions, velocities, Vec::new(), None, named);
            }
        }

        return match index.read_mesh(data, &object_path, time, &opts) {
            Ok(abc_frame) => SeqCacheOutcome::FullMesh(Box::new(StagedCache {
                mesh: abc_frame.mesh,
                generic_attributes: abc_frame.generic_attributes,
                velocities: abc_frame.velocities,
                topology_varying: abc_frame.topology_varying,
                warnings: Vec::new(),
            })),
            Err(_) => fallback(),
        };
    }

    SeqCacheOutcome::Warn(format!(
        "Object '{}': MESH_SEQUENCE_CACHE '{}' uses unsupported cache format '{}' — geometry will hold authored mesh",
        object.name,
        mod_name,
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_cloth_uses_owner_space_and_saved_frame() {
        let file = Blend::parse(include_bytes!("../../../ba-blend/tests/cloth.blend")).unwrap();
        let objects: Vec<_> = file.objects().collect();
        let owner = objects.iter().find(|o| o.name == "Falling cloth").unwrap();
        let mut samples = HashMap::new();
        let mut cache_meshes = HashMap::new();
        let mut warnings = Vec::new();
        for (frame, z) in [(1., 0.), (4., -0.04536128), (2., -0.0057955)] {
            stage(&file, Path::new("."), None, &objects, frame, &mut samples, &mut cache_meshes, &mut warnings, None, None);
            let points = &samples[&owner.old];
            assert_eq!(points.len(), 25);
            assert!((points[0][2] - z).abs() < 1e-6);
        }
    }

    #[test]
    fn recognizes_only_cache_modifiers() {
        for kind in ["CLOTH", "SOFT_BODY", "MESH_CACHE", "MESH_SEQUENCE_CACHE"] {
            assert!(is_cache_modifier(kind));
        }
        for kind in ["SUBSURF", "MIRROR", "PARTICLE_SYSTEM", "COLLISION"] {
            assert!(!is_cache_modifier(kind));
        }
    }

    #[test]
    fn point_cache_filenames_follow_blend_encoding() {
        assert_eq!(hex_name("Flag.001"), "466C61672E303031");
        let base = hex_name("Cube");
        assert_eq!(base, "43756265");
    }

    #[test]
    fn relative_paths_resolve_against_blend_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("a.pc2"), b"fixture").unwrap();
        assert_eq!(
            resolve_path("//a.pc2", dir),
            Some(dir.canonicalize().unwrap().join("a.pc2"))
        );
        assert!(resolve_path("/abs/a.mdd", dir).is_none());
        assert!(resolve_path("//../a.pc2", dir).is_none());
        assert!(resolve_path("", dir).is_none());
    }
}
