use crate::{
    wire::{self, Codec, Entry},
    *,
};
use rayon::prelude::*;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, OnceLock},
};
use self::index::Slabs;

pub(crate) mod index;

const BATCH_ROWS: usize = 512;
const MESH_BATCH: usize = 128;
const INLINE_BYTES: usize = 32;
type Pending = HashMap<H, SlabRef>;
type RecentMesh = [Option<SlabRef>; 7];

/// Bulk record slabs share their allocation with neighboring records. Edits
/// still pin individual large streams and copy only the affected index paths.
#[derive(Clone)]
pub(crate) enum SlabRef {
    Shared(Arc<Slab>),
    Packed(Arc<Vec<Slab>>, usize),
}

impl std::ops::Deref for SlabRef {
    type Target = Slab;

    fn deref(&self) -> &Slab {
        match self {
            Self::Shared(slab) => slab,
            Self::Packed(slabs, index) => &slabs[*index],
        }
    }
}

impl std::fmt::Debug for SlabRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

impl SlabRef {
    fn pin(&self) -> Arc<Slab> {
        match self {
            Self::Shared(slab) => Arc::clone(slab),
            Self::Packed(..) => {
                let Payload::RecordBytes(bytes, start, len) = &self.bytes else { unreachable!() };
                Arc::new(Slab {
                    entry: self.entry,
                    bytes: Payload::RecordBytes(Arc::clone(bytes), *start, *len),
                    summary: self.summary.clone(),
                    tree: OnceLock::new(),
                })
            }
        }
    }
}

struct RecordBatch {
    entries: Vec<Entry>,
    bytes: Vec<u8>,
}

impl RecordBatch {
    fn new<R>(len: usize) -> Self {
        Self { entries: Vec::with_capacity(len), bytes: Vec::with_capacity(len * size_of::<R>()) }
    }

    fn push(&mut self, kind: u16, record: &impl Codec) -> Result<H, Error> {
        let start = self.bytes.len();
        record.put(&mut self.bytes);
        let bytes = &self.bytes[start..];
        let len = bytes.len() as u64;
        let hash = wire::slab_hash(kind, 1, 1, len, bytes);
        let entry = Entry { hash, kind, format: 1, stride: 1, count: len, byte_len: len };
        entry.check()?;
        self.entries.push(entry);
        Ok(hash)
    }

    fn finish(mut self) -> impl Iterator<Item = SlabRef> {
        if self.entries.len() == 1 {
            let entry = self.entries.pop().unwrap();
            let slab = Slab {
                entry,
                bytes: Payload::Bytes(self.bytes),
                summary: OnceLock::new(),
                tree: OnceLock::new(),
            };
            return rayon::iter::Either::Left(std::iter::once(SlabRef::Shared(Arc::new(slab))));
        }
        let bytes = Arc::new(self.bytes);
        let mut start = 0;
        let slabs = Arc::new(self.entries.into_iter().map(|entry| {
            let len = entry.byte_len as usize;
            let slab = Slab {
                entry,
                bytes: Payload::RecordBytes(Arc::clone(&bytes), start, len),
                summary: OnceLock::new(),
                tree: OnceLock::new(),
            };
            start += len;
            slab
        }).collect::<Vec<_>>());
        rayon::iter::Either::Right((0..slabs.len()).map(move |index| SlabRef::Packed(Arc::clone(&slabs), index)))
    }
}

#[derive(Debug)]
pub struct Slab {
    pub entry: Entry,
    bytes: Payload,
    summary: OnceLock<u32>,
    tree: OnceLock<Arc<paged::HashTree>>,
}

// Keep the original allocation (including its alignment and destructor) when
// taking ownership of a numeric mesh stream. Only expose a shared byte view.
#[derive(Debug)]
enum Payload {
    Bytes(Vec<u8>),
    InlineBytes([u8; INLINE_BYTES], u8),
    RecordBytes(Arc<Vec<u8>>, usize, usize),
    MeshBytes(MeshArray<u8>),
    MeshWords(MeshArray<u32>),
    Indices(MeshArray<[u32; 3]>),
    Float2(MeshArray<[f32; 2]>),
    Float3(MeshArray<[f32; 3]>),
    FloatPages(paged::FloatPages),
}
impl Payload {
    fn bytes(&self) -> &[u8] {
        let (ptr, len) = match self {
            Self::Bytes(b) => return b,
            Self::InlineBytes(b, len) => return &b[..usize::from(*len)],
            Self::RecordBytes(b, start, len) => return &b[*start..*start + *len],
            Self::MeshBytes(v) => return v,
            Self::MeshWords(v) => (v.as_ptr().cast::<u8>(), size_of_val(v.as_slice())),
            Self::Indices(v) => (v.as_ptr().cast::<u8>(), size_of_val(v.as_slice())),
            Self::Float2(v) => (v.as_ptr().cast::<u8>(), size_of_val(v.as_slice())),
            Self::Float3(v) => (v.as_ptr().cast::<u8>(), size_of_val(v.as_slice())),
            Self::FloatPages(v) => return v.bytes(),
        };
        // SAFETY: These numeric elements and arrays contain no padding. The
        // initialized range is borrowed for the lifetime of its owner.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }

    fn canonicalize(&mut self) -> Option<u32> {
        fn floats(values: &mut [f32]) -> u32 {
            let mut invalid = false;
            for f in values {
                invalid |= !f.is_finite();
                // BSG1 has only one encoding for zero.
                let bits = if *f == 0. { 0 } else { f.to_bits() };
                *f = f32::from_bits(bits.to_le());
            }
            u32::from(invalid)
        }
        fn mesh_floats<const N: usize>(values: &mut MeshArray<[f32; N]>) -> u32 {
            fn scan(values: &[f32]) -> (bool, bool) {
                values.iter().fold((false, false), |(negative_zero, nonfinite), &v| {
                    (negative_zero | (v.to_bits() == 0x8000_0000), nonfinite | !v.is_finite())
                })
            }
            if cfg!(target_endian = "little") {
                if let Some(unique) = values.unique_mut() {
                    let mut invalid = false;
                    // Keep a block hot if it needs a second pass to normalize zero.
                    for block in unique.as_flattened_mut().chunks_mut(4096) {
                        let (negative_zero, nonfinite) = scan(block);
                        invalid |= nonfinite;
                        if negative_zero {
                            for f in block { if *f == 0. { *f = 0.; } }
                        }
                    }
                    return u32::from(invalid);
                }
                let (negative_zero, nonfinite) = scan(values.as_flattened());
                if !negative_zero { return u32::from(nonfinite); }
            }
            floats(values.as_flattened_mut())
        }

        match self {
            Self::Float2(v) => return Some(mesh_floats(v)),
            Self::Float3(v) => return Some(mesh_floats(v)),
            Self::MeshWords(v) if cfg!(target_endian = "big") => {
                for n in v { *n = n.to_le(); }
            }
            Self::Indices(v) if cfg!(target_endian = "big") => {
                for n in v.as_flattened_mut() { *n = n.to_le(); }
            }
            _ => {}
        }
        None
    }
}
impl Slab {
    pub fn bytes(&self) -> &[u8] {
        self.bytes.bytes()
    }

    fn canonicalize(&mut self) {
        if let Some(summary) = self.bytes.canonicalize() {
            // Identical to the validator's float summary after zero canonicalization.
            self.summary = OnceLock::from(summary);
        }
    }

    fn prepare(&mut self, prehashed: Option<H>) {
        self.canonicalize();
        self.hash(prehashed);
    }

    fn hash(&mut self, prehashed: Option<H>) {
        self.entry.hash = prehashed.unwrap_or_else(|| {
            let e = self.entry;
            if matches!(self.bytes, Payload::Float3(_)) && e.byte_len >= paged::HASH_TREE_MIN as u64 {
                self.tree.get_or_init(|| paged::HashTree::dense(e, self.bytes())).root()
            } else {
                wire::slab_hash(e.kind, e.format, e.stride, e.count, self.bytes())
            }
        });
    }

    /// Read a slab range without materializing any other sparse page.
    pub fn read_at(&self, offset: usize, out: &mut [u8]) -> Option<()> {
        let end = offset.checked_add(out.len()).filter(|&end| end as u64 <= self.entry.byte_len)?;
        if let Payload::FloatPages(pages) = &self.bytes {
            pages.read_at(offset, out);
        } else {
            out.copy_from_slice(&self.bytes()[offset..end]);
        }
        Some(())
    }

    /// Supply complete 4 KiB pages that differ from a shared immutable base.
    /// `None` requires a full-column fetch. A false visitor stops iteration.
    pub fn visit_column_pages(&self, old: &Slab, mut visit: impl FnMut(usize, &[u8]) -> bool) -> Option<bool> {
        if self.entry.hash == old.entry.hash { return Some(true); }
        match (&self.bytes, &old.bytes) {
            (Payload::FloatPages(pages), _) => pages.visit_changes(old, visit),
            (_, Payload::FloatPages(pages)) => pages.visit_changes(self, |offset, bytes| {
                visit(offset, &self.bytes()[offset..offset + bytes.len()])
            }),
            _ => None,
        }
    }

    pub(crate) fn summary(&self, measure: impl FnOnce(&[u8]) -> u32) -> u32 {
        // Each raw format has one payload summary. Role-specific limits
        // (for example, vertex count) still have to be checked per reference.
        *self.summary.get_or_init(|| measure(self.bytes()))
    }
}

/// Persistent CAS. Editing the index copies index paths, not slab payloads.
#[derive(Clone, Default, Debug)]
pub struct Resources {
    pub(crate) slabs: Slabs,
    pending: Option<Pending>,
    prior: Option<Slabs>,
    meshes: Directory,
    materials: Directory,
    assets: Directory,
}

/// Shareable streams of a mesh, independent of its material slots.
#[derive(Clone, Debug)]
pub struct PreparedMesh {
    streams: Resources,
    record: MeshRecord,
}

impl PreparedMesh {
    /// Encode and hash immutable streams once. Any scene using the streams
    /// still validates their format, counts and all contextual references.
    pub fn new(mesh: Mesh) -> Result<Self, Error> {
        let mut streams = Resources::default();
        let record = streams.mesh_streams(mesh, crate::PARALLEL_BYTES, None, None)?;
        Ok(Self { streams, record })
    }

    /// Install a prepared mesh in a scene being finalized for `Scene::build`.
    pub fn insert(&self, scene: &mut Scene, id: Id, slots: Vec<Id>) -> Result<(), Error> {
        let mut record = self.record.clone();
        record.slots = scene.resources.raw(1, slots.into_flattened())?;
        scene.resources.import(&self.streams);
        let hash = scene.resources.record(4, &record)?;
        scene.resources.meshes.insert(id, hash);
        scene.meshes.remove(&id);
        Ok(())
    }
}

/// Encoded graph and immutable resources shared by material assignments.
#[derive(Clone, Debug)]
pub struct PreparedMaterial {
    resources: Resources,
    hash: H,
}

impl PreparedMaterial {
    pub fn new(graph: &MaterialGraph, mut resources: Resources, assets: AssetIndex) -> Result<Self, Error> {
        let hash = resources.material(graph)?;
        resources.index_assets(assets)?;
        Ok(Self { resources, hash })
    }

    /// Install the material in a scene being finalized for `Scene::build`.
    pub fn insert(&self, scene: &mut Scene, id: Id) -> Result<(), Error> {
        scene.resources.import(&self.resources);
        for (&id, &hash) in &self.resources.assets {
            scene.resources.index_asset(id, hash)?;
        }
        scene.resources.materials.insert(id, self.hash);
        scene.materials.remove(&id);
        Ok(())
    }
}

impl Resources {
    /// Candidate allocations for rebuilding an existing scene. Only an exact
    /// content hash hit can enter the new graph; old entries are neither
    /// addressable nor counted against the new snapshot's limits.
    pub fn reusing(source: &Snapshot) -> Self {
        Self { prior: Some(source.slabs.slabs.clone()), ..Default::default() }
    }

    /// Borrow an interned stream without consuming the scene to build a snapshot.
    pub fn bytes(&self, hash: H) -> Option<&[u8]> {
        self.slabs.get(&hash).map(|s| s.bytes())
    }

    /// Merge all interned slabs from `other` into `self`.
    pub fn extend_from(&mut self, other: Resources) {
        for (h, slab) in other.slabs.into_items() {
            self.slabs.or_insert_with(h, || slab);
        }
    }

    fn add(&mut self, kind: u16, format: u16, stride: u32, bytes: Vec<u8>) -> Result<H, Error> {
        self.add_contiguous(kind, format, stride, bytes, wire::update_bytes)
    }

    fn add_contiguous(
        &mut self, kind: u16, format: u16, stride: u32, bytes: Vec<u8>,
        digest: impl FnOnce(&mut blake3::Hasher, &[u8]),
    ) -> Result<H, Error> {
        self.intern(Self::contiguous(kind, format, stride, Payload::Bytes(bytes), digest))
    }

    fn contiguous(
        kind: u16, format: u16, stride: u32, bytes: Payload,
        digest: impl FnOnce(&mut blake3::Hasher, &[u8]),
    ) -> Slab {
        let byte_len = bytes.bytes().len() as u64;
        let count = byte_len / u64::from(stride);
        let mut hash = wire::slab_hasher(kind, format, stride, count, byte_len);
        digest(&mut hash, bytes.bytes());
        Slab {
            entry: Entry {
                hash: hash.finalize().into(), kind, format, stride, count, byte_len,
            },
            bytes,
            summary: OnceLock::new(),
            tree: OnceLock::new(),
        }
    }

    fn intern(&mut self, slab: Slab) -> Result<H, Error> {
        slab.entry.check()?;
        let hash = slab.entry.hash;
        let prior = &self.prior;
        let reuse = || prior.as_ref().and_then(|map| map.get(&hash)).cloned()
            .unwrap_or_else(|| SlabRef::Shared(Arc::new(slab)));
        if let Some(pending) = &mut self.pending {
            pending.entry(hash).or_insert_with(reuse);
        } else {
            self.slabs.or_insert_with(hash, reuse);
        }
        Ok(hash)
    }

