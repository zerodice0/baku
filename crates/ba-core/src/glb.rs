//! Static glTF 2.0 export of the evaluated, world-space BSG1 frame.
//! Prepare geometry in bounded batches. Standalone exports spool the BIN
//! chunk to disk; native authoring can assemble it from cached chunks.
mod geometry;
mod material;
mod optics;
mod stats;

pub use material::{MaterialNote, MaterialNotes, SamplerNote, TextureNote, TextureTransform};

use anyhow::{Context, Result, ensure};
use ba_scene_graph::{Entity, Id, Mesh, MeshArray, NULL, Scene};
use glam::DVec3;
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File},
    io::{self, BufWriter, Seek, Write},
    ops::Range,
    path::Path,
    sync::{Arc, Mutex, Weak},
};

/// A user mesh attribute expanded to the BSG1 triangle corners.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomAttributeNote {
    /// glTF attribute semantic (e.g. `_WEIGHT`).
    pub name: String,
    pub width: usize,
    /// One value per element per corner: `3 * triangles * width` floats.
    pub values: Vec<f32>,
}

/// What the authored document adds to one evaluated mesh.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshNote {
    pub name: Option<String>,
    pub lines: Option<LineNote>,
    /// UV layers in authored `mesh.uv_maps` order, per BSG1 triangle corner.
    pub uv_layers: Vec<MeshArray<[f32; 2]>>,
    /// Linear RGBA vertex color layers, per BSG1 triangle corner.
    pub colors: Vec<Vec<[f32; 4]>>,
    pub custom: Vec<CustomAttributeNote>,
    pub extras: Option<Value>,
    pub deformation: MeshDeformationNote,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LineNote {
    pub positions: Vec<[f32; 3]>,
    pub edges: Vec<[u32; 2]>,
}

/// Skin weights and relative position deltas, indexed by source position.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshDeformationNote {
    pub influences: Vec<Vec<(u32, f32)>>,
    pub morphs: Vec<Vec<[f32; 3]>>,
    /// Current evaluated positions, when they match the bind vertex domain.
    pub posed: Vec<[f32; 3]>,
}

/// Per-entity metadata from the authored document.
#[derive(Clone, Debug, Default)]
pub struct EntityNote {
    pub node_extras: Option<Value>,
    pub mesh: Option<MeshNote>,
    pub camera_extras: Option<Value>,
    pub light_extras: Option<Value>,
    /// Optional KHR_lights_punctual range (cutoff distance) for point/spot lights.
    pub light_range: Option<f32>,
}

pub type EntityNotes = BTreeMap<Id, EntityNote>;

/// Options for the glTF writer beyond geometry and material notes.
#[derive(Clone, Debug)]
pub struct ExportOptions {
    /// Authoring exports leave ordinary mesh geometry local, allowing instances to share it.
    pub local_meshes: bool,
    /// Default true: +Y up. False writes Blender's +Z up unconverted.
    pub y_up: bool,
    pub cameras: bool,
    pub lights: bool,
    pub extras: bool,
    pub texcoords: bool,
    pub normals: bool,
    pub tangents: bool,
    pub materials: bool,
    pub copyright: Option<String>,
    pub scene_extras: Option<Value>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            local_meshes: false,
            y_up: true,
            cameras: true,
            lights: true,
            extras: false,
            texcoords: true,
            normals: true,
            tangents: false,
            materials: true,
            copyright: None,
            scene_extras: None,
        }
    }
}

enum Chunk {
    Mesh(Arc<geometry::Prepared>, Range<usize>),
    Image(Vec<u8>),
}

enum Binary {
    Disk(BufWriter<File>),
    Shared(Vec<Chunk>),
}

impl Binary {
    fn mesh(&mut self, geometry: &Arc<geometry::Prepared>, range: Range<usize>) -> Result<()> {
        match self {
            Self::Disk(bin) => bin.write_all(&geometry.bytes[range])?,
            Self::Shared(chunks) => chunks.push(Chunk::Mesh(geometry.clone(), range)),
        }
        Ok(())
    }

    fn image(&mut self, bytes: &[u8]) -> Result<()> {
        let aligned = bytes.len().next_multiple_of(4);
        match self {
            Self::Disk(bin) => {
                bin.write_all(bytes)?;
                bin.write_all(&[0; 3][..aligned - bytes.len()])?;
            }
            Self::Shared(chunks) => {
                let mut data = Vec::with_capacity(aligned);
                data.extend_from_slice(bytes);
                data.resize(aligned, 0);
                chunks.push(Chunk::Image(data));
            }
        }
        Ok(())
    }

    fn copy_to(&mut self, out: &mut impl Write, size: u32) -> Result<()> {
        let copied = match self {
            Self::Disk(bin) => {
                bin.rewind()?;
                io::copy(bin.get_mut(), out)?
            }
            Self::Shared(chunks) => {
                let mut copied = 0;
                for chunk in chunks {
                    let bytes = match chunk {
                        Chunk::Mesh(mesh, range) => &mesh.bytes[range.clone()],
                        Chunk::Image(bytes) => bytes,
                    };
                    out.write_all(bytes)?;
                    copied += bytes.len() as u64;
                }
                copied
            }
        };
        ensure!(copied == u64::from(size), "inconsistent GLB buffer length");
        Ok(())
    }
}

struct Document {
    bin: Binary,
    size: u32,
    stats: Option<stats::Stats>,
    views: Vec<Value>,
    accessors: Vec<Value>,
    materials: Vec<Value>,
    bindings: BTreeMap<(Id, bool), usize>,
    images: Vec<Value>,
    image_ids: BTreeMap<ba_scene_graph::H, usize>,
    textures: Vec<Value>,
    texture_ids: BTreeMap<(usize, Option<usize>), usize>,
    samplers: Vec<Value>,
    sampler_ids: BTreeMap<SamplerNote, usize>,
    assets: Option<BTreeMap<ba_scene_graph::H, Id>>,
    notes: MaterialNotes,
    options: ExportOptions,
    extensions_used: BTreeSet<String>,
}

