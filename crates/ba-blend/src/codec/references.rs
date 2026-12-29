use super::{Blend, Block, BlockLayout, BlockMeta, BlockOverlay, BlockPayload, Dna, Header, OVERLAY_START_BIT, OrdMap, is_tracked_id};
use std::{cmp::Ordering, collections::{HashMap, HashSet}, sync::{Arc, Mutex, OnceLock}};

/// An SDNA record that contains a pointer to a particular old address.
#[derive(Clone, Copy)]
pub struct PointerBlock {
    pub owner: u64,
    pub meta: BlockMeta,
    start: usize,
}

// Base rows need only the target and source offset (16 bytes on 64-bit hosts).
// An added source sorts after the last base block of its owner, or before
// DNA/ENDB, grouped by added owner. Only edited rows need this larger key.
type Source = (usize, usize, usize);

#[derive(Clone, Default)]
pub(super) struct References {
    base: Arc<OnceLock<Vec<(u64, usize)>>>,
    cold: Arc<Mutex<ColdReferences>>,
    schema: Arc<OnceLock<Vec<RecordPointers>>>,
    changes: OrdMap<(u64, Source), bool>,
}

#[derive(Default)]
struct ColdReferences {
    targets: HashMap<u64, Arc<[usize]>>,
    broad_miss: bool,
}

enum BaseRows<'a> {
    All(&'a [(u64, usize)]),
    Target(Arc<[usize]>),
}

impl BaseRows<'_> {
    fn start_at(&self, index: usize) -> Option<usize> {
        match self {
            Self::All(rows) => rows.get(index).map(|&(_, start)| start),
            Self::Target(rows) => rows.get(index).copied(),
        }
    }
}

struct RecordPointers {
    size: usize,
    offsets: Vec<usize>,
    weights: bool,
}

#[derive(Clone, Copy)]
enum Payload<'a> {
    Raw(&'a [u8]),
    Shared(&'a BlockPayload),
}

impl Payload<'_> {
    fn contiguous(&self) -> Option<&[u8]> {
        match self {
            Self::Raw(bytes) => Some(bytes),
            Self::Shared(bytes) if bytes.pages.is_none() => Some(bytes),
            Self::Shared(_) => None,
        }
    }
}

impl RecordPointers {
    fn targets(&self, h: Header, count: usize, payload: Payload<'_>, mut visit: impl FnMut(u64)) {
        let read = |bytes: &[u8]| {
            if h.pointer_size == 4 {
                u64::from(h.endian.u32(bytes.try_into().unwrap()))
            } else {
                h.endian.u64(bytes.try_into().unwrap())
            }
        };
        if let Some(bytes) = payload.contiguous() {
            for record in bytes.chunks_exact(self.size).take(count) {
                for &offset in &self.offsets {
                    let target = read(&record[offset..offset + h.pointer_size]);
                    if target != 0 {
                        visit(target);
                    }
                }
            }
        } else if let Payload::Shared(bytes) = payload {
            let mut raw = [0; 8];
            let raw = &mut raw[..h.pointer_size];
            for row in 0..count.min(bytes.len() / self.size) {
                for &offset in &self.offsets {
                    bytes.read_at(row * self.size + offset, raw).expect("bounded pointer field");
                    let target = read(raw);
                    if target != 0 {
                        visit(target);
                    }
                }
            }
        }
    }
}

pub(super) struct ReferenceEdit<'a> {
    pub header: Header,
    pub dna: &'a Dna,
    pub layout: &'a BlockLayout,
    pub bytes: &'a [u8],
}

impl ReferenceEdit<'_> {
    fn base_block(&self, start: usize) -> Option<&Block> {
        let blocks = &self.layout.blocks;
        blocks.binary_search_by_key(&start, |b| b.start).ok().map(|i| &blocks[i])
    }

    fn known_data(&self, target: u64) -> bool {
        !self.layout.index.contains_key(&target) && self.layout.unique_data.get(target).is_some()
    }

    fn added_source(&self, ov: &BlockOverlay, owner: u64, start: usize) -> Source {
        if let Some(&slot) = ov.added_ids.get(&owner) {
            return (self.layout.added_before - 1, slot, start);
        }
        if let Some(&idx) = self.layout.index.get(&owner) {
            let owner = self.layout.owner_pos(self.layout.blocks[idx].start).unwrap();
            let after = self.layout.owner_indices.get(owner + 1).copied().unwrap_or(self.layout.blocks.len());
            return (self.layout.blocks[after - 1].start, 0, start);
        }
        // Non-ID top-level additions also appear before DNA/ENDB.
        (self.layout.added_before - 1, start & !OVERLAY_START_BIT, start)
    }
}