    fn intern_packed(&mut self, slab: SlabRef) -> H {
        let hash = slab.entry.hash;
        let prior = &self.prior;
        let reuse = || prior.as_ref().and_then(|map| map.get(&hash)).cloned().unwrap_or(slab);
        if let Some(pending) = &mut self.pending {
            pending.entry(hash).or_insert_with(reuse);
        } else {
            self.slabs.or_insert_with(hash, reuse);
        }
        hash
    }

    fn replace_float_rows(&mut self, base: H, rows: &[(usize, [f32; 3])]) -> Result<H, Error> {
        if rows.is_empty() { return Ok(base); }
        let previous = self.slabs.get(&base).ok_or(Error::Reference)?;
        let entry = previous.entry;
        require(entry.kind == 13 && entry.format == 7 && entry.stride == 12, "float patch stream")?;
        if entry.byte_len >= paged::HASH_TREE_MIN as u64 {
            let SlabRef::Shared(previous) = previous else { unreachable!("float streams are not record slabs") };
            return self.intern(paged::FloatPages::patch(previous, rows)?);
        }
        let mut bytes = previous.bytes().to_vec();
        for &(row, values) in rows {
            let dst = bytes.as_chunks_mut::<12>().0.get_mut(row).ok_or(Error::Size)?;
            require(values.iter().all(|v| v.is_finite()), "float patch row")?;
            for (word, value) in dst.as_chunks_mut::<4>().0.iter_mut().zip(values) {
                *word = if value == 0. { 0f32 } else { value }.to_le_bytes();
            }
        }
        self.add(13, 7, 12, bytes)
    }

    /// Share an immutable validated stream with a rebuilt scene.
    pub fn share(&mut self, source: &Snapshot, hash: H) -> Result<(), Error> {
        let slab = source.slabs.slabs.get(&hash).ok_or(Error::Reference)?;
        self.slabs.or_insert_with(hash, || slab.clone());
        Ok(())
    }
    fn import(&mut self, other: &Self) {
        for (&hash, slab) in other.slabs.iter() {
            self.slabs.or_insert_with(hash, || slab.clone());
        }
    }

    fn index_asset(&mut self, id: Id, hash: H) -> Result<(), Error> {
        match self.assets.entry(id) {
            std::collections::btree_map::Entry::Occupied(e) => require(*e.get() == hash, "asset ID collision"),
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(hash);
                Ok(())
            }
        }
    }

    fn index_assets(&mut self, assets: AssetIndex) -> Result<(), Error> {
        for (id, data) in assets.0 {
            let hash = self.intern(Self::contiguous(13, 1, 1, Payload::MeshBytes(data), wire::update_bytes))?;
            self.index_asset(id, hash)?;
        }
        Ok(())
    }

    pub fn raw(&mut self, format: u16, bytes: Vec<u8>) -> Result<H, Error> {
        let stride = wire::RAW_STRIDES
            .get(
                usize::from(format)
                    .checked_sub(1)
                    .ok_or(Error::Invalid("format"))?,
            )
            .ok_or(Error::Invalid("format"))?;
        self.add(13, format, *stride, bytes)
    }
    fn record(&mut self, kind: u16, record: &impl Codec) -> Result<H, Error> {
        self.intern(Self::record_slab(kind, record))
    }
    fn record_slab(kind: u16, record: &impl Codec) -> Slab {
        let mut bytes = Vec::with_capacity(size_of_val(record));
        record.put(&mut bytes);
        Self::contiguous(kind, 1, 1, Payload::Bytes(bytes), wire::update_bytes)
    }
    pub fn string(&mut self, s: &str) -> Result<H, Error> {
        let len = u32::try_from(s.len()).map_err(|_| Error::Size)?;
        let header = [1u32.to_le_bytes(), len.to_le_bytes()];
        let size = header.as_flattened().len().checked_add(s.len()).ok_or(Error::Size)?;
        let bytes = if size <= INLINE_BYTES {
            let mut bytes = [0; INLINE_BYTES];
            bytes[..8].copy_from_slice(header.as_flattened());
            bytes[8..size].copy_from_slice(s.as_bytes());
            Payload::InlineBytes(bytes, size as u8)
        } else {
            let mut bytes = Vec::with_capacity(size);
            bytes.extend_from_slice(header.as_flattened());
            bytes.extend_from_slice(s.as_bytes());
            Payload::Bytes(bytes)
        };
        self.intern(Self::contiguous(14, 1, 1, bytes, wire::update_bytes))
    }
    pub fn motion(&mut self, m: &Motion) -> Result<H, Error> {
        self.record(12, m)
    }
    pub fn attributes(&mut self, attrs: &mut [Attribute]) -> Result<H, Error> {
        attrs.sort_by_key(|a| a.name);
        self.add(5, 1, 80, pack(attrs))
    }
    pub fn material(&mut self, m: &MaterialGraph) -> Result<H, Error> {
        let (graph, strings) = m.encode()?;
        self.add(14, 1, 1, strings)?;
        self.add(6, 1, 1, graph)
    }
    /// Register one validated shader graph for several distinct material IDs.
    pub fn stage_material_aliases(
        &mut self,
        ids: &[Id],
        graph: &MaterialGraph,
    ) -> Result<(), Error> {
        let hash = self.material(graph)?;
        self.materials.extend(ids.iter().map(|&id| (id, hash)));
        Ok(())
    }

    fn directory(&mut self, entries: &Directory) -> Result<H, Error> {
        let mut b = Vec::with_capacity(entries.len() * 48);
        for (id, h) in entries {
            id.put(&mut b);
            h.put(&mut b)
        }
        self.add(2, 1, 48, b)
    }
    /// Intern geometry once so other IDs with the same validated contents can
    /// use the resulting record without encoding and hashing its streams again.
    pub fn stage_mesh(&mut self, id: Id, mesh: Mesh) -> Result<H, Error> {
        let (hash, _) = self.mesh_with_hashes(mesh, crate::PARALLEL_BYTES, None, None)?;
        self.meshes.insert(id, hash);
        Ok(hash)
    }

    /// Point another ID at an already staged geometry record.
    pub fn assign_mesh(&mut self, id: Id, hash: H) {
        self.meshes.insert(id, hash);
    }

    fn mesh_with_hashes(
        &mut self, mesh: Mesh, threshold: usize, prehashed: Option<(H, H)>,
        recent: Option<&mut RecentMesh>,
    ) -> Result<(H, MeshRecord), Error> {
        let record = self.mesh_record(mesh, threshold, prehashed, recent)?;
        Ok((self.record(4, &record)?, record))
    }

    fn mesh_record(
        &mut self, mut mesh: Mesh, threshold: usize, prehashed: Option<(H, H)>,
        mut recent: Option<&mut RecentMesh>,
    ) -> Result<MeshRecord, Error> {
        let slots = std::mem::take(&mut mesh.slots);
        let mut record = self.mesh_streams(mesh, threshold, prehashed, recent.as_deref_mut())?;
        record.slots = self.intern_stream(1, Payload::Bytes(slots.into_flattened()), recent.map(|r| &mut r[6]))?;
        Ok(record)
    }

    fn intern_stream(&mut self, format: u16, bytes: Payload, recent: Option<&mut Option<SlabRef>>) -> Result<H, Error> {
        self.intern_mesh_slab(Self::stream_slab(format, bytes), recent)
    }

    fn stream_slab(format: u16, bytes: Payload) -> Slab {
        let stride = wire::RAW_STRIDES[usize::from(format) - 1];
        let byte_len = bytes.bytes().len() as u64;
        Slab {
            entry: Entry {
                hash: NULL, kind: 13, format, stride, count: byte_len / u64::from(stride), byte_len,
            },
            bytes,
            summary: OnceLock::new(),
            tree: OnceLock::new(),
        }
    }

    fn intern_mesh_slab(&mut self, mut slab: Slab, recent: Option<&mut Option<SlabRef>>) -> Result<H, Error> {
        slab.canonicalize();
        // Nearby meshes often have identical small topology and slot streams.
        // Compare canonical bytes before hashing, but never rescan a big column.
        if let Some(recent) = recent.filter(|_| slab.entry.byte_len <= 512) {
            if let Some(old) = recent.as_ref()
                && old.bytes() == slab.bytes() {
                return Ok(old.entry.hash);
            }
            slab.hash(None);
            let hash = self.intern(slab)?;
            *recent = self.pending.as_ref().unwrap().get(&hash).cloned();
            return Ok(hash);
        }
        slab.hash(None);
        self.intern(slab)
    }

    fn mesh_streams(
        &mut self, mesh: Mesh, threshold: usize, prehashed: Option<(H, H)>,
        recent: Option<&mut RecentMesh>,
    ) -> Result<MeshRecord, Error> {
        let vertices = mesh.positions.len().try_into().map_err(|_| Error::Size)?;
        let triangles = mesh.indices.len().try_into().map_err(|_| Error::Size)?;
        let mut streams = [
            (7, Payload::Float3(mesh.positions)),
            (9, Payload::Indices(mesh.indices)),
            (7, Payload::Float3(mesh.normals)),
            (6, Payload::Float2(mesh.uv)),
            (3, Payload::MeshWords(mesh.tri_material)),
            (1, Payload::MeshBytes(mesh.tri_flags)),
        ]
        .map(|(format, bytes)| Self::stream_slab(format, bytes));
        let mut hashes = [NULL; 6];
        if let Some(recent) = recent {
            for (i, slab) in streams.into_iter().enumerate() {
                if !matches!(i, 2 | 3) || slab.entry.byte_len != 0 {
                    hashes[i] = self.intern_mesh_slab(slab, Some(&mut recent[i]))?;
                }
            }
        } else {
            let large = streams.iter().filter(|s| s.bytes().len() >= threshold).count();
            let fixed = [prehashed.map(|p| p.0), prehashed.map(|p| p.1), None, None, None, None];
            let work = |(index, slab): (usize, &mut Slab)| slab.prepare(fixed[index]);
            if large >= 2 {
                streams.par_iter_mut().enumerate().for_each(work);
            } else {
                streams.iter_mut().enumerate().for_each(work);
            }
            for (i, slab) in streams.into_iter().enumerate() {
                if !matches!(i, 2 | 3) || slab.entry.byte_len != 0 {
                    hashes[i] = self.intern(slab)?;
                }
            }
        }
        let [positions, indices, normals, uv, tri_material, tri_flags] = hashes;
        let mut attrs = mesh.attrs;
        let record = MeshRecord {
            subtype: 1,
            flags: mesh.corner_normals.into(),
            vertices,
            triangles,
            positions,
            indices,
            normals,
            uv,
            tri_material,
            tri_flags,
            attrs: if attrs.is_empty() { NULL } else { self.attributes(&mut attrs)? },
            slots: NULL,
            author_topology: mesh.author_topology,
            deform: mesh.deform,
        };
        Ok(record)
    }
    fn get(&self, h: H) -> &[u8] {
        self.slabs.get(&h).expect("validated slab reference").bytes()
    }
}

fn pack<T: Codec>(values: &[T]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(size_of_val(values));
    for v in values {
        v.put(&mut bytes)
    }
    bytes
}

/// Topology-preserving deformation patch for an existing mesh in `base`.
/// Reuses `indices`, `uv`, `tri_material`, `tri_flags`, `slots`, and (unless
/// overridden) `attrs` slabs directly from the base snapshot without cloning,
/// canonicalizing, or re-hashing unchanged topology streams.
pub struct MeshDeformPatch {
    pub id: Id,
    pub positions: MeshArray<[f32; 3]>,
    /// Optional pre-canonicalized BLAKE3 slab hash of `positions` (avoids hashing
    /// the position buffer twice when callers already needed it for `BAATTR02`).
    pub positions_hash: Option<H>,
    pub normals: Vec<[f32; 3]>,
    pub corner_normals: bool,
    pub attrs: Option<Vec<Attribute>>,
}

/// Canonical float3 replacements in an existing mesh. Topology and bindings stay unchanged.
pub struct MeshRowsPatch {
    pub id: Id,
    pub positions: Vec<(usize, [f32; 3])>,
    pub normals: Vec<(usize, [f32; 3])>,
}

/// Incremental delta applied to an already-validated [`Snapshot`].
/// Any unchanged mesh, material, entity page, camera, light or asset reuses its
/// pre-hashed, pre-validated slabs directly from the base snapshot.
#[derive(Default)]
pub struct SnapshotPatch {
    pub document_id: Option<Id>,
    pub scene_id: Option<Id>,
    pub frame: Option<i32>,
    pub subframe: Option<f32>,
    pub fps: Option<[u32; 2]>,
    pub provenance: Option<String>,
    pub entities_put: Vec<Entity>,
    pub entities_remove: Vec<Id>,
    pub meshes_put: Vec<(Id, Mesh)>,
    pub meshes_deform_put: Vec<MeshDeformPatch>,
    pub mesh_rows: Vec<MeshRowsPatch>,
    pub meshes_remove: Vec<Id>,
    pub materials_put: Vec<(Id, MaterialGraph)>,
    pub materials_remove: Vec<Id>,
    pub cameras_put: Vec<(Id, Camera)>,
    pub cameras_remove: Vec<Id>,
    pub lights_replace: Option<BTreeMap<Id, Light>>,
    pub lights_put: Vec<(Id, Light)>,
    pub lights_remove: Vec<Id>,
    pub world: Option<World>,
    pub render: Option<RenderSettings>,
    pub color: Option<ColorConfig>,
    pub assets_put: Vec<(Id, Vec<u8>)>,
    /// Pre-hashed raw assets `(asset_id, slab_hash, bytes)` where `slab_hash` is
    /// already `wire::slab_hash(13, 1, 1, bytes.len() as u64, &bytes)`.
    pub assets_put_prehashed: Vec<(Id, H, Vec<u8>)>,
    pub assets_remove: Vec<Id>,
    /// Extra interned resource slabs referenced by new records in this patch.
    pub resources: Resources,
}

