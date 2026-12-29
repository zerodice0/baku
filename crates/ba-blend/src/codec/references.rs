use super::{Blend, Block, BlockLayout, BlockMeta, BlockOverlay, BlockPayload, Dna, Header, OVERLAY_START_BIT, OrdMap, is_tracked_id};
use memchr::memmem::Finder;
use std::{cmp::Ordering, collections::{HashMap, HashSet}, ops::Range, sync::{Arc, Mutex, OnceLock}};

/// An SDNA record that contains a pointer to a particular old address.
#[derive(Clone, Copy)]
pub struct PointerBlock {
    pub owner: u64,
    pub meta: BlockMeta,
    start: usize,
    /// Number of live pointer slots when the source is a raw ID-pointer array.
    pub array_slots: Option<usize>,
}

// Base rows need only the target and source offset (16 bytes on 64-bit hosts).
// An added source sorts after the last base block of its owner, or before
// DNA/ENDB, grouped by added owner. Only edited rows need this larger key.
type Source = (usize, usize, usize, bool);

pub(super) fn material_owner(code: [u8; 4]) -> bool {
    matches!(&code, b"OB\0\0" | b"ME\0\0" | b"CU\0\0" | b"CV\0\0" | b"VO\0\0" | b"MB\0\0" | b"GP\0\0")
}

#[derive(Clone, Copy)]
struct PointerArray {
    pointer: usize,
    count: usize,
    count_size: usize,
    unsigned: bool,
}

impl PointerArray {
    fn of(dna: &Dna, sdna: usize, name: &str) -> Option<Self> {
        let (pointer, count) = match name {
            "Object" | "Mesh" | "Curve" | "Curves" | "Volume" | "MetaBall" => ("mat", "totcol"),
            "GreasePencil" => ("material_array", "material_array_size"),
            _ => return None,
        };
        let pointer = dna.field(sdna, pointer)?;
        let count = dna.field(sdna, count)?;
        if !pointer.pointer || !dna.member_name(pointer.name).starts_with("**")
            || dna.type_name(pointer.ty) != "Material" || count.pointer || count.count == 0
        {
            return None;
        }
        let ty = dna.type_name(count.ty);
        Some(Self {
            pointer: pointer.offset,
            count: count.offset,
            count_size: count.size / count.count,
            unsigned: ty.starts_with('u') || matches!(ty, "bool" | "char"),
        })
    }

    fn read(self, header: Header, bytes: &[u8]) -> Option<(u64, usize)> {
        let ptr = read_pointer(header, bytes.get(self.pointer..self.pointer + header.pointer_size)?);
        if ptr == 0 {
            return None;
        }
        let count = bytes.get(self.count..self.count + self.count_size)?;
        let n = match count.len() {
            1 if self.unsigned => i64::from(count[0]),
            1 => i64::from(count[0] as i8),
            2 if self.unsigned => i64::from(header.endian.u16(count.try_into().ok()?)),
            2 => i64::from(header.endian.u16(count.try_into().ok()?) as i16),
            4 if self.unsigned => i64::from(header.endian.u32(count.try_into().ok()?)),
            4 => i64::from(header.endian.u32(count.try_into().ok()?) as i32),
            8 => header.endian.u64(count.try_into().ok()?) as i64,
            _ => return None,
        };
        (n > 0).then_some((ptr, n as usize))
    }
}

fn read_pointer(header: Header, bytes: &[u8]) -> u64 {
    if header.pointer_size == 4 {
        u64::from(header.endian.u32(bytes.try_into().unwrap()))
    } else {
        header.endian.u64(bytes.try_into().unwrap())
    }
}

pub(super) struct ArrayState {
    source: Source,
    bytes: BlockPayload,
}

#[derive(Clone, Default)]
pub(super) struct References {
    base: Arc<OnceLock<Vec<(u64, usize)>>>,
    cold: Arc<Mutex<ColdReferences>>,
    schema: Arc<OnceLock<Vec<OnceLock<RecordPointers>>>>,
    changes: OrdMap<(u64, Source), bool>,
}

#[derive(Default)]
struct ColdReferences {
    targets: HashMap<u64, Arc<[usize]>>,
    scanned_work: usize,
    plan: Option<ByteSearchPlan>,
    work: Option<PointerWork>,
}

struct ByteSearchPlan {
    ranges: Vec<Range<usize>>,
    bytes: usize,
    work: PointerWork,
}

#[derive(Clone, Copy, Default)]
struct PointerWork {
    blocks: usize,
    slots: usize,
}

impl PointerWork {
    fn add(&mut self, slots: usize) {
        self.blocks += 1;
        self.slots = self.slots.saturating_add(slots);
    }