fn exportable(entity: &Entity) -> bool {
    entity.visibility != 0 || entity.flags & Entity::AUTHORED_HIDDEN != 0
}

fn name(scene: &Scene, entity: &Entity) -> Result<Option<String>> {
    if entity.name == NULL {
        return Ok(None);
    }
    let bytes = scene
        .resources
        .bytes(entity.name)
        .context("missing entity name")?;
    crate::scene::decode_string(bytes, "entity name").map(Some)
}

/// MikkTSpace-compliant per-vertex tangent frame from triangle geometry and UV set:
/// evaluates per-face orthogonalized tangents weighted by interior corner angle (matching
/// Mikkelsen 2008 / Blender MikkTSpace smoothing), preserving handedness sign (+1/-1).
fn compute_tangents(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    indices: &[u32],
) -> Vec<[f32; 4]> {
    fn point(p: [f32; 3]) -> DVec3 {
        DVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]))
    }
    // Tangent, bitangent and the two handedness weights share one dense
    // zero-initialized allocation.
    let mut frames = vec![[0.0_f64; 8]; positions.len()];
    let unit_normals: Vec<_> = normals.iter().map(|&n| point(n).normalize_or_zero()).collect();

    for &[a, b, c] in indices.as_chunks::<3>().0 {
        // The primitive builds indices exclusively from its emitted vertices.
        let idx = [a as usize, b as usize, c as usize];
        let [a, b, c] = idx;
        let p = [point(positions[a]), point(positions[b]), point(positions[c])];
        let [u0, v0] = uvs[a];
        let [u1, v1] = uvs[b];
        let [u2, v2] = uvs[c];

        let e1 = p[1] - p[0];
        let e2 = p[2] - p[0];
        let face_n = e1.cross(e2);
        let area2 = face_n.length();
        if !area2.is_finite() || area2 <= 1e-18 {
            continue;
        }
        let du1 = f64::from(u1) - f64::from(u0);
        let dv1 = f64::from(v1) - f64::from(v0);
        let du2 = f64::from(u2) - f64::from(u0);
        let dv2 = f64::from(v2) - f64::from(v0);
        let det = du1 * dv2 - dv1 * du2;
        if !det.is_finite() || det.abs() <= 1e-18 {
            continue;
        }
        let inv = 1.0 / det;
        let face_t = (e1 * dv2 - e2 * dv1) * inv;
        let face_b = (e2 * du1 - e1 * du2) * inv;
        let face_t_unit = face_t.normalize_or_zero();
        let face_b_unit = face_b.normalize_or_zero();
        if face_t_unit.length_squared() <= 1e-18 || face_b_unit.length_squared() <= 1e-18 {
            continue;
        }

        // Reversing an edge may change a zero's sign, but acos maps both
        // signs of zero to the same angle.
        let ab = e1.normalize_or_zero();
        let ac = e2.normalize_or_zero();
        let bc = (p[2] - p[1]).normalize_or_zero();
        let angles = [ab.dot(ac), bc.dot(-ab), (-ac).dot(-bc)];
        let project = |n: DVec3| {
            let t = (face_t_unit - n * n.dot(face_t_unit)).normalize_or_zero();
            let b = (face_b_unit - n * n.dot(face_b_unit)).normalize_or_zero();
            let negative = n.cross(t).dot(b) < 0.0;
            (t, b, t.length_squared() > 1e-18, b.length_squared() > 1e-18, negative)
        };
        let same_normal = |a: DVec3, b: DVec3| {
            a.x.to_bits() == b.x.to_bits() && a.y.to_bits() == b.y.to_bits()
                && a.z.to_bits() == b.z.to_bits()
        };
        let n0 = unit_normals[a];
        let projection = project(n0);
        for (c, (vertex, cosine)) in idx.into_iter().zip(angles).enumerate() {
            let angle = cosine.clamp(-1.0, 1.0).acos();
            let weight = if angle.is_finite() && angle > 0.0 { angle } else { 1.0 };
            let n = unit_normals[vertex];
            let (t, b, tangent, bitangent, negative) = if c == 0 || same_normal(n, n0) {
                projection
            } else {
                project(n)
            };
            let [tx, ty, tz, bx, by, bz, positive, negative_weight] = &mut frames[vertex];
            if tangent {
                *tx += t.x * weight;
                *ty += t.y * weight;
                *tz += t.z * weight;
            }
            if bitangent {
                *bx += b.x * weight;
                *by += b.y * weight;
                *bz += b.z * weight;
            }
            if negative {
                *negative_weight += weight;
            } else {
                *positive += weight;
            }
        }
    }

    let fallback = |n: DVec3| -> DVec3 {
        let axis = if n.x.abs() < 0.9 { DVec3::X } else { DVec3::Y };
        n.cross(axis).normalize_or_zero()
    };
    frames.into_iter().zip(normals).map(|([tx, ty, tz, bx, by, bz, positive, negative], &normal)| {
            let raw_n = point(normal);
            let n = if raw_n.is_finite() && raw_n.length_squared() > 1e-18 {
                raw_n.normalize()
            } else {
                DVec3::Y
            };
            let mut t = DVec3::new(tx, ty, tz);
            if t.is_finite() && t.length_squared() > 1e-18 {
                t -= n * n.dot(t);
            }
            let t = if t.is_finite() && t.length_squared() > 1e-18 {
                t.normalize()
            } else {
                let f = fallback(n);
                if f.length_squared() > 1e-18 { f } else { DVec3::X }
            };
            let sign = if negative > positive {
                -1.0_f32
            } else if positive > negative {
                1.0_f32
            } else {
                let bt = DVec3::new(bx, by, bz);
                if bt.is_finite() && bt.length_squared() > 1e-18 && n.cross(t).dot(bt) < 0.0 {
                    -1.0_f32
                } else {
                    1.0_f32
                }
            };
            [t.x as f32, t.y as f32, t.z as f32, sign]
        })
        .collect()
}

