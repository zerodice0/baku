//! The stream a save writes: the document without the datablocks nothing uses, with the users
//! of linked data stored as the stream shows them.
//!
//! Blender's save skips a local datablock with no user and no fake user, and writes a linked
//! one only while something written uses it. The document keeps all of them, as a session
//! does, and snapshots and checkpoints copy them. Nothing maintains the stored user counts, so
//! use is read from the pointers the document holds: a datablock is used when a block of
//! another datablock, or of the file's globals, points at it. A pointer Blender does not count
//! as a user generally keeps its target too. Weak override item references do not.

use ba_blend::{Blend, Block, BlockDelta, Dna, Endian};
use rayon::prelude::*;
use std::{collections::{HashMap, HashSet}, io::{self, Write}};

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

/// The pointers of each SDNA struct used by the stream, nested structs included.
fn layouts(dna: &Dna, blocks: &[Block]) -> Vec<Option<Vec<Pointer>>> {
    let mut known: Vec<Option<Vec<Pointer>>> = (0..dna.structures().len()).map(|_| None).collect();
    let mut within = Vec::new();
    for block in blocks.iter().filter(|block| block.sdna != 0) {
        let Some(slot) = known.get_mut(block.sdna) else { continue };
        slot.get_or_insert_with(|| {
            let mut pointers = Vec::new();
            // A struct holds no more pointers than it has bytes, whatever its schema claims.
            let limit = dna.structure(block.sdna).map_or(0, |structure| structure.size);
            flatten(dna, block.sdna, 0, &mut within, limit, &mut pointers);
            pointers
        });
    }
    known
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

fn groups(blocks: &[Block]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        match groups.last_mut() {
            Some(group) if block.code == *b"DATA" => group.end = index + 1,
            _ => groups.push(Group {
                head: index,
                end: index + 1,
            }),
        }
    }
    groups
}

fn is_id(block: &Block) -> bool {
    block.code[..2].iter().all(u8::is_ascii_uppercase) && block.code[2..] == [0, 0]
}

/// How often the blocks of `group` point at each other datablock.
fn targets(
    file: &Blend<'_>,
    group: &Group,
    ids: &HashMap<u64, usize>,
    layouts: &[Option<Vec<Pointer>>],
    arrays: &mut HashSet<u64>,
) -> HashMap<u64, usize> {
    let header = file.header();
    let read = |bytes: &[u8]| -> u64 {
        match bytes.len() {
            4 => u64::from(header.endian.u32(bytes.try_into().unwrap_or_default())),
            _ => header.endian.u64(bytes.try_into().unwrap_or_default()),
        }
    };
    let mut found: HashMap<u64, usize> = HashMap::new();
    let Some(blocks) = file.blocks().get(group.head..group.end) else {
        return found;
    };
    let Some(own) = blocks.first().map(|head| head.old) else {
        return found;
    };
    arrays.clear();
    for (index, block) in (group.head..).zip(blocks).filter(|(_, block)| block.sdna != 0) {
        let Some(structure) = file.dna().structure(block.sdna) else {
            continue;
        };
        if structure.size == 0 || structure.name == "ID" {
            continue;
        }
        let Some(layout) = layouts.get(block.sdna).and_then(Option::as_deref).filter(|v| !v.is_empty()) else {
            continue;
        };
        for element in file.block_payload_at(index).unwrap_or_default()
            .chunks_exact(structure.size).take(block.count)
        {
            for pointer in layout.iter() {
                let Some(bytes) = element.get(pointer.offset..pointer.offset + header.pointer_size)
                else {
                    continue;
                };
                let address = read(bytes);
                if address == 0 {
                    continue;
                }
                if pointer.array {
                    arrays.insert(address);
                } else if address != own && ids.contains_key(&address) {
                    *found.entry(address).or_default() += 1;
                }
            }
        }
    }
    // Material slots and the like: raw arrays of pointers, known as such by the field that
    // points at them.
    for (index, _) in (group.head..).zip(blocks)
        .filter(|(_, block)| block.sdna == 0 && arrays.contains(&block.old))
    {
        for address in file.block_payload_at(index).unwrap_or_default()
            .chunks_exact(header.pointer_size)
            .map(read)
            .filter(|address| *address != own && ids.contains_key(address))
        {
            *found.entry(address).or_default() += 1;
        }
    }
    found
}

/// What a save needs to know of one datablock.
#[derive(Default)]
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
    /// Where the stream stores the user count of a library, a linked datablock or a library
    /// override: the counts a reader asks what reopening would lose. A local datablock keeps
    /// the count it has, which no reader trusts, so a scene without linked data is written
    /// byte for byte.
    users_at: Option<(usize, [u8; 4])>,
}