impl References {
    fn schema(&self, cx: &ReferenceEdit<'_>) -> &[RecordPointers] {
        self.schema.get_or_init(|| {
            let mut stack = Vec::new();
            (0..).map_while(|sdna| {
                let record = cx.dna.structure(sdna)?;
                let mut offsets = Vec::new();
                if sdna != 0 && record.size != 0 {
                    collect_offsets(cx.dna, cx.header.pointer_size, sdna, 0, &mut offsets, &mut stack);
                }
                Some(RecordPointers { size: record.size, offsets, weights: record.name == "MDeformVert" })
            }).collect()
        })
    }

    fn record(&self, cx: &ReferenceEdit<'_>, sdna: usize) -> Option<&RecordPointers> {
        self.schema(cx).get(sdna).filter(|record| !record.weights && !record.offsets.is_empty())
    }

    pub(super) fn records_pointers(&self, cx: &ReferenceEdit<'_>, sdna: usize) -> bool {
        self.record(cx, sdna).is_some()
    }

    fn build_index(&self, cx: &ReferenceEdit<'_>) -> &[(u64, usize)] {
        self.base.get_or_init(|| {
            let mut rows = Vec::new();
            self.scan_base(cx, |target, start| {
                let row = (target, start);
                if rows.last() != Some(&row) && !cx.known_data(target) {
                    rows.push(row);
                }
            });
            rows.sort_unstable();
            rows.dedup();
            rows.shrink_to_fit();
            rows
        })
    }

