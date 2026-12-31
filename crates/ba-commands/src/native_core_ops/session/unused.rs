//! The stream a save writes: the document without the datablocks nothing uses, with the users
//! of linked data stored as the stream shows them.
//!
//! Blender's save skips a local datablock with no user and no fake user, and writes a linked
//! one only while something written uses it. The document keeps all of them, as a session
//! does, and snapshots and checkpoints copy them. Nothing maintains the stored user counts, so
//! use is read from the pointers the document holds: a datablock is used when a block of
//! another datablock, or of the file's globals, points at it. A pointer Blender does not count
//! as a user generally keeps its target too. Weak override item references do not.

use ba_blend::{Blend, Block, BlockDelta, Dna, Endian, codec::PayloadEdits, dna::Field};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::{collections::BTreeSet, io::Write};

const ID_FLAG_FAKEUSER: i64 = 1 << 9;

/// Kinds a save always writes: Blender never counts scenes, workspaces, screens and window
/// managers as unused. Newly created texts carry ID_FLAG_FAKEUSER and stay alive via that flag
/// until a caller explicitly clears use_fake_user.
const ALWAYS_WRITTEN: [&[u8; 2]; 5] = [b"SC", b"WS", b"WM", b"SR", b"SN"];

/// Where a struct holds a pointer, and whether it points at an array of pointers.
struct Pointer {
    offset: usize,
    array: bool,
}

struct Record {
    size: usize,
    pointers: Vec<Pointer>,
    id: Option<IdLayout>,
    shape: Option<Field>,
}

/// Refresh serialized ranges and resolve member offsets only for new SDNA types.
fn index_stream(
    dna: &Dna,
    blocks: &[Block],
    known: &mut [Option<Record>],
    groups: &mut Vec<Group>,
    weak: &mut Vec<usize>,
    mut visit_owner: impl FnMut(usize, usize, &Block, Option<&Record>),
) {
    groups.clear();
    weak.clear();
    let weak_sdna = dna.find("IDOverrideLibraryPropertyOperation");
    let mut within = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        let owner = match groups.last_mut() {
            Some(group) if block.code == *b"DATA" => {
                group.end = index + 1;
                false
            }
            _ => {
                groups.push(Group { head: index, end: index + 1 });
                true
            }
        };
        if weak_sdna == Some(block.sdna) {
            weak.push(index);
        }
        let record = (block.sdna != 0).then(|| known.get_mut(block.sdna)).flatten().map(|slot| {
            &*slot.get_or_insert_with(|| {
                let structure = &dna.structures()[block.sdna];
                let size = structure.size;
                let placeholder = structure.name == "ID";
                let mut pointers = Vec::new();
                if !placeholder && size != 0 {
                    flatten(dna, block.sdna, 0, &mut within, size, &mut pointers);
                }
                Record {
                    size,
                    pointers,
                    id: IdLayout::new(dna, block.sdna, placeholder),
                    shape: dna.field(block.sdna, "from").copied().filter(|f| f.pointer),
                }
            })
        });
        if owner {
            visit_owner(groups.len() - 1, index, block, record);
        }
    }
}

fn flatten(
    dna: &Dna,
    sdna: usize,
    base: usize,
    within: &mut Vec<usize>,
    limit: usize,
    out: &mut Vec<Pointer>,
) {
    let Some(structure) = dna.structure(sdna) else {
        return;
    };
    // A struct a schema nests in itself has no innermost field.
    if within.contains(&sdna) {
        return;
    }
    let width = dna.pointer_size();
    for field in &structure.fields {
        let name = dna.field_name(field);
        let Some(start) = base.checked_add(field.offset) else {
            return;
        };
        if field.pointer {
            // A shape key points back at the datablock it shapes; that is not a use of it.
            if (structure.name == "Key" && name == "*from")
                || (structure.name == "IDOverrideLibraryPropertyOperation"
                    && matches!(name, "*subitem_reference_id" | "*subitem_local_id"))
            {
                continue;
            }
            let array = name.starts_with("**");
            for index in 0..field.count {
                let Some(offset) = index
                    .checked_mul(width)
                    .and_then(|step| start.checked_add(step))
                    .filter(|offset| offset.saturating_add(width) <= limit)
                else {
                    break;
                };
                if out.len() >= limit {
                    return;
                }
                out.push(Pointer { offset, array });
            }
            continue;
        }
        // The datablock header links its neighbours in the list it was written from and
        // names its library; neither is a use.
        let ty = dna.type_name(field.ty);
        if ty == "ID" {
            continue;
        }
        if let Some(child) = dna.find(ty)
            && let Some(inner) = dna.structure(child)
            && inner.size > 0
        {
            for index in 0..field.count {
                let Some(offset) = index
                    .checked_mul(inner.size)
                    .and_then(|step| start.checked_add(step))
                    .filter(|offset| *offset < limit)
                else {
                    break;
                };
                within.push(sdna);
                flatten(dna, child, offset, within, limit, out);
                within.pop();
            }
        }
    }
}

/// A datablock, or the file's globals, with the DATA blocks that follow it.
struct Group {
    head: usize,
    end: usize,
}

fn is_id(block: &Block) -> bool {
    block.code[..2].iter().all(u8::is_ascii_uppercase) && block.code[2..] == [0, 0]
}