fn decode_directory(mut bytes: &[u8]) -> Result<Directory, Error> {
    let mut out = Directory::new();
    while !bytes.is_empty() {
        let id = Id::read(&mut bytes)?;
        let hash = H::read(&mut bytes)?;
        out.insert(id, hash);
    }
    Ok(out)
}

impl Scene {
    pub fn build(self) -> Result<Snapshot, Error> {
        self.build_with_threshold(crate::PARALLEL_BYTES)
    }

    /// Build reusing stream digests that the caller already computed for unchanged mesh buffers.
    pub fn build_with_mesh_hashes(self, hashes: &BTreeMap<Id, (H, H)>) -> Result<Snapshot, Error> {
        self.build_scene(crate::PARALLEL_BYTES, None, Some(hashes))
    }

    /// Build a snapshot while reusing pre-hashed, pre-validated mesh, material,
    /// and asset slab hashes directly from `base`. Unchanged meshes need not
    /// be present in `self.meshes` if their IDs are in `reused_meshes`.
    pub fn build_incremental(
        mut self,
        base: &Snapshot,
        reused_meshes: &BTreeMap<Id, H>,
        reused_materials: &BTreeMap<Id, H>,
        reused_assets: &BTreeMap<Id, H>,
    ) -> Result<Snapshot, Error> {
        let mut slabs = base.slabs.slabs.clone();
        for (h, slab) in self.resources.slabs.into_items() {
            slabs.or_insert_with(h, || slab);
        }
        self.resources.slabs = slabs;
        for (&id, &h) in reused_meshes {
            self.resources.meshes.entry(id).or_insert(h);
        }
        for (&id, &h) in reused_materials {
            self.resources.materials.entry(id).or_insert(h);
        }
        for (&id, &h) in reused_assets {
            if !self.assets.0.contains_key(&id) {
                self.resources.assets.entry(id).or_insert(h);
            }
        }
        self.build_scene(crate::PARALLEL_BYTES, Some(base), None)
    }

    pub(crate) fn build_with_threshold(self, threshold: usize) -> Result<Snapshot, Error> {
        self.build_scene(threshold, None, None)
    }

    fn build_scene(self, threshold: usize, base: Option<&Snapshot>, prehashed: Option<&BTreeMap<Id, (H, H)>>) -> Result<Snapshot, Error> {
        let mut r = self.resources;
        let mesh_chunk = if self.meshes.len() >= 2 * MESH_BATCH {
            Some(MESH_BATCH)
        } else if self.meshes.values().filter(|mesh| {
            size_of_val(mesh.positions.as_slice()) >= threshold
                || size_of_val(mesh.indices.as_slice()) >= threshold
        }).take(2).count() == 2 {
            Some(1)
        } else {
            None
        };
        let batch = base.is_none() && (self.entities.len() >= BATCH_ROWS
            || mesh_chunk.is_some() || r.slabs.len() >= BATCH_ROWS);
        if batch {
            let mut pending = Pending::with_capacity(
                r.slabs.len() + self.entities.len() + 2 * self.meshes.len(),
            );
            pending.extend(std::mem::take(&mut r.slabs).into_items());
            r.pending = Some(pending);
        }
        let mut groups: [Vec<u8>; 256] = std::array::from_fn(|_| Vec::new());
        let mut row = |id: Id, hash: H| {
            let page = &mut groups[usize::from(id[0])];
            id.put(page);
            hash.put(page);
        };
        if self.entities.len() >= BATCH_ROWS {
            let entities: Vec<_> = self.entities.into_iter().collect();
            let batches = entities.par_chunks(64).map(|chunk| {
                let mut records = RecordBatch::new::<Entity>(chunk.len());
                for (_, entity) in chunk { records.push(3, entity)?; }
                Ok::<_, Error>(records)
            }).collect::<Vec<_>>();
            let mut entities = entities.into_iter();
            for records in batches {
                for slab in records?.finish() {
                    let (id, _) = entities.next().expect("one record per entity");
                    row(id, r.intern_packed(slab));
                }
            }
        } else {
            for (id, e) in self.entities { row(id, r.record(3, &e)?); }
        }
        let mut pages = [NULL; 256];
        for (hash, page) in pages.iter_mut().zip(groups) {
            if !page.is_empty() { *hash = r.add(2, 1, 48, page)?; }
        }
        let mut geometry = std::mem::take(&mut r.meshes);
        let prior = &r.prior;
        let mut geometry_bytes = Vec::with_capacity((self.meshes.len() + geometry.len()) * 48);
        if let Some(chunk) = mesh_chunk.filter(|_| batch) {
            let meshes: Vec<_> = self.meshes.into_iter().collect();
            let batches = meshes.into_par_iter().chunks(chunk)
                .map(|chunk| {
                    let mut local = Resources {
                        prior: prior.clone(), pending: Some(Pending::with_capacity(chunk.len() * 2)),
                        ..Resources::default()
                    };
                    let mut recent = std::array::from_fn(|_| None);
                    let reuse = prehashed.is_none() && prior.is_none() && chunk.len() > 1;
                    let mut rows = Vec::with_capacity(chunk.len());
                    let mut records = RecordBatch::new::<MeshRecord>(chunk.len());
                    let mut previous = None;
                    for (id, mesh) in chunk {
                        let hashes = prehashed.and_then(|hashes| hashes.get(&id).copied());
                        let scratch = if reuse { Some(&mut recent) } else { None };
                        let record = local.mesh_record(mesh, threshold, hashes, scratch)?;
                        let hash = match &previous {
                            Some((last, hash)) if *last == record => *hash,
                            _ => {
                                let hash = records.push(4, &record)?;
                                previous = Some((record, hash));
                                hash
                            }
                        };
                        rows.push((id, hash));
                    }
                    for slab in records.finish() { local.intern_packed(slab); }
                    Ok::<_, Error>((rows, local.pending.take().unwrap()))
                }).collect::<Vec<_>>();
            let pending = r.pending.as_mut().unwrap();
            let mut staged = geometry.into_iter().peekable();
            for batch in batches {
                let (rows, slabs) = batch?;
                for (h, slab) in slabs { pending.entry(h).or_insert(slab); }
                for (id, hash) in rows {
                    while let Some((other, h)) = staged.next_if(|(other, _)| *other < id) {
                        other.put(&mut geometry_bytes);
                        h.put(&mut geometry_bytes);
                    }
                    staged.next_if(|(other, _)| *other == id);
                    id.put(&mut geometry_bytes);
                    hash.put(&mut geometry_bytes);
                }
            }
            for (id, hash) in staged {
                id.put(&mut geometry_bytes);
                hash.put(&mut geometry_bytes);
            }
        } else {
            for (id, mesh) in self.meshes {
                let prehashed = prehashed.and_then(|hashes| hashes.get(&id).copied());
                geometry.insert(id, r.mesh_with_hashes(mesh, threshold, prehashed, None)?.0);
            }
            for (id, hash) in geometry {
                id.put(&mut geometry_bytes);
                hash.put(&mut geometry_bytes);
            }
        }
        let mut materials = std::mem::take(&mut r.materials);
        for (id, m) in self.materials {
            materials.insert(id, r.material(&m)?);
        }
        let mut cameras = Directory::new();
        for (id, c) in self.cameras {
            cameras.insert(id, r.record(7, &c)?);
        }
        let mut lights = Directory::new();
        for (id, l) in self.lights {
            lights.insert(id, r.record(8, &l)?);
        }
        r.index_assets(self.assets)?;
        let mut assets = Vec::with_capacity(r.assets.len() * 48);
        for (id, hash) in std::mem::take(&mut r.assets) {
            id.put(&mut assets);
            hash.put(&mut assets);
        }
        let mut provenance = u32::try_from(self.provenance.len())
            .map_err(|_| Error::Size)?
            .encode();
        provenance.extend(self.provenance.as_bytes());
        let root = Root {
            document_id: self.document_id,
            scene_id: self.scene_id,
            frame: self.frame,
            subframe: self.subframe,
            fps_num: self.fps[0],
            fps_den: self.fps[1],
            required: 0,
            pages: r.record(17, &pages)?,
            geometry: r.add(2, 1, 48, geometry_bytes)?,
            materials: r.directory(&materials)?,
            cameras: r.directory(&cameras)?,
            lights: r.directory(&lights)?,
            world: r.record(9, &self.world)?,
            render: r.record(10, &self.render)?,
            color: r.record(16, &self.color)?,
            assets: r.add(11, 1, 1, assets)?,
            provenance: r.add(15, 1, 1, provenance)?,
        };
        let hash = r.record(1, &root)?;
        r.prior = None; // No history chain in a published snapshot.
        if let Some(pending) = r.pending.take() {
            let (live, edges) = validate::reachable_pending(hash, &pending)?;
            let mut payload_bytes = 0;
            let all_live = live.len() == pending.len();
            let mut retained = Vec::with_capacity(live.len());
            for (h, slab) in pending {
                if all_live || live.contains(&h) {
                    payload_bytes += slab.entry.byte_len;
                    retained.push((h, slab));
                }
            }
            r.slabs = Slabs::from_bulk(retained);
            return Ok(Snapshot {
                revision: 0, root: hash, slabs: r, payload_bytes,
                entity_edges: edges.map(Arc::new), entity_pages: OnceLock::new(),
            });
        }
        let mut s = Snapshot {
            revision: 0,
            root: hash,
            slabs: r,
            payload_bytes: 0,
            entity_edges: None,
            entity_pages: OnceLock::new(),
        };
        if let Some(base) = base {
            s.prune_and_validate_incremental(base)?;
        } else {
            s.prune_and_validate()?;
        }
        Ok(s)
    }
}

/// Replacement of the `BAORD001` object-order asset in a flat entity patch.
pub struct OrderSwap {
    pub remove: Option<Id>,
    pub put: Option<(Id, Vec<u8>)>,
}

/// Index updates accompanying a flat entity patch.
struct Indexed {
    names: Resources,
    edges: Arc<validate::EntityEdges>,
    removed_names: std::collections::HashSet<H>,
    order: Option<OrderSwap>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    revision: u64,
    root: H,
    slabs: Resources,
    payload_bytes: u64,
    entity_edges: Option<Arc<validate::EntityEdges>>,
    entity_pages: OnceLock<Arc<[Option<Arc<Slab>>; 256]>>,
}

impl Snapshot {
    /// Read concatenated slabs in descriptor order. Validate the complete
    /// graph, including every content hash, before exposing any typed view.
    pub fn read_payloads(
        descriptor: &[u8],
        mut input: impl std::io::Read,
        len: u64,
    ) -> Result<Self, Error> {
        let (revision, root, entries) = wire::parse(descriptor)?;
        require(
            entries.iter().map(|e| e.byte_len).sum::<u64>() == len,
            "snapshot payload length",
        )?;
        let mut slabs = Resources::default();
        for entry in entries {
            let size = usize::try_from(entry.byte_len).map_err(|_| Error::Size)?;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(size).map_err(|_| Error::Size)?;
            bytes.resize(size, 0);
            input.read_exact(&mut bytes)?;
            slabs.slabs.insert(
                entry.hash,
                SlabRef::Shared(Arc::new(Slab {
                    entry,
                    bytes: Payload::Bytes(bytes),
                    summary: OnceLock::new(),
                    tree: OnceLock::new(),
                })),
            );
        }
        let result = Self {
            revision,
            root,
            slabs,
            payload_bytes: len,
            entity_edges: None,
            entity_pages: OnceLock::new(),
        };
        Validated::new(descriptor, result.slabs().map(Slab::bytes))?;
        Ok(result)
    }