    fn indexed(self) -> usize {
        // Measure cost in equivalent streamed bytes. The compact builder is
        // more expensive per block than the pointer search; calibrate their
        // ratio without consulting a clock during the operation.
        self.blocks.saturating_mul(2048).saturating_add(self.slots.saturating_mul(64))
    }

    fn typed(self) -> usize {
        self.blocks.saturating_mul(128).saturating_add(self.slots.saturating_mul(64))
    }

    fn should_index(self, spent: usize, next: usize) -> bool {
        spent != 0 && spent.saturating_add(next) >= self.indexed()
    }
}

impl ByteSearchPlan {
    fn add(&mut self, range: Range<usize>, slots: usize) {
        if range.is_empty() { return; }
        self.work.add(slots);
        // Include small gaps such as BHeads to avoid restarting the SIMD
        // search while it is still on the same cache line.
        if let Some(last) = self.ranges.last_mut()
            && range.start <= last.end.saturating_add(64)
        {
            self.bytes += range.end.saturating_sub(last.end);
            last.end = last.end.max(range.end);
        } else {
            self.bytes += range.len();
            self.ranges.push(range);
        }
    }

    fn search_work(&self, header: Header) -> usize {
        if header.pointer_size == 8 && header.endian == crate::Endian::Little {
            self.bytes
        } else {
            self.work.typed()
        }
    }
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
    span: Range<usize>,
    weights: bool,
    array: Option<PointerArray>,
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
        let read = |bytes: &[u8]| read_pointer(h, bytes);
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
            return (self.layout.added_before - 1, slot, start, false);
        }
        if let Some(&idx) = self.layout.index.get(&owner) {
            let owner = self.layout.owner_pos(self.layout.blocks[idx].start).unwrap();
            let after = self.layout.owner_indices.get(owner + 1).copied().unwrap_or(self.layout.blocks.len());
            return (self.layout.blocks[after - 1].start, 0, start, false);
        }
        // Non-ID top-level additions also appear before DNA/ENDB.
        (self.layout.added_before - 1, start & !OVERLAY_START_BIT, start, false)
    }
}

impl References {
    fn schema(&self, cx: &ReferenceEdit<'_>) -> &[OnceLock<RecordPointers>] {
        self.schema.get_or_init(|| (0..cx.dna.structures().len()).map(|_| OnceLock::new()).collect())
    }

    fn plan<'s>(schema: &'s [OnceLock<RecordPointers>], cx: &ReferenceEdit<'_>, sdna: usize) -> Option<&'s RecordPointers> {
        if sdna == 0 { return None; }
        let cell = schema.get(sdna)?;
        Some(cell.get_or_init(|| {
            let record = &cx.dna.structures()[sdna];
            let mut offsets = Vec::new();
            if record.size != 0 {
                collect_offsets(cx.dna, cx.header.pointer_size, sdna, 0, &mut offsets, &mut Vec::new());
            }
            let array = PointerArray::of(cx.dna, sdna, &record.name);
            let span = offsets.iter().copied().min().unwrap_or(0)
                ..offsets.iter().copied().max().map_or(0, |last| last + cx.header.pointer_size);
            RecordPointers { size: record.size, offsets, span, weights: record.name == "MDeformVert", array }
        }))
    }

    fn record(&self, cx: &ReferenceEdit<'_>, sdna: usize) -> Option<&RecordPointers> {
        Self::plan(self.schema(cx), cx, sdna).filter(|record| !record.weights && !record.offsets.is_empty())
    }

    pub(super) fn records_pointers(&self, cx: &ReferenceEdit<'_>, sdna: usize) -> bool {
        self.record(cx, sdna).is_some()
    }

    fn make_byte_plan(&self, cx: &ReferenceEdit<'_>) -> ByteSearchPlan {
        let schema = self.schema(cx);
        let mut plan = ByteSearchPlan { ranges: Vec::new(), bytes: 0, work: PointerWork::default() };
        let mut material = None;
        for block in &cx.layout.blocks {
            let sdna = Self::plan(schema, cx, block.sdna);
            if block.code != *b"DATA" {
                material = if material_owner(block.code) {
                    sdna.and_then(|plan| plan.array)
                        .and_then(|array| array.read(cx.header, &cx.bytes[block.start..block.start + block.len]))
                } else {
                    None
                };
            }
            if let Some(record) = sdna.filter(|rec| !rec.weights && !rec.offsets.is_empty()) {
                let count = block.count.min(block.len / record.size);
                if count != 0 {
                    plan.add(block.start + record.span.start
                        ..block.start + (count - 1) * record.size + record.span.end,
                        count.saturating_mul(record.offsets.len()));
                }
            }
            if let Some((old, slots)) = material && block.code == *b"DATA" && block.old == old {
                let slots = slots.min(block.len / cx.header.pointer_size);
                plan.add(block.start..block.start + slots * cx.header.pointer_size, slots);
                material = None;
            }
        }
        plan
    }