    fn rows_for(&self, cx: &ReferenceEdit<'_>, target: u64, broad: bool) -> BaseRows<'_> {
        let slice = |base: &[(u64, usize)]| {
            let start = base.partition_point(|&(old, _)| old < target);
            let end = start + base[start..].partition_point(|&(old, _)| old == target);
            start..end
        };
        if let Some(base) = self.base.get() {
            return BaseRows::All(&base[slice(base)]);
        }
        let mut cold = self.cold.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(base) = self.base.get() {
            return BaseRows::All(&base[slice(base)]);
        }
        if let Some(rows) = cold.targets.get(&target) {
            return BaseRows::Target(Arc::clone(rows));
        }
        // A first single query or a small batch need not index the file.
        // Upgrade only on a different single target: callers using the batch
        // path previously paid for a targeted scan, not a full index.
        if broad && std::mem::replace(&mut cold.broad_miss, true) {
            let base = self.build_index(cx);
            cold.targets.clear();
            return BaseRows::All(&base[slice(base)]);
        }
        let mut rows = Vec::new();
        self.scan_base(cx, |old, start| {
            if old == target && rows.last() != Some(&start) {
                rows.push(start);
            }
        });
        let rows: Arc<[usize]> = rows.into();
        cold.targets.insert(target, rows.clone());
        BaseRows::Target(rows)
    }

    fn prepare_batch(&self, cx: &ReferenceEdit<'_>, ids: &HashSet<u64>) {
        if ids.len() < 2 || self.base.get().is_some() {
            return;
        }
        let mut cold = self.cold.lock().unwrap_or_else(|e| e.into_inner());
        if self.base.get().is_some() {
            return;
        }
        let mut missing: HashMap<_, Vec<usize>, super::FxBuildHasher> = ids.iter().copied()
            .filter(|&id| id != 0 && !cold.targets.contains_key(&id) && !cx.known_data(id))
            .map(|id| (id, Vec::new())).collect();
        if missing.is_empty() {
            return;
        }
        // Avoid hashing each pointer for the usual two-object join.
        if missing.len() <= 2 {
            let mut rows = missing.iter_mut();
            let (&first, left) = rows.next().unwrap();
            if let Some((&second, right)) = rows.next() {
                self.scan_base(cx, |old, start| {
                    let dest = if old == first { &mut *left } else if old == second { &mut *right } else { return };
                    if dest.last() != Some(&start) { dest.push(start); }
                });
            } else {
                self.scan_base(cx, |old, start| {
                    if old == first && left.last() != Some(&start) { left.push(start); }
                });
            }
            cold.targets.extend(missing.into_iter().map(|(id, rows)| (id, rows.into())));
            return;
        }
        self.scan_base(cx, |old, start| {
            if let Some(rows) = missing.get_mut(&old) && rows.last() != Some(&start) {
                rows.push(start);
            }
        });
        cold.targets.extend(missing.into_iter().map(|(id, rows)| (id, rows.into())));
    }

    fn scan_base(&self, cx: &ReferenceEdit<'_>, mut visit: impl FnMut(u64, usize)) {
        let schema = self.schema(cx);
        for block in &cx.layout.blocks {
            let Some(record) = schema.get(block.sdna).filter(|rec| !rec.weights && !rec.offsets.is_empty()) else { continue };
            let bytes = &cx.bytes[block.start..block.start + block.len];
            record.targets(cx.header, block.count, Payload::Raw(bytes), |old| visit(old, block.start));
        }
    }

    fn update(&mut self, cx: &ReferenceEdit<'_>, block: &Block, source: Source, before: Payload<'_>, after: Payload<'_>) {
        let Some(record) = self.record(cx, block.sdna) else { return };
        // Common scalar edits (location, selection, etc.) do not change any
        // outgoing edges. Reserve no temporary storage for those edits.
        if let Some((a, b)) = before.contiguous().zip(after.contiguous())
            && a.len() == b.len()
            && a.chunks_exact(record.size).zip(b.chunks_exact(record.size)).take(block.count).all(|(a, b)| {
                record.offsets.iter().all(|&at| a[at..at + cx.header.pointer_size] == b[at..at + cx.header.pointer_size])
            })
        {
            return;
        }
        if let (Payload::Shared(a), Payload::Shared(b)) = (before, after)
            && b.visit_dirty_pages(a, |_| false) == Some(true)
        {
            return;
        }
        let collect = |payload| {
            let mut targets = Vec::new();
            record.targets(cx.header, block.count, payload, |target| {
                if !cx.known_data(target) {
                    targets.push(target);
                }
            });
            targets.sort_unstable();
            targets.dedup();
            targets
        };
        let a = collect(before);
        let b = collect(after);
        let mut a = a.into_iter().peekable();
        let mut b = b.into_iter().peekable();
        while a.peek().is_some() || b.peek().is_some() {
            let (target, present) = match (a.peek(), b.peek()) {
                (Some(x), Some(y)) if x == y => { a.next(); b.next(); continue; }
                (Some(x), Some(y)) if x < y => (a.next().unwrap(), false),
                (_, Some(_)) => (b.next().unwrap(), true),
                (Some(_), None) => (a.next().unwrap(), false),
                (None, None) => unreachable!(),
            };
            let key = (target, source);
            if self.changes.remove(&key).is_none() {
                self.changes.insert(key, present);
            }
        }
    }

    pub(super) fn replace(&mut self, cx: &ReferenceEdit<'_>, ov: &BlockOverlay, start: usize, payload: &BlockPayload) {
        if start & OVERLAY_START_BIT != 0 {
            if let Some(old) = &ov.added[start & !OVERLAY_START_BIT]
                && self.records_pointers(cx, old.block.sdna)
            {
                let source = cx.added_source(ov, old.owner_old, start);
                self.update(cx, &old.block, source, Payload::Shared(&old.payload), Payload::Shared(payload));
            }
        } else if let Some(block) = cx.base_block(start) {
            let before = ov.base_overrides.get(&start).map(Payload::Shared)
                .unwrap_or_else(|| Payload::Raw(&cx.bytes[start..start + block.len]));
            self.update(cx, block, (start, 0, start), before, Payload::Shared(payload));
        }
    }

    pub(super) fn added(&mut self, cx: &ReferenceEdit<'_>, ov: &BlockOverlay, slot: usize) {
        let entry = ov.added[slot].as_ref().expect("new block");
        if self.records_pointers(cx, entry.block.sdna) {
            let source = cx.added_source(ov, entry.owner_old, entry.block.start);
            self.update(cx, &entry.block, source, Payload::Raw(&[]), Payload::Shared(&entry.payload));
        }
    }

    pub(super) fn remove_added(&mut self, cx: &ReferenceEdit<'_>, ov: &BlockOverlay, slot: usize) {
        if let Some(entry) = &ov.added[slot]
            && self.records_pointers(cx, entry.block.sdna)
        {
            let source = cx.added_source(ov, entry.owner_old, entry.block.start);
            self.update(cx, &entry.block, source, Payload::Shared(&entry.payload), Payload::Raw(&[]));
        }
    }
}

fn collect_offsets(dna: &Dna, pointer_size: usize, sdna: usize, base: usize, out: &mut Vec<usize>, stack: &mut Vec<usize>) {
    if stack.contains(&sdna) { return; }
    let Some(structure) = dna.structure(sdna) else { return };
    stack.push(sdna);
    for field in &structure.fields {
        if field.pointer {
            if structure.name == "ID" && matches!(dna.member_name(field.name), "*next" | "*prev") {
                continue;
            }
            for index in 0..field.count.min(structure.size.saturating_sub(field.offset) / pointer_size) {
                out.push(base + field.offset + index * pointer_size);
            }
        } else if let Some(child) = dna.find(dna.type_name(field.ty)) {
            let size = dna.structure(child).expect("known SDNA").size;
            if size != 0 {
                for index in 0..field.count.min(structure.size.saturating_sub(field.offset) / size) {
                    collect_offsets(dna, pointer_size, child, base + field.offset + index * size, out, stack);
                }
            }
        }
    }
    stack.pop();
}

/// Records pointing at ID addresses, in file order.
pub struct IdReferrers<'f, 'b> {
    file: &'f Blend<'b>,
}

impl IdReferrers<'_, '_> {
    pub fn of(&self, id: u64) -> Vec<PointerBlock> {
        self.file.pointer_blocks(id).collect()
    }
}

impl Blend<'_> {
    fn reference_context(&self) -> ReferenceEdit<'_> {
        ReferenceEdit { header: self.header, dna: self.dna(), layout: &self.layout, bytes: self.bytes.as_slice() }
    }

    /// Visit only records that have an SDNA pointer to `target`, in file order.
    pub fn pointer_blocks(&self, target: u64) -> impl Iterator<Item = PointerBlock> + '_ {
        self.pointer_blocks_impl(target, true)
    }

    fn pointer_blocks_impl(&self, target: u64, broad: bool) -> impl Iterator<Item = PointerBlock> + '_ {
        let cx = self.reference_context();
        // DATA targets are not part of the ID index. Retain the general API
        // (including addresses reused across owners) for callers asking about DATA.
        let scan = target != 0 && (cx.known_data(target) || (
            self.global_raw(target).is_none() && self.overlay.as_ref().is_some_and(|ov| {
                ov.added_data.contains_key(&target)
                    || ov.added_data_runs.get_prev(&target).is_some_and(|(&first, run)| {
                        (target - first) / 8 < (run.end - run.start) as u64 && (target - first) % 8 == 0
                    })
            })
        ));
        let scanned = scan.then(|| self.scan_pointer_target(target));
        let base = if scan || target == 0 { BaseRows::All(&[]) }
            else { self.references.rows_for(&cx, target, broad) };
        let mut rows = (0..).map_while(move |i| base.start_at(i).map(|start| (start, 0, start))).peekable();
        let mut changes = self.references.changes.range((target, (0, 0, 0))..=(target, (usize::MAX, usize::MAX, usize::MAX))).peekable();
        let sources = std::iter::from_fn(move || loop {
            match (rows.peek(), changes.peek()) {
                (Some(&source), Some(&(&(_, change), &present))) => match source.cmp(&change) {
                    Ordering::Less => return rows.next(),
                    Ordering::Equal => { rows.next(); changes.next(); if present { return Some(change); } }
                    Ordering::Greater => { changes.next(); if present { return Some(change); } }
                },
                (Some(_), None) => return rows.next(),
                (None, Some(&(&(_, change), &present))) => { changes.next(); if present { return Some(change); } }
                (None, None) => return None,
            }
        });
        scanned.into_iter().flatten().chain(sources.filter(move |_| !scan && target != 0).filter_map(move |(_, _, start)| {
            let ov = self.overlay.as_deref();
            if start & OVERLAY_START_BIT != 0 {
                let entry = ov?.added.get(start & !OVERLAY_START_BIT)?.as_ref()?;
                return Some(PointerBlock { owner: entry.owner_old, meta: (&entry.block).into(), start });
            }
            let block = cx.base_block(start)?;
            let owner = if block.code == *b"DATA" { self.layout.owner_old(start).unwrap_or(0) } else { block.old };
            if is_tracked_id(block.code, block.old) && ov.is_some_and(|ov| {
                ov.deleted_ids.contains(&owner) || (block.code == *b"DATA" && ov.deleted_data.contains(&(owner, block.old)))
            }) {
                return None;
            }
            Some(PointerBlock { owner, meta: block.into(), start })
        }))
    }

    pub fn id_referrers(&self) -> IdReferrers<'_, '_> {
        IdReferrers { file: self }
    }

    /// Find the live referrers of selected IDs using the same index as single queries.
    pub fn id_referrers_to(&self, ids: &HashSet<u64>) -> HashMap<u64, Vec<PointerBlock>> {
        self.references.prepare_batch(&self.reference_context(), ids);
        ids.iter().map(|&id| (id, self.pointer_blocks_impl(id, false).collect())).collect()
    }

    fn scan_pointer_target(&self, target: u64) -> Vec<PointerBlock> {
        let cx = self.reference_context();
        let schema = self.references.schema(&cx);
        let mut hits = Vec::new();
        let mut owner = 0;
        let mut visit = |block: Block, start| -> Result<(), std::convert::Infallible> {
            if block.code != *b"DATA" { owner = block.old; }
            if let Some(record) = schema.get(block.sdna).filter(|r| !r.offsets.is_empty()) {
                let payload = self.overlay_payload(start).map(Payload::Shared)
                    .unwrap_or_else(|| Payload::Raw(&cx.bytes[start..start + block.len]));
                let mut found = false;
                record.targets(cx.header, block.count, payload, |p| found |= p == target);
                if found { hits.push(PointerBlock { owner, meta: (&block).into(), start }); }
            }
            Ok(())
        };
        let Ok(()) = self.for_each_live_block(&mut visit);
        hits
    }

    /// Read the exact indexed block, including DATA with a reused or zero address.
    pub fn pointer_block_payload(&self, block: PointerBlock) -> &[u8] {
        self.payload_by_raw_start(block.start, block.meta.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AddedBlockSpec, BlockDelta, Compression, codec::SharedDataRun};

    #[test]
    fn indexed_refs_match_full_scan_and_reopened_file_after_edits() -> crate::Result<()> {
        let imported = Blend::parse(include_bytes!("../../tests/instances.blend"))?;
        let original = imported.ids("OB").next().unwrap().old();
        let owner = imported.ids("SC").next().unwrap().old();
        let object = *imported.global_raw(original).unwrap();
        let object_payload = imported.payload_raw(&object).to_vec();
        let sdna = imported.dna().find("CollectionObject").unwrap();
        let record_size = imported.dna().structure(sdna).unwrap().size;
        let offset = imported.dna().field(sdna, "ob").unwrap().offset;
        let data = |target: u64| {
            let mut payload = vec![0; record_size];
            payload[offset..offset + 8].copy_from_slice(&target.to_le_bytes());
            payload
        };
        let fresh = imported.blocks().iter().map(|b| b.old).max().unwrap() + 8;
        let add_object = |old| AddedBlockSpec {
            owner: None, code: object.code, old, sdna: object.sdna,
            count: object.count, payload: object_payload.clone().into(),
        };
        let add_data = |owner, old, target| AddedBlockSpec {
            owner: Some(owner), code: *b"DATA", old, sdna, count: 1, payload: data(target).into(),
        };
        let initial = imported.with_delta(BlockDelta {
            added: vec![add_object(fresh), add_data(owner, fresh + 8, original)],
            ..Default::default()
        })?;
        let mut file = Blend::from_raw(initial.to_bytes(Compression::Raw)?)?;
        let pair = HashSet::from([original, fresh]);
        let checkpoint_refs = file.id_referrers_to(&pair);
        let edited = file.with_delta(BlockDelta {
            changed_data: vec![(owner, fresh + 8, data(fresh))],
            ..Default::default()
        })?;
        assert_eq!(edited.id_referrers_to(&pair)[&fresh].len(), checkpoint_refs[&fresh].len() + 1);
        assert_eq!(file.id_referrers_to(&pair)[&fresh].len(), checkpoint_refs[&fresh].len());
        assert!(file.references.base.get().is_none());
        for unused in [fresh + 16, fresh + 24] {
            assert_eq!(file.pointer_blocks(unused).count(), 0);
        }
        assert!(file.references.base.get().is_some());
        assert_eq!(file.pointer_blocks(fresh).count(), file.scan_pointer_target(fresh).len());
        let logical = |hit: PointerBlock| (hit.owner, hit.meta.code, hit.meta.old);
        let mut state = 0x320B_A1D6_u64;
        let mut checkpoint = file.clone_shared();
        let run = fresh + 32;
        let mut added_owners = Vec::new();
        for turn in 0..72 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let old = run + (turn + 128) * 16;
            let target = if state & 8 == 0 { fresh } else { original };
            let delta = match state % 8 {
                0 => {
                    added_owners.push(old);
                    BlockDelta { added: vec![add_object(old), add_data(old, old + 8, target)], ..Default::default() }
                }
                1 if !added_owners.is_empty() => BlockDelta {
                    deleted_ids: vec![added_owners.swap_remove(state as usize % added_owners.len())],
                    ..Default::default()
                },
                2 => BlockDelta { added: vec![add_data(owner, old, target)], ..Default::default() },
                3 => BlockDelta {
                    // A single delta can replace a pointer more than once.
                    changed_data: vec![(owner, fresh + 8, data(0)), (owner, fresh + 8, data(target))],
                    ..Default::default()
                },
                4 => {
                    let mut sparse = BlockPayload::zeroed(record_size);
                    sparse.write_at(offset, &target.to_le_bytes()).unwrap();
                    BlockDelta { shared_data: vec![(owner, fresh + 8, sparse)], ..Default::default() }
                }
                5 => {
                    checkpoint = file.clone_shared();
                    BlockDelta { ..Default::default() }
                }
                6 => {
                    file = checkpoint.clone_shared();
                    added_owners.retain(|&old| file.global_raw(old).is_some());
                    BlockDelta { ..Default::default() }
                }
                _ if turn == 0 || file.local_data_by_owner_raw(owner, run).is_none() => BlockDelta {
                    added: (0..64).map(|i| add_data(owner, run + i * 8, target)).collect(),
                    ..Default::default()
                },
                _ => BlockDelta {
                    shared_data_runs: vec![SharedDataRun {
                        owner, first: run, sdna, rows: 64, payload: data(target).into(),
                    }],
                    ..Default::default()
                },
            };
            file.apply_delta_in_place(delta)?;
            assert_eq!(file.same_bytes(&checkpoint), file.as_bytes() == checkpoint.as_bytes());
            let reopened = Blend::from_raw(file.to_bytes(Compression::Raw)?)?;
            for target in [original, fresh, old, fresh + 8] {
                let hits = file.pointer_blocks(target).map(logical).collect::<Vec<_>>();
                assert_eq!(hits, file.scan_pointer_target(target).into_iter().map(logical).collect::<Vec<_>>(), "scan at edit {turn}");
                assert_eq!(hits, reopened.pointer_blocks(target).map(logical).collect::<Vec<_>>(), "reopen at edit {turn}");
            }
            assert_eq!(file.ids("OB").map(|o| o.old()).collect::<Vec<_>>(),
                reopened.ids("OB").map(|o| o.old()).collect::<Vec<_>>());
        }
        Ok(())
    }

    #[test]
    fn byte_comparison_handles_bulk_reverts_without_serialized_order() -> crate::Result<()> {
        let scene = Blend::from_raw(crate::writer::Scene::default().encode(Compression::Raw)?)?;
        let owner = scene.ids("SC").next().unwrap().old();
        let first = scene.blocks().iter().map(|b| b.old).max().unwrap() + 8;
        let initial = scene.with_delta(BlockDelta {
            added: (0..300).map(|i| AddedBlockSpec {
                owner: Some(owner), old: first + i * 8, code: *b"DATA", sdna: 0, count: 1,
                payload: vec![1, 0, 0, 0].into(),
            }).collect(),
            ..Default::default()
        })?;
        let overwrite = |file: &Blend<'_>, value| file.with_delta(BlockDelta {
            changed_data: (0..300).map(|i| (owner, first + i * 8, vec![value, 0, 0, 0])).collect(),
            ..Default::default()
        });
        let mut raw = Vec::new();
        initial.write_to(&mut raw)?;
        let imported = Blend::from_raw(raw)?.with_delta(BlockDelta {
            added: vec![AddedBlockSpec {
                owner: Some(owner), old: first + 300 * 8, code: *b"DATA", sdna: 0, count: 1,
                payload: vec![0; 4].into(),
            }],
            ..Default::default()
        })?;
        for before in [&initial, &imported] {
            let changed = overwrite(before, 2)?;
            let reverted = overwrite(&changed, 1)?;
            assert!(!before.same_bytes(&changed));
            assert!(before.same_bytes(&reverted) && reverted.same_bytes(before));
            assert!(before.serialized_order.get().is_none() && reverted.serialized_order.get().is_none());
        }
        Ok(())
    }
}