    pub(crate) fn entity_page(&self, page: u8) -> Option<&[u8]> {
        if self.slabs.slabs.len() < BATCH_ROWS {
            let pages = self.bytes(Root::pages_from_bytes(self.bytes(self.root)?)?)?;
            return self.bytes(*pages.as_chunks::<32>().0.get(usize::from(page))?);
        }
        let pages = self.entity_pages.get_or_init(|| {
            let root = self.bytes(self.root).unwrap();
            let pages = self.bytes(Root::pages_from_bytes(root).unwrap()).unwrap();
            let hashes: &[[u8; 32]] = pages.as_chunks().0;
            Arc::new(std::array::from_fn(|i| self.shared_slab(hashes[i])))
        });
        pages[usize::from(page)].as_ref().map(|p| p.bytes())
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn root(&self) -> H {
        self.root
    }
    pub fn descriptor(&self) -> Vec<u8> {
        wire::descriptor(self.revision, self.root, self.slabs().map(|s| s.entry))
    }
    pub fn slabs(&self) -> impl ExactSizeIterator<Item = &Slab> {
        self.slabs.slabs.iter().map(|(_, slab)| &**slab)
    }
    /// Pin an immutable slab for transport, without retaining the graph.
    pub fn shared_slab(&self, hash: H) -> Option<Arc<Slab>> {
        self.slabs.slabs.get(&hash).map(SlabRef::pin)
    }

    /// Own asset bytes alongside a snapshot, sharing existing in-memory slabs.
    pub fn asset_array(&self, id: Id) -> Option<MeshArray<u8>> {
        let hash = lookup(self.bytes(self.root_record().assets)?, id)?;
        let slab = self.slab(hash)?;
        Some(match &slab.bytes {
            Payload::MeshBytes(bytes) => bytes.clone(),
            _ => slab.bytes().to_vec().into(),
        })
    }

    pub fn slab(&self, hash: H) -> Option<&Slab> {
        self.slabs.slabs.get(&hash).map(|slab| &**slab)
    }
    /// Share a typed XYZ slab when its stored bytes are already in host order.
    pub fn shared_float3(&self, hash: H) -> Option<MeshArray<[f32; 3]>> {
        if cfg!(target_endian = "little") && let Payload::Float3(values) = &self.slab(hash)?.bytes {
            return Some(values.clone());
        }
        None
    }
    pub fn dicing_settings(&self) -> Option<DicingSettings> {
        self.bytes(self.render_settings().options)
            .and_then(|bytes| DicingSettings::read(bytes).ok())
    }
    pub fn bytes(&self, hash: H) -> Option<&[u8]> {
        self.slab(hash).map(Slab::bytes)
    }
    pub fn diff<'a>(&'a self, old: &'a Snapshot) -> impl Iterator<Item = H> + 'a {
        self.slabs
            .slabs
            .keys()
            .copied()
            .filter(|h| !old.slabs.slabs.contains_key(h))
    }

    /// Materialize a scene mesh, sharing its numeric allocations when the
    /// snapshot was built in-process. Wire-loaded slabs still decode from LE.
    pub fn mesh_owned(&self, id: Id) -> Result<(MeshRecord, Mesh), Error> {
        fn stream<T: Codec, const STRIDE: usize>(
            snapshot: &Snapshot,
            hash: H,
            share: impl FnOnce(&Payload) -> Option<MeshArray<T>>,
        ) -> Result<MeshArray<T>, Error> {
            if hash == NULL {
                return Ok(MeshArray::default());
            }
            let slab = snapshot.slab(hash).ok_or(Error::Reference)?;
            if cfg!(target_endian = "little")
                && let Some(array) = share(&slab.bytes)
            {
                return Ok(array);
            }
            slab.bytes().as_chunks::<STRIDE>().0.iter().map(|row| T::decode(row)).collect()
        }
        macro_rules! stream {
            ($hash:expr, $stride:expr, $kind:ident) => {
                stream::<_, $stride>(self, $hash, |payload| match payload {
                    Payload::$kind(array) => Some(array.clone()),
                    _ => None,
                })?
            };
        }
        let record = self.mesh(id).ok_or(Error::Reference)?;
        let attrs = if record.attrs == NULL {
            Vec::new()
        } else {
            self.bytes(record.attrs).ok_or(Error::Reference)?
                .as_chunks::<80>().0.iter().map(|row| Attribute::decode(row))
                .collect::<Result<_, _>>()?
        };
        let mesh = Mesh {
            positions: stream!(record.positions, 12, Float3),
            indices: stream!(record.indices, 12, Indices),
            normals: stream!(record.normals, 12, Float3),
            corner_normals: record.flags != 0,
            uv: stream!(record.uv, 8, Float2),
            tri_material: stream!(record.tri_material, 4, MeshWords),
            tri_flags: stream!(record.tri_flags, 1, MeshBytes),
            slots: self.bytes(record.slots).ok_or(Error::Reference)?.as_chunks::<16>().0.to_vec(),
            attrs,
            author_topology: record.author_topology,
            deform: record.deform,
        };
        Ok((record, mesh))
    }

    /// Return the pre-computed `(positions_hash, indices_hash)` for a mesh ID.
    pub fn mesh_stream_hashes(&self, id: Id) -> Option<(H, H)> {
        let m = self.mesh(id)?;
        Some((m.positions, m.indices))
    }

    /// Read the `(Id, H)` directory for geometry, materials, cameras, lights, or assets.
    pub fn directory_hashes(&self, hash: H) -> Result<Directory, Error> {
        if hash == NULL {
            return Ok(Directory::new());
        }
        let slab = self.slab(hash).ok_or(Error::Reference)?;
        decode_directory(slab.bytes())
    }

    /// Replace existing shader graphs without re-checking unrelated meshes and entities.
    pub fn patch_materials(&self, materials: Vec<(Id, MaterialGraph)>) -> Result<Snapshot, Error> {
        if let Some(snapshot) = self.patch_material_graphs(&materials)? {
            return Ok(snapshot);
        }
        self.patch_incremental(SnapshotPatch { materials_put: materials, ..Default::default() })
    }

    fn patch_material_graphs(&self, edits: &[(Id, MaterialGraph)]) -> Result<Option<Self>, Error> {
        use std::collections::HashSet;

        let mut root = self.root_record();
        let old_directory = root.materials;
        let mut directory = decode_directory(self.slabs.get(old_directory))?;
        let mut seen = HashSet::with_capacity(edits.len());
        if edits.iter().any(|(id, _)| !directory.contains_key(id) || !seen.insert(*id)) {
            return Ok(None);
        }
        let mut slabs = self.slabs.clone();
        let strings = |r: &Resources, graph: H| -> Result<H, Error> {
            H::decode(r.get(graph).get(32..64).ok_or(Error::Reference)?)
        };
        let mut old_graphs = HashSet::new();
        let mut new_slabs = HashSet::new();
        let mut entity_edges = self.entity_edges.clone();
        for (id, graph) in edits {
            let old = directory[id];
            let new = slabs.material(graph)?;
            if old == new {
                continue;
            }
            let a = strings(&slabs, old)?;
            let b = strings(&slabs, new)?;
            let old_refs = shader::validate(slabs.get(old), slabs.get(a))?;
            let new_refs = shader::validate(slabs.get(new), slabs.get(b))?;
            // Identical external references inherit the old image/ramp validation.
            // Changed references require checking their roles in the full graph.
            if new_refs != old_refs {
                return Ok(None);
            }
            old_graphs.insert(old);
            new_slabs.extend([new, b]);
            if let Some(edges) = &mut entity_edges {
                Arc::make_mut(edges).fixed_names.insert(b);
            }
            directory.insert(*id, new);
        }
        if old_graphs.is_empty() {
            return self.with_revision(0).map(Some);
        }
        let mut used_graphs: HashSet<_> = directory.values().copied().collect();
        let world = World::decode(slabs.get(root.world))?;
        if world.shader != NULL {
            used_graphs.insert(world.shader);
        }
        for h in decode_directory(slabs.get(root.lights))?.into_values() {
            let light = Light::decode(slabs.get(h))?;
            if light.shader != NULL {
                used_graphs.insert(light.shader);
            }
        }
        let used_strings: HashSet<_> = used_graphs.iter()
            .map(|&h| strings(&slabs, h)).collect::<Result<_, _>>()?;
        let mut retired = HashSet::from([self.root, old_directory]);
        for old in old_graphs {
            if used_graphs.contains(&old) {
                continue;
            }
            retired.insert(old);
            let table = strings(&slabs, old)?;
            if !used_strings.contains(&table) {
                // All non-shader string references use one-string tables.
                // A shared name needs the ordinary cross-reference walk.
                if u32::read(&mut slabs.get(table))? == 1 {
                    return Ok(None);
                }
                retired.insert(table);
                if let Some(edges) = &mut entity_edges {
                    Arc::make_mut(edges).fixed_names.remove(&table);
                }
            }
        }
        root.materials = slabs.directory(&directory)?;
        let root_hash = slabs.record(1, &root)?;
        new_slabs.extend([root_hash, root.materials]);
        let mut payload_bytes = self.payload_bytes;
        for h in retired {
            if !new_slabs.contains(&h)
                && let Some(slab) = slabs.slabs.remove(&h)
            {
                payload_bytes -= slab.entry.byte_len;
            }
        }
        for h in new_slabs {
            if !self.slabs.slabs.contains_key(&h) {
                payload_bytes = payload_bytes.checked_add(slabs.slabs.get(&h).unwrap().entry.byte_len)
                    .ok_or(Error::Size)?;
            }
        }
        require(
            payload_bytes <= wire::MAX_BYTES && slabs.slabs.len() <= wire::MAX_ENTRIES,
            "snapshot size",
        )?;
        Ok(Some(Self {
            revision: 0, root: root_hash, slabs, payload_bytes, entity_edges,
            entity_pages: self.entity_pages.clone(),
        }))
    }

    /// Apply a targeted incremental delta to this already-validated snapshot,
    /// reusing pre-hashed, pre-validated slabs for all untouched records.
    pub fn patch_incremental(&self, mut patch: SnapshotPatch) -> Result<Snapshot, Error> {
        let root = self.root_record();
        if patch.document_id == Some(root.document_id) {
            patch.document_id = None;
        }
        if patch.scene_id == Some(root.scene_id) {
            patch.scene_id = None;
        }
        if patch.fps == Some([root.fps_num, root.fps_den]) {
            patch.fps = None;
        }
        let local_render = patch.render.as_ref().filter(|next| {
            let mut previous = self.render_settings();
            previous.seed = next.seed;
            previous.camera = next.camera;
            &previous == *next && (next.camera == [0; 16] || self.camera(next.camera).is_some())
        });
        if let Some(snapshot) = self.patch_flat_meshes(&patch)? {
            return Ok(snapshot);
        }
        // A time or pose change with identical bindings uses only previously
        // checked edges. Staged resources not referenced by those edges need
        // not be imported or walked.
        let mut cameras = std::collections::HashSet::new();
        let mut lights = std::collections::HashSet::new();
        if patch.entities_remove.is_empty()
            && patch.document_id.is_none_or(|id| id == self.root_record().document_id)
            && patch.scene_id.is_none()
            && patch.fps.is_none()
            && patch.provenance.is_none()
            && patch.meshes_put.is_empty()
            && patch.meshes_deform_put.is_empty()
            && patch.mesh_rows.is_empty()
            && patch.meshes_remove.is_empty()
            && patch.materials_put.is_empty()
            && patch.materials_remove.is_empty()
            && patch.cameras_remove.is_empty()
            && patch.lights_replace.is_none()
            && patch.lights_remove.is_empty()
            && patch.cameras_put.iter().all(|(id, new)| {
                cameras.insert(*id)
                    && self.camera(*id).is_some_and(|old| new.entity == old.entity && new.options == old.options)
            })
            && patch.lights_put.iter().all(|(id, new)| {
                lights.insert(*id) && self.light(*id).is_some_and(|old| {
                    new.entity == old.entity && new.shader == old.shader && new.options == old.options
                })
            })
            && patch.world.is_none()
            && (patch.render.is_none() || local_render.is_some())
            && patch.color.is_none()
            && patch.assets_put.is_empty()
            && patch.assets_put_prehashed.is_empty()
            && patch.assets_remove.is_empty()
            && patch.entities_put.iter().all(|e| {
                self.entity(e.id).is_some_and(|old| same_edges(&old, e))
            })
        {
            let mut seen = std::collections::HashSet::with_capacity(patch.entities_put.len());
            if patch.entities_put.iter().all(|e| seen.insert(e.id)) {
                let ops: Vec<_> = patch.entities_put.into_iter()
                    .map(|entity| SceneOp::Put(Box::new(entity)))
                    .collect();
                let (mut snapshot, _, _) = self.apply(0, &ops)?;
                if patch.frame.is_some() || patch.subframe.is_some()
                    || !patch.cameras_put.is_empty() || !patch.lights_put.is_empty() || local_render.is_some()
                {
                    let mut root = snapshot.root_record();
                    root.frame = patch.frame.unwrap_or(root.frame);
                    root.subframe = patch.subframe.unwrap_or(root.subframe);
                    require((0.0..1.0).contains(&root.subframe), "root")?;
                    root.cameras = snapshot.replace_settings_rows(root.cameras, 7, patch.cameras_put, validate::camera_fields)?;
                    root.lights = snapshot.replace_settings_rows(root.lights, 8, patch.lights_put, validate::light_fields)?;
                    if let Some(settings) = local_render {
                        let updated = snapshot.slabs.record(10, settings)?;
                        if updated != root.render {
                            snapshot.slabs.slabs.remove(&root.render);
                            root.render = updated;
                            if settings.camera != [0; 16] && let Some(edges) = &mut snapshot.entity_edges {
                                Arc::make_mut(edges).fixed_entities.insert(settings.camera);
                            }
                        }
                    }
                    let next = snapshot.slabs.record(1, &root)?;
                    if snapshot.root != next {
                        snapshot.slabs.slabs.remove(&snapshot.root);
                        snapshot.root = next;
                    }
                    require(snapshot.payload_bytes <= wire::MAX_BYTES && snapshot.slabs.slabs.len() <= wire::MAX_ENTRIES, "snapshot size")?;
                }
                return Ok(snapshot);
            }
        }
        let mut r = self.slabs.clone();
        r.extend_from(patch.resources);
        let mut root = self.root_record();
        if let Some(id) = patch.document_id {
            root.document_id = id;
        }
        if let Some(id) = patch.scene_id {
            root.scene_id = id;
        }
        if let Some(frame) = patch.frame {
            root.frame = frame;
        }
        if let Some(subframe) = patch.subframe {
            root.subframe = subframe;
        }
        if let Some(fps) = patch.fps {
            root.fps_num = fps[0];
            root.fps_den = fps[1];
        }
        if !patch.entities_put.is_empty() || !patch.entities_remove.is_empty() {
            let mut pages = self.slabs.get(root.pages).as_chunks::<32>().0.to_vec();
            let mut groups = BTreeMap::<u8, (Vec<Entity>, Vec<Id>)>::new();
            for e in patch.entities_put {
                groups.entry(e.id[0]).or_default().0.push(e);
            }
            for id in patch.entities_remove {
                groups.entry(id[0]).or_default().1.push(id);
            }
            for (key, (puts, removes)) in groups {
                let slot = &mut pages[usize::from(key)];
                let mut page = if *slot != NULL {
                    decode_directory(self.slabs.get(*slot))?
                } else {
                    Directory::new()
                };
                for id in removes {
                    page.remove(&id);
                }
                for e in puts {
                    let h = r.record(3, &e)?;
                    page.insert(e.id, h);
                }
                *slot = if page.is_empty() {
                    NULL
                } else {
                    r.directory(&page)?
                };
            }
            root.pages = r.add(17, 1, 1, pages.into_flattened())?;
        }
        if !patch.meshes_put.is_empty()
            || !patch.meshes_deform_put.is_empty()
            || !patch.mesh_rows.is_empty()
            || !patch.meshes_remove.is_empty()
        {
            let mut geometry = decode_directory(self.slabs.get(root.geometry))?;
            for id in patch.meshes_remove {
                geometry.remove(&id);
            }
            for deform in patch.meshes_deform_put {
                let prev_hash = *geometry.get(&deform.id).ok_or(Error::Reference)?;
                let prev_rec = MeshRecord::decode(self.slabs.get(prev_hash))?;
                let vertices: u32 = deform
                    .positions
                    .len()
                    .try_into()
                    .map_err(|_| Error::Size)?;
                if vertices != prev_rec.vertices {
                    return Err(Error::Invalid("mesh deform vertex count mismatch"));
                }
                // Keep the typed allocations so mesh_owned can borrow the
                // patched streams instead of decoding every float again.
                let mut streams = [
                    (Payload::Float3(deform.positions), deform.positions_hash),
                    (Payload::Float3(deform.normals.into()), None),
                ].map(|(bytes, prehashed)| {
                    let byte_len = bytes.bytes().len() as u64;
                    (Slab {
                        entry: Entry {
                            hash: NULL,
                            kind: 13,
                            format: 7,
                            stride: 12,
                            count: byte_len / 12,
                            byte_len,
                        },
                        bytes,
                        summary: OnceLock::new(),
                        tree: OnceLock::new(),
                    }, prehashed)
                });
                let large = streams.iter().filter(|(slab, _)| slab.bytes().len() >= crate::PARALLEL_BYTES).count();
                crate::parallel(&mut streams, large, |(slab, prehashed)| slab.prepare(*prehashed));
                let [(positions, _), (normals, _)] = streams;
                let attrs = match deform.attrs {
                    Some(mut attrs) if !attrs.is_empty() => r.attributes(&mut attrs)?,
                    Some(_) => NULL,
                    None => prev_rec.attrs,
                };
                let record = MeshRecord {
                    subtype: prev_rec.subtype,
                    flags: deform.corner_normals.into(),
                    vertices,
                    triangles: prev_rec.triangles,
                    positions: r.intern(positions)?,
                    indices: prev_rec.indices,
                    normals: if normals.bytes().is_empty() {
                        NULL
                    } else {
                        r.intern(normals)?
                    },
                    uv: prev_rec.uv,
                    tri_material: prev_rec.tri_material,
                    tri_flags: prev_rec.tri_flags,
                    attrs,
                    slots: prev_rec.slots,
                    author_topology: prev_rec.author_topology,
                    deform: prev_rec.deform,
                };
                geometry.insert(deform.id, r.record(4, &record)?);
            }
            for rows in patch.mesh_rows {
                let previous = *geometry.get(&rows.id).ok_or(Error::Reference)?;
                let mut record = MeshRecord::decode(r.get(previous))?;
                record.positions = r.replace_float_rows(record.positions, &rows.positions)?;
                record.normals = r.replace_float_rows(record.normals, &rows.normals)?;
                geometry.insert(rows.id, r.record(4, &record)?);
            }
            for (id, mesh) in patch.meshes_put {
                geometry.insert(id, r.mesh_with_hashes(mesh, crate::PARALLEL_BYTES, None, None)?.0);
            }
            root.geometry = r.directory(&geometry)?;
        }
        if !patch.materials_put.is_empty() || !patch.materials_remove.is_empty() {
            let mut materials = decode_directory(self.slabs.get(root.materials))?;
            for id in patch.materials_remove {
                materials.remove(&id);
            }
            for (id, m) in patch.materials_put {
                materials.insert(id, r.material(&m)?);
            }
            root.materials = r.directory(&materials)?;
        }
        if !patch.cameras_put.is_empty() || !patch.cameras_remove.is_empty() {
            let mut cameras = decode_directory(self.slabs.get(root.cameras))?;
            for id in patch.cameras_remove {
                cameras.remove(&id);
            }
            for (id, c) in patch.cameras_put {
                cameras.insert(id, r.record(7, &c)?);
            }
            root.cameras = r.directory(&cameras)?;
        }
        if let Some(lights_map) = patch.lights_replace {
            let mut lights = Directory::new();
            for (id, l) in lights_map {
                lights.insert(id, r.record(8, &l)?);
            }
            root.lights = r.directory(&lights)?;
        } else if !patch.lights_put.is_empty() || !patch.lights_remove.is_empty() {
            let mut lights = decode_directory(self.slabs.get(root.lights))?;
            for id in patch.lights_remove {
                lights.remove(&id);
            }
            for (id, l) in patch.lights_put {
                lights.insert(id, r.record(8, &l)?);
            }
            root.lights = r.directory(&lights)?;
        }
        if let Some(world) = patch.world {
            root.world = r.record(9, &world)?;
        }
        if let Some(render) = patch.render {
            root.render = r.record(10, &render)?;
        }
        if let Some(color) = patch.color {
            root.color = r.record(16, &color)?;
        }
        if !patch.assets_put.is_empty()
            || !patch.assets_put_prehashed.is_empty()
            || !patch.assets_remove.is_empty()
        {
            let mut asset_dir = decode_directory(self.slabs.get(root.assets))?;
            for id in patch.assets_remove {
                asset_dir.remove(&id);
            }
            for (id, hash, bytes) in patch.assets_put_prehashed {
                let byte_len = bytes.len() as u64;
                let slab = Slab {
                    entry: Entry {
                        hash,
                        kind: 13,
                        format: 1,
                        stride: 1,
                        count: byte_len,
                        byte_len,
                    },
                    bytes: Payload::Bytes(bytes),
                    summary: OnceLock::new(),
                    tree: OnceLock::new(),
                };
                asset_dir.insert(id, r.intern(slab)?);
            }
            if !patch.assets_put.is_empty() {
                let mut pending_assets: Vec<(Id, Slab)> = patch
                    .assets_put
                    .into_iter()
                    .map(|(id, bytes)| {
                        let byte_len = bytes.len() as u64;
                        (
                            id,
                            Slab {
                                entry: Entry {
                                    hash: NULL,
                                    kind: 13,
                                    format: 1,
                                    stride: 1,
                                    count: byte_len,
                                    byte_len,
                                },
                                bytes: Payload::Bytes(bytes),
                                summary: OnceLock::new(),
                                tree: OnceLock::new(),
                            },
                        )
                    })
                    .collect();
                let large = pending_assets
                    .iter()
                    .filter(|(_, s)| s.bytes().len() >= crate::PARALLEL_BYTES)
                    .count();
                crate::parallel(&mut pending_assets, large, |(_, slab)| {
                    let e = slab.entry;
                    slab.entry.hash =
                        wire::slab_hash(e.kind, e.format, e.stride, e.count, slab.bytes());
                });
                for (id, slab) in pending_assets {
                    asset_dir.insert(id, r.intern(slab)?);
                }
            }
            let mut assets = Vec::with_capacity(asset_dir.len() * 48);
            for (id, h) in asset_dir {
                id.put(&mut assets);
                h.put(&mut assets);
            }
            root.assets = r.add(11, 1, 1, assets)?;
        }
        if let Some(prov) = patch.provenance {
            let mut provenance = u32::try_from(prov.len())
                .map_err(|_| Error::Size)?
                .encode();
            provenance.extend(prov.as_bytes());
            root.provenance = r.add(15, 1, 1, provenance)?;
        }
        let hash = r.record(1, &root)?;
        r.prior = None;
        let mut next = Snapshot {
            revision: 0,
            root: hash,
            slabs: r,
            payload_bytes: 0,
            entity_edges: None,
            entity_pages: OnceLock::new(),
        };
        next.prune_and_validate_incremental(self)?;
        Ok(next)
    }

    /// Validate changed leaf geometry and flat entity bindings against the
    /// existing graph, retaining shared streams until their last edge is lost.
    fn patch_flat_meshes(&self, patch: &SnapshotPatch) -> Result<Option<Self>, Error> {
        use std::collections::HashSet;

        let Some(edges) = &self.entity_edges else { return Ok(None) };
        if (patch.meshes_put.is_empty() && patch.meshes_remove.is_empty())
            || edges.has_slot_overrides
            || !patch.meshes_deform_put.is_empty() || !patch.mesh_rows.is_empty()
            || patch.document_id.is_some() || patch.scene_id.is_some()
            || patch.fps.is_some()
            || !patch.materials_put.is_empty() || !patch.materials_remove.is_empty()
            || !patch.cameras_put.is_empty() || !patch.cameras_remove.is_empty()
            || !patch.lights_put.is_empty() || !patch.lights_remove.is_empty() || patch.lights_replace.is_some()
            || patch.world.is_some() || patch.render.is_some() || patch.color.is_some()
            || !patch.assets_put_prehashed.is_empty() || patch.provenance.is_some()
        {
            return Ok(None);
        }

        let order = match (&patch.assets_remove[..], &patch.assets_put[..]) {
            ([], []) => None,
            (remove, put) if remove.len() <= 1 && put.len() <= 1
                && put.iter().all(|(_, bytes)| bytes.starts_with(b"BAORD001"))
                && remove.iter().all(|id| self.asset(*id).is_some_and(|bytes| bytes.starts_with(b"BAORD001"))) =>
            {
                Some(OrderSwap { remove: remove.first().copied(), put: put.first().cloned() })
            }
            _ => return Ok(None),
        };
        let mut ids = HashSet::new();
        if !patch.entities_put.iter().map(|e| e.id).chain(patch.entities_remove.iter().copied())
            .all(|id| ids.insert(id))
        {
            return Ok(None);
        }
        let mut puts = Vec::with_capacity(patch.entities_put.len());
        for e in &patch.entities_put {
            let string = if e.name != NULL {
                let slab = patch.resources.slabs.get(&e.name).map(|s| &**s).or_else(|| self.slab(e.name));
                let Some(slab) = slab.filter(|slab| slab.entry.kind == 14) else { return Ok(None) };
                let mut bytes = slab.bytes();
                if u32::read(&mut bytes)? != 1 {
                    return Ok(None);
                }
                let len = u32::read(&mut bytes)? as usize;
                let Some(name) = bytes.get(..len).and_then(|bytes| std::str::from_utf8(bytes).ok()) else { return Ok(None) };
                name.to_owned()
            } else {
                String::new()
            };
            puts.push((e.clone(), string));
        }
        ids.clear();
        let touched = patch.meshes_put.iter().map(|(id, _)| *id).chain(patch.meshes_remove.iter().copied());
        let mut root = self.root_record();
        let initial_geometry = self.slabs.get(root.geometry);
        let mut retired = HashSet::from([self.root]);
        if ![root.materials, root.cameras, root.lights].contains(&root.geometry) {
            retired.insert(root.geometry);
        }
        root.frame = patch.frame.unwrap_or(root.frame);
        root.subframe = patch.subframe.unwrap_or(root.subframe);
        require((0.0..1.0).contains(&root.subframe), "root")?;
        let mut edits = BTreeMap::<Id, Option<H>>::new();
        let mut edges = (**edges).clone();
        for id in touched {
            if !ids.insert(id) {
                return Ok(None);
            }
            if let Some(hash) = lookup(initial_geometry, id) {
                let record = MeshRecord::decode(self.slabs.get(hash))?;
                if record.attrs != NULL || record.deform != NULL {
                    return Ok(None);
                }
                for edge in validate::flat_mesh_edges(hash, &record) {
                    let count = edges.mesh_slabs.get_mut(&edge).ok_or(Error::Reference)?;
                    *count -= 1;
                    if *count == 0 {
                        edges.mesh_slabs.remove(&edge);
                        retired.insert(edge);
                    }
                }
            }
            edits.insert(id, None);
        }
        let mut slabs = self.slabs.clone();
        let mut created = HashSet::new();
        for (id, mesh) in &patch.meshes_put {
            if !mesh.attrs.is_empty() || mesh.deform != NULL
                || (mesh.author_topology != NULL && self.slab(mesh.author_topology).is_none())
            {
                return Ok(None);
            }
            let (hash, record) = slabs.mesh_with_hashes(mesh.clone(), crate::PARALLEL_BYTES, None, None)?;
            validate::check_flat_mesh(hash, &record, &slabs, self, slabs.get(root.materials))?;
            for edge in validate::flat_mesh_edges(hash, &record) {
                edges.mesh_slabs.add(edge);
                retired.remove(&edge);
                if self.slab(edge).is_none() {
                    created.insert(edge);
                }
            }
            edits.insert(*id, Some(hash));
        }
        // Hash the changed directory on the editing thread. For one table,
        // waking and spinning the shared pool costs more CPU than its digest.
        root.geometry = slabs.add_contiguous(2, 1, 48, edit_directory(initial_geometry, edits),
            |hash, bytes| { hash.update(bytes); })?;
        let hash = slabs.record(1, &root)?;
        created.extend([root.geometry, hash]);
        let mut payload_bytes = self.payload_bytes;
        for old in retired {
            if !created.contains(&old) && !edges.fixed_streams.contains(&old)
                && let Some(slab) = slabs.slabs.remove(&old)
            {
                payload_bytes -= slab.entry.byte_len;
            }
        }
        for new in created {
            if self.slab(new).is_none() {
                payload_bytes += slabs.slabs.get(&new).unwrap().entry.byte_len;
            }
        }
        require(payload_bytes <= wire::MAX_BYTES && slabs.slabs.len() <= wire::MAX_ENTRIES, "snapshot size")?;
        let mesh_only = Self {
            revision: 0, root: hash, slabs, payload_bytes, entity_edges: Some(Arc::new(edges)),
            entity_pages: self.entity_pages.clone(),
        };
        let Some(next) = mesh_only.patch_plain_entities(&puts, &patch.entities_remove, order)? else { return Ok(None) };
        let edges = next.entity_edges.as_ref().expect("flat patch maintains edge index");
        if patch.meshes_remove.iter().any(|id| edges.geometry_users.contains_key(id)) {
            return Err(Error::Reference);
        }
        Ok(Some(next))
    }

    /// Camera and light rows may change in place when all their graph edges
    /// stay fixed. Replace the wire directory without validating unrelated
    /// entities, geometry or shaders.
    fn replace_settings_rows<T: Codec>(
        &mut self,
        directory: H,
        kind: u16,
        edits: Vec<(Id, T)>,
        check: fn(&T) -> Result<(), Error>,
    ) -> Result<H, Error> {
        if edits.is_empty() {
            return Ok(directory);
        }
        let mut rows = self.slabs.get(directory).as_chunks::<48>().0.to_vec();
        let mut replaced = std::collections::HashSet::<H>::with_capacity(edits.len());
        for (id, value) in edits {
            let index = rows.binary_search_by(|row| row[..16].cmp(&id)).map_err(|_| Error::Reference)?;
            let bytes = value.encode();
            check(&T::decode(&bytes)?)?;
            let size = bytes.len() as u64;
            let slab_count = self.slabs.slabs.len();
            let next = self.slabs.add(kind, 1, 1, bytes)?;
            if self.slabs.slabs.len() != slab_count {
                self.payload_bytes = self.payload_bytes.checked_add(size).ok_or(Error::Size)?;
            }
            let row = &mut rows[index];
            if row[16..] != next {
                replaced.insert(row[16..].try_into().unwrap());
                row[16..].copy_from_slice(&next);
            }
        }
        if replaced.is_empty() {
            return Ok(directory);
        }
        for row in &rows {
            let hash: &H = row[16..].try_into().unwrap();
            replaced.remove(hash);
        }
        for hash in replaced {
            if let Some(old) = self.slabs.slabs.remove(&hash) {
                self.payload_bytes -= old.entry.byte_len;
            }
        }
        let next = self.slabs.add(2, 1, 48, rows.into_flattened())?;
        self.slabs.slabs.remove(&directory);
        Ok(next)
    }

    // Only the private builder/editor can discard detached roots. On the
    // receiving side an orphan is always an error.
    fn prune_and_validate(&mut self) -> Result<(), Error> {
        let (live, edges) = validate::reachable(self.root, self.slabs())?;
        self.prune(&live);
        self.entity_edges = edges.map(Arc::new);
        Ok(())
    }

    fn prune_and_validate_incremental(&mut self, base: &Snapshot) -> Result<(), Error> {
        let base_geom = base.root_record().geometry;
        let next_geom = self.root_record().geometry;
        let mut trusted_meshes = std::collections::HashSet::<H>::new();
        let mut trusted_topo = validate::TrustedMeshTopo::default();
        if let Some(base_slab) = base.slabs.slabs.get(&base_geom) {
            let base_rows = base_slab.bytes().as_chunks::<48>().0;
            trusted_meshes.reserve(base_rows.len());
            for row in base_rows {
                let mh: H = row[16..].try_into().unwrap();
                trusted_meshes.insert(mh);
            }
            // Only decode base MeshRecords whose ID was modified in `next_geom`!
            if next_geom != base_geom
                && let Some(next_slab) = self.slabs.slabs.get(&next_geom)
            {
                let mut base_by_id = std::collections::HashMap::<Id, H>::new();
                for row in next_slab.bytes().as_chunks::<48>().0 {
                    let mh: H = row[16..].try_into().unwrap();
                    if !trusted_meshes.contains(&mh) {
                        if base_by_id.is_empty() {
                            base_by_id.reserve(base_rows.len());
                            for brow in base_rows {
                                let bid: Id = brow[..16].try_into().unwrap();
                                let bmh: H = brow[16..].try_into().unwrap();
                                base_by_id.insert(bid, bmh);
                            }
                        }
                        let nid: Id = row[..16].try_into().unwrap();
                        if let Some(&old_mh) = base_by_id.get(&nid)
                            && let Some(m_slab) = base.slabs.slabs.get(&old_mh)
                            && let Ok(rec) = MeshRecord::decode(m_slab.bytes())
                        {
                            trusted_topo
                                .indices_min_verts
                                .entry(rec.indices)
                                .and_modify(|v| *v = (*v).min(rec.vertices))
                                .or_insert(rec.vertices);
                            if let Some(slots_slab) = base.slabs.slabs.get(&rec.slots) {
                                let slot_count = slots_slab.bytes().len() / 16;
                                trusted_topo
                                    .materials_min_slots
                                    .entry(rec.tri_material)
                                    .and_modify(|s| *s = (*s).min(slot_count))
                                    .or_insert(slot_count);
                            }
                            trusted_topo.tri_flags.insert(rec.tri_flags);
                        }
                    }
                }
            }
        }
        let (live, edges) = validate::reachable_incremental(
            self.root,
            self.slabs(),
            &base.slabs.slabs,
            &trusted_meshes,
            &trusted_topo,
        )?;
        self.prune(&live);
        self.entity_edges = edges.map(Arc::new);
        Ok(())
    }

    fn prune(&mut self, live: &std::collections::HashSet<H>) {
        let mut bytes = 0;
        let dead: Vec<_> = self.slabs.slabs.iter().filter_map(|(&hash, slab)| {
            if live.contains(&hash) {
                bytes += slab.entry.byte_len;
                None
            } else {
                Some(hash)
            }
        }).collect();
        self.payload_bytes = bytes;
        for h in dead {
            self.slabs.slabs.remove(&h);
        }
    }

    /// Replace or remove flat entities reusing existing geometry. Each supplied
    /// name is encoded here, so the only changed references are validated mesh
    /// IDs and name tables. `order` replaces the object-order asset, which no
    /// other record refers to. Other edits require the general graph validator.
    pub fn patch_plain_entities(
        &self,
        puts: &[(Entity, String)],
        removes: &[Id],
        order: Option<OrderSwap>,
    ) -> Result<Option<Self>, Error> {
        use std::collections::HashSet;

        let Some(edges) = &self.entity_edges else { return Ok(None) };
        let plain = |e: &Entity| {
            e.parent == [0; 16] && e.override_slots == NULL && e.motion == NULL && e.attrs == NULL
        };
        let mut edges = Arc::clone(edges);
        let index = Arc::make_mut(&mut edges);
        let mut names_removed = HashSet::new();
        let mut ids = HashSet::with_capacity(puts.len() + removes.len());
        let mut names = Resources::default();
        if let Some(order) = &order {
            let assets = self.slabs.get(self.root_record().assets);
            if let Some(id) = order.remove
                && let Some(hash) = lookup(assets, id)
                && (index.mesh_slabs.contains_key(&hash) || index.asset_reads.contains(&hash)
                    || assets.as_chunks::<48>().0.iter().any(|row| row[..16] != id && row[16..] == hash))
            {
                return Ok(None);
            }
            if let Some((id, _)) = &order.put
                && Some(*id) != order.remove && lookup(assets, *id).is_some()
            {
                return Ok(None);
            }
        }
        for id in puts.iter().map(|(e, _)| e.id).chain(removes.iter().copied()) {
            require(ids.insert(id), "multiple operations on one ID")?;
            if let Some(old) = self.entity(id) {
                if !plain(&old) {
                    return Ok(None);
                }
                if old.geometry != [0; 16] {
                    let count = index.geometry_users.get_mut(&old.geometry).expect("indexed entity geometry");
                    *count -= 1;
                    if *count == 0 {
                        index.geometry_users.remove(&old.geometry);
                    }
                }
                if old.name != NULL {
                    let count = index.names.get_mut(&old.name).expect("indexed entity name");
                    *count -= 1;
                    if *count == 0 {
                        index.names.remove(&old.name);
                        names_removed.insert(old.name);
                    }
                }
            }
        }
        let mut ops = Vec::with_capacity(ids.len());
        for (entity, name) in puts {
            if !plain(entity) || (entity.geometry != [0; 16] && self.mesh(entity.geometry).is_none()) {
                return Ok(None);
            }
            if entity.geometry != [0; 16] {
                *index.geometry_users.entry(entity.geometry).or_insert(0) += 1;
            }
            require(!name.contains('\0'), "NUL in string")?;
            let mut e = entity.clone();
            e.name = if name.is_empty() { NULL } else { names.string(name)? };
            if e.name != NULL {
                *index.names.entry(e.name).or_insert(0) += 1;
            }
            ops.push(SceneOp::Put(Box::new(e)));
        }
        for &id in removes {
            if index.fixed_entities.contains(&id) {
                return Ok(None);
            }
            ops.push(SceneOp::Delete(id));
        }
        names_removed.retain(|h| !index.names.contains_key(h) && !index.fixed_names.contains(h));
        self.apply_entities(0, &ops, Some(Indexed { names, edges, removed_names: names_removed, order }))
            .map(|(snapshot, _, _)| Some(snapshot))
    }

    pub(crate) fn apply(
        &self,
        revision: u64,
        ops: &[SceneOp],
    ) -> Result<(Self, Vec<H>, usize), Error> {
        self.apply_entities(revision, ops, None)
    }

    fn apply_entities(
        &self,
        revision: u64,
        ops: &[SceneOp],
        indexed: Option<Indexed>,
    ) -> Result<(Self, Vec<H>, usize), Error> {
        if ops.is_empty() && indexed.as_ref().is_none_or(|i| i.order.is_none()) {
            let mut next = self.clone();
            next.revision = revision;
            return Ok((next, vec![], 0));
        }
        let mut groups = BTreeMap::<u8, Vec<(Id, Option<&Entity>)>>::new();
        for op in ops {
            let (id, value) = match op {
                SceneOp::Put(e) => (e.id, Some(e.as_ref())),
                SceneOp::Delete(id) => (*id, None),
            };
            groups.entry(id[0]).or_default().push((id, value));
        }
        let mut root = self.root_record();
        // A validated page directory is exactly 256 hash-sized rows.
        let mut pages = self.slabs.get(root.pages).as_chunks::<32>().0.to_vec();
        let mut r = self.slabs.clone();
        let mut changed = Vec::new();
        let mut retired = Vec::new();
        let mut edges = self.entity_edges.clone();
        let update_sizes = indexed.is_some();
        retired.extend([self.root, root.pages]);
        if let Some(Indexed { names, edges: next_edges, removed_names, order }) = indexed {
            changed.extend(names.slabs.keys().copied());
            r.extend_from(names);
            retired.extend(removed_names);
            edges = Some(next_edges);
            if let Some(OrderSwap { remove, put }) = order {
                let mut assets = decode_directory(self.slabs.get(root.assets))?;
                retired.push(root.assets);
                if let Some(id) = remove
                    && let Some(old) = assets.remove(&id)
                {
                    require(self.slabs.get(old).starts_with(b"BAORD001"), "order asset")?;
                    Arc::make_mut(edges.as_mut().expect("order edge index")).fixed_streams.remove(&old);
                    retired.push(old);
                }
                if let Some((id, bytes)) = put {
                    require(bytes.starts_with(b"BAORD001"), "order asset")?;
                    let hash = r.raw(1, bytes)?;
                    Arc::make_mut(edges.as_mut().expect("order edge index")).fixed_streams.insert(hash);
                    changed.push(hash);
                    assets.insert(id, hash);
                }
                let mut table = Vec::with_capacity(assets.len() * 48);
                for (id, hash) in assets {
                    id.put(&mut table);
                    hash.put(&mut table);
                }
                root.assets = r.add(11, 1, 1, table)?;
                changed.push(root.assets);
            }
        }
        let mut structural = false;
        for (key, mut edits) in groups {
            edits.sort_unstable_by_key(|(id, _)| *id);
            require(
                !edits.windows(2).any(|a| a[0].0 == a[1].0),
                "multiple operations on one ID",
            )?;
            let slot = &mut pages[usize::from(key)];
            // A single replacement needs no re-sorting or page reconstruction.
            // Insertions, deletions and batches still take the directory path.
            if let [(id, Some(entity))] = edits.as_slice()
                && *slot != NULL
                && let rows = self.slabs.get(*slot).as_chunks::<48>().0
                && let Ok(index) = rows.binary_search_by(|row| row[..16].cmp(id))
            {
                let previous = rows[index][16..].try_into().unwrap();
                let old = Entity::decode(self.slabs.get(previous))?;
                validate::entity_fields(entity)?;
                structural |= !same_edges(&old, entity);
                retired.extend([*slot, previous]);
                let hash = r.record(3, *entity)?;
                let mut updated = rows.to_vec();
                updated[index][16..].copy_from_slice(&hash);
                *slot = r.add(2, 1, 48, updated.into_flattened())?;
                changed.extend([hash, *slot]);
                continue;
            }
            let mut page = Directory::new();
            if *slot != NULL {
                let mut c = self.slabs.get(*slot);
                while !c.is_empty() {
                    page.insert(Id::read(&mut c)?, H::read(&mut c)?);
                }
                retired.push(*slot);
            }
            for (id, new) in edits {
                let old = page.remove(&id);
                retired.extend(old);
                if let Some(e) = new {
                    validate::entity_fields(e)?;
                    let hash = r.record(3, e)?;
                    page.insert(id, hash);
                    changed.push(hash);
                    // Transform/visibility edits preserve every edge. All ID or
                    // resource changes must pass the whole cross-reference walk.
                    structural |= match old {
                        None => true,
                        Some(h) => {
                            let prev = Entity::decode(self.slabs.get(h))?;
                            !same_edges(&prev, e)
                        }
                    };
                } else {
                    require(old.is_some(), "delete missing entity")?;
                    structural = true;
                }
            }
            *slot = if page.is_empty() {
                NULL
            } else {
                let h = r.directory(&page)?;
                changed.push(h);
                h
            };
        }
        root.pages = r.add(17, 1, 1, pages.into_flattened())?;
        let hash = r.record(1, &root)?;
        changed.extend([root.pages, hash]);
        changed.sort_unstable();
        changed.dedup();
        let mut payload_bytes = self.payload_bytes;
        for old in retired {
            if changed.binary_search(&old).is_err()
                && let Some(slab) = r.slabs.remove(&old)
                && update_sizes
            {
                payload_bytes -= slab.entry.byte_len;
            }
        }
        changed.retain(|h| !self.slabs.slabs.contains_key(h));
        let bytes = changed.iter().map(|h| r.get(*h).len()).sum::<usize>();
        if update_sizes {
            payload_bytes = payload_bytes.checked_add(bytes as u64).ok_or(Error::Size)?;
            require(payload_bytes <= wire::MAX_BYTES && r.slabs.len() <= wire::MAX_ENTRIES, "snapshot size")?;
        }
        let mut next = Self {
            revision,
            root: hash,
            slabs: r,
            payload_bytes,
            entity_edges: edges,
            entity_pages: OnceLock::new(),
        };
        if structural && !update_sizes {
            next.prune_and_validate()?;
        }
        Ok((next, changed, bytes))
    }
}

fn same_edges(a: &Entity, b: &Entity) -> bool {
    a.parent == b.parent
        && a.geometry == b.geometry
        && a.override_slots == b.override_slots
        && a.motion == b.motion
        && a.attrs == b.attrs
        && a.name == b.name
}

/// Merge sorted edits with sorted wire rows. Copy each unchanged run at once.
fn edit_directory(bytes: &[u8], edits: BTreeMap<Id, Option<H>>) -> Vec<u8> {
    let mut rows = bytes.as_chunks::<48>().0;
    let mut output = Vec::with_capacity(bytes.len() + edits.len() * 48);
    for (id, hash) in edits {
        // Look just past the edited ID. Nearby changes avoid searching the
        // entire tail, while sparse changes skip over runs of unchanged IDs.
        let mut end = rows.len().min(1);
        while end < rows.len() && rows[end - 1][..16] < id[..] {
            end = end.saturating_mul(2).min(rows.len());
        }
        let start = rows[..end].partition_point(|row| row[..16] < id[..]);
        output.extend_from_slice(rows[..start].as_flattened());
        rows = &rows[start..];
        if rows.first().is_some_and(|row| row[..16] == id[..]) {
            rows = &rows[1..];
        }
        if let Some(hash) = hash {
            output.extend(id);
            output.extend(hash);
        }
    }
    output.extend_from_slice(rows.as_flattened());
    output
}

pub(crate) fn lookup(bytes: &[u8], id: Id) -> Option<H> {
    let rows = bytes.as_chunks::<48>().0;
    let i = rows.binary_search_by(|row| row[..16].cmp(&id)).ok()?;
    rows[i][16..].try_into().ok()
}

mod fields;
mod paged;
pub use fields::FieldEdit;
pub use paged::PAGE as COLUMN_PAGE_BYTES;

#[cfg(test)]
mod incremental_tests {
    use super::*;