impl Document {
    // Every view starts at a 4-byte boundary. The chunk length includes
    // padding; an image's view length must exclude it.
    fn view(&mut self, len: usize, target: Option<u32>) -> Result<usize> {
        let start = self.size;
        let count = u32::try_from(len).context("oversized GLB view")?;
        self.size = start
            .checked_add(count)
            .and_then(|v| v.checked_next_multiple_of(4))
            .context("GLB exceeds 4 GiB")?;
        let mut view = json!({"buffer":0,"byteOffset":start,"byteLength":len});
        if let Some(target) = target {
            view["target"] = json!(target);
        }
        self.views.push(view);
        Ok(self.views.len() - 1)
    }

    fn mesh(
        &mut self, scene: &Scene, note: Option<&MeshNote>, slots: &[Id],
        prepared: BuiltMesh,
    ) -> Result<Value> {
        let (geometry, error) = match prepared {
            BuiltMesh::Cached(prepared) => (prepared, None),
            BuiltMesh::Fresh(work) => (Arc::new(work.geometry), work.error),
        };
        let mut primitives = Vec::with_capacity(geometry.primitives.len());
        for primitive in &geometry.primitives {
            let mut attributes = json!({});
            let mut indices = 0;
            let mut targets = Vec::new();
            for accessor in &primitive.accessors {
                let target = if accessor.name.is_some() || accessor.morph { 34962 } else { 34963 };
                let view = self.view(accessor.len, Some(target))?;
                let mut value = accessor.json.clone();
                value["bufferView"] = json!(view);
                let index = self.accessors.len();
                self.accessors.push(value);
                if accessor.morph {
                    targets.push(json!({"POSITION":index}));
                } else if let Some(name) = &accessor.name {
                    attributes[name] = json!(index);
                } else {
                    indices = index;
                }
            }
            self.bin.mesh(&geometry, primitive.bytes.clone())?;
            let mut value = json!({"attributes":attributes,"indices":indices});
            if primitive.lines {
                value["mode"] = json!(1);
            }
            if !targets.is_empty() {
                value["targets"] = json!(targets);
            }
            if self.options.materials && !primitive.lines && let Some(&id) = slots.get(primitive.slot) {
                value["material"] = json!(self.material(scene, id, primitive.uv)?);
            }
            primitives.push(value);
        }
        let mut value = json!({"primitives":primitives});
        if let Some(note) = note {
            if let Some(name) = &note.name {
                value["name"] = json!(name);
            }
            if let Some(extras) = &note.extras {
                value["extras"] = extras.clone();
            }
        }
        if let Some(stats) = &mut self.stats {
            stats.merge(&geometry.stats);
        }
        if let Some(error) = error {
            return Err(error);
        }
        Ok(value)
    }

    fn json_text(&mut self, mut root: Value) -> Result<Vec<u8>> {
        if self.size != 0 {
            root["buffers"] = json!([{"byteLength": self.size}]);
        }
        if !self.textures.is_empty() {
            root["textures"] = Value::Array(std::mem::take(&mut self.textures));
        } else if !self.images.is_empty() {
            root["textures"] = Value::Array(
                (0..self.images.len())
                    .map(|i| json!({"source":i}))
                    .collect(),
            );
        }
        if !self.samplers.is_empty() {
            root["samplers"] = Value::Array(std::mem::take(&mut self.samplers));
        }
        let mut used = self.extensions_used.clone();
        if let Some(list) = root["extensionsUsed"].as_array() {
            for value in list {
                if let Some(name) = value.as_str() {
                    used.insert(name.to_owned());
                }
            }
        }
        if !used.is_empty() {
            root["extensionsUsed"] =
                json!(used.into_iter().collect::<Vec<String>>());
        }
        for (key, list) in [
            ("bufferViews", std::mem::take(&mut self.views)),
            ("accessors", std::mem::take(&mut self.accessors)),
            ("materials", std::mem::take(&mut self.materials)),
            ("images", std::mem::take(&mut self.images)),
        ] {
            if !list.is_empty() {
                root[key] = Value::Array(list);
            }
        }
        let mut text = serde_json::to_vec(&root)?;
        text.resize(text.len().next_multiple_of(4), b' ');
        Ok(text)
    }

    fn finish<W: Write>(mut self, root: Value, output: impl FnOnce(u32) -> W) -> Result<W> {
        let text = self.json_text(root)?;
        let total = 20
            + text.len() as u64
            + if self.size > 0 {
                8 + u64::from(self.size)
            } else {
                0
            };
        let total = u32::try_from(total).context("GLB exceeds 4 GiB")?;
        let mut out = output(total);
        out.write_all(b"glTF\x02\0\0\0")?;
        out.write_all(&total.to_le_bytes())?;
        out.write_all(&(text.len() as u32).to_le_bytes())?;
        out.write_all(b"JSON")?;
        out.write_all(&text)?;
        if self.size > 0 {
            out.write_all(&self.size.to_le_bytes())?;
            out.write_all(b"BIN\0")?;
            self.bin.copy_to(&mut out, self.size)?;
        }
        out.flush()?;
        Ok(out)
    }
}

enum BuiltMesh {
    Fresh(geometry::Work),
    Cached(Arc<geometry::Prepared>),
}

type SharedMeshes = BTreeMap<Id, Arc<Mesh>>;

struct CachedMesh {
    mesh: Weak<Mesh>,
    transform: [u32; 12],
    slots: usize,
    geometry: Arc<geometry::Prepared>,
}

#[derive(Default)]
struct Cache {
    entries: VecDeque<CachedMesh>,
    bytes: usize,
}

static MESH_CACHE: Mutex<Cache> = Mutex::new(Cache { entries: VecDeque::new(), bytes: 0 });