/// Append one dense target index per reference. Repeated references are distinct users.
fn targets(
    file: &Blend<'_>,
    group: &Group,
    ids: &FxHashMap<u64, usize>,
    layouts: &[Option<Record>],
    arrays: &mut FxHashSet<u64>,
    found: &mut Vec<usize>,
) {
    let header = file.header();
    match (header.pointer_size, header.endian) {
        (4, Endian::Little) => targets_words(file, group, ids, layouts, arrays, found, |bytes| u64::from(u32::from_le_bytes(bytes))),
        (4, Endian::Big) => targets_words(file, group, ids, layouts, arrays, found, |bytes| u64::from(u32::from_be_bytes(bytes))),
        (_, Endian::Little) => targets_words(file, group, ids, layouts, arrays, found, u64::from_le_bytes),
        (_, Endian::Big) => targets_words(file, group, ids, layouts, arrays, found, u64::from_be_bytes),
    }
}

fn targets_words<const WIDTH: usize>(
    file: &Blend<'_>,
    group: &Group,
    ids: &FxHashMap<u64, usize>,
    layouts: &[Option<Record>],
    arrays: &mut FxHashSet<u64>,
    found: &mut Vec<usize>,
    read: impl Fn([u8; WIDTH]) -> u64,
) {
    let blocks = &file.blocks()[group.head..group.end];
    let own = blocks[0].old;
    arrays.clear();
    for (index, block) in (group.head..).zip(blocks).filter(|(_, block)| block.sdna != 0) {
        let Some(record) = layouts.get(block.sdna).and_then(Option::as_ref)
            .filter(|record| !record.pointers.is_empty()) else { continue };
        for element in file.block_payload_at(index).unwrap_or_default()
            .chunks_exact(record.size).take(block.count)
        {
            for pointer in &record.pointers {
                let Some(bytes) = element.get(pointer.offset..).and_then(<[u8]>::first_chunk::<WIDTH>) else {
                    continue;
                };
                let address = read(*bytes);
                if address == 0 {
                    continue;
                }
                if pointer.array {
                    arrays.insert(address);
                } else if address != own && let Some(&target) = ids.get(&address) {
                    found.push(target);
                }
            }
        }
    }
    // Material slots and the like: raw arrays of pointers, known as such by the field that
    // points at them.
    if !arrays.is_empty() {
        for (index, _) in (group.head..).zip(blocks)
            .filter(|(_, block)| block.sdna == 0 && arrays.contains(&block.old))
        {
            found.extend(file.block_payload_at(index).unwrap_or_default()
                .as_chunks::<WIDTH>().0.iter().copied()
                .map(&read)
                .filter(|&address| address != own)
                .filter_map(|address| ids.get(&address).copied()));
        }
    }
}

/// A compressed adjacency list. Each shard owns one edge buffer, not one allocation
/// per datablock. Shards keep large pointer scans parallel without copying their results.
struct TargetShard {
    ends: Vec<usize>,
    edges: Vec<usize>,
}

struct Targets {
    shard_len: usize,
    shards: Vec<TargetShard>,
    edits: FxHashMap<usize, Vec<usize>>,
}

impl Targets {
    fn new(file: &Blend<'_>, groups: &[Group], ids: &FxHashMap<u64, usize>, layouts: &[Option<Record>]) -> Self {
        let scan = |groups: &[Group]| {
            let mut ends = Vec::with_capacity(groups.len() + 1);
            let mut edges = Vec::new();
            let mut arrays = FxHashSet::default();
            ends.push(0);
            for group in groups {
                targets(file, group, ids, layouts, &mut arrays, &mut edges);
                ends.push(edges.len());
            }
            TargetShard { ends, edges }
        };
        const GROUPS_PER_TASK: usize = 8192;
        if groups.len() >= 2 * GROUPS_PER_TASK {
            Self {
                shard_len: GROUPS_PER_TASK,
                shards: groups.par_chunks(GROUPS_PER_TASK).map(scan).collect(),
                edits: FxHashMap::default(),
            }
        } else {
            Self { shard_len: groups.len().max(1), shards: vec![scan(groups)], edits: FxHashMap::default() }
        }
    }

    fn from(&self, group: usize) -> &[usize] {
        if let Some(edges) = self.edits.get(&group) {
            return edges;
        }
        let shard = &self.shards[group / self.shard_len];
        let local = group % self.shard_len;
        &shard.edges[shard.ends[local]..shard.ends[local + 1]]
    }
}

/// Resolved ID member ranges; Value's scalar access uses little-endian signedness
/// independently of the file-endian pointer scan used for graph edges.
struct Scalar {
    field: Field,
    unsigned: bool,
}

impl Scalar {
    fn new(dna: &Dna, sdna: usize, name: &str) -> Option<Self> {
        let field = *dna.field(sdna, name)?;
        let ty = dna.type_name(field.ty);
        Some(Self { field, unsigned: ty.starts_with('u') || matches!(ty, "bool" | "char") })
    }

