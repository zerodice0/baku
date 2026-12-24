//! Editable document heads and immutable, content-addressed geometry packs.
use crate::{Camera, Document, Geometry, Light, Material, Object, Transform, mesh::Mesh, snapshot};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock},
    time::SystemTime,
};
use tempfile::{NamedTempFile, TempPath};

const MAGIC: &[u8; 5] = b"BANS5";
const PACK_MAGIC: &[u8; 5] = b"BANP1";
const INLINE: usize = 1024;
/// Geometry not in a pack yet stays in the head up to this size, so that an
/// ordinary edit writes and flushes one file.
const MAX_UNPACKED: usize = 256 << 10;
const CACHE_SIZE: usize = 4;
const GC_MIN_BYTES: u64 = 8 << 20;
const GC_MAX_PACKS: usize = 64;
type Hash = [u8; 32];

#[derive(Clone, Copy, Debug)]
pub(super) struct Info {
    pub root: Hash,
    pub entities: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct Reference {
    pack: Hash,
    offset: u64,
    len: u64,
    hash: Hash,
}

/// Same encoding as `Vec<u8>`, without visiting each byte.
struct Bytes(Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        <&[u8]>::deserialize(deserializer).map(|bytes| Self(bytes.to_vec()))
    }
}

#[derive(Deserialize, Serialize)]
enum Payload {
    Inline(Bytes),
    Packed(Reference),
}

#[derive(Deserialize, Serialize)]
struct ObjectHeader {
    name: String,
    transform: Transform,
    material: Option<String>,
    geometry: Payload,
}

#[derive(Deserialize, Serialize)]
struct Body {
    active: Option<String>,
    meshes: Vec<ObjectHeader>,
    materials: Vec<Material>,
    camera: Option<Camera>,
    light: Option<Light>,
    studio: String,
    bulk: Option<Payload>,
}

pub(super) const BULK_FIELDS: [&str; 3] = ["__bulk", "__bulk_groups", "__shape_imports"];

#[derive(Debug, Default)]
pub(super) struct Bulk {
    fields: serde_json::Map<String, serde_json::Value>,
    encoded: OnceLock<(Hash, Vec<u8>)>,
}

impl Clone for Bulk {
    fn clone(&self) -> Self {
        Self { fields: self.fields.clone(), encoded: OnceLock::new() }
    }
}

impl Bulk {
    pub fn fields(&self) -> &serde_json::Map<String, serde_json::Value> {
        &self.fields
    }

    pub fn fields_mut(&mut self) -> &mut serde_json::Map<String, serde_json::Value> {
        self.encoded.take();
        &mut self.fields
    }

    fn encode(&self) -> Option<(Hash, &[u8])> {
        if self.fields.is_empty() {
            return None;
        }
        let (hash, bytes) = self.encoded.get_or_init(|| {
            let bytes = serde_json::to_vec(&self.fields).expect("JSON values serialize");
            (*blake3::hash(&bytes).as_bytes(), bytes)
        });
        Some((*hash, bytes))
    }

    fn decode(bytes: Vec<u8>, hash: Hash) -> Result<Self> {
        let fields = serde_json::from_slice(&bytes)?;
        Ok(Self { fields, encoded: OnceLock::from((hash, bytes)) })
    }
}

