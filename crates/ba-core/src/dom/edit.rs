//! A scoped SDNA edit. Only changed payloads are materialized while staging.
//! DATA blocks must follow their ID, and their addresses are only unique within it.
use super::{Kind, Result, ShimError};
use ba_blend::{AddedBlockSpec, Blend, BlockDelta, BlockMeta, Endian, Value, codec::{BlockPayload, SharedDataRun}};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct Key {
    pub owner: u64,
    pub old: u64,
    data: bool,
}

impl Key {
    pub fn old(self) -> u64 {
        self.old
    }
    pub fn is_data(self) -> bool {
        self.data
    }
    pub fn id(old: u64) -> Self {
        Self {
            owner: old,
            old,
            data: false,
        }
    }
    pub fn data(owner: u64, old: u64) -> Self {
        Self {
            owner,
            old,
            data: true,
        }
    }
    pub fn value<'a>(self, file: &'a Blend<'_>) -> Result<Value<'a>> {
        let owner = file
            .get(self.owner)
            .ok_or_else(|| ShimError::removed("missing owning ID"))?;
        if !self.data {
            return Ok(owner);
        }
        owner
            .local_get(self.old)
            .ok_or_else(|| ShimError::removed("missing owned DATA"))
    }
}

/// Semantic mutations recorded while staging, so persistent collection, view
/// layer and object-membership indexes update incrementally instead of
/// rescanning the document.
#[derive(Clone, Debug)]
pub(super) enum CacheOp {
    ObjectCreated { old: u64 },
    ObjectDeleted { old: u64 },
    CollectionLinkAdded { collection: Key, link: u64, object: u64 },
    CollectionLinkRemoved { collection: Key, link: u64, object: u64 },
    CollectionChildAdded { collection: Key, link: u64, child: u64 },
    CollectionChildRemoved { collection: Key, link: u64, child: u64 },
    ViewBaseAdded { view_layer: Key, base: u64, object: u64, selected: bool },
    ViewBaseRemoved { view_layer: Key, base: u64, object: u64 },
    CollectionDeleted { key: Key },
}

pub(super) struct EditFinish {
    pub delta: BlockDelta,
    pub added: Vec<Key>,
    pub deleted: Vec<Key>,
    pub changed_keys: Vec<Key>,
    pub ops: Vec<CacheOp>,
    pub next_addr: u64,
    pub object_transforms_only: bool,
    pub pose_transforms_only: bool,
    pub object_names_only: bool,
    pub local_modifier_only: bool,
    pub plain_objects: Option<(Vec<u64>, Vec<u64>)>,
    pub mesh_rows: super::MeshRows,
    pub mesh_topology: Option<(u64, super::MeshTopologyProof)>,
    pub topology_neutral: bool,
    pub metadata_only: bool,
    pub pose_driver_only: bool,
}

pub(super) struct Edit<'a> {
    pub file: &'a Blend<'static>,
    cache: Option<Arc<super::DomCache>>,
    added_blocks: HashMap<Key, BlockMeta>,
    changed: HashMap<Key, Vec<u8>>,
    shared: HashMap<Key, BlockPayload>,
    mesh_copies: Vec<(u64, u64)>,
    mesh_rows: super::MeshRows,
    mesh_topology: Option<(u64, super::MeshTopologyProof)>,
    topology_neutral: bool,
    metadata_only: bool,
    pose_driver_only: bool,
    default_materials: Vec<u64>,
    appended_data: Vec<AddedBlockSpec>,
    shared_data_runs: Vec<SharedDataRun>,
    added: Vec<Key>,
    deleted: HashSet<Key>,
    ops: Vec<CacheOp>,
    next: u64,
}

impl<'a> Edit<'a> {
    pub fn new(file: &'a Blend<'static>) -> Self {
        let max = file
            .blocks()
            .iter()
            .map(|b| b.old)
            .max()
            .unwrap_or(0);
        let next = (max.saturating_add(0x1000).saturating_add(7)) & !7;
        Self::with_next(file, None, next.max(max.saturating_add(8)))
    }

    pub(super) fn with_cache(file: &'a Blend<'static>, cache: Arc<super::DomCache>, next: u64) -> Self {
        Self::with_next(file, Some(cache), next)
    }

    pub(super) fn with_next(file: &'a Blend<'static>, cache: Option<Arc<super::DomCache>>, next: u64) -> Self {
        Self {
            file,
            cache,
            added_blocks: HashMap::default(),
            changed: HashMap::default(),
            shared: HashMap::default(),
            mesh_copies: Vec::new(),
            mesh_rows: Default::default(),
            mesh_topology: None,
            topology_neutral: false,
            metadata_only: false,
            pose_driver_only: false,
            default_materials: Vec::new(),
            appended_data: Vec::new(),
            shared_data_runs: Vec::new(),
            added: Vec::new(),
            deleted: HashSet::default(),
            ops: Vec::new(),
            next,
        }
    }