fn datablock(file: &Blend<'_>, head: &Block) -> Option<Datablock> {
    let id = file.get(head.old)?;
    // A placeholder is the header alone; any other datablock starts with it.
    let placeholder = id.ty() == "ID";
    let record = id;
    let id = if placeholder { id } else { id.field("id")? };
    let flag = id.field("flag")?.int("");
    let code: &[u8] = &head.code[..2];
    let library = id.ptr("lib");
    let linked = library != 0 || placeholder;
    let users_at = if linked || code == b"LI" || id.ptr("override_library") != 0 {
        id.field("us").and_then(|users| {
            Some((head.start.checked_add(users.offset())?, users.bytes().try_into().ok()?))
        })
    } else {
        None
    };
    Some(Datablock {
        linked,
        library,
        is_library: code == b"LI",
        fake_user: flag & ID_FLAG_FAKEUSER != 0,
        runtime: id.int("tag") & (1 << 2) != 0,
        always_written: ALWAYS_WRITTEN.iter().any(|kept| kept.as_slice() == code),
        shapes: if code == b"KE" { record.ptr("from") } else { 0 },
        users_at,
    })
}

/// Which datablocks a save leaves out, and how many users each written one has among the
/// written ones.
struct Written {
    left_out: Vec<bool>,
    users: HashMap<u64, usize>,
    /// Per library, the written datablocks linked from it.
    linked_from: HashMap<u64, usize>,
}

fn decide(
    blocks: &[Block],
    groups: &[Group],
    ids: &HashMap<u64, usize>,
    info: &HashMap<usize, Datablock>,
    targets: &[HashMap<u64, usize>],
    session_users: &impl Fn(u64) -> usize,
) -> Written {
    let address = |group: usize| {
        groups
            .get(group)
            .and_then(|group| blocks.get(group.head))
            .map_or(0, |head| head.old)
    };
    let mut left_out = vec![false; groups.len()];

    // A local datablock is unused when nothing at all points at it: what points at it from a
    // datablock that is itself left out still counts, as it does in Blender's session.
    let mut pointed_at: HashMap<u64, usize> = HashMap::new();
    for found in targets {
        for (target, count) in found {
            *pointed_at.entry(*target).or_default() += count;
        }
    }
    for (&group, datablock) in info {
        if datablock.runtime
            || !datablock.linked
                && !datablock.is_library
                && !datablock.always_written
                && !datablock.fake_user
                && datablock.shapes == 0
                && !pointed_at.contains_key(&address(group))
                && session_users(address(group)) == 0
        {
            mark(&mut left_out, group);
        }
    }

    let mut users: HashMap<u64, usize> = HashMap::new();
    let mut linked_from: HashMap<u64, usize> = HashMap::new();
    let mut shaped_by: HashMap<u64, Vec<usize>> = HashMap::new();
    for (group, found) in targets.iter().enumerate() {
        if !marked(&left_out, group) {
            for (target, count) in found {
                *users.entry(*target).or_default() += count;
            }
        }
    }
    for (&group, datablock) in info {
        if datablock.linked && !marked(&left_out, group) {
            *linked_from.entry(datablock.library).or_default() += 1;
        }
        if datablock.shapes != 0 {
            shaped_by.entry(datablock.shapes).or_default().push(group);
        }
    }

    // Linked datablocks, libraries and shape keys follow what is written: each is looked at
    // again when the last thing that kept it is left out, so the work is one pass over the
    // pointers however long the chains are.
    let mut pending: Vec<usize> = info
        .iter()
        .filter(|(_, datablock)| datablock.linked || datablock.is_library || datablock.shapes != 0)
        .map(|(&group, _)| group)
        .collect();
    while let Some(group) = pending.pop() {
        if marked(&left_out, group) {
            continue;
        }
        // A block under a datablock code that the schema does not describe as one is never
        // left out, whatever points at it or is linked from it.
        let Some(datablock) = info.get(&group) else {
            continue;
        };
        let unused = users.get(&address(group)).is_none_or(|count| *count == 0);
        let leave_out = if datablock.shapes != 0 {
            unused
                && ids
                    .get(&datablock.shapes)
                    .is_some_and(|shaped| marked(&left_out, *shaped))
        } else if datablock.is_library {
            unused
                && linked_from
                    .get(&address(group))
                    .is_none_or(|count| *count == 0)
        } else {
            datablock.linked && !datablock.fake_user && unused
        };
        if !leave_out {
            continue;
        }
        mark(&mut left_out, group);
        for (target, count) in targets.get(group).into_iter().flatten() {
            let Some(left) = users.get_mut(target) else {
                continue;
            };
            *left = left.saturating_sub(*count);
            if *left == 0
                && let Some(&user) = ids.get(target)
            {
                pending.push(user);
            }
        }
        if datablock.linked
            && let Some(left) = linked_from.get_mut(&datablock.library)
        {
            *left = left.saturating_sub(1);
            if *left == 0
                && let Some(&library) = ids.get(&datablock.library)
            {
                pending.push(library);
            }
        }
        if let Some(keys) = shaped_by.get(&address(group)) {
            pending.extend(keys);
        }
    }
    Written {
        left_out,
        users,
        linked_from,
    }
}