impl Document {
    pub(crate) fn absorb_bulk(&mut self, studio: &mut serde_json::Value) {
        if let Some(fields) = studio.as_object_mut() {
            for key in BULK_FIELDS {
                if let Some(value) = fields.remove(key)
                    && self.bulk.fields.get(key) != Some(&value)
                {
                    Arc::make_mut(&mut self.bulk).fields_mut().insert(key.into(), value);
                }
            }
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Locations(Arc<HashMap<Hash, Reference>>);

type Stamp = (FileStamp, Option<Hash>);
#[derive(PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl FileStamp {
    fn new(meta: fs::Metadata) -> std::io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

struct Cached {
    directory: PathBuf,
    stamp: Stamp,
    editable: Editable,
}

static CACHE: Mutex<VecDeque<Cached>> = Mutex::new(VecDeque::new());

#[derive(Clone, Default)]
pub(super) struct Editable {
    pub doc: Arc<Document>,
    pub info: Option<Info>,
    pub locations: Locations,
}

static EMPTY: LazyLock<Editable> = LazyLock::new(|| {
    let doc = Document::default();
    let snapshot = crate::graph::session(&doc).expect("the empty session is valid");
    Editable {
        doc: Arc::new(doc),
        info: Some(Info { root: snapshot.root(), entities: 0 }),
        locations: Locations::default(),
    }
});

pub(super) enum Head {
    Editable(Editable),
    Header(u64, Info),
    Pinned(u64),
}

pub(super) fn peek(directory: &Path) -> Result<Option<Head>> {
    let file = match File::open(directory.join("scene.bin")) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut input = BufReader::new(file);
    let (magic, revision, _) = prefix(&mut input)?;
    Ok(match &magic {
        MAGIC => Some(Head::Header(revision, read_info(&mut input)?)),
        snapshot::MAGIC => Some(Head::Pinned(revision)),
        _ => None,
    })
}

fn word<const N: usize>(input: &mut impl Read) -> std::io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn id() -> Result<Hash> {
    let mut nonce = [0; 32];
    getrandom::fill(&mut nonce).map_err(|e| anyhow::anyhow!("native document nonce: {e}"))?;
    Ok(nonce)
}

fn pack_path(directory: &Path, pack: Hash) -> PathBuf {
    directory.join("geometry").join(format!("{}.pack", blake3::Hash::from_bytes(pack).to_hex()))
}

fn pack_id(path: &Path) -> Option<Hash> {
    if path.extension()? != "pack" {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let id = blake3::Hash::from_hex(stem).ok()?;
    (id.to_hex().as_str() == stem).then(|| *id.as_bytes())
}

fn prefix(input: &mut impl Read) -> Result<([u8; 5], u64, Option<Hash>)> {
    let magic = word(input).context("unknown native document version")?;
    if &magic == MAGIC || &magic == snapshot::MAGIC {
        let rev = u64::from_le_bytes(word(input)?);
        let id = if &magic == MAGIC { Some(word(input)?) } else { None };
        Ok((magic, rev, id))
    } else {
        Ok((magic, 0, None))
    }
}

pub(super) fn load(directory: &Path) -> Result<Head> {
    let path = directory.join("scene.bin");
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            forget(directory);
            return Ok(Head::Editable(EMPTY.clone()));
        }
        Err(e) => return Err(e.into()),
    };
    let stamp = file.metadata().and_then(FileStamp::new).ok();
    let mut input = BufReader::new(file);
    let (magic, revision, id) = prefix(&mut input)?;
    if &magic == snapshot::MAGIC {
        forget(directory);
        return Ok(Head::Pinned(revision));
    }
    // Atomic replacement changes the inode on Unix; ctime also detects
    // in-place writes with a restored mtime. Windows uses the unique head
    // nonce even for equal-size writes at the same timestamp. Legacy files
    // have no nonce and cannot safely hit that cache on Windows.
    let stamp = stamp.filter(|_| cfg!(unix) || id.is_some()).map(|stamp| (stamp, id));
    if let Some(stamp) = &stamp {
        let mut cache = CACHE.lock().unwrap();
        if let Some(index) = cache.iter().position(|e| e.directory == directory) {
            let cached = cache.remove(index).unwrap();
            if &cached.stamp == stamp {
                let result = cached.editable.clone();
                cache.push_back(cached);
                return Ok(Head::Editable(result));
            }
        }
    }
    let editable = if &magic == MAGIC {
        let info = read_info(&mut input)?;
        let body = read_body(input)?;
        decode(directory, revision, info, body)?
    } else {
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes)?;
        let doc = match &magic {
            b"BANS3" => {
                let (mut doc, studio): (Document, &str) = postcard::from_bytes(&bytes)
                    .map_err(|e| anyhow::anyhow!("native document: {e}"))?;
                let mut studio = serde_json::from_str(studio)?;
                doc.absorb_bulk(&mut studio);
                doc.studio = Arc::new(studio);
                doc
            }
            b"BANS2" => postcard::from_bytes(&bytes).map_err(|e| anyhow::anyhow!("native document: {e}"))?,
            _ => anyhow::bail!("unknown native document version"),
        };
        Editable { doc: Arc::new(doc), ..Editable::default() }
    };
    if let Some(stamp) = stamp {
        remember(directory, stamp, editable.clone());
    }
    Ok(Head::Editable(editable))
}

fn remember(directory: &Path, stamp: Stamp, editable: Editable) {
    let mut cache = CACHE.lock().unwrap();
    cache.retain(|entry| entry.directory != directory);
    if cache.len() == CACHE_SIZE {
        cache.pop_front();
    }
    cache.push_back(Cached { directory: directory.into(), stamp, editable });
}

pub(super) fn remember_loaded(directory: &Path, editable: &Editable) {
    // The writer lock protects this read. A legacy file lacks persisted
    // snapshot info; reuse the result of its first clean projection.
    let mut cache = CACHE.lock().unwrap();
    if let Some(entry) = cache.iter_mut().find(|entry| entry.directory == directory)
        && Arc::ptr_eq(&entry.editable.doc, &editable.doc)
    {
        entry.editable.info = editable.info;
    }
}

pub(super) fn forget(directory: &Path) {
    CACHE.lock().unwrap().retain(|e| e.directory != directory);
}

fn read_info(input: &mut impl Read) -> Result<Info> {
    Ok(Info { root: word(input)?, entities: usize::try_from(u64::from_le_bytes(word(input)?))? })
}

fn read_body(mut input: impl Read) -> Result<Body> {
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes)?;
    postcard::from_bytes(&bytes).map_err(|e| anyhow::anyhow!("native document: {e}"))
}