    fn read(&self, bytes: &[u8]) -> Option<i64> {
        let bytes = member(bytes, self.field)?;
        if self.field.pointer || self.field.count == 0 {
            return Some(0);
        }
        let width = bytes.len() / self.field.count;
        let bytes = &bytes[..width];
        Some(match width {
            1 if self.unsigned => i64::from(bytes[0]),
            1 => i64::from(bytes[0] as i8),
            2 if self.unsigned => i64::from(u16::from_le_bytes(bytes.try_into().unwrap())),
            2 => i64::from(i16::from_le_bytes(bytes.try_into().unwrap())),
            4 if self.unsigned => i64::from(u32::from_le_bytes(bytes.try_into().unwrap())),
            4 => i64::from(i32::from_le_bytes(bytes.try_into().unwrap())),
            8 => i64::from_le_bytes(bytes.try_into().unwrap()),
            _ => 0,
        })
    }
}

fn member(bytes: &[u8], field: Field) -> Option<&[u8]> {
    bytes.get(field.offset..)?.get(..field.size)
}

fn pointer(bytes: &[u8], field: Option<Field>) -> u64 {
    field.and_then(|field| member(bytes, field))
        .and_then(|bytes| bytes.first_chunk())
        .map_or(0, |&bytes| u64::from_le_bytes(bytes))
}

struct IdLayout {
    prefix: Option<Field>,
    flag: Option<Scalar>,
    tag: Option<Scalar>,
    lib: Option<Field>,
    override_library: Option<Field>,
    users: Option<Field>,
}

impl IdLayout {
    fn new(dna: &Dna, sdna: usize, placeholder: bool) -> Option<Self> {
        let prefix = if placeholder { None } else {
            Some(*dna.field(sdna, "id").filter(|field| !field.pointer)?)
        };
        let id = match prefix {
            Some(field) => dna.structure_index_for_type(field.ty)?,
            None => sdna,
        };
        let ptr = |name| dna.field(id, name).copied().filter(|field| field.pointer);
        Some(Self {
            prefix,
            flag: Scalar::new(dna, id, "flag"),
            tag: Scalar::new(dna, id, "tag"),
            lib: ptr("lib"),
            override_library: ptr("override_library"),
            users: dna.field(id, "us").copied(),
        })
    }
}

/// What a save needs to know of one datablock.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Datablock {
    /// Linked from a library, as a whole record or as a placeholder.
    linked: bool,
    /// The library a linked datablock comes from.
    library: u64,
    is_library: bool,
    fake_user: bool,
    runtime: bool,
    always_written: bool,
    /// For a shape key, the datablock it shapes: it is written with that one.
    shapes: u64,
    /// Offset within the ID block of the user count of a library, a linked datablock
    /// or a library override. Local datablocks keep the count they already have.
    users_at: Option<(usize, [u8; 4])>,
}

impl Record {
    fn datablock(&self, head: &Block, bytes: &[u8]) -> (bool, Option<Datablock>) {
        let Some((record, id)) = bytes.get(..self.size).zip(self.id.as_ref()) else {
            return (false, None);
        };
        let placeholder = id.prefix.is_none();
        let bytes = match id.prefix {
            Some(field) => match member(record, field) {
                Some(bytes) => bytes,
                None => return (false, None),
            },
            None => record,
        };
        let library = pointer(bytes, id.lib);
        let link_candidate = library != 0 && head.code != *b"DATA";
        let Some(flag) = id.flag.as_ref().and_then(|flag| flag.read(bytes))
            .filter(|_| head.old != 0 && is_id(head)) else { return (link_candidate, None); };
        let code: &[u8] = &head.code[..2];
        let linked = library != 0 || placeholder;
        let users_at = if linked || code == b"LI" || pointer(bytes, id.override_library) != 0 {
            id.users.and_then(|field| {
                let at = id.prefix.map_or(0, |f| f.offset).checked_add(field.offset)?;
                Some((at, member(bytes, field)?.try_into().ok()?))
            })
        } else {
            None
        };
        (link_candidate, Some(Datablock {
            linked,
            library,
            is_library: code == b"LI",
            fake_user: flag & ID_FLAG_FAKEUSER != 0,
            runtime: id.tag.as_ref().and_then(|tag| tag.read(bytes)).unwrap_or_default() & (1 << 2) != 0,
            always_written: ALWAYS_WRITTEN.iter().any(|kept| kept.as_slice() == code),
            shapes: if code == b"KE" { pointer(record, self.shape) } else { 0 },
            users_at,
        }))
    }
}

/// Most groups need just one byte of state. Retain user patches and linked
/// dependencies only for the groups that can need them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Local {
    Keep,
    Drop,
    KeepIfUsed,
}

impl Local {
    fn from_id(id: Option<Datablock>) -> Self {
        match id {
            Some(id) if id.runtime => Self::Drop,
            Some(id) if !id.linked && !id.is_library && !id.always_written
                && !id.fake_user && id.shapes == 0 => Self::KeepIfUsed,
            _ => Self::Keep,
        }
    }

    fn unused(self, users: usize, session_users: impl FnOnce() -> usize) -> bool {
        self == Self::Drop || self == Self::KeepIfUsed && users == 0 && session_users() == 0
    }
}

impl Datablock {
    fn follows_written(&self) -> bool {
        self.linked || self.is_library || self.shapes != 0 || self.users_at.is_some()
    }
}

/// Which datablocks a save leaves out, and how many users each written one has among the
/// written ones.
struct Written {
    left_out: Vec<bool>,
    users: Vec<usize>,
    /// Per library, the written datablocks linked from it. Absent for scenes without links.
    linked_from: Vec<usize>,
}

