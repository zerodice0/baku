use super::{Blend, Block, BlockDelta, BlockMeta, Dna, Header, OVERLAY_START_BIT, OrdMap};
use std::{cell::OnceCell, collections::{HashMap, HashSet}, sync::Arc};

/// An SDNA record that contains a pointer to a particular old address.
#[derive(Clone, Copy)]
pub struct PointerBlock {
    pub owner: u64,
    pub meta: BlockMeta,
    start: usize,
}

// Within a target, order by the owning ID's raw start and then the block's
// raw start. Added owners occupy a separate range inserted before DNA/ENDB.
type Source = (u64, usize, usize);

const AUTHORING_REFERENCE_LIMIT: usize = 262_144;

#[derive(Clone)]
pub(super) struct References {
    blocks: OrdMap<Source, ()>,
    offsets: Arc<Vec<Vec<usize>>>,
    id_insert_at: usize,
    limit: Option<usize>,
}

impl References {
    pub(super) fn records_pointers(&self, sdna: usize) -> bool {
        self.offsets.get(sdna).is_some_and(|offsets| !offsets.is_empty())
    }

    /// Seed an index for a small source layout at its first authored insertion.
    /// Large imported layouts remain lazy; edits to a new scene pay only for
    /// the pointers they write rather than scanning all earlier insertions.
    pub(super) fn start_authoring(file: &Blend<'_>, delta: &BlockDelta) -> Option<Self> {
        if file.layout.blocks.len() > 256
            || file.is_structural()
            || !delta.shared_data.is_empty()
            || !delta.shared_data_runs.is_empty()
            || !delta.added.iter().any(|spec| {
                spec.owner.is_none() && super::is_tracked_id(spec.code, spec.old)
            })
        {
            return None;
        }
        Self::build(file, Some(AUTHORING_REFERENCE_LIMIT))
    }

    fn build(file: &Blend<'_>, limit: Option<usize>) -> Option<Self> {
        let dna = file.dna();
        let mut offsets = Vec::new();
        while dna.structure(offsets.len()).is_some() {
            let sdna = offsets.len();
            let mut fields = Vec::new();
            if sdna != 0 {
                collect_offsets(dna, file.header.pointer_size, sdna, 0, 0, &mut fields);
            }
            offsets.push(fields);
        }
        let mut refs = Self {
            blocks: OrdMap::new(),
            offsets: Arc::new(offsets),
            limit,
            id_insert_at: file.layout.blocks.iter().find(|b| matches!(&b.code, b"DNA1" | b"ENDB"))
                .map_or(OVERLAY_START_BIT - 1, |block| block.start),
        };
        let mut owner = 0;
        let mut visit = |block: Block, raw| -> Result<(), ()> {
            if block.code != *b"DATA" {
                owner = raw;
            }
            if refs.records_pointers(block.sdna) {
                refs.update(file.header, dna, block, owner, &[], file.payload_by_raw_start(raw, block.len))?;
            }
            Ok(())
        };
        if let Some(overlay) = file.overlay.as_deref().filter(|ov| ov.structural) {
            file.for_each_live_block(overlay, &mut visit).ok()?;
        } else {
            for &block in &file.layout.blocks {
                visit(block, block.start).ok()?;
            }
        }
        Some(refs)
    }

    fn update(&mut self, header: Header, dna: &Dna, block: Block, owner_start: usize, before: &[u8], after: &[u8]) -> Result<(), ()> {
        let Some(offsets) = self.offsets.get(block.sdna).filter(|fields| !fields.is_empty()) else {
            return Ok(());
        };
        if self.limit.is_some_and(|limit| !after.is_empty() && block.count.saturating_mul(offsets.len()) > limit) {
            return Err(());
        }
        let size = dna.structure(block.sdna).expect("indexed SDNA").size;
        let source = |target| (target, owner_start, block.start);
        // Process removals before insertions. A block may contain the same
        // address more than once or move it from one pointer field to another.
        let read = |payload: &[u8], at| {
            let n = header.pointer_size;
            let Some(raw) = payload.get(at..at + n) else { return 0 };
            if n == 4 {
                u64::from(header.endian.u32(raw.try_into().unwrap()))
            } else {
                header.endian.u64(raw.try_into().unwrap())
            }
        };
        let count = block.count.min(before.len().max(after.len()) / size);
        let mut changed = before.is_empty();
        if !before.is_empty() {
            for item in 0..count {
                for &offset in offsets {
                    let at = item * size + offset;
                    let old = read(before, at);
                    if old != read(after, at) {
                        changed = true;
                        if old != 0 {
                            self.blocks.remove(&source(old));
                        }
                    }
                }
            }
        }
        if changed && !after.is_empty() {
            for item in 0..count {
                for &offset in offsets {
                    let target = read(after, item * size + offset);
                    if target != 0 {
                        let key = source(target);
                        // Do not copy a path in the persistent tree for a
                        // pointer that survived a change to another field.
                        if before.is_empty() || !self.blocks.contains_key(&key) {
                            self.blocks.insert(key, ());
                        }
                    }
                }
            }
        }
        if self.limit.is_some_and(|limit| self.blocks.len() > limit) {
            return Err(());
        }
        Ok(())
    }