fn cached_geometry(
    entity: &Entity, mesh: &Arc<Mesh>, slots: &[Id], doc: &Document,
) -> Result<BuiltMesh> {
    const MAX_ENTRIES: usize = 64;
    const MAX_BYTES: usize = 256 << 20;
    let identity = Arc::downgrade(mesh);
    let transform = entity.transform.map(f32::to_bits);
    let matches = |entry: &CachedMesh| {
        entry.mesh.ptr_eq(&identity) && entry.transform == transform && entry.slots == slots.len()
    };
    let get = |cache: &mut Cache| {
        let index = cache.entries.iter().position(matches)?;
        let entry = cache.entries.remove(index).unwrap();
        let result = entry.geometry.clone();
        cache.entries.push_back(entry);
        Some(BuiltMesh::Cached(result))
    };
    if let Some(hit) = get(&mut MESH_CACHE.lock().unwrap()) {
        return Ok(hit);
    }
    // This API uses default export options without authored notes. The Arc
    // itself fixes stream contents and per-face slot indices; bindings are
    // resolved later so a material replacement cannot invalidate the bytes.
    let work = geometry::prepare(entity, mesh, slots, None, &doc.options, &doc.notes, true)?;
    let bytes = work.geometry.retained_bytes();
    if work.error.is_some() || bytes > MAX_BYTES {
        return Ok(BuiltMesh::Fresh(work));
    }
    let mut cache = MESH_CACHE.lock().unwrap();
    if let Some(hit) = get(&mut cache) {
        return Ok(hit);
    }
    while cache.entries.len() >= MAX_ENTRIES || cache.bytes > MAX_BYTES - bytes {
        let removed = cache.entries.pop_front().unwrap();
        cache.bytes -= removed.geometry.retained_bytes();
    }
    let geometry = Arc::new(work.geometry);
    cache.bytes += bytes;
    cache.entries.push_back(CachedMesh { mesh: identity, transform, slots: slots.len(), geometry: geometry.clone() });
    Ok(BuiltMesh::Cached(geometry))
}

type Job<'a> = (&'a Entity, Option<&'a Mesh>, Option<&'a Arc<Mesh>>);

const IDENTITY: [f32; 12] = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.];

#[derive(Default)]
struct ExportCache<'a> {
    entries: VecDeque<(geometry::Reusable<'a>, Arc<geometry::Prepared>)>,
    bytes: usize,
}

impl<'a> ExportCache<'a> {
    fn find(&mut self, key: geometry::Reusable<'_>) -> Option<Arc<geometry::Prepared>> {
        let index = self.entries.iter().position(|(known, _)| known.matches(key))?;
        let entry = self.entries.remove(index).unwrap();
        let output = Arc::clone(&entry.1);
        self.entries.push_front(entry);
        Some(output)
    }

    fn insert(&mut self, key: geometry::Reusable<'a>, geometry: &Arc<geometry::Prepared>) {
        const MAX_BYTES: usize = 16 << 20;
        // Keep more small meshes without raising the retained-byte budget.
        const MAX_ENTRIES: usize = 128;
        let size = geometry.retained_bytes();
        if size > MAX_BYTES {
            return;
        }
        while self.bytes > MAX_BYTES - size || self.entries.len() == MAX_ENTRIES {
            self.bytes -= self.entries.pop_back().unwrap().1.retained_bytes();
        }
        self.entries.push_front((key, Arc::clone(geometry)));
        self.bytes += size;
    }
}

fn local_mesh(doc: &Document, note: Option<&MeshNote>) -> bool {
    doc.options.local_meshes && note.is_none_or(|note| {
        note.deformation.influences.is_empty() && note.deformation.morphs.is_empty()
    })
}

fn build_job<'a>(
    scene: &'a Scene, doc: &Document, entities: &EntityNotes, &(entity, record, raw): &Job<'a>,
) -> Result<(&'a [Id], BuiltMesh)> {
    let record = record.context("missing entity mesh")?;
    let slots = mesh_slots(scene, entity, record)?;
    let built = if let Some(raw) = raw {
        cached_geometry(entity, raw, slots, doc)?
    } else {
        let note = entities.get(&entity.id).and_then(|note| note.mesh.as_ref());
        let local;
        let entity = if local_mesh(doc, note) {
            local = Entity { transform: IDENTITY, ..entity.clone() };
            &local
        } else {
            entity
        };
        BuiltMesh::Fresh(geometry::prepare(entity, record, slots, note, &doc.options, &doc.notes, doc.stats.is_some())?)
    };
    Ok((slots, built))
}

fn mesh_slots<'a>(scene: &'a Scene, entity: &Entity, mesh: &'a Mesh) -> Result<&'a [Id]> {
    if entity.override_slots == NULL {
        return Ok(&mesh.slots);
    }
    let bytes = scene.resources.bytes(entity.override_slots).context("missing slot override")?;
    let (slots, rest) = bytes.as_chunks::<16>();
    ensure!(rest.is_empty() && slots.len() == mesh.slots.len(), "invalid slot override");
    Ok(slots)
}

/// Atomically publish the current evaluated frame. A failed export never
/// truncates an existing destination. No authoring document is required.
pub fn write(scene: &Scene, path: &Path) -> Result<()> {
    publish(
        scene,
        path,
        true,
        None,
        MaterialNotes::new(),
        EntityNotes::new(),
        ExportOptions::default(),
        true,
    )
    .map(drop)
}

/// Export with geometric QA for the native export.glb command.
pub fn export(scene: &Scene, path: &Path, overwrite: bool) -> Result<Value> {
    export_noted(scene, path, overwrite, MaterialNotes::new())
}

/// [`export`], with what the authored document adds to the frame's materials.
pub fn export_noted(
    scene: &Scene,
    path: &Path,
    overwrite: bool,
    notes: MaterialNotes,
) -> Result<Value> {
    export_with(
        scene,
        path,
        overwrite,
        notes,
        EntityNotes::new(),
        ExportOptions::default(),
    )
}