fn decide(
    blocks: &[Block],
    groups: &[Group],
    ids: &FxHashMap<u64, usize>,
    local: &[Local],
    special: &FxHashMap<usize, Datablock>,
    targets: &Targets,
    mut users: Vec<usize>,
    session_users: &impl Fn(u64) -> usize,
) -> Written {
    let address = |group: usize| blocks[groups[group].head].old;
    // A local datablock is unused when nothing at all points at it: a user that
    // is itself left out still counts, as it does in Blender's session.
    let mut left_out: Vec<_> = local.iter().zip(&users).enumerate().map(|(group, (&kind, &users))| {
        kind.unused(users, || session_users(address(group)))
    }).collect();
    let mut pending = Vec::new();

    let mut linked_from = Vec::new();
    // Shape keys form an adjacency list by target. Allocate only where such a
    // relation exists; all pointer targets and user counters themselves are dense.
    let mut shaped_by = FxHashMap::<usize, Vec<usize>>::default();
    for (&group, datablock) in special {
        if !left_out[group] && (datablock.linked || datablock.is_library || datablock.shapes != 0) {
            pending.push(group);
        }
        if datablock.linked && !left_out[group]
            && let Some(&library) = ids.get(&datablock.library)
        {
            if linked_from.is_empty() {
                linked_from.resize(groups.len(), 0usize);
            }
            linked_from[library] += 1;
        }
        if let Some(&shaped) = ids.get(&datablock.shapes) {
            shaped_by.entry(shaped).or_default().push(group);
        }
    }
    // Switch to the users of the written stream. Only debts of deleted groups
    // need to be visited again, not every edge.
    if !special.is_empty() {
        for (group, &skip) in left_out.iter().enumerate() {
            if skip {
                for &target in targets.from(group) {
                    users[target] -= 1;
                }
            }
        }
    }

    // Linked datablocks, libraries and shape keys follow what is written: each is looked at
    // again when the last thing that kept it is left out.
    while let Some(group) = pending.pop() {
        if left_out[group] {
            continue;
        }
        let Some(datablock) = special.get(&group) else {
            continue;
        };
        let unused = users[group] == 0;
        let leave_out = if datablock.shapes != 0 {
            unused && ids.get(&datablock.shapes).is_some_and(|&shaped| left_out[shaped])
        } else if datablock.is_library {
            unused && linked_from.get(group).is_none_or(|&count| count == 0)
        } else {
            datablock.linked && !datablock.fake_user && unused
        };
        if !leave_out {
            continue;
        }
        left_out[group] = true;
        for &target in targets.from(group) {
            users[target] -= 1;
            if users[target] == 0 {
                pending.push(target);
            }
        }
        if datablock.linked
            && let Some(&library) = ids.get(&datablock.library)
        {
            linked_from[library] -= 1;
            if linked_from[library] == 0 {
                pending.push(library);
            }
        }
        if let Some(keys) = shaped_by.get(&group) {
            pending.extend(keys);
        }
    }
    Written { left_out, users, linked_from }
}

struct Splice {
    start: usize,
    end: usize,
    replacement: [u8; 8],
    len: usize,
}

pub(super) struct WritePlan(Vec<Splice>);

impl WritePlan {
    pub(super) fn unchanged(&self) -> bool {
        self.0.is_empty()
    }