    pub fn value(&self, key: Key) -> Result<Value<'a>> {
        key.value(self.file)
    }

    pub(super) fn read_action(&self, value: Value<'_>) -> Option<Arc<ba_blend::rig::Action>> {
        match self.cache.as_ref() {
            Some(cache) => cache.action_reads.get(value),
            None => ba_blend::rig::action(value).map(Arc::new),
        }
    }

    fn exists_id(&self, id: u64) -> bool {
        if self.deleted.contains(&Key::id(id)) {
            return false;
        }
        self.added_blocks.contains_key(&Key::id(id)) || self.file.get(id).is_some()
    }

    fn insert(
        &mut self,
        owner: Option<u64>,
        code: [u8; 4],
        sdna: usize,
        count: usize,
        len: usize,
    ) -> Result<Key> {
        if let Some(id) = owner
            && !self.exists_id(id)
        {
            return Err(ShimError::removed("unknown DATA owner"));
        }
        if i64::try_from(len).is_err() || i64::try_from(count).is_err() || count == 0 {
            return Err(ShimError::range("invalid block size"));
        }
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(len)
            .map_err(|_| ShimError::range("out of memory allocating block"))?;
        payload.resize(len, 0);
        let key = self.reserve(owner, code, sdna, count, len)?;
        self.changed.insert(key, payload);
        Ok(key)
    }

    fn reserve(&mut self, owner: Option<u64>, code: [u8; 4], sdna: usize, count: usize, len: usize) -> Result<Key> {
        let old = self.next;
        self.next = old
            .checked_add(8)
            .ok_or_else(|| ShimError::range("address space exhausted"))?;
        let key = owner.map_or_else(|| Key::id(old), |id| Key::data(id, old));
        self.added_blocks.insert(
            key,
            BlockMeta {
                code,
                old,
                sdna,
                count,
                len,
            },
        );
        self.added.push(key);
        Ok(key)
    }

    /// Retain private evaluated edits when the authored owner was not reevaluated.
    pub(super) fn replay_graph_owner(&mut self, owner: u64, base: &Blend<'_>, edited: &Blend<'_>) -> Result<()> {
        let id = Key::id(owner);
        let Some(payload) = edited.id_payload(owner) else { return Ok(()); };
        if base.id_payload(owner).is_some_and(|before| before != payload) {
            self.bytes_mut(id)?.copy_from_slice(payload);
        }
        for (meta, payload) in edited.owned_data(owner) {
            if meta.old == 0 { continue; }
            let key = Key::data(owner, meta.old);
            if let Some(previous) = base.local_block_meta(owner, meta.old) {
                if previous == meta && base.local_payload(owner, meta.old).is_some_and(|before| before != payload) {
                    self.bytes_mut(key)?.copy_from_slice(payload);
                }
            } else {
                self.next = self.next.max(meta.old.checked_add(8)
                    .ok_or_else(|| ShimError::range("address space exhausted"))?);
                self.added_blocks.insert(key, meta);
                self.added.push(key);
                self.changed.insert(key, payload.to_vec());
            }
        }
        for (meta, _) in base.owned_data(owner) {
            if meta.old != 0 && edited.local_block_meta(owner, meta.old).is_none() {
                self.delete(Key::data(owner, meta.old))?;
            }
        }
        Ok(())
    }

    /// Insert an existing ID block payload with the next allocated address.
    pub(super) fn add_raw_id(
        &mut self,
        code: [u8; 4],
        sdna: usize,
        count: usize,
        len: usize,
        payload: &[u8],
    ) -> Result<Key> {
        let key = self.insert(None, code, sdna, count, len)?;
        let dst = self.bytes_mut(key)?;
        if payload.len() != dst.len() {
            return Err(ShimError::range("invalid ID block payload size"));
        }
        dst.copy_from_slice(payload);
        Ok(key)
    }

    pub fn add_id(&mut self, kind: Kind, name: &str) -> Result<Key> {
        let code = kind.code();
        if code.len() != 2 || name.is_empty() {
            return Err(ShimError::value("expected a named ID"));
        }
        let mut tag = [0; 4];
        tag[..2].copy_from_slice(code.as_bytes());
        let sdna = self.schema(kind.sdna())?;
        let len = self.file.dna().structure(sdna).unwrap().size;
        let key = self.insert(None, tag, sdna, 1, len)?;
        self.string(key, "id.name", &format!("{code}{name}"))?;
        // Match Blender 5.3 starting user counts: Scenes start at 1, Texts
        // start with a fake user (id.flag |= 512, us = 1), and newly created
        // unlinked datablocks (meshes, objects, materials, cameras, lights,
        // collections, etc.) start at 0 until referenced.
        match kind {
            Kind::Scene => {
                self.int(key, "id.us", 1)?;
            }
            Kind::Text => {
                self.int(key, "id.flag", 512)?;
                self.int(key, "id.us", 1)?;
            }
            _ => {
                self.int(key, "id.us", 0)?;
            }
        }
        Ok(key)
    }

    fn schema(&self, ty: &str) -> Result<usize> {
        self.file
            .dna()
            .find(ty)
            .ok_or_else(|| ShimError::unsupported(format!("missing SDNA type {ty}")))
    }

    pub fn add(&mut self, owner: u64, ty: &str, count: usize) -> Result<Key> {
        let sdna = self.schema(ty)?;
        let len = self
            .file
            .dna()
            .structure(sdna)
            .unwrap()
            .size
            .checked_mul(count)
            .ok_or_else(|| ShimError::range("block size overflow"))?;
        self.insert(Some(owner), *b"DATA", sdna, count, len)
    }

    pub(super) fn raw_zeroed(&mut self, owner: u64, len: usize) -> Result<Key> {
        let len = len.checked_next_multiple_of(4).ok_or_else(|| ShimError::range("block size overflow"))?;
        self.insert(Some(owner), *b"DATA", 0, 1, len)
    }

    pub fn raw(&mut self, owner: u64, bytes: &[u8]) -> Result<Key> {
        let key = self.raw_zeroed(owner, bytes.len())?;
        self.bytes_mut(key)?[..bytes.len()].copy_from_slice(bytes);
        Ok(key)
    }

    /// Store an owned, NUL-terminated SDNA string without an intermediate copy.
    pub(super) fn c_string(&mut self, owner: u64, text: &str) -> Result<Key> {
        let key = self.insert(Some(owner), *b"DATA", 0, 1, (text.len() + 1).next_multiple_of(4))?;
        self.bytes_mut(key)?[..text.len()].copy_from_slice(text.as_bytes());
        Ok(key)
    }

    pub(super) fn default_shader_tree_cache(&self) -> Option<Arc<super::DomCache>> {
        self.cache.clone()
    }

    pub(super) fn add_owned_raw_data(&mut self, owner: u64, mut bytes: Vec<u8>) -> Result<Key> {
        let len = bytes.len().checked_next_multiple_of(4)
            .ok_or_else(|| ShimError::range("block size overflow"))?;
        bytes.resize(len, 0);
        self.add_shared_data(owner, 0, 1, bytes.into())
    }

    pub(super) fn add_shared_data(
        &mut self, owner: u64, sdna: usize, count: usize, payload: BlockPayload,
    ) -> Result<Key> {
        if !self.exists_id(owner) {
            return Err(ShimError::removed("unknown DATA owner"));
        }
        let key = self.reserve(Some(owner), *b"DATA", sdna, count, payload.len())?;
        self.shared.insert(key, payload);
        Ok(key)
    }

    /// Append DATA that will not be edited again in this transaction. Store it
    /// directly in delta order instead of staging each new address in maps.
    pub(super) fn append_data_batch(
        &mut self, owner: u64, sdna: usize, blocks: impl ExactSizeIterator<Item = (usize, BlockPayload)>,
    ) -> Result<u64> {
        if !self.exists_id(owner) {
            return Err(ShimError::removed("unknown DATA owner"));
        }
        let first = self.next;
        let bytes = u64::try_from(blocks.len()).ok().and_then(|n| n.checked_mul(8))
            .ok_or_else(|| ShimError::range("address space exhausted"))?;
        self.next = self.next.checked_add(bytes)
            .ok_or_else(|| ShimError::range("address space exhausted"))?;
        self.appended_data.extend(blocks.enumerate().map(|(index, (count, payload))| AddedBlockSpec {
            owner: Some(owner), code: *b"DATA", old: first + index as u64 * 8, sdna, count, payload,
        }));
        Ok(first)
    }

    pub(super) fn set_shared_data_run(&mut self, run: SharedDataRun) {
        self.shared_data_runs.push(run);
    }

    pub(super) fn next_address(&self) -> u64 {
        self.next
    }

    /// Reserve staging capacity and return the start of the next sequential
    /// DATA addresses, so a template can relocate before inserting payloads.
    pub(super) fn prepare_shared_data(&mut self, count: usize) -> Result<u64> {
        let bytes = u64::try_from(count).ok().and_then(|n| n.checked_mul(8))
            .ok_or_else(|| ShimError::range("address space exhausted"))?;
        self.next.checked_add(bytes).ok_or_else(|| ShimError::range("address space exhausted"))?;
        self.added_blocks.reserve(count);
        self.added.reserve(count);
        self.shared.reserve(count);
        Ok(self.next)
    }

    pub(super) fn note_mesh_topology(&mut self, old: u64, proof: super::MeshTopologyProof) {
        self.mesh_topology = Some((old, proof));
    }

    pub(super) fn note_topology_neutral(&mut self) {
        self.topology_neutral = true;
    }

    pub(super) fn note_metadata_only(&mut self) {
        self.metadata_only = true;
    }

    pub(super) fn note_pose_driver(&mut self) {
        self.pose_driver_only = true;
    }

    pub(super) fn note_mesh_row(&mut self, old: u64, kind: super::MeshEditKind, rows: std::ops::Range<usize>) {
        self.mesh_rows.entry((old, kind)).or_default().insert(rows);
    }

    /// Consume addresses of DATA blocks replaced before a buffered edit was published.
    /// Keeping the sequence preserves the stream that immediate edits would save.
    pub(super) fn skip_block_addresses(&mut self, count: usize) -> Result<()> {
        self.next = u64::try_from(count).ok().and_then(|n| n.checked_mul(8))
            .and_then(|n| self.next.checked_add(n))
            .ok_or_else(|| ShimError::range("address space exhausted"))?;
        Ok(())
    }

    pub(super) fn note_mesh_copy(&mut self, copy: u64, original: u64) {
        self.mesh_copies.push((copy, original));
    }

    pub(super) fn note_default_material(&mut self, old: u64) {
        self.default_materials.push(old);
    }

    pub fn delete(&mut self, key: Key) -> Result<()> {
        self.block(key)?;
        self.deleted.insert(key);
        Ok(())
    }

    fn block(&self, key: Key) -> Result<BlockMeta> {
        if self.deleted.contains(&key) || self.deleted.contains(&Key::id(key.owner)) {
            return Err(ShimError::removed("block no longer exists"));
        }
        if let Some(block) = self.added_blocks.get(&key) {
            return Ok(*block);
        }
        if key.data {
            if self.file.id_block_meta(key.owner).is_none() {
                return Err(ShimError::removed("missing owning ID"));
            }
            return self
                .file
                .local_block_meta(key.owner, key.old)
                .ok_or_else(|| ShimError::removed("block no longer exists"));
        }
        self.file
            .id_block_meta(key.old)
            .ok_or_else(|| ShimError::removed("block no longer exists"))
    }
    fn existing_payload(&self, key: Key) -> Result<&[u8]> {
        if key.data {
            self.file
                .local_payload(key.owner, key.old)
                .ok_or_else(|| ShimError::removed("block no longer exists"))
        } else {
            self.file
                .id_payload(key.old)
                .ok_or_else(|| ShimError::removed("block no longer exists"))
        }
    }
    pub fn bytes(&self, key: Key) -> Result<&[u8]> {
        let _ = self.block(key)?;
        if let Some(buf) = self.changed.get(&key) {
            return Ok(buf.as_slice());
        }
        if let Some(buf) = self.shared.get(&key) {
            return Ok(buf);
        }
        self.existing_payload(key)
    }
    pub fn bytes_mut(&mut self, key: Key) -> Result<&mut [u8]> {
        let _ = self.block(key)?;
        if !self.changed.contains_key(&key) {
            let copy = match self.shared.remove(&key) {
                Some(payload) => payload.to_vec(),
                None => self.existing_payload(key)?.to_vec(),
            };
            self.changed.insert(key, copy);
        }
        Ok(self.changed.get_mut(&key).unwrap().as_mut_slice())
    }

    /// Patch DATA without materializing its untouched bytes.
    pub(super) fn patch_data(&mut self, key: Key, offset: usize, bytes: &[u8]) -> Result<()> {
        let block = self.block(key)?;
        let end = offset.checked_add(bytes.len())
            .filter(|&end| end <= block.len)
            .ok_or_else(|| ShimError::range("mesh buffer extends past data block"))?;
        if let Some(buf) = self.changed.get_mut(&key) {
            buf[offset..end].copy_from_slice(bytes);
            return Ok(());
        }
        let staged = self.shared.remove(&key);
        let was_staged = staged.is_some();
        let mut payload = staged.or_else(|| self.file.shared_local_payload(key.owner, key.old))
            .ok_or_else(|| ShimError::removed("missing owned DATA"))?;
        let mut input = bytes;
        let same = payload.slice(offset..end).unwrap().chunks().all(|chunk| {
            let (current, tail) = input.split_at(chunk.len());
            input = tail;
            current == chunk
        });
        if !same {
            payload.write_at(offset, bytes).unwrap();
            self.shared.insert(key, payload);
        } else if was_staged {
            self.shared.insert(key, payload);
        }
        Ok(())
    }

    pub(super) fn set_shared_data(&mut self, key: Key, payload: BlockPayload) -> Result<()> {
        let block = self.block(key)?;
        // A file pads its blocks to the alignment, so a byte column may end inside the last word.
        let padding = block.len.checked_sub(payload.len()).filter(|&n| key.is_data() && n < 8)
            .ok_or_else(|| ShimError::range("edited DATA block length mismatch"))?;
        if padding != 0 {
            let mut offset = 0;
            for chunk in payload.chunks() {
                self.patch_data(key, offset, chunk)?;
                offset += chunk.len();
            }
            return Ok(());
        }
        self.changed.remove(&key);
        self.shared.insert(key, payload);
        Ok(())
    }

    /// Replace a raw DATA block with an already encoded owned buffer.
    pub(super) fn replace_raw_data(&mut self, key: Key, bytes: Vec<u8>) -> Result<()> {
        let block = self.block(key)?;
        if block.len != bytes.len() {
            return Err(ShimError::range("edited block length mismatch"));
        }
        if self.shared.get(&key).is_some() || self.changed.get(&key).is_some() {
            return self.patch_data(key, 0, &bytes);
        }
        let mut current = self.file.shared_local_payload(key.owner, key.old)
            .ok_or_else(|| ShimError::removed("missing owned DATA"))?;
        if current.replace_column(bytes) {
            self.shared.insert(key, current);
        }
        Ok(())
    }

    pub(super) fn note_position_column(&mut self, key: Key, count: usize) {
        let Some(after) = self.shared.get(&key) else {
            if self.changed.contains_key(&key) {
                self.note_mesh_row(key.owner, super::MeshEditKind::Positions, 0..count);
            }
            return;
        };
        let Some(before) = self.file.shared_local_payload(key.owner, key.old) else {
            self.note_mesh_row(key.owner, super::MeshEditKind::Positions, 0..count);
            return;
        };
        let mut dirty = super::MeshRowRanges::default();
        let mut changed_rows = 0;
        let max_sparse_rows = (count / 4).max(256);
        // The immutable payload's page tree already knows which pages to
        // compare. Clip to complete float3 rows, including page straddlers.
        let complete = after.visit_dirty_pages(&before, |page| {
            let start = page.start / 12;
            let end = page.end.div_ceil(12).min(count);
            const MAX: usize = 4096 + 24;
            let mut old = [0; MAX];
            let mut new = [0; MAX];
            let len = (end - start) * 12;
            if len > MAX || before.read_at(start * 12, &mut old[..len]).is_none()
                || after.read_at(start * 12, &mut new[..len]).is_none()
            {
                return false;
            }
            for (i, (a, b)) in old[..len].chunks_exact(12).zip(new[..len].chunks_exact(12)).enumerate() {
                if a != b {
                    changed_rows += 1;
                    if changed_rows > max_sparse_rows { return false; }
                    dirty.insert(start + i..start + i + 1);
                }
            }
            true
        });
        if complete == Some(true) {
            for span in dirty.spans() {
                self.note_mesh_row(key.owner, super::MeshEditKind::Positions, span);
            }
        } else {
            self.note_mesh_row(key.owner, super::MeshEditKind::Positions, 0..count);
        }
    }

    fn range(&self, key: Key, path: &str) -> Result<std::ops::Range<usize>> {
        let dna = self.file.dna();
        let mut sdna = self.block(key)?.sdna;
        let mut start = 0;
        let mut parts = path.split('.').peekable();
        while let Some(name) = parts.next() {
            let field = dna
                .field(sdna, name)
                .ok_or_else(|| ShimError::missing(format!("unknown SDNA field {path}")))?;
            start += field.offset;
            if parts.peek().is_none() {
                return Ok(start..start + field.size);
            }
            if field.pointer {
                return Err(ShimError::value("cannot descend into a pointer"));
            }
            sdna = self.schema(dna.type_name(field.ty))?;
        }
        Err(ShimError::missing("empty SDNA path"))
    }

    pub fn field(&mut self, key: Key, path: &str) -> Result<&mut [u8]> {
        let range = self.range(key, path)?;
        self.bytes_mut(key)?
            .get_mut(range)
            .ok_or_else(|| ShimError::range("field outside block"))
    }

    /// Write the low bit of one byte-sized field across DATA blocks of one owner.
    pub(super) fn flag_column(&mut self, owner: u64, changes: &[(u64, bool)], field: &str) -> Result<()> {
        let Some(&(first, _)) = changes.first() else { return Ok(()); };
        let dna = self.file.dna();
        let first_block = self.block(Key::data(owner, first))?;
        let layout = dna.field(first_block.sdna, field)
            .ok_or_else(|| ShimError::missing(format!("unknown SDNA field {field}")))?;
        if layout.size == 0 || layout.pointer {
            return Err(ShimError::invalid(format!("invalid flag field {field}")));
        }
        let little = self.file.header().endian == Endian::Little;
        let offset = if little { layout.offset } else { layout.offset + layout.size - 1 };
        let sdna = first_block.sdna;
        let len = first_block.len;
        for &(base, select) in changes {
            let key = Key::data(owner, base);
            if let Some(buf) = self.changed.get_mut(&key) {
                let byte = buf.get_mut(offset)
                    .ok_or_else(|| ShimError::range("field outside block"))?;
                *byte = (*byte & !1) | u8::from(select);
                continue;
            }
            if let Some(payload) = self.shared.get_mut(&key) {
                let mut byte = [0u8; 1];
                payload.read_at(offset, &mut byte)
                    .ok_or_else(|| ShimError::range("field outside block"))?;
                let next = (byte[0] & !1) | u8::from(select);
                if next != byte[0] {
                    payload.write_at(offset, &[next])
                        .ok_or_else(|| ShimError::range("field outside block"))?;
                }
                continue;
            }
            let block = self.block(key)?;
            if block.sdna != sdna || block.len != len {
                return Err(ShimError::invalid("flag column blocks have different layouts"));
            }
            let Some(mut payload) = self.file.shared_local_payload(owner, base) else {
                let dst = self.field(key, field)?;
                let low = if little { dst.first_mut() } else { dst.last_mut() }
                    .ok_or_else(|| ShimError::invalid("empty flag field"))?;
                *low = (*low & !1) | u8::from(select);
                continue;
            };
            let mut byte = [0u8; 1];
            payload.read_at(offset, &mut byte)
                .ok_or_else(|| ShimError::range("field outside block"))?;
            let next = (byte[0] & !1) | u8::from(select);
            if next != byte[0] {
                payload.write_at(offset, &[next])
                    .ok_or_else(|| ShimError::range("field outside block"))?;
                self.shared.insert(key, payload);
            }
        }
        Ok(())
    }

    /// Write an integer field across DATA blocks of one owner without per-block lookups.
    pub(super) fn word_column(&mut self, owner: u64, changes: &[(u64, i64)], field: &str) -> Result<()> {
        let Some(&(first, _)) = changes.first() else { return Ok(()); };
        let dna = self.file.dna();
        let first_block = self.block(Key::data(owner, first))?;
        let layout = dna.field(first_block.sdna, field)
            .ok_or_else(|| ShimError::missing(format!("unknown SDNA field {field}")))?;
        if layout.size == 0 || layout.size > 4 || layout.pointer {
            return Err(ShimError::invalid(format!("invalid word field {field}")));
        }
        let little = self.file.header().endian == Endian::Little;
        let offset = layout.offset;
        let size = layout.size;
        let sdna = first_block.sdna;
        let len = first_block.len;
        for &(base, value) in changes {
            let key = Key::data(owner, base);
            let mut bytes = [0u8; 4];
            bytes[..size].copy_from_slice(&(value as u64).to_le_bytes()[..size]);
            if !little {
                bytes[..size].reverse();
            }
            if let Some(buf) = self.changed.get_mut(&key) {
                let dst = buf.get_mut(offset..offset + size)
                    .ok_or_else(|| ShimError::range("field outside block"))?;
                if dst != &bytes[..size] {
                    dst.copy_from_slice(&bytes[..size]);
                }
                continue;
            }
            if let Some(payload) = self.shared.get_mut(&key) {
                let mut current = [0u8; 4];
                payload.read_at(offset, &mut current[..size])
                    .ok_or_else(|| ShimError::range("field outside block"))?;
                if current[..size] != bytes[..size] {
                    payload.write_at(offset, &bytes[..size])
                        .ok_or_else(|| ShimError::range("field outside block"))?;
                }
                continue;
            }
            let block = self.block(key)?;
            if block.sdna != sdna || block.len != len {
                return Err(ShimError::invalid("word column blocks have different layouts"));
            }
            let Some(mut payload) = self.file.shared_local_payload(owner, base) else {
                let dst = self.field(key, field)?;
                if dst != &bytes[..size] {
                    dst.copy_from_slice(&bytes[..size]);
                }
                continue;
            };
            let mut current = [0u8; 4];
            payload.read_at(offset, &mut current[..size])
                .ok_or_else(|| ShimError::range("field outside block"))?;
            if current[..size] != bytes[..size] {
                payload.write_at(offset, &bytes[..size])
                    .ok_or_else(|| ShimError::range("field outside block"))?;
                self.shared.insert(key, payload);
            }
        }
        Ok(())
    }

    pub fn ptr(&mut self, key: Key, path: &str, addr: u64) -> Result<()> {
        let e = self.file.header().endian;
        let width = self.file.header().pointer_size;
        let dst = self.field(key, path)?;
        if dst.len() != width {
            return Err(ShimError::value("invalid pointer field"));
        }
        write_uint(e, dst, addr)
    }

    pub fn int(&mut self, key: Key, path: &str, value: i64) -> Result<()> {
        let e = self.file.header().endian;
        let dst = self.field(key, path)?;
        let bits = dst.len() * 8;
        if !matches!(bits, 8 | 16 | 32 | 64)
            || (bits < 64 && (value < -(1_i64 << (bits - 1)) || value >= (1_i64 << bits)))
        {
            return Err(ShimError::range(format!("integer outside {path}")));
        }
        write_uint(e, dst, (value as u64) & (u64::MAX >> (64 - bits)))
    }
    pub fn floats(&mut self, key: Key, path: &str, values: &[f32]) -> Result<()> {
        let e = self.file.header().endian;
        let dst = self.field(key, path)?;
        if dst.len() != std::mem::size_of_val(values) || !values.iter().all(|v| v.is_finite()) {
            return Err(ShimError::value(format!("invalid {path} vector")));
        }
        for (chunk, v) in dst.as_chunks_mut::<4>().0.iter_mut().zip(values) {
            write_uint(e, chunk, u64::from(v.to_bits()))?;
        }
        Ok(())
    }
    pub fn string(&mut self, key: Key, path: &str, value: &str) -> Result<()> {
        let dst = self.field(key, path)?;
        if value.len() >= dst.len() || value.contains('\0') {
            return Err(ShimError::value(format!("invalid string for {path}")));
        }
        dst.fill(0);
        dst[..value.len()].copy_from_slice(value.as_bytes());
        Ok(())
    }

    // Derived records embed Link (or a base containing it) at offset 0.
    fn links(&self, key: Key, path: Option<&str>) -> Result<[u64; 2]> {
        let src = self.bytes(key)?;
        let width = self.file.header().pointer_size;
        let range = match path {
            Some(p) => self.range(key, p)?,
            None => 0..2 * width,
        };
        let data = src
            .get(range)
            .filter(|v| v.len() == 2 * width)
            .ok_or_else(|| ShimError::value("invalid ListBase"))?;
        let read = |s: &[u8]| match width {
            4 => u64::from(self.file.header().endian.u32(s.try_into().unwrap())),
            _ => self.file.header().endian.u64(s.try_into().unwrap()),
        };
        Ok([read(&data[..width]), read(&data[width..])])
    }
    fn set_links(&mut self, key: Key, path: Option<&str>, links: [u64; 2]) -> Result<()> {
        let h = self.file.header();
        let range = match path {
            Some(p) => self.range(key, p)?,
            None => 0..2 * h.pointer_size,
        };
        let dst = self
            .bytes_mut(key)?
            .get_mut(range)
            .filter(|v| v.len() == 2 * h.pointer_size)
            .ok_or_else(|| ShimError::value("invalid list link"))?;
        for (chunk, address) in dst.chunks_exact_mut(h.pointer_size).zip(links) {
            write_uint(h.endian, chunk, address)?;
        }
        Ok(())
    }
    pub fn push(&mut self, parent: Key, list: &str, item: Key) -> Result<()> {
        let [first, last] = self.links(parent, Some(list))?;
        if parent.owner != item.owner
            || first == item.old
            || last == item.old
            || self.links(item, None)? != [0, 0]
            || (first == 0) != (last == 0)
        {
            return Err(ShimError::value("invalid list append"));
        }
        if last != 0 {
            let tail = Key::data(parent.owner, last);
            let [next, prev] = self.links(tail, None)?;
            if next != 0 {
                return Err(ShimError::value("invalid list tail"));
            }
            self.set_links(tail, None, [item.old, prev])?;
        }
        self.set_links(item, None, [0, last])?;
        self.set_links(
            parent,
            Some(list),
            [if first == 0 { item.old } else { first }, item.old],
        )
    }
    pub(super) fn prepend(&mut self, parent: Key, list: &str, item: Key) -> Result<()> {
        let [first, last] = self.links(parent, Some(list))?;
        if parent.owner != item.owner
            || first == item.old
            || last == item.old
            || self.links(item, None)? != [0, 0]
            || (first == 0) != (last == 0)
        {
            return Err(ShimError::value("invalid list prepend"));
        }
        if first != 0 {
            let head = Key::data(parent.owner, first);
            let [next, prev] = self.links(head, None)?;
            if prev != 0 {
                return Err(ShimError::value("invalid list head"));
            }
            self.set_links(head, None, [next, item.old])?;
        }
        self.set_links(item, None, [first, 0])?;
        self.set_links(parent, Some(list), [item.old, if last == 0 { item.old } else { last }])
    }
    pub fn unlink(&mut self, parent: Key, list: &str, item: Key) -> Result<()> {
        let [mut first, mut last] = self.links(parent, Some(list))?;
        let [next, prev] = self.links(item, None)?;
        if parent.owner != item.owner
            || (first == item.old) != (prev == 0)
            || (last == item.old) != (next == 0)
        {
            return Err(ShimError::value("not a member of this list"));
        }
        if prev == 0 {
            first = next;
        } else {
            let before = Key::data(parent.owner, prev);
            let [old, p] = self.links(before, None)?;
            if old != item.old {
                return Err(ShimError::value("broken list link"));
            }
            self.set_links(before, None, [next, p])?;
        }
        if next == 0 {
            last = prev;
        } else {
            let after = Key::data(parent.owner, next);
            let [n, old] = self.links(after, None)?;
            if old != item.old {
                return Err(ShimError::value("broken list link"));
            }
            self.set_links(after, None, [n, prev])?;
        }
        self.set_links(item, None, [0, 0])?;
        self.set_links(parent, Some(list), [first, last])
    }

    pub(super) fn note_object_created(&mut self, old: u64) {
        self.ops.push(CacheOp::ObjectCreated { old });
    }
    pub(super) fn note_object_deleted(&mut self, old: u64) {
        self.ops.push(CacheOp::ObjectDeleted { old });
    }
    pub(super) fn note_collection_link_added(
        &mut self,
        collection: Key,
        link: u64,
        object: u64,
    ) {
        self.ops.push(CacheOp::CollectionLinkAdded {
            collection,
            link,
            object,
        });
    }
    pub(super) fn note_collection_link_removed(
        &mut self,
        collection: Key,
        link: u64,
        object: u64,
    ) {
        self.ops.push(CacheOp::CollectionLinkRemoved {
            collection,
            link,
            object,
        });
    }
    pub(super) fn note_collection_child_added(
        &mut self,
        collection: Key,
        link: u64,
        child: u64,
    ) {
        self.ops.push(CacheOp::CollectionChildAdded {
            collection,
            link,
            child,
        });
    }
    pub(super) fn note_collection_child_removed(
        &mut self,
        collection: Key,
        link: u64,
        child: u64,
    ) {
        self.ops.push(CacheOp::CollectionChildRemoved {
            collection,
            link,
            child,
        });
    }
    pub(super) fn note_view_base_added(&mut self, view_layer: Key, base: u64, object: u64, selected: bool) {
        self.ops.push(CacheOp::ViewBaseAdded { view_layer, base, object, selected });
    }
    pub(super) fn note_view_base_removed(
        &mut self,
        view_layer: Key,
        base: u64,
        object: u64,
    ) {
        self.ops.push(CacheOp::ViewBaseRemoved {
            view_layer,
            base,
            object,
        });
    }
    pub(super) fn note_collection_deleted(&mut self, key: Key) {
        self.ops.push(CacheOp::CollectionDeleted { key });
    }

    pub(super) fn collection_data(&self, key: Key) -> Result<Arc<super::CollectionData>> {
        let value = self.value(key)?;
        Ok(super::collection_data(self.cache.as_deref(), key, value))
    }
    pub(super) fn view_data(&self, key: Key) -> Result<Arc<super::ViewData>> {
        let value = self.value(key)?;
        Ok(super::view_data(self.cache.as_deref(), key, value))
    }

    pub fn finish(self) -> Result<Vec<u8>> {
        let file = self.file;
        let finish = self.finish_meta()?;
        if finish.delta.is_empty() {
            return Ok(file.to_bytes(ba_blend::Compression::Raw)?);
        }
        let next = file.with_delta(finish.delta)?;
        Ok(next.into_bytes(ba_blend::Compression::Raw)?)
    }

    pub(super) fn finish_meta(mut self) -> Result<EditFinish> {
        let mut delta = BlockDelta {
            mesh_copies: std::mem::take(&mut self.mesh_copies),
            default_materials: std::mem::take(&mut self.default_materials),
            shared_data_runs: std::mem::take(&mut self.shared_data_runs),
            ..Default::default()
        };
        let mut added = std::mem::take(&mut self.added);
        let mut deleted = Vec::with_capacity(self.deleted.len());
        if !self.deleted.is_empty() {
            added.retain(|key| {
                let live = !self.deleted.contains(key) && !self.deleted.contains(&Key::id(key.owner));
                if !live {
                    self.changed.remove(key);
                }
                live
            });
        }
        delta.added.reserve_exact(added.len());

        for &key in &added {
            let meta = self.added_blocks[&key];
            let payload = self.shared.remove(&key).or_else(|| self.changed.remove(&key).map(BlockPayload::from))
                .ok_or_else(|| ShimError::removed("missing staged block payload"))?;
            delta.added.push(AddedBlockSpec {
                owner: key.data.then_some(key.owner),
                code: meta.code,
                old: meta.old,
                sdna: meta.sdna,
                count: meta.count,
                payload,
            });
        }

        if !self.appended_data.is_empty() {
            self.appended_data.retain(|spec| !self.deleted.contains(&Key::id(spec.owner.unwrap())));
            if let Some(first) = self.appended_data.first() {
                let at = added.partition_point(|key| key.old < first.old);
                added.splice(at..at, self.appended_data.iter().map(|spec| Key::data(spec.owner.unwrap(), spec.old)));
                delta.added.splice(at..at, std::mem::take(&mut self.appended_data));
            }
        }

        let mut changed_keys = Vec::with_capacity(self.changed.len() + self.shared.len());
        for &key in &self.deleted {
            if self.added_blocks.contains_key(&key) {
                continue;
            }
            if key.data {
                if self.deleted.contains(&Key::id(key.owner)) {
                    continue;
                }
                delta.deleted_data.push((key.owner, key.old));
            } else {
                delta.deleted_ids.push(key.old);
            }
            deleted.push(key);
        }

        let remaining_changed = std::mem::take(&mut self.changed);
        for (key, data) in remaining_changed {
            if self.deleted.contains(&key) || self.deleted.contains(&Key::id(key.owner)) {
                continue;
            }
            let existing = self.existing_payload(key)?;
            if existing.len() != data.len() {
                return Err(ShimError::range("edited block length mismatch"));
            }
            if existing == data.as_slice() {
                continue;
            }
            if key.data {
                delta.changed_data.push((key.owner, key.old, data));
            } else {
                delta.changed_ids.push((key.old, data));
            }
            changed_keys.push(key);
        }

        for (key, payload) in self.shared {
            if self.deleted.contains(&key) || self.deleted.contains(&Key::id(key.owner)) {
                continue;
            }
            delta.shared_data.push((key.owner, key.old, payload));
            changed_keys.push(key);
        }
        changed_keys.extend(delta.shared_data_runs.iter().map(|run| Key::id(run.owner)));
        let single_field = |value: Value<'_>, bytes: &[u8], field: &str| {
            let Some(field) = value.field(field) else { return false; };
            let start = field.offset() - value.offset();
            let end = start + field.bytes().len();
            let old = value.bytes();
            old[..start] == bytes[..start] && old[end..] == bytes[end..]
        };
        let only_ids = deleted.is_empty()
            && delta.changed_data.is_empty()
            && delta.shared_data.is_empty()
            && delta.shared_data_runs.is_empty();
        let modifier = |ty: &str| matches!(ty, "SubsurfModifierData" | "BevelModifierData" | "SolidifyModifierData"
            | "EdgeSplitModifierData" | "SmoothModifierData" | "DecimateModifierData" | "TriangulateModifierData"
            | "WeightedNormalModifierData" | "WeldModifierData" | "DisplaceModifierData"
            | "MirrorModifierData" | "ArrayModifierData" | "SimpleDeformModifierData");
        // Only records of stack-local modifiers and the owner list may change.
        let local_modifier_only = deleted.is_empty() && delta.shared_data.is_empty()
            && delta.shared_data_runs.is_empty() && (!added.is_empty() || !delta.changed_data.is_empty())
            && delta.added.iter().all(|b| b.owner.is_some()
                && self.file.dna().structure(b.sdna).is_some_and(|ty| modifier(&ty.name)))
            && delta.changed_ids.iter().all(|(owner, bytes)| self.file.get(*owner).is_some_and(|value| {
                value.ty() == "Object" && single_field(value, bytes, "modifiers")
            }))
            && delta.changed_data.iter().all(|(owner, old, _)| {
                Key::data(*owner, *old).value(self.file).is_ok_and(|value| modifier(value.ty()))
            });
        let only_ids = only_ids && added.is_empty();
        let object_names_only = only_ids && !delta.changed_ids.is_empty()
            && delta.changed_ids.iter().all(|(old, bytes)| {
                self.file.get(*old).is_some_and(|value| {
                    matches!(value.ty(), "Object" | "Mesh") && single_field(value, bytes, "id.name")
                })
            });
        let mut transform_fields = None;
        let object_transforms_only = only_ids && !object_names_only
            && delta.changed_ids.iter().all(|(old, bytes)| {
                let Some(value) = self.file.get(*old).filter(|value| value.ty() == "Object") else {
                    return false;
                };
                let old = value.bytes();
                let names = ["loc", "dloc", "rot", "drot", "quat", "dquat",
                    "rotAxis", "drotAxis", "rotAngle", "drotAngle", "scale", "dscale", "size", "dsize", "rotmode",
                    "visibility_flag", "restrictflag"];
                // All Object records in a file use the same DNA layout.
                let fields = transform_fields.get_or_insert_with(|| {
                    let mut fields = names.map(|name| {
                        let field = value.field(name)?;
                        let start = field.offset() - value.offset();
                        let end = start + field.bytes().len();
                        let visibility = matches!(name, "visibility_flag" | "restrictflag");
                        let range = if visibility {
                            let low = match self.file.header().endian {
                                Endian::Little => start,
                                Endian::Big => end - 1,
                            };
                            low..low + 1
                        } else { start..end };
                        Some((range, visibility))
                    });
                    fields.sort_unstable_by_key(|field| field.as_ref().map_or(usize::MAX, |(range, _)| range.start));
                    fields
                });
                let mut cursor = 0;
                for (range, visibility) in fields.iter().flatten() {
                    // Only a render flag on a viewport-enabled object may change.
                    if range.start < cursor || *visibility
                        && (old[range.start] & 1 != 0 || (old[range.start] ^ bytes[range.start]) & !4 != 0)
                    {
                        continue;
                    }
                    if old[cursor..range.start] != bytes[cursor..range.start] {
                        return false;
                    }
                    cursor = range.end;
                }
                old[cursor..] == bytes[cursor..]
            });
        let pose_transforms_only = self.pose_driver_only || deleted.is_empty() && added.is_empty()
            && delta.changed_ids.is_empty() && delta.shared_data.is_empty() && delta.shared_data_runs.is_empty()
            && !delta.changed_data.is_empty()
            && delta.changed_data.iter().all(|(owner, old, bytes)| {
                Key::data(*owner, *old).value(self.file).is_ok_and(|value| {
                    value.ty() == "bPoseChannel" && only(value, bytes,
                        ["loc", "eul", "quat", "rotAxis", "rotAngle", "size", "rotmode"])
                })
            });
        let plain_objects = if object_transforms_only || pose_transforms_only || object_names_only || local_modifier_only {
            None
        } else {
            plain_object_changes(self.file, &delta, &self.ops)
        };
        let topology_neutral = self.topology_neutral || (only_ids && !delta.changed_ids.is_empty()
            && delta.changed_ids.iter().all(|(old, bytes)| self.file.get(*old).is_some_and(|v| {
                if v.ty() != "Object" || v.int("type") != 1 || !matches!(v.int("mode"), 0 | 1)
                    || !single_field(v, bytes, "mode")
                {
                    return false;
                }
                let field = v.field("mode").unwrap();
                let start = field.offset() - v.offset();
                let Ok(word) = bytes[start..start + field.bytes().len()].try_into() else { return false };
                matches!(match v.header().endian {
                    Endian::Little => i32::from_le_bytes(word),
                    Endian::Big => i32::from_be_bytes(word),
                }, 0 | 1)
            })));
        Ok(EditFinish {
            delta,
            added,
            deleted,
            changed_keys,
            ops: self.ops,
            next_addr: self.next,
            object_transforms_only,
            pose_transforms_only,
            object_names_only,
            local_modifier_only,
            plain_objects,
            mesh_rows: self.mesh_rows,
            mesh_topology: self.mesh_topology,
            topology_neutral,
            metadata_only: self.metadata_only,
            pose_driver_only: self.pose_driver_only,
        })
    }
}