/// [`export_noted`] with per-entity attributes, extras and export options.
pub fn export_with(
    scene: &Scene,
    path: &Path,
    overwrite: bool,
    notes: MaterialNotes,
    entities: EntityNotes,
    options: ExportOptions,
) -> Result<Value> {
    publish(
        scene,
        path,
        overwrite,
        Some(stats::Stats::default()),
        notes,
        entities,
        options,
        true,
    )
}

/// A GLB's JSON and disk-backed BIN before container assembly.
pub struct FileDraft {
    pub text: Vec<u8>,
    pub bin: File,
    pub bin_len: usize,
    pub stats: Option<GeometryStats>,
}

pub struct GeometryStats(stats::Stats);

impl GeometryStats {
    pub fn has_triangles(&self) -> bool {
        self.0.has_triangles()
    }

    pub fn report(self, path: &Path, bytes: u64) -> Value {
        self.0.report(path, bytes)
    }
}

/// Assemble geometry without writing a container that the caller would have
/// to unpack again to add animation, variants or compression.
pub fn file_draft(
    scene: &Scene,
    path: &Path,
    notes: MaterialNotes,
    entities: EntityNotes,
    options: ExportOptions,
    qa: bool,
) -> Result<FileDraft> {
    let bin = disk_binary(path)?;
    let (mut doc, root) = assemble(
        scene, bin, qa.then(stats::Stats::default), notes, entities, options, None, true,
    )?;
    let text = doc.json_text(root)?;
    let Binary::Disk(bin) = doc.bin else { unreachable!() };
    Ok(FileDraft {
        text, bin: bin.into_inner()?, bin_len: doc.size as usize, stats: doc.stats.map(GeometryStats),
    })
}

fn disk_binary(path: &Path) -> Result<Binary> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    Ok(Binary::Disk(BufWriter::new(tempfile::tempfile_in(dir)?)))
}

/// Use immutable mesh streams shared with the authoring document. The
/// scene's corresponding mesh records still supply the material slots.
pub fn export_shared(
    scene: &Scene, meshes: &BTreeMap<Id, Arc<Mesh>>, path: &Path,
) -> Result<(Vec<u8>, Value)> {
    let (mut doc, root) = assemble(
        scene, Binary::Shared(Vec::new()), Some(stats::Stats::default()), MaterialNotes::new(),
        EntityNotes::new(), ExportOptions::default(), Some(meshes), true,
    )?;
    let stats = doc.stats.take().unwrap();
    let bytes = doc.finish(root, |size| Vec::with_capacity(size as usize))?;
    let report = stats.report(path, bytes.len() as u64);
    Ok((bytes, report))
}

#[allow(clippy::too_many_arguments)]
fn publish(
    scene: &Scene,
    path: &Path,
    overwrite: bool,
    stats: Option<stats::Stats>,
    notes: MaterialNotes,
    entities: EntityNotes,
    options: ExportOptions,
    parallel: bool,
) -> Result<Value> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let bin = disk_binary(path)?;
    let (mut doc, root) = assemble(scene, bin, stats, notes, entities, options, None, parallel)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    let stats = doc.stats.take();
    let out = tmp.as_file_mut();
    doc.finish(root, |_| out)?;
    let len = tmp.as_file().metadata()?.len();
    if overwrite {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(stats.map_or(Value::Null, |s| s.report(path, len)))
}