fn marked(flags: &[bool], index: usize) -> bool {
    flags.get(index).copied().unwrap_or(false)
}

fn mark(flags: &mut [bool], index: usize) {
    if let Some(flag) = flags.get_mut(index) {
        *flag = true;
    }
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
        if self.unchanged() {
            file.write(out, ba_blend::Compression::Raw)
        } else {
            file.write(SpliceWriter { out, splices: &self.0, offset: 0 }, ba_blend::Compression::Raw)
        }
    }
}

struct SpliceWriter<'a, W> {
    out: W,
    splices: &'a [Splice],
    offset: usize,
}

impl<W: Write> Write for SpliceWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut rest = bytes;
        while let Some((splice, tail)) = self.splices.split_first() {
            let before = splice.start.saturating_sub(self.offset);
            if before >= rest.len() {
                break;
            }
            if self.offset <= splice.start {
                self.out.write_all(&rest[..before])?;
                self.out.write_all(&splice.replacement[..splice.len])?;
            }
            let next = (splice.end - self.offset).min(rest.len());
            self.offset += next;
            rest = &rest[next..];
            if self.offset == splice.end {
                self.splices = tail;
            } else {
                break;
            }
        }
        self.out.write_all(rest)?;
        self.offset += rest.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// Plan only the bytes changed by saving: unused blocks, user counts and weak pointers.
pub(super) fn write_plan(file: &Blend<'_>, session_users: impl Fn(u64) -> usize) -> WritePlan {
    let blocks = file.blocks();
    let groups = groups(blocks);
    let ids: HashMap<u64, usize> = groups
        .iter()
        .enumerate()
        .filter_map(|(index, group)| {
            let head = blocks.get(group.head)?;
            // The null address names nothing: no pointer finds a datablock there.
            (head.old != 0 && is_id(head)).then_some((head.old, index))
        })
        .collect();
    let info: HashMap<usize, Datablock> = ids
        .values()
        .filter_map(|&group| {
            let head = blocks.get(groups.get(group)?.head)?;
            Some((group, datablock(file, head)?))
        })
        .collect();
    let layouts = layouts(file.dna(), blocks);
    // Do not wake the worker pool for a scan that fits in one task.
    const GROUPS_PER_TASK: usize = 8192;
    let targets: Vec<_> = if groups.len() >= 2 * GROUPS_PER_TASK {
        groups.par_iter().with_min_len(GROUPS_PER_TASK)
            .map_init(HashSet::new, |arrays, group| targets(file, group, &ids, &layouts, arrays))
            .collect()
    } else {
        let mut arrays = HashSet::new();
        groups.iter()
            .map(|group| targets(file, group, &ids, &layouts, &mut arrays))
            .collect()
    };
    let written = decide(blocks, &groups, &ids, &info, &targets, &session_users);

    let endian = file.header().endian;
    let mut changes = Vec::new();
    // Linked data stores the users the stream shows for it, so whoever reads the file next
    // finds counts that are true of it.
    for (&group, datablock) in &info {
        if marked(&written.left_out, group) {
            continue;
        }
        let Some((at, previous)) = datablock.users_at else {
            continue;
        };
        let Some(old) = groups
            .get(group)
            .and_then(|group| blocks.get(group.head))
            .map(|head| head.old)
        else {
            continue;
        };
        let mut users =
            written.users.get(&old).copied().unwrap_or(0) + usize::from(datablock.fake_user)
                + session_users(old);
        if datablock.is_library {
            users += written.linked_from.get(&old).copied().unwrap_or(0);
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
                for block in blocks.iter().filter(|b| b.sdna == sdna) {
                    for (i, element) in file.payload(block).chunks_exact(stride).take(block.count).enumerate() {
                        let Some(slot) = element.get(field.offset..field.offset + width) else { continue };
                        let address = match slot.try_into() {
                            Ok(bytes) => endian.u64(bytes),
                            Err(_) => match slot.try_into() {
                                Ok(bytes) => u64::from(endian.u32(bytes)),
                                Err(_) => continue,
                            },
                        };
                        if ids.get(&address).is_some_and(|&group| marked(&written.left_out, group)) {
                            let at = block.start + i * stride + field.offset;
                            changes.push(Splice { start: at, end: at + width, replacement: [0; 8], len: width });
                        }
                    }
                }
            }
        }
    }

    let block_size = file.header().block_size();
    for (index, group) in groups.iter().enumerate() {
        if marked(&written.left_out, index) {
            let last = &blocks[group.end - 1];
            changes.push(Splice {
                start: blocks[group.head].start - block_size,
                end: last.start + last.len,
                replacement: [0; 8],
                len: 0,
            });
        }
    }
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