fn only<const N: usize>(value: Value<'_>, bytes: &[u8], names: [&str; N]) -> bool {
    let mut ranges = names.map(|name| value.field(name).map(|field| {
        let start = field.offset() - value.offset();
        start..start + field.bytes().len()
    }).unwrap_or_default());
    ranges.sort_unstable_by_key(|range| range.start);
    let mut cursor = 0;
    let old = value.bytes();
    for range in ranges {
        if range.start < cursor {
            continue;
        }
        if old[cursor..range.start] != bytes[cursor..range.start] {
            return false;
        }
        cursor = range.end;
    }
    old[cursor..] == bytes[cursor..]
}

// Structural object edits may also bump ID users and maintain the collection
// and view-layer linked lists. Other side effects require the general lower.
fn plain_object_changes(file: &Blend<'_>, delta: &BlockDelta, ops: &[CacheOp]) -> Option<(Vec<u64>, Vec<u64>)> {

    if !delta.default_materials.is_empty() {
        return None;
    }
    let mut objects = Vec::new();
    let mut meshes = Vec::new();
    let mesh = |old| file.id_block_meta(old).is_some_and(|meta| meta.code == *b"ME\0\0");
    let rewires = |id: Value<'_>, bytes: &[u8]| id.field("data").is_some_and(|field| {
        let start = field.offset() - id.offset();
        field.bytes() != &bytes[start..start + field.bytes().len()]
    });
    let changed_ids = std::cell::LazyCell::new(|| delta.changed_ids.iter()
        .map(|(old, bytes)| (*old, bytes.as_slice())).collect::<HashMap<_, _>>());
    let deleted_ids = std::cell::LazyCell::new(|| delta.deleted_ids.iter().copied().collect::<HashSet<_>>());
    let rewired = |id: Value<'_>| changed_ids.get(&id.old()).is_some_and(|bytes| rewires(id, bytes));
    let base_hidden_only = |base: Value<'_>, bytes: &mut dyn Iterator<Item = u8>| {
        let flag = base.field("flag").filter(|flag| flag.bytes().len() >= 2)?;
        let flag_offset = flag.offset() - base.offset();
        let hidden_byte = flag_offset + match file.header().endian {
            Endian::Little => 1,
            Endian::Big => flag.bytes().len() - 2,
        };
        base.bytes().iter().copied().zip(bytes).enumerate().all(|(i, (a, b))| {
            (a ^ b) & if i == hidden_byte { !1 } else { u8::MAX } == 0
        }).then_some(base.ptr("object"))
    };
    for (owner, old, payload) in &delta.shared_data {
        if mesh(*owner) {
            meshes.push(*owner);
        } else {
            let base = Key::data(*owner, *old).value(file).ok()?;
            if base.ty() != "Base" || base.bytes().len() != payload.len() {
                return None;
            }
            objects.push(base_hidden_only(base, &mut payload.chunks().flatten().copied())?);
        }
    }
    for run in &delta.shared_data_runs {
        if !mesh(run.owner) {
            return None;
        }
        meshes.push(run.owner);
    }
    let mut collections = HashSet::default();
    let mut views = HashSet::default();
    let mut child_links = HashSet::default();
    for op in ops {
        match *op {
            CacheOp::ObjectCreated { old } | CacheOp::ObjectDeleted { old } => objects.push(old),
            CacheOp::CollectionLinkAdded { collection, object, .. }
            | CacheOp::CollectionLinkRemoved { collection, object, .. } => {
                collections.insert(collection);
                objects.push(object);
            }
            CacheOp::CollectionChildAdded { collection, .. } => { child_links.insert(collection); }
            CacheOp::ViewBaseAdded { view_layer, object, .. }
            | CacheOp::ViewBaseRemoved { view_layer, object, .. } => {
                views.insert(view_layer);
                objects.push(object);
            }
            _ => return None,
        }
    }
    let mut created = HashSet::default();
    for block in &delta.added {
        if block.owner.is_none() {
            match &block.code {
                b"OB\0\0" => objects.push(block.old),
                b"ME\0\0" => meshes.push(block.old),
                b"CA\0\0" | b"LA\0\0" | b"GR\0\0" => {},
                _ => return None,
            }
            created.insert(block.old);
        }
    }
    for block in &delta.added {
        let Some(owner) = block.owner else { continue; };
        if created.contains(&owner) {
            continue;
        }
        if mesh(owner) {
            meshes.push(owner);
        } else if !file.dna().structure(block.sdna).is_some_and(|ty| {
            matches!(ty.name.as_str(), "CollectionObject" | "Base")
                || !child_links.is_empty() && matches!(ty.name.as_str(), "CollectionChild" | "LayerCollection")
        }) {
            let raw = file.get(owner).filter(|raw| raw.ty() == "Object" && mesh(raw.ptr("data")))?;
            let bytes = *changed_ids.get(&owner)?;
            let pointer = |name| {
                let value = raw.field(name)?;
                let from = value.offset() - raw.offset();
                Some(u64::from_le_bytes(bytes[from..from + value.bytes().len()].try_into().ok()?))
            };
            if pointer("mat") != Some(block.old) && pointer("matbits") != Some(block.old) {
                return None;
            }
            if !rewires(raw, bytes) {
                meshes.push(raw.ptr("data"));
            }
        }
    }
    for &old in &delta.deleted_ids {
        let id = file.get(old)?;
        match id.ty() {
            "Object" if matches!(id.int("type"), 0 | 1 | 10 | 11)
                && id.ptr("adt") == 0 && id.ptr("modifiers.first") == 0 && id.ptr("constraints.first") == 0 => {
                objects.push(old);
            }
            "Mesh" if id.ptr("key") == 0 && id.ptr("adt") == 0
                && file.object_data_users(old).is_empty() => {}
            _ => return None,
        }
    }
    for (old, bytes) in &delta.changed_ids {
        let id = file.get(*old)?;
        if only(id, bytes, ["id.us"]) {
            continue;
        }
        match id.ty() {
            "Object" if only(id, bytes, ["parent", "parentinv", "parsubstr", "partype", "id.us",
                "visibility_flag", "restrictflag", "loc", "rot", "quat", "rotAxis", "rotAngle",
                "scale", "size", "dloc", "drot", "dquat", "drotAxis", "drotAngle", "dscale", "dsize"]) || rewires(id, bytes)
                    && only(id, bytes, ["data", "mat", "matbits", "totcol", "actcol"]) => {
                if id.ptr("modifiers.first") != 0
                    && let Some(visibility) = id.field("visibility_flag").or_else(|| id.field("restrictflag"))
                {
                    let start = visibility.offset() - id.offset();
                    let low = match file.header().endian {
                        Endian::Little => start,
                        Endian::Big => start + visibility.bytes().len() - 1,
                    };
                    let disabled = |flags: u8| flags & 5 == 5;
                    if disabled(id.bytes()[low]) != disabled(bytes[low]) {
                        // The stack changes between evaluated and authored geometry.
                        // Rebuild its binding and revisit users of that geometry.
                        return None;
                    }
                }
                objects.push(*old);
            }
            "Object" if mesh(id.ptr("data")) && only(id, bytes, ["mat", "matbits", "totcol", "actcol"]) => {
                meshes.push(id.ptr("data"));
            }
            "Mesh" => meshes.push(*old),
            "Collection" if collections.contains(&Key::id(*old)) && only(id, bytes, ["gobject"]) => {}
            "Collection" if child_links.contains(&Key::id(*old)) && only(id, bytes, ["children"]) => {}
            _ => return None,
        }
    }
    for (owner, old, bytes) in &delta.changed_data {
        if mesh(*owner) {
            meshes.push(*owner);
            continue;
        }
        let key = Key::data(*owner, *old);
        let value = key.value(file).ok()?;
        if let Some(raw) = file.get(*owner).filter(|raw| raw.ty() == "Object" && mesh(raw.ptr("data"))
            && [raw.ptr("mat"), raw.ptr("matbits")].contains(old))
        {
            if !rewired(raw) {
                meshes.push(raw.ptr("data"));
            }
            continue;
        }
        match value.ty() {
            "CollectionObject" | "Base" if only(value, bytes, ["next", "prev"]) => {}
            "Base" if value.bytes().len() == bytes.len() => {
                objects.push(base_hidden_only(value, &mut bytes.iter().copied())?);
            }
            "Collection" if collections.contains(&key) && only(value, bytes, ["gobject"]) => {}
            "Collection" if child_links.contains(&key) && only(value, bytes, ["children"]) => {}
            "LayerCollection" if !child_links.is_empty() && only(value, bytes, ["layer_collections", "next", "prev"]) => {}
            "CollectionChild" if !child_links.is_empty() && only(value, bytes, ["next", "prev"]) => {}
            "ViewLayer" if views.contains(&key) && only(value, bytes, ["object_bases", "basact"]) => {}
            "ViewLayer" if !child_links.is_empty() && only(value, bytes, ["layer_collections"]) => {}
            _ => return None,
        }
    }
    for &(owner, old) in &delta.deleted_data {
        if deleted_ids.contains(&owner) {
            continue;
        }
        if mesh(owner) {
            meshes.push(owner);
        } else if let Some(raw) = file.get(owner).filter(|raw| {
            raw.ty() == "Object" && mesh(raw.ptr("data")) && [raw.ptr("mat"), raw.ptr("matbits")].contains(&old)
        }) {
            if !rewired(raw) {
                meshes.push(raw.ptr("data"));
            }
        } else if !Key::data(owner, old).value(file).is_ok_and(|value| matches!(value.ty(), "Base" | "CollectionObject")) {
            return None;
        }
    }
    Some((objects, meshes))
}

pub(super) fn write_uint(e: Endian, dst: &mut [u8], value: u64) -> Result<()> {
    if dst.len() > 8 || (dst.len() < 8 && value >= (1u64 << (8 * dst.len()))) {
        return Err(ShimError::range("value does not fit field"));
    }
    match e {
        Endian::Little => dst.copy_from_slice(&value.to_le_bytes()[..dst.len()]),
        Endian::Big => dst.copy_from_slice(&value.to_be_bytes()[8 - dst.len()..]),
    }
    Ok(())
}