    fn build_index(&self, cx: &ReferenceEdit<'_>) -> &[(u64, usize)] {
        self.base.get_or_init(|| {
            let mut rows = Vec::new();
            // Most addresses near a DATA record on the heap are other DATA
            // records. A bitmap per 512-byte address range compresses that
            // membership test and reuses it for pointers into the same range.
            let pages = (cx.layout.unique_data.0.len() > 1024).then(|| {
                let mut pages = HashMap::<_, u64, super::FxBuildHasher>::default();
                for &(old, _) in &cx.layout.unique_data.0 {
                    if old & 7 == 0 {
                        *pages.entry(old >> 9).or_default() |= 1 << ((old >> 3) & 63);
                    }
                }
                for &old in cx.layout.index.keys() {
                    if old & 7 == 0 && let Some(bits) = pages.get_mut(&(old >> 9)) {
                        *bits &= !(1 << ((old >> 3) & 63));
                    }
                }
                pages
            });
            let mut recent = [(u64::MAX, 0); 64];
            let mut known_data = |target: u64| {
                if let Some(pages) = &pages && target & 7 == 0 {
                    let page = target >> 9;
                    let slot = &mut recent[(page & 63) as usize];
                    if slot.0 != page {
                        *slot = (page, pages.get(&page).copied().unwrap_or(0));
                    }
                    slot.1 & (1_u64 << ((target >> 3) & 63)) != 0
                } else {
                    cx.known_data(target)
                }
            };
            self.scan_base(cx, |target, start| {
                let row = (target, start * 2);
                if rows.last() != Some(&row) && !known_data(target) { rows.push(row); }
            });
            drop(pages);
            self.scan_base_arrays(cx, |target, token| rows.push((target, token)));
            rows.sort_unstable();
            rows.dedup();
            rows.shrink_to_fit();
            rows
        })
    }