#[allow(clippy::too_many_arguments)]
fn assemble(
    scene: &Scene, bin: Binary, stats: Option<stats::Stats>, notes: MaterialNotes,
    entities: EntityNotes, options: ExportOptions, shared: Option<&SharedMeshes>, parallel: bool,
) -> Result<(Document, Value)> {
    let mut doc = Document {
        bin,
        size: 0,
        stats,
        views: vec![],
        accessors: vec![],
        materials: vec![],
        bindings: BTreeMap::new(),
        images: vec![],
        image_ids: BTreeMap::new(),
        textures: vec![],
        texture_ids: BTreeMap::new(),
        samplers: vec![],
        sampler_ids: BTreeMap::new(),
        assets: None,
        notes,
        options,
        extensions_used: BTreeSet::new(),
    };
    let mut asset = json!({"version":"2.0","generator":"ba-core"});
    if let Some(copyright) = doc
        .options
        .copyright
        .as_deref()
        .filter(|text| !text.is_empty())
    {
        asset["copyright"] = json!(copyright);
    }
    let mut root = json!({"asset":asset,"scene":0,"scenes":[{}]});
    if let Some(extras) = doc.options.scene_extras.clone() {
        root["scenes"][0]["extras"] = extras;
    }
    let mut meshes = Vec::new();
    let mut nodes = Vec::new();
    let jobs: Vec<_> = scene.entities.values()
        .filter(|e| e.geometry != [0; 16] && exportable(e))
        .filter_map(|entity| {
            let raw = shared.and_then(|map| map.get(&entity.geometry));
            let record = scene.meshes.get(&entity.geometry);
            if raw.map(Arc::as_ref).or(record).is_some_and(|mesh| mesh.indices.is_empty())
                && !entities.get(&entity.id).and_then(|note| note.mesh.as_ref()).is_some_and(|m| m.lines.is_some())
            {
                None
            } else {
                Some((entity, record, raw))
            }
        }).collect();
    let mesh_note = |id: &Id| entities.get(id).and_then(|note| note.mesh.as_ref());
    let mut shared_nodes = BTreeMap::<Id, Vec<(usize, &[Id], Id)>>::new();
    let mut reuse = ExportCache::default();
    // Assign mesh indices first so parallel preparation skips repeated instances.
    const BATCH_SIZE: usize = 8;
    const BATCH_TRIANGLES: usize = 16_384;
    let mut jobs = jobs.as_slice();
    while !jobs.is_empty() {
        let (mut len, mut triangles) = (0, 0usize);
        for &(_, record, raw) in jobs.iter().take(BATCH_SIZE) {
            let count = raw.map(Arc::as_ref).or(record).map_or(0, |m| m.indices.len());
            let next = triangles.saturating_add(count);
            if len > 0 && next > BATCH_TRIANGLES {
                break;
            }
            len += 1;
            triangles = next;
        }
        let (batch, remaining) = jobs.split_at(len);
        jobs = remaining;
        let mut plan = [(0, false, false); BATCH_SIZE];
        let mut keys = [None; BATCH_SIZE];
        let mut from_batch = [None; BATCH_SIZE];
        let mut ready: [Option<Arc<geometry::Prepared>>; BATCH_SIZE] = std::array::from_fn(|_| None);
        let mut next_mesh = meshes.len();
        let mut large = false;
        let mut work_count = 0;
        for (i, (p, &(entity, record, raw))) in plan.iter_mut().zip(batch).enumerate() {
            let note = mesh_note(&entity.id);
            let local = local_mesh(&doc, note);
            if local {
                let slots = mesh_slots(scene, entity, record.context("missing entity mesh")?)?;
                let known = shared_nodes.entry(entity.geometry).or_default();
                if let Some(&(index, _, _)) = known.iter().find(|&&(_, former_slots, former)| {
                    former_slots == slots && mesh_note(&former) == note
                }) {
                    *p = (index, true, false);
                    continue;
                }
                known.push((next_mesh, slots, entity.id));
            }
            *p = (next_mesh, local, true);
            next_mesh += 1;
            if raw.is_none() && let Some(record) = record {
                let slots = mesh_slots(scene, entity, record)?;
                keys[i] = geometry::Reusable::new(record, note, slots, &doc.notes,
                    if local { IDENTITY } else { entity.transform });
                if let Some(key) = keys[i] {
                    if let Some(geometry) = reuse.find(key) {
                        ready[i] = Some(geometry);
                        continue;
                    }
                    if let Some(prior) = keys[..i].iter().position(|prior| prior.is_some_and(|prior| prior.matches(key))) {
                        from_batch[i] = Some(prior);
                        continue;
                    }
                }
            }
            work_count += 1;
            large |= raw.map(Arc::as_ref).or(record).is_some_and(|m| m.indices.len() >= 1024);
        }
        let mut prepared = (parallel && large && work_count > 1).then(|| {
            // These are short per-mesh jobs. Coarse splits avoid waking one
            // Rayon worker per mesh while retaining overlapping preparation.
            batch.par_iter().with_min_len(batch.len().div_ceil(3)).enumerate()
                .map(|(i, job)| (plan[i].2 && from_batch[i].is_none() && ready[i].is_none())
                    .then(|| build_job(scene, &doc, &entities, job)))
                .collect::<Vec<_>>().into_iter().flatten()
        });
        for (i, (job @ (entity, record, _), &(mesh, local, build))) in batch.iter().zip(&plan).enumerate() {
            let mut node = json!({"mesh":mesh});
            if local {
                let [a,b,c,x,d,e,f,y,g,h,i,z] = entity.transform;
                let matrix = if doc.options.y_up {
                    [a,c,-b,x,g,i,-h,z,-d,-f,e,-y]
                } else {
                    entity.transform
                };
                optics::transform(&mut node, matrix, false)?;
            }
            if let Some(name) = name(scene, entity)? {
                node["name"] = json!(name);
            }
            if let Some(note) = entities.get(&entity.id) && let Some(extras) = &note.node_extras {
                node["extras"] = extras.clone();
            }
            if build {
                let cached = ready[i].clone().or_else(|| from_batch[i].and_then(|prior| ready[prior].clone()));
                let (slots, built) = if let Some(geometry) = cached {
                    (mesh_slots(scene, entity, record.context("missing entity mesh")?)?, BuiltMesh::Cached(geometry))
                } else {
                    let (slots, built) = match &mut prepared {
                        Some(results) => results.next().unwrap()?,
                        None => build_job(scene, &doc, &entities, job)?,
                    };
                    let built = match (keys[i], built) {
                        (Some(key), BuiltMesh::Fresh(geometry::Work { geometry, error: None })) => {
                            let geometry = Arc::new(geometry);
                            reuse.insert(key, &geometry);
                            ready[i] = Some(Arc::clone(&geometry));
                            BuiltMesh::Cached(geometry)
                        }
                        (_, built) => built,
                    };
                    (slots, built)
                };
                meshes.push(doc.mesh(scene, mesh_note(&entity.id), slots, built)?);
            }
            nodes.push(node);
        }
    }
    if !meshes.is_empty() {
        root["meshes"] = Value::Array(meshes);
    }
    optics::append_with(
        scene,
        &mut root,
        &mut nodes,
        &doc.options,
        &entities,
    )?;
    if !nodes.is_empty() {
        root["scenes"][0]["nodes"] = json!((0..nodes.len()).collect::<Vec<_>>());
        root["nodes"] = Value::Array(nodes);
    }
    let mut used = doc.extensions_used.clone();
    if let Some(list) = root["extensionsUsed"].as_array() {
        for value in list {
            if let Some(name) = value.as_str() {
                used.insert(name.to_owned());
            }
        }
    }
    if !used.is_empty() {
        root["extensionsUsed"] = json!(used.into_iter().collect::<Vec<String>>());
    }
    Ok((doc, root))
}
#[cfg(test)]
mod tests {
    use super::*;
    use ba_scene_graph::{
        MaterialGraph,
        shader::{Link, Node, Value as Param},
    };