    fn ordered_id(n: u16) -> Id {
        let mut id = [0; 16];
        id[..2].copy_from_slice(&n.to_be_bytes());
        id
    }

    #[test]
    fn encoded_asset_shares_the_bytes_with_same_snapshot_root() {
        let data = b"encoded asset";
        let expected_hash = wire::slab_hash(13, 1, 1, data.len() as u64, data);
        let id = expected_hash[..16].try_into().unwrap();
        let mut legacy = Scene::default();
        let hash = legacy.resources.raw(1, data.to_vec()).unwrap();
        legacy.resources.index_asset(id, hash).unwrap();

        let mut shared = Scene::default();
        assert_eq!(
            shared.assets.intern_encoded(vec![std::borrow::Cow::Borrowed(data)]).unwrap(),
            expected_hash,
        );
        let snapshot = shared.clone().build().unwrap();
        assert_eq!(snapshot.root(), legacy.build().unwrap().root());
        assert!(snapshot.asset_array(id).unwrap().is_shared_with(&shared.assets.0[&id]));
    }

    #[test]
    fn large_build_reports_the_first_serial_error() {
        let mut scene = Scene::default();
        for i in 1..=1024 {
            let id = ordered_id(i);
            scene.entities.insert(id, Entity::new(id));
            scene.meshes.insert(id, Mesh::default());
        }
        scene.entities.get_mut(&ordered_id(1)).unwrap().flags = u32::MAX;
        scene.entities.get_mut(&ordered_id(1024)).unwrap().geometry = [9; 16];
        assert!(matches!(scene.clone().build(), Err(Error::Invalid("entity ID/flags"))));

        let first = scene.meshes.get_mut(&ordered_id(1)).unwrap();
        first.indices = vec![[0, 0, 0]].into();
        let last = scene.meshes.get_mut(&ordered_id(1024)).unwrap();
        last.positions = vec![[f32::NAN, 0., 0.]].into();
        assert!(matches!(scene.build(), Err(Error::Invalid("vertex index"))));
    }