    fn rows_for(&self, cx: &ReferenceEdit<'_>, target: u64) -> BaseRows<'_> {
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
        let spent = cold.scanned_work;
        let plan = cold.plan.get_or_insert_with(|| self.make_byte_plan(cx));
        let work = plan.search_work(cx.header);
        let estimate = plan.work;
        if estimate.should_index(spent, work) {
            cold.plan = None;
            cold.targets.clear();
            let base = self.build_index(cx);
            return BaseRows::All(&base[slice(base)]);
        }
        let [rows] = self.search_base(cx, plan, [target]);
        cold.work = Some(estimate);
        cold.scanned_work = spent.saturating_add(work);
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
        let spent = cold.scanned_work;
        let cached = cold.work;
        if cached.is_some_and(|estimate| estimate.should_index(spent, estimate.typed())) {
            cold.plan = None;
            cold.targets.clear();
            self.build_index(cx);
            return;
        }
        let work = if missing.len() <= 2 {
            let mut targets = missing.into_keys();
            let first_id = targets.next().unwrap();
            let second_id = targets.next();
            let mut first = Vec::new();
            let mut second = Vec::new();
            let work = self.search_typed(cx, cached, |old, token| {
                let rows = if old == first_id { &mut first }
                    else if second_id == Some(old) { &mut second }
                    else { return; };
                if rows.last() != Some(&token) { rows.push(token); }
            });
            for (id, mut rows) in std::iter::once((first_id, first)).chain(second_id.zip(Some(second))) {
                if rows.last().is_some_and(|token| token & 1 != 0) {
                    rows.sort_unstable();
                }
                cold.targets.insert(id, rows.into());
            }
            work
        } else {
            let work = self.search_typed(cx, cached, |old, token| {
                if let Some(rows) = missing.get_mut(&old) && rows.last() != Some(&token) {
                    rows.push(token);
                }
            });
            cold.targets.extend(missing.into_iter().map(|(id, mut rows)| {
                if rows.last().is_some_and(|token| token & 1 != 0) {
                    rows.sort_unstable();
                }
                (id, rows.into())
            }));
            work
        };
        cold.work = Some(work);
        cold.scanned_work = spent.saturating_add(work.typed());
    }

    /// Search the uncompressed pointer-bearing spans for a single address,
    /// or fuse several addresses into one schema walk. Only matches in SDNA
    /// pointer fields or declared array slots count.
    /// Overlay pointer changes are merged separately by `Blend::pointer_blocks`.
    fn search_base<const N: usize>(&self, cx: &ReferenceEdit<'_>, byte_plan: &ByteSearchPlan, targets: [u64; N]) -> [Vec<usize>; N] {
        let mut rows = std::array::from_fn(|_| Vec::new());
        let width = cx.header.pointer_size;
        if N != 1 || width != 8 || cx.header.endian != crate::Endian::Little {
            let mut found = |old, token| {
                if let Some(i) = targets.iter().position(|&target| target == old)
                    && rows[i].last() != Some(&token)
                {
                    rows[i].push(token);
                }
            };
            self.scan_base(cx, |old, start| found(old, start * 2));
            self.scan_base_arrays(cx, found);
            for rows in &mut rows {
                rows.sort_unstable();
                rows.dedup();
            }
            return rows;
        }
        let encoded = targets.map(u64::to_le_bytes);
        let schema = self.schema(cx);
        let mut block: Option<(&Block, Option<&RecordPointers>, Option<(usize, usize)>)> = None;
        let mut saw_array = false;
        let mut hit = |at: usize, index: usize| {
            let blocks = &cx.layout.blocks;
            let (record, plan, array) = match block {
                Some(entry) if at < entry.0.start + entry.0.len => entry,
                _ => {
                    let i = blocks.partition_point(|b| b.start <= at);
                    let Some(record) = i.checked_sub(1).and_then(|i| blocks.get(i)) else { return; };
                    let plan = Self::plan(schema, cx, record.sdna)
                        .filter(|r| !r.weights && !r.offsets.is_empty());
                    let array = Self::search_array_at(schema, cx, i - 1);
                    block = Some((record, plan, array));
                    (record, plan, array)
                }
            };
            let offset = at - record.start;
            if let Some(plan) = plan
                && offset / plan.size < record.count.min(record.len / plan.size)
                && plan.offsets.contains(&(offset % plan.size))
            {
                let token = record.start * 2;
                if rows[index].last() != Some(&token) { rows[index].push(token); }
            }
            if let Some((token, slots)) = array && offset % width == 0 && offset / width < slots {
                saw_array = true;
                if rows[index].last() != Some(&token) { rows[index].push(token); }
            }
        };
        let finder = Finder::new(&encoded[0]);
        for range in &byte_plan.ranges {
            let mut from = range.start;
            while let Some(offset) = finder.find(&cx.bytes[from..range.end]) {
                let at = from + offset;
                hit(at, 0);
                // A non-pointer occurrence may overlap a real pointer.
                from = at + 1;
            }
        }
        if saw_array {
            for rows in &mut rows {
                rows.sort_unstable();
                rows.dedup();
            }
        }
        rows
    }

    fn search_array_at(schema: &[OnceLock<RecordPointers>], cx: &ReferenceEdit<'_>, index: usize) -> Option<(usize, usize)> {
        let owners = &cx.layout.owner_indices;
        let pos = owners.partition_point(|&owner| owner < index).checked_sub(1)?;
        let owner = &cx.layout.blocks[owners[pos]];
        if !material_owner(owner.code) || owners.get(pos + 1).is_some_and(|&next| index >= next) {
            return None;
        }
        let candidate = &cx.layout.blocks[index];
        let array = Self::plan(schema, cx, owner.sdna)?.array?;
        let (address, slots) = array.read(cx.header, &cx.bytes[owner.start..owner.start + owner.len])?;
        if address != candidate.old || cx.layout.blocks[owners[pos] + 1..index].iter().any(|b| b.old == address) {
            return None;
        }
        Some((owner.start * 2 + 1, slots.min(candidate.len / cx.header.pointer_size)))
    }

    fn scan_base(&self, cx: &ReferenceEdit<'_>, mut visit: impl FnMut(u64, usize)) {
        self.scan_base_records(cx, |block, record| {
            let bytes = &cx.bytes[block.start..block.start + block.len];
            record.targets(cx.header, block.count, Payload::Raw(bytes), |old| visit(old, block.start));
        });
    }

    fn scan_base_records(&self, cx: &ReferenceEdit<'_>, mut visit: impl FnMut(&Block, &RecordPointers)) {
        let schema = self.schema(cx);
        for block in &cx.layout.blocks {
            if let Some(record) = Self::plan(schema, cx, block.sdna)
                .filter(|rec| !rec.weights && !rec.offsets.is_empty())
            {
                visit(block, record);
            }
        }
    }

    fn search_typed(&self, cx: &ReferenceEdit<'_>, work: Option<PointerWork>, mut found: impl FnMut(u64, usize)) -> PointerWork {
        let work = if let Some(work) = work {
            self.scan_base(cx, |target, start| found(target, start * 2));
            work
        } else {
            let mut work = PointerWork::default();
            self.scan_base_records(cx, |block, record| {
                let bytes = &cx.bytes[block.start..block.start + block.len];
                let count = block.count.min(block.len / record.size);
                work.add(count.saturating_mul(record.offsets.len()));
                record.targets(cx.header, count, Payload::Raw(bytes), |old| found(old, block.start * 2));
            });
            work
        };
        self.scan_base_arrays(cx, found);
        work
    }

    fn scan_base_arrays(&self, cx: &ReferenceEdit<'_>, mut visit: impl FnMut(u64, usize)) {
        let schema = self.schema(cx);
        let owners = &cx.layout.owner_indices;
        for (position, &index) in owners.iter().enumerate() {
            let block = &cx.layout.blocks[index];
            if !material_owner(block.code) { continue; }
            let end = owners.get(position + 1).copied().unwrap_or(cx.layout.blocks.len());
            if end == index + 1 { continue; }
            let Some(array) = Self::plan(schema, cx, block.sdna).and_then(|rec| rec.array) else { continue };
            let bytes = &cx.bytes[block.start..block.start + block.len];
            let Some((address, slots)) = array.read(cx.header, bytes) else { continue };
            // These ranges do not overlap. Scanning the owner's DATA once is
            // linear overall and avoids global-address and owner binary searches.
            let Some(data) = cx.layout.blocks[index + 1..end].iter().find(|b| b.old == address) else { continue };
            let array = &cx.bytes[data.start..data.start + data.len];
            for raw in array.chunks_exact(cx.header.pointer_size).take(slots) {
                let target = read_pointer(cx.header, raw);
                if target != 0 {
                    visit(target, block.start * 2 + 1);
                }
            }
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
            self.update(cx, block, (start, 0, start, false), before, Payload::Shared(payload));
        }
    }

    pub(super) fn added(&mut self, cx: &ReferenceEdit<'_>, ov: &BlockOverlay, slot: usize) {
        let entry = ov.added[slot].as_ref().expect("new block");
        if self.records_pointers(cx, entry.block.sdna) {
            let source = cx.added_source(ov, entry.owner_old, entry.block.start);
            self.update(cx, &entry.block, source, Payload::Raw(&[]), Payload::Shared(&entry.payload));
        }
    }

    pub(super) fn update_array(&mut self, header: Header, before: Option<ArrayState>, after: Option<ArrayState>) {
        if before.as_ref().zip(after.as_ref()).is_some_and(|(a, b)| a.source == b.source && a.bytes == b.bytes) {
            return;
        }
        let targets = |array: &ArrayState| {
            let mut found = Vec::new();
            let mut raw = [0; 8];
            let raw = &mut raw[..header.pointer_size];
            for offset in (0..array.bytes.len()).step_by(header.pointer_size) {
                array.bytes.read_at(offset, raw).expect("bounded array slot");
                let target = read_pointer(header, raw);
                if target != 0 {
                    found.push(target);
                }
            }
            found.sort_unstable();
            found.dedup();
            found
        };
        for (state, present) in [(before, false), (after, true)] {
            if let Some(state) = state {
                for target in targets(&state) {
                    let key = (target, state.source);
                    if self.changes.remove(&key).is_none() {
                        self.changes.insert(key, present);
                    }
                }
            }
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

    /// Visit records and declared raw ID-pointer arrays pointing at `target`,
    /// grouped by owner in file order.
    pub fn pointer_blocks(&self, target: u64) -> impl Iterator<Item = PointerBlock> + '_ {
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
            else { self.references.rows_for(&cx, target) };
        let mut rows = (0..).map_while(move |i| base.start_at(i).map(|token| {
            let start = token / 2;
            (start, 0, start, token & 1 != 0)
        })).peekable();
        let mut changes = self.references.changes.range(
            (target, (0, 0, 0, false))..=(target, (usize::MAX, usize::MAX, usize::MAX, true))
        ).peekable();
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
        scanned.into_iter().flatten().chain(sources.filter(move |_| !scan && target != 0).filter_map(move |(_, _, start, array)| {
            let ov = self.overlay.as_deref();
            if start & OVERLAY_START_BIT != 0 {
                let entry = ov?.added.get(start & !OVERLAY_START_BIT)?.as_ref()?;
                if array {
                    return self.material_array_hit(entry.owner_old);
                }
                return Some(PointerBlock { owner: entry.owner_old, meta: (&entry.block).into(), start, array_slots: None });
            }
            let block = cx.base_block(start)?;
            let owner = if block.code == *b"DATA" { self.layout.owner_old(start).unwrap_or(0) } else { block.old };
            if is_tracked_id(block.code, block.old) && ov.is_some_and(|ov| {
                ov.deleted_ids.contains(&owner) || (block.code == *b"DATA" && ov.deleted_data.contains(&(owner, block.old)))
            }) {
                return None;
            }
            if array {
                self.material_array_hit(owner)
            } else {
                Some(PointerBlock { owner, meta: block.into(), start, array_slots: None })
            }
        }))
    }

    /// Test whether a particular owner references an ID from a typed DATA record,
    /// without requiring a full reverse index for an isolated membership query.
    pub fn id_has_owned_reference(&self, target: u64, owner: u64, sdna: usize) -> bool {
        self.pointer_blocks(target).any(|hit| {
            hit.owner == owner && hit.meta.code == *b"DATA" && hit.meta.sdna == sdna
        })
    }

    pub fn id_referrers(&self) -> IdReferrers<'_, '_> {
        IdReferrers { file: self }
    }

    /// Combine cold lookups when one edit needs several addresses. Later
    /// queries can iterate only the cached hits and authored pointer changes.
    pub fn prepare_id_referrers(&self, ids: impl Iterator<Item = u64>) {
        if self.references.base.get().is_none() {
            self.references.prepare_batch(&self.reference_context(), &ids.collect());
        }
    }

    /// Find the live referrers of selected IDs using the same index as single queries.
    pub fn id_referrers_to(&self, ids: &HashSet<u64>) -> HashMap<u64, Vec<PointerBlock>> {
        self.references.prepare_batch(&self.reference_context(), ids);
        ids.iter().map(|&id| (id, self.pointer_blocks(id).collect())).collect()
    }

    fn scan_pointer_target(&self, target: u64) -> Vec<PointerBlock> {
        let cx = self.reference_context();
        let schema = self.references.schema(&cx);
        let mut hits = Vec::new();
        let mut owner = 0;
        let mut visit = |block: Block, start| -> Result<(), std::convert::Infallible> {
            if block.code != *b"DATA" { owner = block.old; }
            if let Some(record) = References::plan(schema, &cx, block.sdna).filter(|r| !r.offsets.is_empty()) {
                let payload = self.overlay_payload(start).map(Payload::Shared)
                    .unwrap_or_else(|| Payload::Raw(&cx.bytes[start..start + block.len]));
                let mut found = false;
                record.targets(cx.header, block.count, payload, |p| found |= p == target);
                if found {
                    hits.push(PointerBlock { owner, meta: (&block).into(), start, array_slots: None });
                }
            }
            if material_owner(block.code)
                && let Some(hit) = self.material_array_hit(owner)
                && self.pointer_block_payload(hit).chunks_exact(cx.header.pointer_size)
                    .take(hit.array_slots.unwrap()).any(|raw| read_pointer(cx.header, raw) == target)
            {
                hits.push(hit);
            }
            Ok(())
        };
        let Ok(()) = self.for_each_live_block(&mut visit);
        hits
    }

    fn material_array_plan(&self, block: &Block) -> Option<PointerArray> {
        if !material_owner(block.code) { return None; }
        let cx = self.reference_context();
        References::plan(self.references.schema(&cx), &cx, block.sdna)?.array
    }

    pub(super) fn material_array_link(&self, owner: u64) -> Option<(u64, usize)> {
        let block = self.global_raw(owner)?;
        self.material_array_plan(block)?.read(self.header, self.payload_raw(block))
    }

    /// Revalidate an indexed array against an in-flight owner's payload before
    /// changing the DATA. The caller must also bound the slots by its DATA length.
    pub fn edited_array_slots(&self, hit: PointerBlock, owner_payload: &[u8]) -> Option<usize> {
        hit.array_slots?;
        let (address, count) = self.material_array_plan(self.global_raw(hit.owner)?)?
            .read(self.header, owner_payload)?;
        (address == hit.meta.old).then_some(count)
    }

    fn material_array_hit(&self, owner: u64) -> Option<PointerBlock> {
        let (address, count) = self.material_array_link(owner)?;
        let block = self.local_data_by_owner_raw(owner, address)?;
        let slots = count.min(block.len / self.header.pointer_size);
        (slots != 0).then(|| PointerBlock {
            owner, meta: block.into(), start: block.start, array_slots: Some(slots)
        })
    }

    pub(super) fn material_array_state(&self, owner: u64) -> Option<ArrayState> {
        let hit = self.material_array_hit(owner)?;
        let size = hit.array_slots.unwrap() * self.header.pointer_size;
        let start = self.global_raw(owner)?.start;
        let mut source = if start & OVERLAY_START_BIT != 0 {
            self.reference_context().added_source(self.overlay.as_deref()?, owner, start)
        } else {
            (start, 0, start, false)
        };
        source.3 = true;
        let bytes = self.shared_raw_payload(hit.start, hit.meta.len).slice(0..size)?;
        Some(ArrayState { source, bytes })
    }

    /// Real slots from the SDNA-declared material pointer array and its count.
    /// Padding and other untyped DATA must never be interpreted as ID pointers.
    pub fn id_material_pointers(&self, owner: u64) -> impl Iterator<Item = u64> + '_ {
        self.material_array_hit(owner).into_iter().flat_map(|hit| {
            self.pointer_block_payload(hit).chunks_exact(self.header.pointer_size)
                .take(hit.array_slots.unwrap()).map(|raw| read_pointer(self.header, raw))
        })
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
    fn cold_pointer_search_matches_sdna_for_compressed_scenes_and_false_candidates() -> crate::Result<()> {
        let check = |file: &Blend<'_>, targets: [u64; 2]| {
            let refs = References::default();
            let cx = file.reference_context();
            let mut expected = [Vec::new(), Vec::new()];
            let mut add = |target, token| {
                for (i, &address) in targets.iter().enumerate() {
                    if target == address { expected[i].push(token); }
                }
            };
            refs.scan_base(&cx, |old, start| add(old, start * 2));
            refs.scan_base_arrays(&cx, add);
            for rows in &mut expected {
                rows.sort_unstable();
                rows.dedup();
            }
            let plan = refs.make_byte_plan(&cx);
            assert_eq!(refs.search_base(&cx, &plan, targets), expected);
            assert_eq!(refs.search_base(&cx, &plan, [targets[0]])[0], expected[0]);
            assert_eq!(refs.search_base(&cx, &plan, [targets[1]])[0], expected[1]);
        };
        for input in [
            include_bytes!("../../tests/cloth.blend").as_slice(),
            include_bytes!("../../tests/geometry.blend").as_slice(),
            include_bytes!("../../tests/instances.blend").as_slice(),
            include_bytes!("../../tests/surfaces.blend").as_slice(),
        ] {
            let file = Blend::parse(input)?;
            let first = file.ids("OB").next().unwrap().old();
            for code in ["OB", "ME", "MA", "NT", "SC"] {
                if let Some(id) = file.ids(code).find(|id| id.old() != first) {
                    check(&file, [first, id.old()]);
                }
            }
        }
        let imported = Blend::parse(include_bytes!("../../tests/instances.blend"))?;
        let owner = imported.ids("SC").next().unwrap().old();
        let base = imported.ids("OB").next().unwrap().old();
        let sdna = imported.dna().find("Base").unwrap();
        let size = imported.dna().structure(sdna).unwrap().size;
        let at = imported.dna().field(sdna, "object").unwrap().offset;
        let address = 0x0101_0101_0101_0101_u64;
        let old = imported.blocks().iter().map(|b| b.old).max().unwrap() + 8;
        let mut payload = vec![0; size * 2];
        payload[at - 1..at + 8].fill(1);
        payload[size + at..size + at + 8].copy_from_slice(&base.to_le_bytes());
        let file = imported.with_delta(BlockDelta {
            added: vec![
                AddedBlockSpec { owner: Some(owner), old, code: *b"DATA", sdna, count: 2, payload: payload.into() },
                AddedBlockSpec { owner: Some(owner), old: old + 8, code: *b"DATA", sdna: 0, count: 1, payload: vec![1; 8].into() },
            ],
            ..Default::default()
        })?;
        let reopened = Blend::from_raw(file.to_bytes(Compression::Raw)?)?;
        check(&reopened, [address, base]);
        assert_eq!(reopened.pointer_blocks(address).map(|hit| hit.meta.old).collect::<Vec<_>>(), [old]);
        Ok(())
    }

    #[test]
    fn base_flag_column_preserves_pointer_references_and_rejects_stale_payloads() -> crate::Result<()> {
        let mut file = Blend::parse(include_bytes!("../../tests/instances.blend"))?.clone_shared();
        let scene = file.ids("SC").next().unwrap();
        let owner = scene.old();
        let base = scene.list("view_layers").next().unwrap().list("object_bases").next().unwrap();
        let old = base.old();
        let pointer = base.ptr("object");
        let selected = base.int("flag") as u64 & 1;
        let before = file.clone_shared();
        let column = file.base_flag_column(owner, "flag", true, [(old, selected ^ 1)].into_iter())?.unwrap();
        let stale = file.base_flag_column(owner, "flag", true, [(old, selected ^ 1)].into_iter())?.unwrap();
        file.apply_delta_in_place(BlockDelta { base_flags: Some(column), ..Default::default() })?;
        assert_eq!(file.get(owner).unwrap().local_get(old).unwrap().int("flag") as u64 & 1, selected ^ 1);
        assert!(file.apply_delta_in_place(BlockDelta { base_flags: Some(stale), ..Default::default() }).is_err());
        let indexed = |f: &Blend<'_>| f.pointer_blocks(pointer).map(|hit| (hit.owner, hit.meta.old)).collect::<Vec<_>>();
        assert_eq!(indexed(&file), indexed(&before));
        let column = file.base_flag_column(owner, "flag", true, [(old, selected)].into_iter())?;
        file.apply_delta_in_place(BlockDelta { base_flags: column, ..Default::default() })?;
        assert_eq!(file.to_bytes(Compression::Raw)?, before.to_bytes(Compression::Raw)?);
        Ok(())
    }

    #[test]
    fn scoped_material_arrays_follow_live_slot_counts_and_payloads() -> crate::Result<()> {
        let mut file = Blend::parse(include_bytes!("../../tests/instances.blend"))?.clone_shared();
        let owner = file.ids("ME").next().unwrap().old();
        let target = file.ids("OB").next().unwrap().old();
        let other = file.ids("SC").next().unwrap().old();
        let old = file.blocks().iter().map(|b| b.old).max().unwrap() + 8;
        let record = *file.global_raw(owner).unwrap();
        let mat = file.dna().field(record.sdna, "mat").unwrap().offset;
        let count = *file.dna().field(record.sdna, "totcol").unwrap();
        let id_bytes = file.payload_raw(&record).to_vec();
        let id = |address: u64, n: u32| {
            let mut bytes = id_bytes.clone();
            bytes[mat..mat + 8].copy_from_slice(&address.to_le_bytes());
            bytes[count.offset..count.offset + count.size]
                .copy_from_slice(&n.to_le_bytes()[..count.size]);
            bytes
        };
        let raw = |values: [u64; 3]| values.into_iter().flat_map(u64::to_le_bytes).collect::<Vec<_>>();
        let add = |address, values| AddedBlockSpec {
            owner: Some(owner), code: *b"DATA", old: address, sdna: 0, count: 1, payload: raw(values).into(),
        };
        file.apply_delta_in_place(BlockDelta {
            changed_ids: vec![(owner, id(old, 2))],
            added: vec![add(old, [target, target, other]), add(old + 8, [other, other, target])],
            ..Default::default()
        })?;
        let mut file = Blend::from_raw(file.to_bytes(Compression::Raw)?)?;
        let check = |file: &Blend<'_>, expected: &[u64]| -> crate::Result<()> {
            let reopen = Blend::from_raw(file.to_bytes(Compression::Raw)?)?;
            for file in [file, &reopen] {
                assert_eq!(file.id_material_pointers(owner).collect::<Vec<_>>(), expected);
                for addr in [target, other] {
                    let indexed = file.pointer_blocks(addr)
                        .filter(|hit| hit.owner == owner).find_map(|hit| hit.array_slots);
                    assert_eq!(indexed, expected.contains(&addr).then_some(expected.len()));
                }
            }
            Ok(())
        };
        check(&file, &[target, target])?;
        let checkpoint = file.clone_shared();
        file.apply_delta_in_place(BlockDelta {
            changed_ids: vec![(owner, id(old + 8, 1))], ..Default::default()
        })?;
        check(&file, &[other])?;
        file.apply_delta_in_place(BlockDelta {
            shared_data: vec![(owner, old + 8, raw([target, other, target]).into())], ..Default::default()
        })?;
        check(&file, &[target])?;
        file.apply_delta_in_place(BlockDelta { deleted_data: vec![(owner, old + 8)], ..Default::default() })?;
        check(&file, &[])?;
        file.apply_delta_in_place(BlockDelta { added: vec![add(old + 8, [other, target, target])], ..Default::default() })?;
        check(&file, &[other])?;
        check(&checkpoint, &[target, target])?;
        Ok(())
    }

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
        let mut original_rows = vec![
            add_object(fresh),
            add_data(owner, fresh + 8, original),
            // A DATA address can equal a global ID address. The index must
            // retain references to that address rather than filtering them.
            add_data(owner, fresh, fresh),
        ];
        original_rows.extend((0..1025).map(|i| add_data(owner, fresh + 0x10000 + i * 8, 0)));
        let initial = imported.with_delta(BlockDelta { added: original_rows, ..Default::default() })?;
        let mut file = Blend::from_raw(initial.to_bytes(Compression::Raw)?)?;
        assert!(file.layout.unique_data.get(fresh).is_some());
        assert!(file.global_raw(fresh).is_some());
        let pair = HashSet::from([original, fresh]);
        let checkpoint_refs = file.id_referrers_to(&pair);
        let edited = file.with_delta(BlockDelta {
            changed_data: vec![(owner, fresh + 8, data(fresh))],
            ..Default::default()
        })?;
        assert_eq!(edited.id_referrers_to(&pair)[&fresh].len(), checkpoint_refs[&fresh].len() + 1);
        assert_eq!(file.id_referrers_to(&pair)[&fresh].len(), checkpoint_refs[&fresh].len());
        assert!(file.references.base.get().is_none());
        let plan = file.references.make_byte_plan(&file.reference_context());
        let build_after = plan.work.indexed().div_ceil(plan.bytes);
        for index in 0..build_after {
            let unused = fresh + 0x1000 + index as u64 * 8;
            assert_eq!(file.pointer_blocks(unused).count(), 0);
        }
        assert!(file.references.base.get().is_some());
        assert_eq!(file.pointer_blocks(fresh).count(), file.scan_pointer_target(fresh).len());
        let logical = |hit: PointerBlock| (hit.owner, hit.meta, hit.array_slots);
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