    #[test]
    fn shared_parallel_export_matches_serial_bytes_and_report() -> Result<()> {
        let mut full = Scene::default();
        for id in [[11; 16], [12; 16]] {
            full.materials.insert(id, MaterialGraph::principled([f32::from(id[0]) / 20.; 3]));
        }
        let mut mesh = Mesh {
            positions: vec![[0., -0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 1.]].into(),
            slots: vec![[11; 16], [12; 16]],
            corner_normals: true,
            ..Default::default()
        };
        for _ in 0..512 {
            mesh.indices.extend([[0, 1, 2], [0, 2, 3]]);
            mesh.tri_material.extend([1, 0]);
            mesh.uv.extend([[0., 0.], [1., 0.], [1., 1.], [0.5, 0.], [1., 1.], [0., 1.]]);
            mesh.normals.extend([[0., -0., 1.]; 3]);
            mesh.normals.extend([[0., -0.70710677, 0.70710677]; 3]);
        }
        full.meshes.insert([1; 16], mesh.clone());
        mesh.uv.clear();
        full.meshes.insert([2; 16], mesh);
        for (n, geometry) in [(1, 1), (2, 1), (3, 1), (4, 2)] {
            let mut entity = Entity::new([n; 16]);
            entity.geometry = [geometry; 16];
            if n == 3 {
                entity.transform[0] = -1.;
                entity.transform[3] = 2.;
                entity.override_slots = full.resources.raw(1, [[12; 16], [11; 16]].into_iter().flatten().collect())?;
            }
            full.entities.insert(entity.id, entity);
        }
        let mut shared = full.clone();
        let streams = shared.meshes.iter_mut().map(|(&id, mesh)| {
            let mut source = std::mem::take(mesh);
            mesh.slots = std::mem::take(&mut source.slots);
            (id, Arc::new(source))
        }).collect::<BTreeMap<_, _>>();
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("scene.glb");
        let serial = |scene: &Scene| publish(
            scene, &path, true, Some(stats::Stats::default()), MaterialNotes::new(),
            EntityNotes::new(), ExportOptions::default(), false,
        );
        let expected = serial(&full)?;
        let initial_bounds = expected["bounds_yup"].clone();
        let bytes = fs::read(&path)?;
        for _ in 0..2 {
            let (cached, report) = export_shared(&shared, &streams, &path)?;
            assert_eq!(expected, report);
            assert!(bytes == cached);
        }

        full.entities.get_mut(&[3; 16]).unwrap().transform[3] = -4.;
        shared.entities.get_mut(&[3; 16]).unwrap().transform[3] = -4.;
        let expected = serial(&full)?;
        let moved_bytes = fs::read(&path)?;
        assert_ne!(expected["bounds_yup"], initial_bounds);
        assert_ne!(moved_bytes, bytes);
        let (cached, report) = export_shared(&shared, &streams, &path)?;
        assert_eq!(expected, report);
        assert!(moved_bytes == cached);
        Ok(())
    }