    #[test]
    fn packed_records_match_individual_record_bytes_and_keep_pinned_payloads() {
        let mut scene = Scene::default();
        for i in 1..=512 {
            let id = ordered_id(i);
            let mut entity = Entity::new(id);
            entity.geometry = id;
            entity.transform[3] = f32::from(i);
            scene.entities.insert(id, entity);
            scene.meshes.insert(id, Mesh { positions: vec![[f32::from(i), 0., 0.]].into(), ..Mesh::default() });
        }
        let base = Scene::default().build().unwrap();
        let serial = scene.clone().build_incremental(&base, &BTreeMap::new(), &BTreeMap::new(), &BTreeMap::new()).unwrap();
        let bulk = scene.build().unwrap();
        assert_eq!(bulk.descriptor(), serial.descriptor());
        assert!(bulk.slabs().zip(serial.slabs()).all(|(a, b)| a.bytes() == b.bytes()));
        let entity = bulk.slabs().find(|s| s.entry.kind == 3).unwrap();
        let expected = bulk.entity(Entity::decode(entity.bytes()).unwrap().id).unwrap().encode();
        let pinned = bulk.shared_slab(entity.entry.hash).unwrap();
        drop(bulk);
        assert_eq!(pinned.bytes(), expected.as_slice());
    }