    pub(super) fn edited(&mut self, file: &Blend<'_>, delta: &BlockDelta) -> Result<(), ()> {
        let mut update = |block: &Block, owner, payload| {
            if !self.records_pointers(block.sdna) {
                return Ok(());
            }
            self.update(file.header, file.dna(), *block, owner, file.payload_raw(block), payload)
        };
        for &old in &delta.deleted_ids {
            if let Some(id) = file.global_raw(old) {
                let owner = id.start;
                update(id, owner, &[])?;
                for block in file.owned_data_blocks(old) {
                    update(block, owner, &[])?;
                }
            }
        }
        for &(owner, old) in &delta.deleted_data {
            if let Some(id) = file.global_raw(owner)
                && let Some(block) = file.local_data_raw(id.start, old)
            {
                update(block, id.start, &[])?;
            }
        }
        for (old, payload) in &delta.changed_ids {
            if let Some(block) = file.global_raw(*old) {
                update(block, block.start, payload)?;
            }
        }
        for (owner, old, payload) in &delta.changed_data {
            if let Some(id) = file.global_raw(*owner)
                && let Some(block) = file.local_data_raw(id.start, *old)
            {
                update(block, id.start, payload)?;
            }
        }
        if delta.added.is_empty() {
            return Ok(());
        }
        let next = file.overlay.as_ref().map_or(0, |ov| ov.added.len());
        let additions: HashMap<_, _> = delta.added.iter().enumerate().filter_map(|(i, spec)| {
            spec.owner.is_none().then_some((spec.old, OVERLAY_START_BIT | (next + i)))
        }).collect();
        let mut last_owner = None;
        for (i, spec) in delta.added.iter().enumerate() {
            if !self.records_pointers(spec.sdna) {
                continue;
            }
            let start = OVERLAY_START_BIT | (next + i);
            let owner = spec.owner.unwrap_or(spec.old);
            let anchor = match last_owner {
                Some((id, anchor)) if id == owner => anchor,
                _ => {
                    let Some(anchor) = additions.get(&owner).copied()
                        .or_else(|| file.global_raw(owner).map(|b| b.start)) else { continue };
                    last_owner = Some((owner, anchor));
                    anchor
                }
            };
            let block = Block { code: spec.code, old: spec.old, sdna: spec.sdna, count: spec.count, len: spec.payload.len(), start };
            self.update(file.header, file.dna(), block, anchor, &[], &spec.payload)?;
        }
        Ok(())
    }
}

fn collect_offsets(dna: &Dna, pointer_size: usize, sdna: usize, base: usize, depth: usize, out: &mut Vec<usize>) {
    if depth > 24 {
        return;
    }
    let Some(structure) = dna.structure(sdna) else { return };
    for field in &structure.fields {
        if field.pointer {
            if structure.name == "ID" && matches!(dna.member_name(field.name), "*next" | "*prev") {
                continue;
            }
            for index in 0..field.count {
                let at = field.offset + index * pointer_size;
                if at + pointer_size <= structure.size {
                    out.push(base + at);
                }
            }
        } else if let Some(child) = dna.find(dna.type_name(field.ty)) {
            let size = dna.structure(child).expect("known SDNA").size;
            if size != 0 {
                for index in 0..field.count {
                    let at = field.offset + index * size;
                    if at + size <= structure.size {
                        collect_offsets(dna, pointer_size, child, base + at, depth + 1, out);
                    }
                }
            }
        }
    }
}

/// Records pointing at ID addresses, in no particular order. Prefer the
/// incrementally maintained index; very dense pointer tables use a transient
/// scan instead of retaining an index entry for every weight row.
pub struct IdReferrers<'f, 'b> {
    file: &'f Blend<'b>,
    indexed: OnceCell<bool>,
    scanned: OnceCell<HashMap<u64, Vec<PointerBlock>>>,
}

impl IdReferrers<'_, '_> {
    pub fn of(&self, id: u64) -> Vec<PointerBlock> {
        if *self.indexed.get_or_init(|| {
            if self.file.references.get().is_some() {
                return true;
            }
            // Don't build a persistent pointer table for a bulk array merely
            // to answer a few questions about its owning ID.
            if let Some(index) = References::build(self.file, Some(AUTHORING_REFERENCE_LIMIT)) {
                let _ = self.file.references.set(index);
                true
            } else {
                false
            }
        }) {
            return self.file.pointer_blocks(id).collect();
        }
        self.scanned.get_or_init(|| self.file.scan_referrers(|_| true)).get(&id).cloned().unwrap_or_default()
    }
}