    /// The linked writer needs to follow references in the filtered scene.
    /// Apply only the metadata edits, rather than writing and reparsing all
    /// of the surviving meshes and packed bytes to present that view.
    pub(super) fn filtered(&self, file: &Blend<'_>) -> ba_blend::Result<Blend<'static>> {
        let mut delta = BlockDelta::default();
        let blocks = file.blocks();
        let mut splices = self.0.iter().peekable();
        while let Some(splice) = splices.next() {
            let index = blocks.partition_point(|b| b.start <= splice.start);
            if splice.len == 0 {
                delta.deleted_ids.push(blocks[index].old);
                continue;
            }
            let index = index - 1;
            let block = &blocks[index];
            let end = block.start + block.len;
            let mut payload = file.payload(block).to_vec();
            let mut patch = |s: &Splice| {
                payload[s.start - block.start..s.end - block.start].copy_from_slice(&s.replacement[..s.len]);
            };
            patch(splice);
            while splices.peek().is_some_and(|s| s.start < end) {
                patch(splices.next().unwrap());
            }
            if block.code == *b"DATA" {
                let owner = blocks[..index].iter().rev().find(|b| b.code != *b"DATA")
                    .ok_or(ba_blend::Error::Invalid("unowned save metadata"))?;
                delta.changed_data.push((owner.old, block.old, payload));
            } else {
                delta.changed_ids.push((block.old, payload));
            }
        }
        file.with_delta(delta)
    }

    pub(super) fn write_zstd(&self, file: &Blend<'_>, out: impl Write) -> ba_blend::Result<()> {
        file.write_zstd_spliced(
            out,
            self.0.iter().map(|s| (s.start..s.end, &s.replacement[..s.len])),
        )
    }

    pub(super) fn write(&self, file: &Blend<'_>, out: impl Write) -> ba_blend::Result<()> {
        file.write_raw_spliced(
            out,
            self.0.iter().map(|s| (s.start..s.end, &s.replacement[..s.len])),
        )
    }
}

/// Retain the exact save-specific edges and user counts, not scene payloads. The RNA
/// reverse index intentionally has different rules for headers, arrays and weak links.
pub(super) struct Graph {
    groups: Vec<Group>,
    ids: FxHashMap<u64, usize>,
    layouts: Vec<Option<Record>>,
    local: Vec<Local>,
    special: FxHashMap<usize, Datablock>,
    targets: Targets,
    users: Vec<usize>,
    weak: Vec<usize>,
    linked_candidates: Vec<bool>,
    candidate_count: usize,
    local_omissions: Option<BTreeSet<usize>>,
    #[cfg(test)]
    pub(super) group_scans: usize,
}

fn inspect(file: &Blend<'_>, head: usize, block: &Block, record: Option<&Record>) -> (bool, Option<Datablock>) {
    record.filter(|record| record.id.is_some())
        .map_or((false, None), |record| record.datablock(block, file.block_payload_at(head).unwrap_or_default()))
}

impl Graph {
    pub(super) fn new(file: &Blend<'_>) -> Self {
        let blocks = file.blocks();
        let owners = file.owner_count_hint();
        let mut groups = Vec::with_capacity(owners);
        let mut weak = Vec::new();
        let mut layouts: Vec<_> = (0..file.dna().structures().len()).map(|_| None).collect();
        let mut ids = FxHashMap::with_capacity_and_hasher(owners, Default::default());
        let mut local = Vec::with_capacity(owners);
        let mut linked_candidates = Vec::with_capacity(owners);
        let mut special = FxHashMap::default();
        let mut candidate_count = 0;
        index_stream(file.dna(), blocks, &mut layouts, &mut groups, &mut weak, |group, index, head, record| {
            if head.old != 0 && is_id(head) {
                ids.insert(head.old, group);
            }
            let (candidate, data) = inspect(file, index, head, record);
            linked_candidates.push(candidate);
            candidate_count += usize::from(candidate);
            local.push(Local::from_id(data));
            if let Some(data) = data.filter(Datablock::follows_written) {
                special.insert(group, data);
            }
        });
        let targets = Targets::new(file, &groups, &ids, &layouts);
        let mut users = vec![0; groups.len()];
        for target in targets.shards.iter().flat_map(|shard| shard.edges.iter().copied()) {
            users[target] += 1;
        }
        Self {
            #[cfg(test)]
            group_scans: groups.len(),
            groups, ids, layouts, local, special, targets, users, weak, linked_candidates,
            candidate_count, local_omissions: None,
        }
    }

    pub(super) fn linked(&self, file: &Blend<'_>) -> bool {
        // Keep the writer's exact validation of library and placeholder records. Avoid
        // constructing a Value per block when the raw records have no library pointer.
        file.ids("LI").next().is_some() || (self.candidate_count != 0 && file.linked_ids().next().is_some())
    }

    /// Re-read only owners named by the payload journal. Return whether the
    /// previous plan must be replaced, or `None` when a global might have changed.
    pub(super) fn refresh(&mut self, file: &Blend<'_>, edits: PayloadEdits) -> Option<bool> {
        if edits.blocks.is_empty() && !edits.offsets_changed {
            return Some(false);
        }
        if edits.offsets_changed {
            let blocks = file.blocks();
            // DATA edits move serialized positions but preserve all owner indices.
            // Rebuild only the block ranges, not the untouched groups' edges or counts.
            let old_len = self.groups.len();
            index_stream(file.dna(), blocks, &mut self.layouts, &mut self.groups, &mut self.weak, |_, _, _, _| {});
            if self.groups.len() != old_len {
                return None;
            }
        }
        let mut changed = edits.offsets_changed;
        let mut arrays = FxHashSet::default();
        let mut edges = Vec::new();
        let mut dirty = FxHashSet::default();
        let weak_sdna = file.dna().find("IDOverrideLibraryPropertyOperation");
        for touched in edits.blocks.chunk_by(|a, b| a.0 == b.0) {
            let owner = touched[0].0;
            let group = *self.ids.get(&owner)?;
            let range = &self.groups[group];
            let head_changed = touched[0].1.is_none();
            let mut edges_changed = head_changed || edits.offsets_changed;
            if !edits.offsets_changed && !head_changed {
                for &(_, old) in touched {
                    let meta = file.local_block_meta(owner, old?)?;
                    changed |= weak_sdna == Some(meta.sdna);
                    // Raw arrays can contain pointers; a typed record without
                    // pointer fields cannot alter any of this owner's edges.
                    edges_changed |= meta.sdna == 0
                        || self.layouts.get(meta.sdna).and_then(Option::as_ref)
                            .is_some_and(|record| !record.pointers.is_empty());
                }
            }
            if head_changed {
                let head = &file.blocks()[range.head];
                let (candidate, data) = inspect(file, range.head, head, self.layouts.get(head.sdna).and_then(Option::as_ref));
                // A linked candidate may have edited the ID.name used by linked_ids.
                changed |= candidate || self.linked_candidates[group];
                self.candidate_count -= usize::from(std::mem::replace(&mut self.linked_candidates[group], candidate));
                self.candidate_count += usize::from(candidate);
                let local = Local::from_id(data);
                if std::mem::replace(&mut self.local[group], local) != local {
                    changed = true;
                    dirty.insert(group);
                }
                let special = data.filter(Datablock::follows_written);
                if self.special.get(&group) != special.as_ref() {
                    changed = true;
                    if let Some(data) = special {
                        self.special.insert(group, data);
                    } else {
                        self.special.remove(&group);
                    }
                }
            }
            if !edges_changed {
                continue;
            }
            #[cfg(test)]
            { self.group_scans += 1; }
            // Weak selectors can change independently of counted edges.
            changed |= self.weak.get(self.weak.partition_point(|&i| i < range.head)).is_some_and(|&i| i < range.end);
            edges.clear();
            targets(file, &self.groups[group], &self.ids, &self.layouts, &mut arrays, &mut edges);
            let old = self.targets.from(group);
            if old == edges {
                continue;
            }
            changed = true;
            for &target in old {
                self.users[target] -= 1;
                dirty.insert(target);
            }
            for &target in &edges {
                self.users[target] += 1;
                dirty.insert(target);
            }
            edges = self.targets.edits.insert(group, edges).unwrap_or_default();
        }
        if !self.special.is_empty() || !self.weak.is_empty() {
            self.local_omissions = None;
        } else if let Some(omissions) = &mut self.local_omissions {
            for group in dirty {
                if self.local[group].unused(self.users[group], || 0) {
                    omissions.insert(group);
                } else {
                    omissions.remove(&group);
                }
            }
        }
        Some(changed)
    }