    #[test]
    fn bulk_entity_pages_do_not_reuse_a_stale_cache_after_edits() {
        let mut scene = Scene::default();
        for i in 1..=1024 {
            let id = ordered_id(i);
            scene.entities.insert(id, Entity::new(id));
        }
        let edited = ordered_id(1);
        let removed = ordered_id(2);
        let original = scene.build().unwrap();
        let mut entity = original.entity(edited).unwrap();
        entity.transform[3] = 7.;
        let next = original.patch_plain_entities(&[(entity, "edited".into())], &[removed], None)
            .unwrap().unwrap();
        assert_eq!(next.entity_transform(edited).unwrap()[3], 7.);
        assert!(next.entity(removed).is_none());
        assert_eq!(original.entity_transform(edited).unwrap()[3], 0.);
        assert!(original.entity(removed).is_some());
    }

    fn sample_mesh(offset: f32, mat: Id) -> Mesh {
        Mesh {
            positions: vec![
                [offset, 0.0, 0.0],
                [offset + 1.0, 0.0, 0.0],
                [offset, 1.0, 0.0],
            ].into(),
            indices: vec![[0, 1, 2]].into(),
            normals: vec![[0.0, 0.0, 1.0]; 3].into(),
            corner_normals: false,
            uv: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]].into(),
            tri_material: vec![0].into(),
            tri_flags: vec![1].into(),
            attrs: vec![],
            slots: vec![mat],
            author_topology: NULL,
            deform: NULL,
        }
    }

    #[test]
    fn adaptive_subdivision_cage_round_trips_alongside_legacy_meshes() {
        let mut scene = Scene::default();
        let material = [1; 16];
        scene.materials.insert(material, MaterialGraph::principled([0.2, 0.3, 0.4]));
        let regular = [2; 16];
        let adaptive = [3; 16];
        let triangle = sample_mesh(0., material);
        scene.meshes.insert(regular, triangle.clone());
        let legacy = scene.clone().build().unwrap();
        assert_eq!(legacy.mesh(regular).unwrap().author_topology, NULL);

        let mut cage = b"BASUB001".to_vec();
        [2u8, 4, 0, 0].put(&mut cage);
        0.75f32.put(&mut cage);
        [3u32, 1, 3, 1, 0, 0].put(&mut cage);
        for p in triangle.positions.iter().chain(triangle.normals.iter()) {
            p.put(&mut cage);
        }
        [3u32, 0].put(&mut cage);
        1u8.put(&mut cage);
        [0u32, 1, 2].put(&mut cage);
        [0u32, 1].put(&mut cage);
        0.5f32.put(&mut cage);
        let hash = scene.resources.raw(1, cage.clone()).unwrap();
        let mut triangle = triangle;
        triangle.author_topology = hash;
        scene.meshes.insert(adaptive, triangle);
        let settings = DicingSettings {
            camera: [0; 16], render_rate: 1.25, viewport_rate: 8.0, offscreen_scale: 4.,
            max_level: 5, viewport: false,
        };
        scene.render.options = settings.stage(&mut scene.resources).unwrap();
        let options = scene.render.options;
        let snapshot = scene.build().unwrap();
        let verified = crate::Validated::new(&snapshot.descriptor(), snapshot.slabs().map(Slab::bytes)).unwrap();
        assert_eq!(verified.mesh(regular), legacy.mesh(regular));
        assert_eq!(verified.mesh(adaptive).unwrap().author_topology, hash);
        assert_eq!(verified.bytes(hash), Some(cage.as_slice()));
        assert_eq!(DicingSettings::read(verified.bytes(options).unwrap()).unwrap(), settings);
    }

    #[test]
    fn shared_streams_keep_canonical_wire_values_after_a_mesh_edit() {
        let mut source = sample_mesh(0.0, [1; 16]);
        source.positions[0][2] = -0.0;
        let mut changed = source.clone();
        changed.positions[0][0] = 0.5;
        assert_eq!(source.positions[0][0], 0.0);
        assert!(source.indices.is_shared_with(&changed.indices));
        let mut resources = Resources::default();
        let a = resources.mesh_streams(source.clone(), usize::MAX, None, None).unwrap();
        let b = resources.mesh_streams(changed, usize::MAX, None, None).unwrap();
        assert_ne!(a.positions, b.positions);
        assert_eq!(a.indices, b.indices);
        assert_eq!(source.positions[0][2].to_bits(), 0x8000_0000);
        assert_eq!(&resources.get(a.positions)[8..12], &[0; 4]);
    }

    #[test]
    fn mesh_deform_rejects_nonfinite_stream_after_zero_canonicalization() {
        let mat = [1; 16];
        let mesh = [2; 16];
        let mut scene = Scene::default();
        scene.materials.insert(mat, MaterialGraph::principled([0.5; 3]));
        let original = sample_mesh(0.0, mat);
        scene.meshes.insert(mesh, original.clone());
        let base = scene.build().unwrap();
        let mut positions = original.positions.to_vec();
        positions[0][1] = f32::INFINITY;
        positions[0][2] = -0.0;
        assert!(matches!(base.patch_incremental(SnapshotPatch {
            meshes_deform_put: vec![MeshDeformPatch {
                id: mesh, positions: positions.into(), positions_hash: None, normals: original.normals.to_vec(),
                corner_normals: original.corner_normals, attrs: None,
            }],
            ..SnapshotPatch::default()
        }), Err(Error::Invalid("noncanonical float"))));
    }

    #[test]
    fn flat_entity_edits_preserve_shared_names_and_check_dependents() {
        let mut scene = Scene::default();
        let a = [1; 16];
        let b = [2; 16];
        let c = [3; 16];
        let name = scene.resources.string("shared").unwrap();
        let mut first = Entity::new(a);
        first.name = name;
        let mut child = Entity::new(b);
        child.parent = a;
        child.name = name;
        scene.entities.insert(a, first);
        scene.entities.insert(b, child);
        let original = scene.clone().build().unwrap();
        assert!(original.patch_plain_entities(&[], &[a], None).unwrap().is_none());

        let mut new = Entity::new(c);
        let order = |ids: &[Id]| {
            let mut bytes = b"BAORD001".to_vec();
            (ids.len() as u32).put(&mut bytes);
            bytes.extend_from_slice(ids.as_flattened());
            bytes
        };
        let added = original.patch_plain_entities(
            &[(new.clone(), "shared".into())], &[],
            Some(OrderSwap { remove: None, put: Some(([7; 16], order(&[a, b, c]))) }),
        ).unwrap().unwrap();
        scene.assets.0.insert([7; 16], order(&[a, b, c]).into());
        new.name = name;
        scene.entities.insert(c, new.clone());
        assert_eq!(added.descriptor(), scene.clone().build().unwrap().descriptor());

        scene.entities.remove(&c);
        scene.assets.0.remove(&[7; 16]);
        scene.assets.0.insert([8; 16], order(&[a, b]).into());
        let removed = added.patch_plain_entities(
            &[], &[c], Some(OrderSwap { remove: Some([7; 16]), put: Some(([8; 16], order(&[a, b]))) }),
        ).unwrap().unwrap();
        assert_eq!(removed.descriptor(), scene.clone().build().unwrap().descriptor());
        assert!(removed.bytes(name).is_some());

        let mut newer = Entity::new(c);
        let added = removed.patch_plain_entities(&[(newer.clone(), "unique".into())], &[], None).unwrap().unwrap();
        newer.name = scene.resources.string("unique").unwrap();
        assert!(added.bytes(newer.name).is_some());
        let removed = added.patch_plain_entities(&[], &[c], None).unwrap().unwrap();
        assert!(removed.bytes(newer.name).is_none());
        assert_eq!(removed.descriptor(), scene.build().unwrap().descriptor());
    }

    #[test]
    fn material_patch_keeps_shared_shader_slabs_and_prunes_unshared_ones() {
        let old = MaterialGraph::principled([0.2, 0.3, 0.4]);
        let new = MaterialGraph::principled([0.9, 0.8, 0.7]);
        let mut scene = Scene::default();
        let a = [1; 16];
        let b = [2; 16];
        scene.materials.insert(a, old.clone());
        scene.materials.insert(b, old);
        let base = scene.clone().build().unwrap();
        let old_hash = base.directory_hashes(base.root_record().materials).unwrap()[&a];
        let one = base.patch_materials(vec![(a, new.clone())]).unwrap();
        scene.materials.insert(a, new.clone());
        let expected = scene.clone().build().unwrap();
        assert_eq!(one.descriptor(), expected.descriptor());
        assert!(one.bytes(old_hash).is_some());
        let two = one.patch_materials(vec![(b, new.clone())]).unwrap();
        scene.materials.insert(b, new);
        assert_eq!(two.descriptor(), scene.build().unwrap().descriptor());
        assert!(two.bytes(old_hash).is_none());
    }

    #[test]
    fn entity_patch_matches_full_snapshot_with_and_without_structural_changes() {
        let mut scene = Scene::default();
        let a = [11; 16];
        let b = [12; 16];
        let c = [13; 16];
        for id in [a, b] {
            scene.entities.insert(id, Entity::new(id));
        }
        let start = scene.clone().build().unwrap();
        let mut moved = scene.entities[&b].clone();
        moved.transform[3] = 5.;
        let mut first = scene.entities[&a].clone();
        first.transform[7] = -2.;
        scene.entities.insert(b, moved.clone());
        scene.entities.insert(a, first.clone());
        let mut staged = Resources::default();
        let unused = staged.string("unused frame sample name").unwrap();
        let patched = start.patch_incremental(SnapshotPatch {
            frame: Some(5),
            entities_put: vec![moved, first],
            resources: staged,
            ..Default::default()
        }).unwrap();
        assert!(patched.bytes(unused).is_none());
        scene.frame = 5;
        let full = scene.clone().build().unwrap();
        assert_eq!(patched.root(), full.root());
        assert_eq!(patched.diff(&start).collect::<Vec<_>>(), full.diff(&start).collect::<Vec<_>>());
        let mut renamed = scene.entities[&a].clone();
        let mut resources = Resources::default();
        renamed.name = resources.string("new name").unwrap();
        scene.resources.extend_from(resources.clone());
        scene.entities.insert(a, renamed.clone());
        scene.entities.remove(&b);
        scene.entities.insert(c, Entity::new(c));
        let structural = patched.patch_incremental(SnapshotPatch {
            entities_put: vec![Entity::new(c), renamed],
            entities_remove: vec![b],
            resources,
            ..Default::default()
        }).unwrap();
        let full = scene.build().unwrap();
        assert_eq!(structural.root(), full.root());
        assert_eq!(structural.diff(&patched).collect::<Vec<_>>(), full.diff(&patched).collect::<Vec<_>>());
    }

    #[test]
    fn directory_patch_preserves_wire_order_across_mixed_edits() {
        let mut entries: Directory = (2..=128_u8).step_by(2).map(|i| ([i; 16], [i; 32])).collect();
        let mut resources = Resources::default();
        let start = resources.directory(&entries).unwrap();
        let edits = BTreeMap::from([
            ([1; 16], Some([131; 32])),
            ([2; 16], None),
            ([16; 16], Some([132; 32])),
            ([37; 16], None),
            ([63; 16], Some([133; 32])),
            ([94; 16], None),
            ([128; 16], Some([134; 32])),
            ([140; 16], Some([135; 32])),
        ]);
        let changed = edit_directory(resources.get(start), edits.clone());
        for (id, hash) in edits {
            if let Some(hash) = hash {
                entries.insert(id, hash);
            } else {
                entries.remove(&id);
            }
        }
        let canonical = resources.directory(&entries).unwrap();
        assert_eq!(changed, resources.get(canonical));
        let patched = resources.add_contiguous(2, 1, 48, changed, |hash, bytes| { hash.update(bytes); }).unwrap();
        assert_eq!(patched, canonical);
    }

    #[test]
    fn flat_mesh_patch_keeps_shared_streams_and_checks_unchanged_bindings() {
        let mat = [1; 16];
        let a = [2; 16];
        let b = [3; 16];
        let owner = [4; 16];
        let order = [5; 16];
        let mut scene = Scene::default();
        scene.materials.insert(mat, MaterialGraph::principled([0.2, 0.3, 0.4]));
        let empty = scene.clone().build().unwrap();
        scene.meshes.insert(a, sample_mesh(0., mat));
        scene.meshes.insert(b, sample_mesh(0., mat));
        let mut entity = Entity::new(owner);
        entity.geometry = a;
        scene.entities.insert(owner, entity.clone());
        let base = empty.patch_incremental(SnapshotPatch {
            meshes_put: vec![(a, scene.meshes[&a].clone()), (b, scene.meshes[&b].clone())],
            entities_put: vec![entity.clone()],
            ..Default::default()
        }).unwrap();
        assert_eq!(base.descriptor(), scene.clone().build().unwrap().descriptor());

        assert!(matches!(base.patch_incremental(SnapshotPatch {
            meshes_remove: vec![a],
            ..Default::default()
        }), Err(Error::Reference)));
        entity.geometry = b;
        let mut order_bytes = b"BAORD001".to_vec();
        order_bytes.extend(1_u32.to_le_bytes());
        order_bytes.extend(owner);
        let edited = base.patch_incremental(SnapshotPatch {
            meshes_remove: vec![a],
            entities_put: vec![entity.clone()],
            assets_put: vec![(order, order_bytes.clone())],
            ..Default::default()
        }).unwrap();
        scene.assets.0.insert(order, order_bytes.into());
        scene.meshes.remove(&a);
        scene.entities.insert(owner, entity);
        assert_eq!(edited.descriptor(), scene.clone().build().unwrap().descriptor());
        let removed = edited.patch_incremental(SnapshotPatch {
            meshes_remove: vec![b],
            entities_remove: vec![owner],
            assets_remove: vec![order],
            ..Default::default()
        }).unwrap();
        scene.meshes.clear();
        scene.entities.clear();
        scene.assets.0.clear();
        assert_eq!(removed.descriptor(), scene.build().unwrap().descriptor());
    }

    #[test]
    fn patch_incremental_rechecks_shared_indices_for_changed_vertex_count() {
        let mat = [1; 16];
        let mesh = [2; 16];
        let mut scene = Scene::default();
        scene.materials.insert(mat, MaterialGraph::principled([0.2, 0.3, 0.4]));
        scene.meshes.insert(mesh, sample_mesh(0.0, mat));
        let base = scene.build().expect("base build");

        let mut smaller = sample_mesh(0.0, mat);
        smaller.positions.make_mut().pop();
        smaller.normals.make_mut().pop();
        let patch = SnapshotPatch {
            meshes_put: vec![(mesh, smaller)],
            ..SnapshotPatch::default()
        };
        assert!(matches!(
            base.patch_incremental(patch),
            Err(Error::Invalid("vertex index"))
        ));
    }

    #[test]
    fn patch_incremental_matches_full_build_bit_exact_and_shares_static_slabs() {
        let mat_static = [1u8; 16];
        let mat_dyn = [2u8; 16];
        let mesh_static = [10u8; 16];
        let mesh_dyn = [11u8; 16];
        let ent_static_id = [20u8; 16];
        let ent_dyn_id = [21u8; 16];
        let light_id = [30u8; 16];
        let asset_static = [40u8; 16];
        let asset_dyn = [41u8; 16];

        let mut base_scene = Scene {
            document_id: [1; 16],
            scene_id: [2; 16],
            frame: 1,
            subframe: 0.0,
            fps: [24, 1],
            provenance: "test".into(),
            ..Scene::default()
        };
        base_scene.materials.insert(mat_static, MaterialGraph::principled([0.2, 0.3, 0.4]));
        base_scene.materials.insert(mat_dyn, MaterialGraph::principled([0.9, 0.1, 0.1]));
        base_scene.meshes.insert(mesh_static, sample_mesh(0.0, mat_static));
        base_scene.meshes.insert(mesh_dyn, sample_mesh(2.0, mat_dyn));
        let mut e_static = Entity::new(ent_static_id);
        e_static.geometry = mesh_static;
        let mut e_dyn = Entity::new(ent_dyn_id);
        e_dyn.geometry = mesh_dyn;
        let e_light = Entity::new(light_id);
        base_scene.entities.insert(ent_static_id, e_static.clone());
        base_scene.entities.insert(ent_dyn_id, e_dyn.clone());
        base_scene.entities.insert(light_id, e_light.clone());
        base_scene.lights.insert(
            light_id,
            Light {
                entity: light_id,
                kind: 1,
                flags: 0,
                rgb: [1.0, 1.0, 1.0],
                energy: 100.0,
                size_x: 0.0,
                size_y: 0.0,
                radius: 0.1,
                spot_angle: 0.0,
                blend: 0.0,
                sun_angle: 0.0,
                shader: NULL,
                options: NULL,
            },
        );
        base_scene.assets.0.insert(asset_static, b"STATIC".to_vec().into());
        base_scene.assets.0.insert(asset_dyn, b"OLD_DYN".to_vec().into());

        let base_snap = base_scene.clone().build().expect("base build");

        // A directory can contain two rows that share the same light slab.
        // Replacing one row must preserve that shared record and its byte count.
        let light_alias = [31; 16];
        let mut aliases = base_scene.clone();
        aliases.lights.insert(light_alias, aliases.lights[&light_id].clone());
        let alias_base = aliases.clone().build().expect("shared light");
        let mut light = aliases.lights[&light_id].clone();
        light.energy = 77.;
        aliases.lights.insert(light_id, light.clone());
        aliases.frame = 2;
        let patched_aliases = alias_base.patch_incremental(SnapshotPatch {
            frame: Some(2),
            lights_put: vec![(light_id, light)],
            ..SnapshotPatch::default()
        }).expect("light patch");
        let full_aliases = aliases.build().expect("full shared light");
        assert_eq!(patched_aliases.descriptor(), full_aliases.descriptor());
        assert!(patched_aliases.slabs().map(Slab::bytes).eq(full_aliases.slabs().map(Slab::bytes)));

        // Frame 2: update dynamic entity transform, dynamic mesh, dynamic material, dynamic light, dynamic asset.
        let mut e_dyn_2 = e_dyn;
        e_dyn_2.transform[3] = 5.0;
        let mesh_dyn_2 = sample_mesh(7.0, mat_dyn);
        let mat_dyn_2 = MaterialGraph::principled([0.1, 0.9, 0.2]);
        let mut light_2 = base_scene.lights[&light_id].clone();
        light_2.energy = 250.0;

        let mut full_deform = base_scene.clone();
        let mut full_scene = base_scene;
        full_scene.frame = 2;
        full_scene.entities.insert(ent_dyn_id, e_dyn_2.clone());
        full_scene.meshes.insert(mesh_dyn, mesh_dyn_2.clone());
        full_scene.materials.insert(mat_dyn, mat_dyn_2.clone());
        full_scene.lights.insert(light_id, light_2.clone());
        full_scene.assets.0.remove(&asset_dyn);
        full_scene.assets.0.insert(asset_dyn, b"NEW_DYN".to_vec().into());
        let expected = full_scene.build().expect("full frame 2 build");

        let patch = SnapshotPatch {
            frame: Some(2),
            entities_put: vec![e_dyn_2],
            meshes_put: vec![(mesh_dyn, mesh_dyn_2)],
            materials_put: vec![(mat_dyn, mat_dyn_2)],
            lights_put: vec![(light_id, light_2)],
            assets_put: vec![(asset_dyn, b"NEW_DYN".to_vec())],
            ..SnapshotPatch::default()
        };
        let patched = base_snap.patch_incremental(patch).expect("incremental patch");

        assert_eq!(patched.root(), expected.root(), "root hash mismatch");
        assert_eq!(patched.descriptor(), expected.descriptor(), "descriptor mismatch");
        assert_eq!(patched.slabs().len(), expected.slabs().len());
        let desc = patched.descriptor();
        Validated::new(&desc, patched.slabs().map(Slab::bytes)).expect("patched validates");

        // Verify the unchanged static mesh's position slab pointer is literally shared with base_snap.
        let static_base_rec = base_snap.mesh(mesh_static).unwrap();
        let static_patched_rec = patched.mesh(mesh_static).unwrap();
        assert_eq!(static_base_rec.positions, static_patched_rec.positions);
        assert!(std::ptr::eq(
            base_snap.bytes(static_base_rec.positions).unwrap().as_ptr(),
            patched.bytes(static_patched_rec.positions).unwrap().as_ptr(),
        ));

        // Verify MeshDeformPatch + assets_put_prehashed produces bit-exact root hash
        // and shares topology/UV/material/flag slab pointers with the base snapshot.
        let mut deform_mesh = sample_mesh(11.0, mat_dyn);
        deform_mesh.normals = vec![[0.0, 1.0, 0.0]; 3].into();
        let prehashed_bytes = b"PREHASHED_ATTR".to_vec();
        let prehashed_h =
            wire::slab_hash(13, 1, 1, prehashed_bytes.len() as u64, &prehashed_bytes);
        full_deform.frame = 3;
        full_deform.meshes.insert(mesh_dyn, deform_mesh.clone());
        full_deform.assets.0.insert(asset_dyn, prehashed_bytes.clone().into());
        let expected_deform = full_deform.build().expect("expected deform build");
        let p_bytes: Vec<u8> = deform_mesh
            .positions
            .iter()
            .flatten()
            .flat_map(|&v| (if v == 0.0 { 0.0f32 } else { v }).to_le_bytes())
            .collect();
        let pos_h = wire::slab_hash(13, 7, 12, deform_mesh.positions.len() as u64, &p_bytes);
        let deform_patch = SnapshotPatch {
            frame: Some(3),
            meshes_deform_put: vec![MeshDeformPatch {
                id: mesh_dyn,
                positions: deform_mesh.positions,
                positions_hash: Some(pos_h),
                normals: deform_mesh.normals.into_vec(),
                corner_normals: false,
                attrs: None,
            }],
            assets_put_prehashed: vec![(asset_dyn, prehashed_h, prehashed_bytes)],
            ..SnapshotPatch::default()
        };
        let patched_deform = base_snap
            .patch_incremental(deform_patch)
            .expect("deform incremental patch");
        assert_eq!(patched_deform.root(), expected_deform.root());
        let base_dyn_rec = base_snap.mesh(mesh_dyn).unwrap();
        let next_dyn_rec = patched_deform.mesh(mesh_dyn).unwrap();
        assert_eq!(base_dyn_rec.indices, next_dyn_rec.indices);
        assert!(std::ptr::eq(
            base_snap.bytes(base_dyn_rec.indices).unwrap().as_ptr(),
            patched_deform.bytes(next_dyn_rec.indices).unwrap().as_ptr(),
        ));
    }


}