impl Blend<'_> {
    /// Visit only records that have an SDNA pointer to `target`, in file order.
    pub fn pointer_blocks(&self, target: u64) -> impl Iterator<Item = PointerBlock> + '_ {
        let refs = self.references.get_or_init(|| References::build(self, None).expect("unbounded reference index"));
        let insert = refs.id_insert_at;
        let base = |start| {
            let blocks = &self.layout.blocks;
            blocks.binary_search_by_key(&start, |block| block.start).ok().map(|i| &blocks[i])
        };
        refs.blocks.range((target, 0, 0)..(target, insert, 0))
            .chain(refs.blocks.range((target, OVERLAY_START_BIT, 0)..=(target, usize::MAX, usize::MAX)))
            .chain(refs.blocks.range((target, insert, 0)..(target, OVERLAY_START_BIT, 0)))
            .map(move |(&(_, anchor, start), ())| {
                let (block, owner) = if start & OVERLAY_START_BIT != 0 {
                    let slot = start & !OVERLAY_START_BIT;
                    let entry = self.overlay.as_ref().unwrap().added[slot].as_ref().unwrap();
                    (&entry.block, entry.owner_old)
                } else {
                    let block = base(start).unwrap();
                    let owner = if block.code == *b"DATA" { base(anchor).map_or(0, |b| b.old) } else { block.old };
                    (block, owner)
                };
                PointerBlock { owner, meta: block.into(), start }
            })
    }

    /// `pointer_blocks` for a caller that only asks about ID addresses.
    pub fn id_referrers(&self) -> IdReferrers<'_, '_> {
        IdReferrers { file: self, indexed: OnceCell::new(), scanned: OnceCell::new() }
    }

    /// Find users of a batch of IDs without retaining the full pointer index.
    pub fn id_referrers_to(&self, ids: &HashSet<u64>) -> HashMap<u64, Vec<PointerBlock>> {
        if ids.is_empty() {
            return HashMap::new();
        }
        if self.references.get().is_some() {
            ids.iter().map(|&id| (id, self.pointer_blocks(id).collect())).collect()
        } else {
            self.scan_referrers(|id| ids.contains(&id))
        }
    }

    /// Visit selected SDNA pointer targets, skipping weight rows.
    fn scan_referrers(&self, want: impl Fn(u64) -> bool) -> HashMap<u64, Vec<PointerBlock>> {
        let dna = self.dna();
        let size = self.header.pointer_size;
        // Indexed by SDNA: files with vertex groups have a record per vertex.
        let mut fields: Vec<Option<Vec<usize>>> = Vec::new();
        let mut found: HashMap<u64, Vec<PointerBlock>> = HashMap::new();
        let mut scan = |block: &Block, owner: u64| {
            if block.sdna == 0 {
                return;
            }
            if block.sdna >= fields.len() {
                fields.resize(block.sdna + 1, None);
            }
            let offsets = fields[block.sdna].get_or_insert_with(|| {
                let mut offsets = Vec::new();
                // Weight rows only point at their own DATA, never at an ID.
                if dna.structure(block.sdna).is_none_or(|s| s.name != "MDeformVert") {
                    collect_offsets(dna, size, block.sdna, 0, 0, &mut offsets);
                }
                offsets
            });
            if offsets.is_empty() {
                return;
            }
            let record = dna.structure(block.sdna).expect("indexed SDNA").size;
            let payload = self.payload_by_raw_start(block.start, block.len);
            for item in payload.chunks_exact(record).take(block.count) {
                for &at in offsets.iter() {
                    let raw = &item[at..at + size];
                    let target = if size == 4 {
                        u64::from(self.header.endian.u32(raw.try_into().unwrap()))
                    } else {
                        self.header.endian.u64(raw.try_into().unwrap())
                    };
                    if target == 0 || !want(target) {
                        continue;
                    }
                    let blocks = found.entry(target).or_default();
                    if blocks.last().is_none_or(|last| last.start != block.start) {
                        blocks.push(PointerBlock { owner, meta: block.into(), start: block.start });
                    }
                }
            }
        };
        let overlay = self.overlay.as_deref();
        let mut owner = 0;
        let mut owner_deleted = false;
        for block in &self.layout.blocks {
            if block.code != *b"DATA" {
                owner = block.old;
                owner_deleted = overlay.is_some_and(|ov| ov.deleted_ids.contains(&owner));
            }
            if owner_deleted || (block.code == *b"DATA"
                && overlay.is_some_and(|ov| ov.deleted_data.contains(&(owner, block.old))))
            {
                continue;
            }
            scan(block, owner);
        }
        if let Some(ov) = overlay {
            for entry in ov.added.iter().flatten() {
                if entry.block.code != *b"DATA" {
                    scan(&entry.block, entry.block.old);
                } else if !ov.deleted_ids.contains(&entry.owner_old) {
                    scan(&entry.block, entry.owner_old);
                }
            }
        }
        found
    }

    /// Read the exact indexed block, including DATA with a reused or zero address.
    pub fn pointer_block_payload(&self, block: PointerBlock) -> &[u8] {
        self.payload_by_raw_start(block.start, block.meta.len)
    }
}