    pub(super) fn plan(&mut self, file: &Blend<'_>, session_users: impl Fn(u64) -> usize) -> WritePlan {
        if self.special.is_empty() && self.weak.is_empty() {
            let omissions = self.local_omissions.get_or_insert_with(|| {
                self.local.iter().zip(&self.users).enumerate().filter_map(|(group, (&kind, &users))| {
                    kind.unused(users, || 0).then_some(group)
                }).collect()
            });
            return WritePlan(omissions.iter().filter_map(|&group| {
                let range = &self.groups[group];
                (self.local[group] == Local::Drop || session_users(file.blocks()[range.head].old) == 0)
                    .then(|| omit(file, range))
            }).collect());
        }
        plan_with_users(self, file, session_users)
    }
}

pub(super) fn plan_with_users(graph: &Graph, file: &Blend<'_>, session_users: impl Fn(u64) -> usize) -> WritePlan {
    let blocks = file.blocks();
    let Graph { groups, ids, local, special, targets, users, weak, .. } = graph;
    let written = decide(blocks, groups, ids, local, special, targets, users.clone(), &session_users);

    let endian = file.header().endian;
    let mut changes = Vec::new();
    // Linked data stores the users the stream shows for it, so whoever reads the file next
    // finds counts that are true of it.
    for (&group, datablock) in special {
        if written.left_out[group] {
            continue;
        }
        let Some((offset, previous)) = datablock.users_at else {
            continue;
        };
        let head = &blocks[groups[group].head];
        let Some(at) = head.start.checked_add(offset) else { continue };
        let old = head.old;
        let mut users = written.users[group] + usize::from(datablock.fake_user) + session_users(old);
        if datablock.is_library {
            users += written.linked_from.get(group).copied().unwrap_or(0);
        }
        if datablock.always_written {
            users = users.max(1);
        }
        let users = i32::try_from(users).unwrap_or(i32::MAX);
        let stored = match endian {
            Endian::Little => users.to_le_bytes(),
            Endian::Big => users.to_be_bytes(),
        };
        if previous != stored {
            let mut replacement = [0; 8];
            replacement[..4].copy_from_slice(&stored);
            changes.push(Splice { start: at, end: at + 4, replacement, len: 4 });
        }
    }
    // These are weak selectors, not users. Preserve the name and index in
    // the override operation but clear pointers to IDs absent from the file.
    if written.left_out.contains(&true)
        && let Some(sdna) = file.dna().find("IDOverrideLibraryPropertyOperation")
    {
        let stride = file.dna().structure(sdna).map_or(0, |s| s.size);
        let width = file.header().pointer_size;
        if stride >= width {
            for field in ["subitem_reference_id", "subitem_local_id"] {
                let Some(field) = file.dna().field(sdna, field) else { continue };
                for block in weak.iter().map(|&i| &blocks[i]) {
                    for (i, element) in file.payload(block).chunks_exact(stride).take(block.count).enumerate() {
                        let Some(slot) = element.get(field.offset..field.offset + width) else { continue };
                        let address = match slot.try_into() {
                            Ok(bytes) => endian.u64(bytes),
                            Err(_) => match slot.try_into() {
                                Ok(bytes) => u64::from(endian.u32(bytes)),
                                Err(_) => continue,
                            },
                        };
                        if ids.get(&address).is_some_and(|&group| written.left_out[group]) {
                            let at = block.start + i * stride + field.offset;
                            changes.push(Splice { start: at, end: at + width, replacement: [0; 8], len: width });
                        }
                    }
                }
            }
        }
    }

    changes.extend(groups.iter().enumerate().filter_map(|(i, group)| {
        written.left_out[i].then(|| omit(file, group))
    }));
    // A deleted group can cover a weak pointer patch. Keep only the deletion.
    changes.sort_unstable_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
    let mut end = 0;
    changes.retain(|s| {
        if s.start < end {
            return false;
        }
        end = s.end;
        true
    });
    WritePlan(changes)
}

fn omit(file: &Blend<'_>, group: &Group) -> Splice {
    let blocks = file.blocks();
    let last = &blocks[group.end - 1];
    Splice {
        start: blocks[group.head].start - file.header().block_size(),
        end: last.start + last.len,
        replacement: [0; 8],
        len: 0,
    }
}

#[cfg(test)]
/// Plan only the bytes changed by saving: unused blocks, user counts and weak pointers.
pub(super) fn write_plan(file: &Blend<'_>, session_users: impl Fn(u64) -> usize) -> WritePlan {
    plan_with_users(&Graph::new(file), file, session_users)
}

#[cfg(test)]
mod tests {
    use super::super::super::testkit::Harness;
    use super::*;
    use ba_core::dom::{Kind, NativeEngine};
    use serde_json::json;