fn decode(directory: &Path, revision: u64, info: Info, body: Body) -> Result<Editable> {
    let mut files = HashMap::<Hash, File>::new();
    let mut loaded = HashMap::<Hash, (Reference, Mesh)>::new();
    let mut unpacked = HashMap::<Hash, Mesh>::new();
    let mut meshes = Vec::with_capacity(body.meshes.len());
    for object in body.meshes {
        let geometry = match object.geometry {
            Payload::Inline(Bytes(bytes)) if bytes.len() < INLINE => {
                decode_geometry(bytes.as_slice(), bytes.len() as u64, None)?
            }
            Payload::Inline(Bytes(bytes)) => match unpacked.entry(*blake3::hash(&bytes).as_bytes()) {
                std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let mesh = decode_geometry(bytes.as_slice(), bytes.len() as u64, None)?;
                    let _ = mesh.derived().hash.set(*e.key());
                    e.insert(mesh).clone()
                }
            },
            Payload::Packed(r) => {
                if let Some((cached, mesh)) = loaded.get(&r.hash)
                    && (cached.pack, cached.offset, cached.len) == (r.pack, r.offset, r.len)
                {
                    mesh.clone()
                } else {
                    let file = match files.entry(r.pack) {
                        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                        std::collections::hash_map::Entry::Vacant(e) => e.insert(File::open(pack_path(directory, r.pack))?),
                    };
                    seek_payload(file, r)?;
                    let mesh = decode_geometry(file, r.len, Some(r.hash))?;
                    let _ = mesh.derived().hash.set(r.hash);
                    loaded.insert(r.hash, (r, mesh.clone()));
                    mesh
                }
            }
        };
        meshes.push(Object { name: object.name, transform: object.transform, material: object.material, geometry });
    }
    let mut locations: HashMap<_, _> = loaded.into_iter().map(|(hash, (r, _))| (hash, r)).collect();
    let bulk = match body.bulk {
        None => Bulk::default(),
        Some(Payload::Inline(Bytes(bytes))) => {
            let hash = *blake3::hash(&bytes).as_bytes();
            Bulk::decode(bytes, hash)?
        }
        Some(Payload::Packed(r)) => {
            let bytes = match files.get_mut(&r.pack) {
                Some(file) => read_payload(file, r)?,
                None => read_payload(&mut File::open(pack_path(directory, r.pack))?, r)?,
            };
            locations.insert(r.hash, r);
            Bulk::decode(bytes, r.hash)?
        }
    };
    Ok(Editable {
        doc: Arc::new(Document {
            revision,
            active: body.active,
            meshes,
            materials: body.materials,
            camera: body.camera,
            light: body.light,
            studio: Arc::new(serde_json::from_str(&body.studio)?),
            bulk: Arc::new(bulk),
            warnings: Vec::new(),
        }),
        info: Some(info),
        locations: Locations(Arc::new(locations)),
    })
}

fn seek_payload(file: &mut File, r: Reference) -> Result<()> {
    let total = file.metadata()?.len();
    ensure!(
        r.offset >= 9 && r.offset.checked_add(r.len).is_some_and(|end| end <= total),
        "invalid native geometry range"
    );
    file.seek(SeekFrom::Start(r.offset))?;
    Ok(())
}

fn read_payload(file: &mut File, r: Reference) -> Result<Vec<u8>> {
    seek_payload(file, r)?;
    let len = usize::try_from(r.len)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len)?;
    bytes.resize(len, 0);
    file.read_exact(&mut bytes)?;
    ensure!(blake3::hash(&bytes).as_bytes() == &r.hash, "invalid native geometry hash");
    Ok(bytes)
}

fn geometry_len(g: &Geometry) -> usize {
    16 + 12 * (g.positions.len() + g.indices.len())
}

fn geometry_bytes(g: &Geometry, mut write: impl FnMut(&[u8])) {
    write(&(g.positions.len() as u64).to_le_bytes());
    write(&(g.indices.len() as u64).to_le_bytes());
    #[cfg(target_endian = "little")]
    {
        write(bytemuck::cast_slice(&g.positions));
        write(bytemuck::cast_slice(&g.indices));
    }
    #[cfg(target_endian = "big")]
    {
        for p in g.positions.iter().flatten() {
            write(&p.to_le_bytes());
        }
        for i in g.indices.iter().flatten() {
            write(&i.to_le_bytes());
        }
    }
}