    #[test]
    fn out_of_range_material_indices_keep_separate_primitives() -> Result<()> {
        let mut scene = Scene::default();
        let mesh_id = [1; 16];
        let mut entity = Entity::new([2; 16]);
        entity.geometry = mesh_id;
        scene.entities.insert(entity.id, entity);
        let slots = [[11; 16], [12; 16]];
        for (id, color) in slots.into_iter().zip([0.25, 0.75]) {
            scene.materials.insert(id, MaterialGraph::principled([color; 3]));
        }
        scene.meshes.insert(mesh_id, Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]].into(),
            indices: vec![[0, 1, 2]; 4].into(),
            tri_material: vec![0, 1, 5, 7].into(),
            slots: slots.to_vec(),
            ..Default::default()
        });
        let path = Path::new("material-indices.glb");
        let encode = |scene: &Scene| -> Result<Value> {
            let (bytes, _) = export_shared(scene, &BTreeMap::new(), path)?;
            let len = u32::from_le_bytes(bytes[12..16].try_into()?) as usize;
            Ok(serde_json::from_slice(&bytes[20..20 + len])?)
        };

        let root = encode(&scene)?;
        let primitives = root["meshes"][0]["primitives"].as_array().unwrap();
        assert_eq!(
            primitives.iter().map(|p| p["material"].as_u64()).collect::<Vec<_>>(),
            vec![Some(0), Some(1), Some(1), Some(1)]
        );
        assert!(primitives.iter().all(|p| {
            root["accessors"][p["indices"].as_u64().unwrap() as usize]["count"] == 3
        }));

        scene.meshes.get_mut(&mesh_id).unwrap().slots.clear();
        let root = encode(&scene)?;
        let primitives = root["meshes"][0]["primitives"].as_array().unwrap();
        assert_eq!(primitives.len(), 4);
        assert!(primitives.iter().all(|p| p.get("material").is_none()));
        Ok(())
    }

    #[test]
    fn repeated_corner_after_many_uv_seams_uses_the_original_vertex() -> Result<()> {
        let mut mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]].into(),
            ..Mesh::default()
        };
        for x in [0., 0.125, 0.25, 0.375, 0.5, 0.625, 0.5] {
            mesh.indices.push([0, 1, 2]);
            mesh.uv.extend([[x, 0.], [1., 0.], [0., 1.]]);
        }
        let work = geometry::prepare(
            &Entity::new([1; 16]), &mesh, &[], None, &ExportOptions::default(),
            &MaterialNotes::new(), false,
        )?;
        assert!(work.error.is_none());
        let primitive = &work.geometry.primitives[0];
        assert_eq!(primitive.accessors[0].json["count"], 8);
        let end = primitive.bytes.end;
        let indices = &work.geometry.bytes[end - 3 * 4..end];
        assert_eq!(indices, [6u32, 1, 2].map(u32::to_le_bytes).as_flattened());
        Ok(())
    }

    #[test]
    fn snapshot_overrides_and_uv_seams_survive_export() -> Result<()> {
        let mut scene = Scene::default();
        let mut entity = Entity::new([7; 16]);
        entity.geometry = [8; 16];
        entity.override_slots = scene.resources.raw(1, vec![2; 16])?;
        entity.name = scene.resources.string("Overridden")?;
        scene.meshes.insert(
            entity.geometry,
            Mesh {
                positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]].into(),
                indices: vec![[0, 1, 2], [0, 2, 3]].into(),
                uv: vec![[0., 0.], [1., 0.], [1., 1.], [0.5, 0.], [1., 1.], [0., 1.]].into(),
                tri_material: vec![0; 2].into(),
                tri_flags: vec![0; 2].into(),
                slots: vec![[1; 16]],
                ..Default::default()
            },
        );
        scene.entities.insert(entity.id, entity);
        scene
            .materials
            .insert([1; 16], MaterialGraph::principled([0.3; 3]));
        let mut mat = MaterialGraph::principled([0.2; 3]);
        mat.nodes
            .get_mut(&1)
            .unwrap()
            .params
            .insert("metallic", Param::F32(0.75));
        scene.materials.insert([2; 16], mat);
        let mut scene = crate::scene::rebuild(&scene.build()?)?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("scene.glb");
        write(&scene, &path)?;
        let data = fs::read(&path)?;
        let len = u32::from_le_bytes(data[12..16].try_into()?) as usize;
        let root: Value = serde_json::from_slice(&data[20..20 + len])?;
        assert_eq!(root["nodes"][0]["name"], "Overridden");
        assert_eq!(root["materials"].as_array().unwrap().len(), 1);
        assert_eq!(
            root["materials"][0]["pbrMetallicRoughness"]["metallicFactor"],
            0.75
        );
        assert_eq!(root["accessors"][0]["count"], 5);
        scene.meshes.get_mut(&[8; 16]).unwrap().indices[1][2] = 4;
        assert!(write(&scene, &path).is_err());
        assert_eq!(fs::read(path)?, data);
        Ok(())
    }

    #[test]
    fn exclude_emitter_but_preserve_authored_render_hidden_and_emission() -> Result<()> {
        let mut scene = Scene::default();
        for (id, flags) in [(1, 0), (2, Entity::AUTHORED_HIDDEN)] {
            let mut e = Entity::new([id; 16]);
            e.geometry = [4; 16];
            e.visibility = 0;
            e.flags = flags;
            e.transform[3] = f32::from(id);
            scene.entities.insert(e.id, e);
        }
        scene.meshes.insert(
            [4; 16],
            Mesh {
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]].into(),
                indices: vec![[0, 1, 2]].into(),
                tri_flags: vec![0].into(),
                tri_material: vec![0].into(),
                slots: vec![[5; 16]],
                ..Default::default()
            },
        );
        let node = Node {
            ty: "emission",
            params: BTreeMap::from([
                ("color", Param::F3([0.25, 1., 0.])),
                ("strength", Param::F32(4.)),
            ]),
        };
        scene.materials.insert(
            [5; 16],
            MaterialGraph {
                nodes: BTreeMap::from([(1, node)]),
                links: vec![Link {
                    src: 1,
                    out: "emission",
                    dst: 0,
                    inlet: "surface",
                }],
            },
        );
        let scene = crate::scene::rebuild(&scene.build()?)?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("emit.glb");
        let report = export(&scene, &path, true)?;
        assert_eq!(report["objects"], 1);
        assert_eq!(report["bounds_yup"]["min"][0], 2.);
        let data = fs::read(path)?;
        let len = u32::from_le_bytes(data[12..16].try_into()?) as usize;
        let root: Value = serde_json::from_slice(&data[20..20 + len])?;
        let m = &root["materials"][0];
        assert_eq!(m["emissiveFactor"], json!([0.25, 1., 0.]));
        assert_eq!(
            m["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"],
            4.
        );
        Ok(())
    }

    #[test]
    fn embedded_texture_has_unpadded_view_and_aligned_indices() -> Result<()> {
        let mut scene = Scene::default();
        let mut entity = Entity::new([1; 16]);
        entity.geometry = [2; 16];
        scene.entities.insert(entity.id, entity);
        let mut data = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(1, 1).write_to(&mut data, image::ImageFormat::Png)?;
        let png = data.into_inner();
        let hash = ba_scene_graph::wire::slab_hash(13, 1, 1, png.len() as u64, &png);
        scene.assets.0.insert([73; 16], png.clone().into());
        let mut mat = MaterialGraph::principled([0.5; 3]);
        mat.nodes.insert(
            2,
            Node {
                ty: "image_texture",
                params: BTreeMap::from([
                    ("filename", Param::Asset(hash)),
                    ("colorspace", Param::Str("sRGB".into())),
                    ("alpha_type", Param::Enum("straight".into())),
                ]),
            },
        );
        mat.links.push(Link {
            src: 2,
            out: "color",
            dst: 1,
            inlet: "base_color",
        });
        mat.links.push(Link {
            src: 2,
            out: "alpha",
            dst: 1,
            inlet: "alpha",
        });
        mat.nodes.get_mut(&1).unwrap().params.remove("alpha");
        mat.nodes.get_mut(&1).unwrap().params.remove("base_color");
        scene.materials.insert([3; 16], mat);
        scene.meshes.insert(
            [2; 16],
            Mesh {
                positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.]].into(),
                indices: vec![[0, 1, 2]].into(),
                uv: vec![[0., 0.], [1., 0.], [1., 1.]].into(),
                tri_material: vec![0].into(),
                tri_flags: vec![0].into(),
                slots: vec![[3; 16]],
                ..Default::default()
            },
        );
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("texture.glb");
        write(&scene, &path)?;
        let data = fs::read(&path)?;
        let scene = crate::scene::rebuild(&scene.build()?)?;
        write(&scene, &path)?;
        assert_eq!(fs::read(&path)?, data);
        let len = u32::from_le_bytes(data[12..16].try_into()?) as usize;
        let root: Value = serde_json::from_slice(&data[20..20 + len])?;
        assert_eq!(root["materials"][0]["alphaMode"], "BLEND");
        let i = root["images"][0]["bufferView"].as_u64().unwrap() as usize;
        let view = &root["bufferViews"][i];
        assert_eq!(view["byteLength"], png.len());
        let start = 28 + len + view["byteOffset"].as_u64().unwrap() as usize;
        assert_eq!(&data[start..start + png.len()], png);
        assert_eq!(data.len() % 4, 0);
        Ok(())
    }
}