    fn written_stream(file: &Blend<'_>) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_plan(file, |_| 0).write(file, &mut bytes).unwrap();
        bytes
    }

    /// The names of the datablocks of `code` in the stream a save of `engine` writes.
    fn written(engine: &NativeEngine, code: &str) -> Vec<String> {
        let stream = written_stream(engine.document());
        let file = Blend::parse(&stream).expect("the written stream parses");
        let mut names: Vec<String> = file.ids(code).map(|id| id.id_name().to_string()).collect();
        names.sort();
        names
    }

    /// One block as the 5.x stream holds it.
    fn block(code: &[u8; 4], sdna: u32, old: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = code.to_vec();
        out.extend_from_slice(&sdna.to_le_bytes());
        out.extend_from_slice(&old.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        out.extend_from_slice(&1u64.to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// `bytes` with `blocks` put in front of the document's own.
    fn with_blocks(file: &Blend<'_>, mut bytes: Vec<u8>, blocks: &[Vec<u8>]) -> Vec<u8> {
        let first = file.blocks()[0].start - file.header().block_size();
        bytes.splice(first..first, blocks.concat());
        bytes
    }

    #[test]
    fn a_datablock_the_schema_does_not_describe_is_kept_as_it_is() {
        const LIBRARY: u64 = 0xDEAD_0000;
        let mut h = Harness::factory();
        h.engine.create(Kind::Material, "Linked").unwrap();
        let document = h.engine.document();
        assert!(document.block(LIBRARY).is_none());

        // A material nothing uses, linked from a "library" that is raw bytes under a
        // datablock code: the save leaves the material out and has nothing to say about
        // what it came from.
        let material = document.ids("MA").next().unwrap();
        let mut bytes = document.as_bytes().to_vec();
        let at = document.block(material.old()).unwrap().start
            + material.field("id.lib").unwrap().offset();
        bytes[at..at + 8].copy_from_slice(&LIBRARY.to_le_bytes());
        for code in [b"ZZ\0\0", b"LI\0\0"] {
            let crafted = with_blocks(document, bytes.clone(), &[block(code, 0, LIBRARY, &[7; 8])]);
            let path = h.path("crafted.blend");
            std::fs::write(&path, &crafted).unwrap();
            let mut session = Harness::empty();
            session.ok("session.open", json!({"path": path}));
            session.ok("session.save", json!({"path": path}));
            let saved = std::fs::read(&path).unwrap();
            let file = Blend::parse(&saved).unwrap();
            assert_eq!(
                file.ids("MA").count(),
                0,
                "the unused linked material is left out"
            );
            let kept = file
                .block(LIBRARY)
                .expect("the undescribed block is written");
            assert_eq!(file.payload(kept), [7; 8]);
            assert_eq!(file.ids("OB").count(), 3);
        }
    }

    #[test]
    fn a_placeholder_without_a_library_is_left_out_alone() {
        let h = Harness::factory();
        let document = h.engine.document();
        // A link placeholder that names no library, beside a datablock at the null address.
        let placeholder = document.dna().find("ID").expect("the ID struct");
        let size = document.dna().structure(placeholder).unwrap().size;
        let crafted = with_blocks(
            document,
            document.as_bytes().to_vec(),
            &[
                block(b"ZZ\0\0", 0, 0, &[7; 8]),
                block(b"ID\0\0", placeholder as u32, 0xDEAD_0100, &vec![0; size]),
            ],
        );
        let path = h.path("placeholder.blend");
        std::fs::write(&path, &crafted).unwrap();
        let mut session = Harness::empty();
        session.ok("session.open", json!({"path": path}));
        session.ok("session.save", json!({"path": path}));
        let saved = std::fs::read(&path).unwrap();
        let file = Blend::parse(&saved).unwrap();
        assert!(
            file.block(0xDEAD_0100).is_none(),
            "the unused placeholder is left out"
        );
        let kept = file.blocks().iter().find(|block| block.code == *b"ZZ\0\0");
        assert_eq!(kept.map(|block| file.payload(block)), Some(&[7u8; 8][..]));
        assert_eq!(file.ids("OB").count(), 3);
    }
    #[test]
    fn fixed_size_key_coordinates_do_not_rescan_save_graph_edges() {
        let h = Harness::factory();
        let source = h.engine.document();
        let owner = source.ids("SC").next().unwrap().old();
        let old = source.blocks().iter().map(|b| b.old).max().unwrap() + 8;
        let sdna = source.dna().find("BezTriple").unwrap();
        let size = source.dna().structure(sdna).unwrap().size;
        let original = source.with_delta(BlockDelta {
            added: vec![ba_blend::codec::AddedBlockSpec {
                owner: Some(owner), code: *b"DATA", old, sdna, count: 1,
                payload: vec![0; size].into(),
            }],
            ..Default::default()
        }).unwrap();
        let mut graph = Graph::new(&original);
        let scans = graph.group_scans;
        let edited = original.with_delta(BlockDelta {
            changed_data: vec![(owner, old, vec![7; size])],
            ..Default::default()
        }).unwrap();
        assert_eq!(graph.refresh(&edited, edited.payload_edits_since(original.payload_revision()).unwrap()), Some(false));
        assert_eq!(graph.group_scans, scans);
        let mut bytes = Vec::new();
        graph.plan(&edited, |_| 0).write(&edited, &mut bytes).unwrap();
        assert_eq!(bytes, written_stream(&edited));
    }

    #[test]
    fn a_scene_whose_datablocks_are_all_used_is_written_as_it_is() {
        for h in [Harness::factory(), Harness::empty()] {
            let document = h.engine.document();
            assert!(
                write_plan(document, |_| 0).unchanged(),
                "a fresh scene holds nothing unused"
            );
        }
    }

    #[test]
    fn unused_datablocks_are_left_out_and_used_ones_stay() {
        let mut h = Harness::factory();
        h.engine.create(Kind::Material, "Orphan").unwrap();
        let kept = h.engine.create(Kind::Material, "Kept").unwrap();
        h.engine
            .set_json(kept, "use_fake_user", json!(true))
            .unwrap();
        h.engine.create(Kind::Action, "Idle").unwrap();
        h.engine.create(Kind::Collection, "Loose").unwrap();
        h.engine.create_text("notes", "kept").unwrap();
        let mesh = h.engine.create(Kind::Mesh, "Body").unwrap();
        h.engine.create_object("Body", Some(mesh)).unwrap();
        // An object in no collection is unused; the mesh it holds is still used by it.
        let lone_mesh = h.engine.create(Kind::Mesh, "LoneMesh").unwrap();
        let lone = h.engine.create_object("Lone", Some(lone_mesh)).unwrap();
        let scene = h.engine.active_scene().unwrap();
        let master = h.engine.ptr(scene, "master_collection").unwrap().unwrap();
        h.engine.unlink_object(master, lone).unwrap();
        let live = h.engine.document().as_bytes().to_vec();

        assert_eq!(written(&h.engine, "MA"), ["Kept"]);
        assert_eq!(written(&h.engine, "AC"), [] as [&str; 0]);
        assert_eq!(written(&h.engine, "GR"), [] as [&str; 0]);
        assert_eq!(written(&h.engine, "TX"), ["notes"]);
        assert_eq!(
            written(&h.engine, "OB"),
            ["Body", "Camera", "Cube", "Light"]
        );
        assert_eq!(written(&h.engine, "ME"), ["Body", "Cube", "LoneMesh"]);
        assert_eq!(written(&h.engine, "CA"), ["Camera"]);
        assert_eq!(written(&h.engine, "LA"), ["Light"]);
        assert_eq!(written(&h.engine, "SC").len(), 1);
        // The document keeps what the save left out.
        assert_eq!(h.engine.document().as_bytes(), live);
        assert!(h.engine.find(Kind::Material, "Orphan").is_ok());

        // What is written is a scene of its own: it opens, and nothing in it is unused.
        let stream = written_stream(h.engine.document());
        assert!(stream.len() < live.len());
        let reopened = NativeEngine::from_bytes(&stream).expect("the written scene opens");
        assert_eq!(reopened.document().ids("OB").count(), 4);
        assert_eq!(
            written(&reopened, "ME"),
            ["Body", "Cube"],
            "LoneMesh lost its user"
        );
    }

    #[test]
    fn local_editor_ids_keep_their_initial_user_for_the_next_save() {
        let mut h = Harness::factory();
        let texture = h.engine.create(Kind::Texture, "Paint Texture").unwrap();
        h.engine.apidata_add_initial_user(texture).unwrap();
        let src = h.engine.document();
        let mut bytes = Vec::new();
        write_plan(src, |id| h.engine.apidata_session_users(id)).write(src, &mut bytes).unwrap();
        let reopened = NativeEngine::from_bytes(&bytes).unwrap();
        assert!(reopened.find(Kind::Texture, "Paint Texture").is_ok());
        assert!(written(&reopened, "TE").is_empty());
    }

    #[test]
    fn a_child_collection_and_its_objects_are_used() {
        let mut h = Harness::factory();
        let scene = h.engine.active_scene().unwrap();
        let master = h.engine.ptr(scene, "master_collection").unwrap().unwrap();
        let props = h.engine.create(Kind::Collection, "Props").unwrap();
        h.engine.link_child(master, props).unwrap();
        let cube = h.engine.find(Kind::Object, "Cube").unwrap();
        h.engine.link_object(props, cube).unwrap();
        h.engine.unlink_object(master, cube).unwrap();
        assert_eq!(written(&h.engine, "GR"), ["Props"]);
        assert_eq!(written(&h.engine, "OB"), ["Camera", "Cube", "Light"]);
        assert!(write_plan(h.engine.document(), |_| 0).unchanged());
    }
}