fn encode_geometry(g: &Geometry) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(geometry_len(g));
    geometry_bytes(g, |part| bytes.extend_from_slice(part));
    bytes
}

impl Mesh {
    pub(crate) fn hash(&self) -> Hash {
        *self.derived().hash.get_or_init(|| {
            let mut hash = blake3::Hasher::new();
            geometry_bytes(self, |bytes| { hash.update(bytes); });
            *hash.finalize().as_bytes()
        })
    }
}

fn decode_geometry(mut input: impl Read, len: u64, expected: Option<Hash>) -> Result<Mesh> {
    ensure!(len >= 16, "invalid native geometry length");
    let points = word(&mut input)?;
    let faces = word(&mut input)?;
    let v = usize::try_from(u64::from_le_bytes(points))?;
    let t = usize::try_from(u64::from_le_bytes(faces))?;
    ensure!(
        v.checked_add(t).and_then(|n| n.checked_mul(12))
            .and_then(|n| u64::try_from(n).ok()) == len.checked_sub(16),
        "invalid native geometry length"
    );
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<[u32; 3]> = Vec::new();
    positions.try_reserve_exact(v)?;
    indices.try_reserve_exact(t)?;
    positions.resize(v, [0.; 3]);
    indices.resize(t, [0; 3]);
    input.read_exact(bytemuck::cast_slice_mut(&mut positions))?;
    input.read_exact(bytemuck::cast_slice_mut(&mut indices))?;
    if let Some(expected) = expected {
        let mut hash = blake3::Hasher::new();
        hash.update(&points).update(&faces)
            .update(bytemuck::cast_slice(&positions)).update(bytemuck::cast_slice(&indices));
        ensure!(hash.finalize().as_bytes() == &expected, "invalid native geometry hash");
    }
    #[cfg(target_endian = "big")]
    {
        for p in positions.iter_mut().flatten() {
            *p = f32::from_bits(u32::from_le(p.to_bits()));
        }
        for i in indices.iter_mut().flatten() {
            *i = u32::from_le(*i);
        }
    }
    ensure!(indices.iter().flatten().all(|&i| (i as usize) < v), "invalid native geometry index");
    Ok(Geometry { positions, indices }.into())
}

fn packs(directory: &Path) -> Result<Vec<(Hash, PathBuf)>> {
    let mut result = Vec::new();
    let entries = match fs::read_dir(directory.join("geometry")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(result),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file() && let Some(id) = pack_id(&path) {
            result.push((id, path));
        }
    }
    Ok(result)
}

fn catalog(directory: &Path, wanted: &HashSet<Hash>) -> Result<Locations> {
    let mut result = HashMap::new();
    for (pack, path) in packs(directory)? {
        let mut input = BufReader::new(File::open(path)?);
        if let Ok(candidates) = read_index(&mut input, pack, wanted) {
            // Orphaned/incomplete files are not authority. Verify candidate
            // payloads before a new head can start referencing them.
            let mut file = input.into_inner();
            for r in candidates {
                if !result.contains_key(&r.hash)
                    && seek_payload(&mut file, r).is_ok()
                    && blake3::Hasher::new().update_reader((&mut file).take(r.len))
                        .is_ok_and(|hash| hash.finalize().as_bytes() == &r.hash)
                {
                    result.insert(r.hash, r);
                }
            }
        }
        if result.len() == wanted.len() {
            break;
        }
    }
    Ok(Locations(Arc::new(result)))
}

fn read_index(input: &mut BufReader<File>, pack: Hash, wanted: &HashSet<Hash>) -> Result<Vec<Reference>> {
    ensure!(&word::<5>(input)? == PACK_MAGIC, "invalid native geometry pack");
    let count = u64::from(u32::from_le_bytes(word(input)?));
    let mut offset = 9 + 40 * count;
    let total = input.get_ref().metadata()?.len();
    ensure!(offset <= total, "truncated native geometry pack index");
    let mut found = Vec::new();
    for _ in 0..count {
        let hash = word(input)?;
        let len = u64::from_le_bytes(word(input)?);
        if wanted.contains(&hash) {
            found.push(Reference { pack, offset, len, hash });
        }
        offset = offset.checked_add(len).context("invalid native geometry range")?;
    }
    ensure!(offset == total, "invalid native geometry pack length");
    Ok(found)
}

#[derive(Clone, Copy)]
enum Chunk<'a> {
    Mesh(&'a Mesh),
    Json(&'a [u8]),
}

impl Chunk<'_> {
    fn len(self) -> usize {
        match self {
            Self::Mesh(mesh) => geometry_len(mesh),
            Self::Json(bytes) => bytes.len(),
        }
    }

    fn for_each(self, mut write: impl FnMut(&[u8])) {
        match self {
            Self::Mesh(mesh) => geometry_bytes(mesh, write),
            Self::Json(bytes) => write(bytes),
        }
    }
}

struct StagedPack {
    file: NamedTempFile,
    parent: PathBuf,
    created: bool,
}

fn write_pack(directory: &Path, nonce: Hash, missing: &[(Hash, Chunk<'_>)]) -> Result<(StagedPack, Locations)> {
    let parent = directory.join("geometry");
    let created = !parent.try_exists()?;
    if created {
        fs::create_dir_all(&parent)?;
    }
    let mut file = NamedTempFile::new_in(&parent)?;
    let count = u32::try_from(missing.len())?;
    let mut locations = HashMap::with_capacity(missing.len());
    let mut offset = 9 + 40 * u64::from(count);
    for &(hash, chunk) in missing {
        let len = chunk.len() as u64;
        locations.insert(hash, Reference { pack: nonce, offset, len, hash });
        offset = offset.checked_add(len).context("native geometry pack size overflow")?;
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(usize::try_from(offset)?)?;
    bytes.extend_from_slice(PACK_MAGIC);
    bytes.extend_from_slice(&count.to_le_bytes());
    for &(hash, chunk) in missing {
        bytes.extend_from_slice(&hash);
        bytes.extend_from_slice(&(chunk.len() as u64).to_le_bytes());
    }
    for &(_, chunk) in missing {
        chunk.for_each(|data| bytes.extend_from_slice(data));
    }
    file.write_all(&bytes)?;
    Ok((StagedPack { file, parent, created }, Locations(Arc::new(locations))))
}

pub(super) struct StagedHead {
    pub file: NamedTempFile,
    nonce: Hash,
    locations: Locations,
}

pub(super) fn stage_head(directory: &Path, edited: &Editable) -> Result<StagedHead> {
    let doc = &edited.doc;
    let info = edited.info.context("missing projected scene")?;
    let nonce = id()?;
    let bulk = doc.bulk.encode();
    let packed = doc.meshes.iter().map(|o| &o.geometry)
        .filter(|mesh| geometry_len(mesh) >= INLINE)
        .map(|mesh| (mesh.hash(), Chunk::Mesh(mesh)))
        .chain(bulk.filter(|(_, bytes)| bytes.len() >= INLINE).map(|(h, b)| (h, Chunk::Json(b))));
    let unknown = |hash: &Hash| !edited.locations.0.contains_key(hash);
    let unpacked: usize = packed.clone().filter(|(hash, _)| unknown(hash)).map(|(_, chunk)| chunk.len()).sum();
    let mut existing = Locations::default();
    let mut pack = None;
    if unpacked > MAX_UNPACKED {
        let mut missing: HashSet<_> = packed.clone().map(|(hash, _)| hash).filter(unknown).collect();
        existing = catalog(directory, &missing)?;
        missing.retain(|hash| !existing.0.contains_key(hash));
        if !missing.is_empty() {
            let new: Vec<_> = packed.filter(|(hash, _)| missing.remove(hash)).collect();
            let (staged, added) = write_pack(directory, nonce, &new)?;
            Arc::make_mut(&mut existing.0).extend(added.0.iter().map(|(&hash, &r)| (hash, r)));
            pack = Some(staged);
        }
    }
    let mut locations = HashMap::new();
    let mut packed_ref = |hash: Hash| {
        let r = edited.locations.0.get(&hash).or_else(|| existing.0.get(&hash)).copied()?;
        locations.insert(hash, r);
        Some(Payload::Packed(r))
    };
    let mut meshes = Vec::with_capacity(doc.meshes.len());
    for object in &doc.meshes {
        let g = &object.geometry;
        let geometry = (geometry_len(g) >= INLINE).then(|| packed_ref(g.hash())).flatten()
            .unwrap_or_else(|| Payload::Inline(Bytes(encode_geometry(g))));
        meshes.push(ObjectHeader { name: object.name.clone(), transform: object.transform.clone(), material: object.material.clone(), geometry });
    }
    let body = Body {
        active: doc.active.clone(), meshes, materials: doc.materials.clone(), camera: doc.camera.clone(), light: doc.light.clone(),
        studio: serde_json::to_string(doc.studio.as_ref())?,
        bulk: bulk.map(|(hash, bytes)| {
            (bytes.len() >= INLINE).then(|| packed_ref(hash)).flatten()
                .unwrap_or_else(|| Payload::Inline(Bytes(bytes.to_vec())))
        }),
    };
    let mut bytes = Vec::with_capacity(4096 + unpacked + body.studio.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&doc.revision.to_le_bytes());
    bytes.extend_from_slice(&nonce);
    bytes.extend_from_slice(&info.root);
    bytes.extend_from_slice(&(info.entities as u64).to_le_bytes());
    let bytes = postcard::to_extend(&body, bytes).map_err(|e| anyhow::anyhow!("native document: {e}"))?;
    let mut file = NamedTempFile::new_in(directory)?;
    file.write_all(&bytes)?;
    if let Some(pack) = pack {
        let (packed, head) = rayon::join(|| pack.file.as_file().sync_all(), || file.as_file().sync_all());
        packed?;
        head?;
        // The pack and its name are durable before the head can refer to it.
        pack.file.persist_noclobber(pack_path(directory, nonce))?;
        sync_pack_directory(directory, &pack.parent, pack.created)?;
    } else {
        file.as_file().sync_all()?;
    }
    Ok(StagedHead { file, nonce, locations: Locations(Arc::new(locations)) })
}

impl StagedHead {
    pub(super) fn publish(self, directory: &Path, mut edited: Editable) -> Result<()> {
        let file = self.file.persist(directory.join("scene.bin"))?;
        edited.locations = self.locations;
        // Read after rename because Unix ctime can change on the rename.
        if let Ok(stamp) = file.metadata().and_then(FileStamp::new) {
            remember(directory, (stamp, Some(self.nonce)), edited.clone());
        }
        drop(file);
        collect_after_publish(directory, &edited.locations);
        Ok(())
    }
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(windows)]
fn flush_head_directory(directory: &Path) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_BACKUP_SEMANTICS opens the directory itself. Some file
    // systems reject FlushFileBuffers on directories; leave packs intact.
    File::options().read(true).write(true).custom_flags(0x0200_0000)
        .open(directory)?.sync_all()?;
    Ok(())
}

#[cfg(not(windows))]
fn flush_head_directory(directory: &Path) -> Result<()> {
    sync_dir(directory)
}

fn sync_pack_directory(directory: &Path, pack_dir: &Path, created: bool) -> Result<()> {
    // A newly created geometry directory must also be durable before its
    // first published head references a pack inside it.
    sync_dir(pack_dir)?;
    if created {
        sync_dir(directory)?;
    }
    #[cfg(windows)]
    {
        let _ = flush_head_directory(pack_dir);
        let _ = flush_head_directory(directory);
    }
    Ok(())
}

pub(super) fn collect_after_publish(directory: &Path, locations: &Locations) {
    // Never turn an already published transaction into an error.
    let _ = collect(directory, locations);
}

fn references(path: &Path) -> Result<HashSet<Hash>> {
    let mut input = BufReader::new(File::open(path)?);
    let (magic, _, _) = prefix(&mut input)?;
    if &magic != MAGIC {
        ensure!(matches!(&magic, b"BANS2" | b"BANS3" | b"BANS4"), "unknown native document version");
        return Ok(HashSet::new());
    }
    read_info(&mut input)?;
    let body = read_body(input)?;
    Ok(body.meshes.into_iter().map(|o| o.geometry).chain(body.bulk)
        .filter_map(|payload| match payload {
            Payload::Packed(r) => Some(r.pack),
            Payload::Inline(_) => None,
        }).collect())
}

fn collect(directory: &Path, locations: &Locations) -> Result<()> {
    let committed: HashSet<_> = locations.0.values().map(|r| r.pack).collect();
    let live_bytes = locations.0.values().fold(0u64, |sum, r| sum.saturating_add(r.len));
    let capacity = GC_MIN_BYTES.max(live_bytes);
    let mut candidates: Vec<_> = packs(directory)?.into_iter()
        .filter(|(pack, _)| !committed.contains(pack))
        .map(|(pack, path)| (pack, path, None))
        .collect();
    let exceeds_budget = |packs: &mut [(Hash, PathBuf, Option<u64>)]| -> Result<bool> {
        if packs.len() > GC_MAX_PACKS {
            return Ok(true);
        }
        let mut bytes = 0u64;
        for (_, path, size) in packs {
            let len = match *size {
                Some(len) => len,
                None => {
                    let len = fs::metadata(path)?.len();
                    *size = Some(len);
                    len
                }
            };
            bytes = bytes.saturating_add(len);
            if bytes > capacity {
                return Ok(true);
            }
        }
        Ok(false)
    };
    if !exceeds_budget(&mut candidates)? {
        return Ok(());
    }
    // The writer lock excludes changes while references are read. Delay
    // directory flushes until we know that there are packs to unlink.
    let mut live = references(&directory.join("scene.bin"))?;
    let snapshot_directory = directory.join("snapshots");
    let has_snapshots = match fs::read_dir(&snapshot_directory) {
        Ok(snapshots) => {
            for snapshot in snapshots {
                let path = snapshot?.path();
                if path.extension().is_some_and(|ext| ext == "bin") {
                    live.extend(references(&path)?);
                }
            }
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    candidates.retain(|(pack, _, _)| !live.contains(pack));
    if !exceeds_budget(&mut candidates)? {
        return Ok(());
    }
    // Old directory entries may reappear after a crash until both the
    // head rename and any snapshot changes that dropped these packs persist.
    flush_head_directory(directory)?;
    if has_snapshots {
        flush_head_directory(&snapshot_directory)?;
    }
    for (_, path, _) in candidates {
        fs::remove_file(path)?;
    }
    sync_dir(&directory.join("geometry"))
}

pub(super) struct Output {
    pub file: TempPath,
    pub path: PathBuf,
    pub overwrite: bool,
}

impl Output {
    pub fn publish(self) -> Result<()> {
        if self.overwrite {
            self.file.persist(self.path)?;
        } else {
            self.file.persist_noclobber(self.path)?;
        }
        Ok(())
    }
}

pub(super) fn fork(from: &Path, directory: &Path, to: &Path) -> Result<()> {
    let destination = to.join("scene.bin");
    if from == destination {
        return Ok(());
    }
    let live = match references(from) {
        Ok(live) => live,
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) => return Ok(()),
        Err(e) => return Err(e),
    };
    if directory != to && !live.is_empty() {
        let parent = to.join("geometry");
        fs::create_dir_all(&parent)?;
        for pack in live {
            let source = pack_path(directory, pack);
            let target = pack_path(to, pack);
            if target.try_exists()? {
                // Names are immutable unique pack IDs. Both locks exclude
                // publication/deletion while the destination is prepared.
                continue;
            }
            if fs::hard_link(&source, &target).is_err() {
                let mut file = NamedTempFile::new_in(&parent)?;
                std::io::copy(&mut File::open(&source)?, file.as_file_mut())?;
                file.as_file().sync_all()?;
                file.persist_noclobber(target)?;
            }
        }
        sync_pack_directory(to, &parent, true)?;
    }
    let mut file = NamedTempFile::new_in(to)?;
    std::io::copy(&mut File::open(from)?, file.as_file_mut())?;
    file.as_file().sync_all()?;
    file.persist(destination)?;
    forget(to);
    collect_after_publish(to, &Locations::default());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(name: &str, vertices: usize, marker: f32) -> Document {
        let mut positions = vec![[marker, 0., 0.]; vertices];
        positions[1] = [marker, 1., 0.];
        positions[2] = [marker, 0., 1.];
        Document {
            meshes: vec![Object {
                name: name.into(),
                geometry: Geometry { positions, indices: vec![[0, 1, 2]] }.into(),
                ..Default::default()
            }],
            revision: 7,
            ..Default::default()
        }
    }

    fn publish(directory: &Path, doc: Document) -> Result<()> {
        let _lock = crate::writer_lock(directory)?;
        let state = match load(directory)? {
            Head::Editable(editable) => editable,
            Head::Header(..) | Head::Pinned(_) => unreachable!(),
        };
        let editable = Editable {
            info: Some(Info { root: crate::graph::session(&doc)?.root(), entities: doc.meshes.len() }),
            locations: state.locations,
            doc: Arc::new(doc),
        };
        stage_head(directory, &editable)?.publish(directory, editable)
    }

    #[test]
    fn detects_foreign_head_with_same_size_and_mtime() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let foreign = tempfile::tempdir()?;
        publish(dir.path(), document("Left", 3, 0.))?;
        publish(foreign.path(), document("Next", 3, 0.))?;
        let head = dir.path().join("scene.bin");
        let before = head.metadata()?;
        let mut replacement = NamedTempFile::new_in(dir.path())?;
        replacement.write_all(&fs::read(foreign.path().join("scene.bin"))?)?;
        assert_eq!(replacement.as_file().metadata()?.len(), before.len());
        replacement.as_file().set_modified(before.modified()?)?;
        replacement.persist(head)?;
        let reply = crate::execute(dir.path(), "object.get", &json!({"object":"Next"}))?;
        assert_eq!(reply["name"], "Next");
        assert_eq!(reply["revision"], 7);
        Ok(())
    }

    #[test]
    fn reload_round_trips_inline_and_packed_geometry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut doc = document("Big", 25_000, 0.25);
        doc.meshes.extend(document("Small", 3, -0.5).meshes);
        doc.studio = json!({"active":"Small","scene":{"camera":null}}).into();
        doc.absorb_bulk(&mut json!({"__bulk_groups": {"Big": vec![1; 2000]}}));
        let expected = postcard::to_allocvec(&doc)?;
        let expected_studio = Arc::clone(&doc.studio);
        let expected_bulk = Arc::clone(&doc.bulk);
        publish(dir.path(), doc)?;
        assert_eq!(packs(dir.path())?.len(), 1);
        let _lock = crate::writer_lock(dir.path())?;
        forget(dir.path());
        let Head::Editable(reloaded) = load(dir.path())? else { unreachable!() };
        assert_eq!(postcard::to_allocvec(reloaded.doc.as_ref())?, expected);
        assert_eq!(reloaded.doc.studio, expected_studio);
        assert_eq!(reloaded.doc.bulk.fields(), expected_bulk.fields());
        drop(_lock);
        let pack = packs(dir.path())?;
        crate::execute(dir.path(), "object.transform", &json!({"object":"Big","location":[1,2,3]}))?;
        assert_eq!(packs(dir.path())?, pack);
        assert!(fs::metadata(dir.path().join("scene.bin"))?.len() < 1024);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn collects_only_packs_unreferenced_by_heads_and_snapshots() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let session = dir.path();
        let head = session.join("scene.bin");
        let snapshots = session.join("snapshots");
        fs::create_dir(&snapshots)?;
        publish(session, document("Big", 25_000, 0.))?;
        let pinned = snapshots.join("keep.bin");
        fs::copy(&head, &pinned)?;
        let keep = *references(&pinned)?.iter().next().unwrap();
        publish(session, document("Big", 25_000, 1.))?;
        let discard = *references(&head)?.iter().next().unwrap();
        publish(session, document("Big", 25_000, 2.))?;
        assert!(pack_path(session, keep).is_file());
        assert!(pack_path(session, discard).exists());
        let trigger = || -> Result<()> {
            // A crash can leave an unreferenced pack behind. The collector
            // only needs its size because no committed head points to it.
            File::create(pack_path(session, id()?))?.set_len(GC_MIN_BYTES + 1)?;
            let mut staged = crate::open(session)?;
            staged.run("object.transform", &json!({"object":"Big","location":[1,2,3]}))?;
            staged.commit()
        };
        trigger()?;
        assert!(pack_path(session, keep).is_file());
        assert!(!pack_path(session, discard).exists());
        let other = tempfile::tempdir()?;
        crate::fork_snapshot(&pinned, other.path())?;
        assert!(pack_path(other.path(), keep).is_file());
        fs::remove_file(pinned)?;
        trigger()?;
        assert!(!pack_path(session, keep).exists());
        assert!(pack_path(other.path(), keep).is_file());
        Ok(())
    }

    #[test]
    fn staged_revisions_advance_only_after_successful_commands() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let session = dir.path();
        publish(session, document("Part", 3, 0.))?;
        let head = session.join("scene.bin");
        let before = fs::read(&head)?;
        let mut staged = crate::stage(session, None, "object.transform", &json!({
            "object": "Part", "location": [1, 2, 3]
        }))?;
        assert_eq!(staged.reply()["revision"], 8);
        assert!(staged.run("object.transform", &json!({
            "object": "Part", "material": "Missing",
        })).is_err());
        let report = staged.run("session.info", &json!({}))?;
        assert_eq!(report["revision"], 8);
        assert_eq!(fs::read(&head)?, before);
        let report = staged.run("object.transform", &json!({"object": "Part", "scale": [2, 2, 2]}))?;
        assert_eq!(report["revision"], 9);
        staged.commit()?;
        let report = crate::execute(session, "object.get", &json!({"object": "Part"}))?;
        assert_eq!(report["revision"], 9);
        assert_eq!(report["transform"]["location"], json!([1., 2., 3.]));
        assert_eq!(report["transform"]["scale"], json!([2., 2., 2.]));
        Ok(())
    }

    #[test]
    fn upgrades_bans3_on_dirty_commit_without_changing_geometry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let doc = document("Big", 25_000, 0.);
        let geometry = postcard::to_allocvec(&doc.meshes[0].geometry)?;
        let bytes = postcard::to_extend(&(&doc, r#"{"objects":[]}"#), b"BANS3".to_vec())?;
        fs::write(dir.path().join("scene.bin"), &bytes)?;
        let info = crate::execute(dir.path(), "session.info", &json!({}))?;
        assert_eq!(info["revision"], 7);
        assert_eq!(fs::read(dir.path().join("scene.bin"))?, bytes);
        let info = crate::execute(dir.path(), "object.transform", &json!({"object":"Big","location":[1,2,3]}))?;
        assert_eq!(info["revision"], 8);
        assert!(fs::read(dir.path().join("scene.bin"))?.starts_with(MAGIC));
        assert_eq!(packs(dir.path())?.len(), 1);
        let _lock = crate::writer_lock(dir.path())?;
        forget(dir.path());
        let Head::Editable(reloaded) = load(dir.path())? else { unreachable!() };
        assert_eq!(postcard::to_allocvec(&reloaded.doc.meshes[0].geometry)?, geometry);
        assert_eq!(reloaded.doc.studio.as_ref(), &json!({"objects":[]}));
        Ok(())
    }
}
