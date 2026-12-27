//! Read library metadata and selected ID groups without inflating unrelated DATA.
use super::{Block, Dna, Error, Header, Pointer, Result, pointers};
use crate::{Blend, compression};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufReader, Read, Seek, SeekFrom};

struct Frame {
    start: usize,
    size: usize,
    compressed: u64,
    compressed_size: usize,
}

struct Input<R> {
    file: BufReader<R>,
    len: usize,
    raw_position: usize,
    frames: Vec<Frame>,
    /// Decoded frames, the latest last.
    decoded: VecDeque<(usize, Vec<u8>)>,
    /// Frames known to be read next, ascending: decoded a batch at a time.
    plan: Vec<usize>,
    /// Without a plan: the frame after the last batch, and that batch's width.
    next: usize,
    ahead: usize,
}

/// Bytes of each ID block kept from the header walk; the name is near its start.
const ID_HEAD: usize = 512;

fn word(bytes: &[u8]) -> usize {
    u32::from_le_bytes(bytes.try_into().expect("32-bit seek table word")) as usize
}

fn at(file: &mut (impl Read + Seek), offset: u64, dst: &mut [u8]) -> Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(dst)?;
    Ok(())
}

impl<R: Read + Seek> Input<R> {
    fn open(file: R) -> Result<Option<Self>> {
        let mut file = BufReader::new(file);
        let len = file.seek(SeekFrom::End(0))?;
        let mut magic = [0; 7];
        at(&mut file, 0, &mut magic)?;
        if &magic == b"BLENDER" {
            return Ok(Some(Self {
                file, raw_position: magic.len(),
                len: usize::try_from(len).map_err(|_| Error::Invalid("library is too large"))?,
                frames: Vec::new(), decoded: VecDeque::new(), plan: Vec::new(), next: 0, ahead: 0,
            }));
        }
        if magic[..4] != [0x28, 0xb5, 0x2f, 0xfd] || len < 17 { return Ok(None); }
        let mut footer = [0; 9];
        at(&mut file, len - 9, &mut footer)?;
        if footer[4..] != [0, 0xb1, 0xea, 0x92, 0x8f] { return Ok(None); }
        let count = word(&footer[..4]);
        let table_len = (count as u64).checked_mul(8).and_then(|n| n.checked_add(17))
            .ok_or(Error::Invalid("invalid library seek table"))?;
        let table = len.checked_sub(table_len).ok_or(Error::Invalid("truncated library seek table"))?;
        let mut record = [0; 8];
        at(&mut file, table, &mut record)?;
        if record[..4] != [0x5e, 0x2a, 0x4d, 0x18] || word(&record[4..]) as u64 != table_len - 8 {
            return Err(Error::Invalid("invalid library seek table"));
        }
        let mut frames = Vec::new();
        let mut start = 0usize;
        let mut compressed = 0u64;
        for _ in 0..count {
            file.read_exact(&mut record)?;
            let compressed_size = word(&record[..4]);
            let size = word(&record[4..]);
            if compressed_size == 0 { return Err(Error::Invalid("empty compressed library frame")); }
            if size != 0 { frames.push(Frame { start, size, compressed, compressed_size }); }
            start = start.checked_add(size).ok_or(Error::Invalid("inflated library is too large"))?;
            compressed = compressed.checked_add(compressed_size as u64).ok_or(Error::Invalid("library offset overflow"))?;
        }
        if compressed != table || frames.is_empty() { return Err(Error::Invalid("inconsistent library seek table")); }
        Ok(Some(Self {
            file, len: start, raw_position: 0, frames,
            decoded: VecDeque::new(), plan: Vec::new(), next: 0, ahead: 0,
        }))
    }

    fn frame_at(&self, offset: usize) -> usize {
        self.frames.partition_point(|frame| frame.start <= offset) - 1
    }

    /// Name the byte ranges about to be read, in stream order, so their frames decode together.
    fn expect(&mut self, ranges: impl Iterator<Item = std::ops::Range<usize>>) {
        self.plan.clear();
        if self.frames.is_empty() { return; }
        for range in ranges.filter(|range| !range.is_empty() && range.end <= self.len) {
            let first = self.frame_at(range.start).max(self.plan.last().map_or(0, |&last| last + 1));
            self.plan.extend(first..=self.frame_at(range.end - 1));
        }
    }

    /// The decoded bytes of frame `index`, decoding it with the frames read after it.
    fn frame(&mut self, index: usize) -> Result<&[u8]> {
        let held = |decoded: &VecDeque<(usize, Vec<u8>)>| decoded.iter().position(|(i, _)| *i == index);
        let at = if let Some(at) = held(&self.decoded) { at } else {
            let workers = rayon::current_num_threads().max(1);
            let batch: Vec<usize> = match self.plan.binary_search(&index) {
                Ok(at) => self.plan[at..].iter().take(workers).copied().collect(),
                // A sequential walk reads further ahead the longer it stays sequential; a jump
                // over unread data starts again with one frame.
                Err(_) => {
                    self.ahead = if index == self.next { (self.ahead * 2).clamp(1, workers) } else { 1 };
                    (index..self.frames.len()).take(self.ahead).collect()
                }
            };
            self.next = batch.last().map_or(0, |&last| last + 1);
            let mut jobs = Vec::with_capacity(batch.len());
            for i in batch {
                if self.decoded.iter().any(|(held, _)| *held == i) { continue; }
                let frame = &self.frames[i];
                let mut compressed = Vec::new();
                compressed.try_reserve_exact(frame.compressed_size)
                    .map_err(|_| Error::Invalid("cannot allocate compressed library frame"))?;
                compressed.resize(frame.compressed_size, 0);
                self.file.seek(SeekFrom::Start(frame.compressed))?;
                self.file.get_mut().read_exact(&mut compressed)?;
                jobs.push((i, compressed, frame.size));
            }
            let fresh = jobs.into_par_iter().map(|(i, compressed, size)| -> Result<(usize, Vec<u8>)> {
                let mut source = compressed.as_slice();
                let bytes = compression::read(&mut source, size)?;
                if bytes.len() != size || !source.is_empty() {
                    return Err(Error::Invalid("inconsistent compressed library frame"));
                }
                Ok((i, bytes))
            }).collect::<Result<Vec<_>>>()?;
            self.decoded.extend(fresh);
            while self.decoded.len() > 2 * workers { self.decoded.pop_front(); }
            held(&self.decoded).ok_or(Error::Invalid("missing projected library frame"))?
        };
        Ok(&self.decoded[at].1)
    }

    fn read(&mut self, mut offset: usize, mut dst: &mut [u8]) -> Result<()> {
        if self.len.saturating_sub(offset) < dst.len() { return Err(Error::Invalid("truncated projected library")); }
        if self.frames.is_empty() {
            let relative = offset as i128 - self.raw_position as i128;
            if let Ok(distance) = i64::try_from(relative) { self.file.seek_relative(distance)?; }
            else { self.file.seek(SeekFrom::Start(offset as u64))?; }
            self.file.read_exact(dst)?;
            self.raw_position = offset + dst.len();
            return Ok(());
        }
        while !dst.is_empty() {
            let index = self.frame_at(offset);
            let start = self.frames[index].start;
            let bytes = self.frame(index)?;
            let local = offset - start;
            let count = dst.len().min(bytes.len() - local);
            let (first, rest) = dst.split_at_mut(count);
            first.copy_from_slice(&bytes[local..local + count]);
            dst = rest;
            offset += count;
        }
        Ok(())
    }

    fn payload(&mut self, block: &Block, dst: &mut Vec<u8>) -> Result<()> {
        dst.try_reserve(block.len.saturating_sub(dst.len()))
            .map_err(|_| Error::Invalid("cannot allocate library pointer scan buffer"))?;
        dst.resize(block.len, 0);
        self.read(block.start, dst)
    }

    fn append(&mut self, block: &Block, header: Header, dst: &mut Vec<u8>) -> Result<std::ops::Range<usize>> {
        let count = header.block_size().checked_add(block.len).ok_or(Error::Invalid("projected library range overflow"))?;
        let start = dst.len();
        let end = start.checked_add(count).ok_or(Error::Invalid("projected library size overflow"))?;
        dst.try_reserve(count).map_err(|_| Error::Invalid("cannot allocate projected library block"))?;
        dst.resize(end, 0);
        self.read(block.start - header.block_size(), &mut dst[start..end])?;
        Ok(start + header.block_size()..end)
    }
}

#[derive(Clone, Copy)]
struct IdFields {
    name: (usize, usize),
    library: usize,
    asset: usize,
}

fn id_fields(dna: &Dna, sdna: usize) -> Option<IdFields> {
    let id = dna.find("ID")?;
    let base = if sdna == id { 0 } else {
        let field = dna.field(sdna, "id")?;
        if dna.type_name(field.ty) != "ID" || field.pointer { return None; }
        field.offset
    };
    let name = dna.field(id, "name")?;
    let library = dna.field(id, "lib")?;
    let asset = dna.field(id, "asset_data")?;
    Some(IdFields {
        name: (base + name.offset, name.size),
        library: base + library.offset,
        asset: base + asset.offset,
    })
}

fn pointer(bytes: &[u8], offset: usize) -> Result<u64> {
    let bytes = bytes.get(offset..).and_then(|bytes| bytes.first_chunk::<8>())
        .ok_or(Error::Invalid("projected library pointer outside block"))?;
    Ok(u64::from_le_bytes(*bytes))
}

fn track(block: &Block) -> bool {
    block.old != 0 && !matches!(&block.code, b"DATA" | b"DNA1" | b"ENDB" | b"GLOB" | b"REND" | b"TEST" | b"USER")
}

pub enum Projection<'a> {
    Names(&'a [(&'a str, &'a str)]),
    Metadata,
}

fn append_metadata(
    input: &mut Input<impl Read + Seek>, header: Header, dna: &Dna,
    blocks: &[Block], id: IdFields, out: &mut Vec<u8>,
) -> Result<()> {
    let root = input.append(&blocks[0], header, out)?;
    let asset = pointer(&out[root], id.asset)?;
    if asset == 0 { return Ok(()); }
    let Some(meta) = blocks[1..].iter().find(|b| b.old == asset
        && dna.structure(b.sdna).is_some_and(|s| s.name == "AssetMetaData")) else { return Ok(()); };
    let data = input.append(meta, header, out)?;
    let mut keep = HashSet::new();
    for member in ["description", "author", "license", "copyright"] {
        if let Some(field) = dna.field(meta.sdna, member) {
            keep.insert(pointer(&out[data.clone()], field.offset)?);
        }
    }
    let tag_list = dna.field(meta.sdna, "tags").and_then(|field| {
        let ty = dna.find(dna.type_name(field.ty))?;
        Some(field.offset + dna.field(ty, "first")?.offset)
    });
    let mut tag = tag_list.map_or(Ok(0), |offset| pointer(&out[data], offset))?;
    let mut tags = HashSet::new();
    if tag != 0 {
        let index: HashMap<_, _> = blocks[1..].iter().filter(|block| block.old != 0
            && dna.structure(block.sdna).is_some_and(|s| s.name == "AssetTag"))
            .map(|block| (block.old, block)).collect();
        let mut bytes = [0; 8];
        while tag != 0 && tags.insert(tag) {
            let Some(block) = index.get(&tag) else { break; };
            keep.insert(tag);
            let Some(next) = dna.field(block.sdna, "next") else { break; };
            if block.len < next.offset + bytes.len() {
                return Err(Error::Invalid("truncated library asset tag"));
            }
            input.read(block.start + next.offset, &mut bytes)?;
            tag = u64::from_le_bytes(bytes);
        }
    }
    for block in &blocks[1..] {
        if block.old != 0 && block.old != asset && keep.contains(&block.old) {
            input.append(block, header, out)?;
        }
    }
    Ok(())
}

/// Return `None` for compression formats that cannot seek to independent frames.
/// Raw and Blender's seekable zstd streams read block headers and ID names first,
/// then read payloads only for the requested dependency closure.
pub fn read_selected(
    source: impl Read + Seek, projection: Projection<'_>,
) -> Result<Option<Blend<'static>>> {
    let Some(mut input) = Input::open(source)? else { return Ok(None); };
    let mut header_bytes = [0; 17];
    input.read(0, &mut header_bytes)?;
    let header = Header::parse(&header_bytes)?;
    let mut blocks = Vec::new();
    let mut groups = HashMap::new();
    let mut owner = None;
    let mut address_to_owner = HashMap::new();
    let mut offset = header.len_bytes();
    let mut raw = [0; 32];
    let mut dna_index = None;
    let mut heads = Vec::new();
    let end = loop {
        input.read(offset, &mut raw)?;
        let block = Block::parse_header(&raw, offset, input.len, header)?;
        offset = block.start + block.len;
        let index = blocks.len();
        if block.code != *b"DATA" {
            if let Some(previous) = owner.replace(index) { groups.insert(previous, index); }
            if track(&block) && address_to_owner.insert(block.old, index).is_some() {
                return Err(Error::Invalid("duplicate projected library ID"));
            }
            if block.code == *b"DNA1" && dna_index.replace(index).is_some() {
                return Err(Error::Invalid("duplicate library DNA"));
            }
        }
        if track(&block) {
            let at = heads.len();
            heads.resize(at + block.len.min(ID_HEAD), 0);
            input.read(block.start, &mut heads[at..])?;
        }
        blocks.push(block);
        if block.code == *b"ENDB" {
            if offset != input.len || block.len != 0 { return Err(Error::Invalid("bad projected library end block")); }
            break index;
        }
    };
    let dna_index = dna_index.ok_or(Error::Invalid("missing library DNA"))?;
    let dna_block = &blocks[dna_index];
    let mut dna_bytes = Vec::new();
    let dna_range = input.append(dna_block, header, &mut dna_bytes)?;
    let dna = crate::codec::parse_dna_cached(&dna_bytes[dna_range], header)?;
    let Projection::Names(requests) = projection else {
        let mut out = header_bytes.to_vec();
        let mut names = HashMap::<usize, Option<IdFields>>::new();
        let listed = |block: &&Block| track(block) && block.code != *b"LI\0\0";
        input.expect(blocks.iter().filter(listed).map(|block| block.start..block.start + block.len));
        for (index, block) in blocks.iter().enumerate().filter(|(_, block)| listed(block)) {
            if let Some(id) = *names.entry(block.sdna).or_insert_with(|| id_fields(&dna, block.sdna)) {
                append_metadata(&mut input, header, &dna, &blocks[index..groups[&index]], id, &mut out)?;
            }
        }
        out.extend_from_slice(&dna_bytes);
        blocks[end].encode_into(header, &mut out)?;
        return Blend::from_raw(out).map(Some);
    };
    let requested: HashSet<_> = requests.iter().copied().collect();
    let requested_types: HashSet<_> = requests.iter().map(|&(code, _)| code).collect();
    let mut names = HashMap::<usize, Option<IdFields>>::new();
    let mut ids = HashMap::new();
    let mut pending = VecDeque::new();
    let mut name = Vec::new();
    let mut seen_heads = 0;
    for (index, block) in blocks.iter().enumerate() {
        if !track(block) { continue; }
        let head = &heads[seen_heads..seen_heads + block.len.min(ID_HEAD)];
        seen_heads += head.len();
        let Some(layout) = *names.entry(block.sdna).or_insert_with(|| id_fields(&dna, block.sdna)) else { continue; };
        let (field, size) = layout.name;
        if field + size > block.len { return Err(Error::Invalid("invalid projected library ID name")); }
        name.resize(size, 0);
        // ID headers of other types need not be touched, except linked placeholders.
        let block_code = std::str::from_utf8(&block.code[..2]).unwrap_or_default();
        if block_code == "ID" || requested_types.contains(block_code) {
            match head.get(field..field + size) {
                Some(known) => name.copy_from_slice(known),
                None => input.read(block.start + field, &mut name)?,
            }
            let tail = name.iter().position(|byte| *byte == 0).unwrap_or(name.len());
            if let Ok(name) = std::str::from_utf8(&name[..tail])
                && let (Some(code), Some(name)) = (name.get(..2), name.get(2..))
                && requested.contains(&(code, name))
            { pending.push_back(index); }
        }
        ids.insert(index, layout);
    }
    let mut seen = HashSet::new();
    let mut layouts = HashMap::<usize, Vec<Pointer>>::new();
    let mut archived = HashMap::new();
    let mut selection = Vec::new();
    let mut local = HashMap::new();
    let mut arrays = HashSet::new();
    let mut payload = Vec::new();
    let mut table = Vec::new();
    while let Some(index) = pending.pop_front() {
        if !seen.insert(index) { continue; }
        let block = &blocks[index];
        let stop = groups[&index];
        let Some(id) = ids.get(&index).copied() else { continue; };
        input.payload(block, &mut payload)?;
        let library = pointer(&payload, id.library)?;
        if library != 0 {
            let &definition = address_to_owner.get(&library).ok_or(Error::Invalid("missing projected library owner"))?;
            pending.push_back(definition);
            let is_archive = if let Some(&known) = archived.get(&definition) { known } else {
                let source = &blocks[definition];
                let flag = dna.field(source.sdna, "flag");
                let mut raw = [0; 2];
                if let Some(field) = flag { input.read(source.start + field.offset, &mut raw)?; }
                let known = u16::from_le_bytes(raw) & crate::linked::LIBRARY_FLAG_IS_ARCHIVE != 0;
                archived.insert(definition, known);
                known
            };
            if !is_archive {
                // A linked ID is resolved in its defining file. Its source
                // header is sufficient; its source DATA is not used by linkers.
                selection.push(index..index + 1);
                continue;
            }
        }
        if block.code == *b"LI\0\0" {
            if let Some(field) = dna.field(block.sdna, "archive_parent_library") {
                let parent = pointer(&payload, field.offset)?;
                if let Some(&parent) = address_to_owner.get(&parent) { pending.push_back(parent); }
            }
            selection.push(index..stop);
            continue;
        }
        local.clear();
        for (position, owned) in blocks[index + 1..stop].iter().enumerate() {
            if owned.old != 0 && local.insert(owned.old, index + position + 1).is_some() {
                return Err(Error::Invalid("duplicate DATA address in projected library ID"));
            }
        }
        arrays.clear();
        for (i, owned) in blocks[index..stop].iter().enumerate() {
            if owned.sdna == 0 || owned.count == 0 { continue; }
            let layout = match layouts.entry(owned.sdna) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let mut fields = Vec::new();
                    pointers(&dna, owned.sdna, 0, &mut fields)?;
                    entry.insert(fields)
                }
            };
            let width = dna.structure(owned.sdna).ok_or(Error::Invalid("bad SDNA index"))?.size;
            if width == 0 || width.checked_mul(owned.count) != Some(owned.len) {
                return Err(Error::Invalid("bad projected library block size"));
            }
            if !layout.iter().any(|p| !p.clear) { continue; }
            if i != 0 { input.payload(owned, &mut payload)?; }
            for p in layout.iter().filter(|p| !p.clear) {
                for n in 0..owned.count {
                    let old = pointer(&payload, n * width + p.offset)?;
                    if old == 0 { continue; }
                    if p.global && !p.array && let Some(&target) = address_to_owner.get(&old) {
                        if ids.contains_key(&target) { pending.push_back(target); }
                    } else if let Some(&target) = local.get(&old) {
                        if p.array && blocks[target].sdna == 0 && arrays.insert(target) {
                            input.payload(&blocks[target], &mut table)?;
                            let words = table.as_chunks::<8>();
                            if !words.1.is_empty() { return Err(Error::Invalid("truncated projected pointer table")); }
                            for word in words.0 {
                                let old = u64::from_le_bytes(*word);
                                if old != 0 && (p.global || !local.contains_key(&old))
                                    && let Some(&target) = address_to_owner.get(&old)
                                    && ids.contains_key(&target)
                                { pending.push_back(target); }
                            }
                        }
                    } else if let Some(&target) = address_to_owner.get(&old) && ids.contains_key(&target) {
                        pending.push_back(target);
                    }
                }
            }
        }
        selection.push(index..stop);
    }
    drop(payload);
    drop(table);
    // Keep each DATA block with its owner in the original stream order.
    selection.sort_unstable_by_key(|range| range.start);
    let mut projected = header_bytes.to_vec();
    let size = selection.iter().try_fold(dna_bytes.len() + header.block_size(), |size, group| {
        let first = blocks[group.start].start - header.block_size();
        let last = &blocks[group.end - 1];
        size.checked_add(last.start + last.len - first).ok_or(Error::Invalid("projected library is too large"))
    })?;
    projected.try_reserve_exact(size).map_err(|_| Error::Invalid("cannot allocate projected library"))?;
    input.expect(selection.iter().map(|group| {
        let last = &blocks[group.end - 1];
        blocks[group.start].start - header.block_size()..last.start + last.len
    }));
    for group in selection {
        let first = blocks[group.start].start - header.block_size();
        let last = &blocks[group.end - 1];
        let end = projected.len() + (last.start + last.len - first);
        let start = projected.len();
        projected.resize(end, 0);
        input.read(first, &mut projected[start..end])?;
    }
    projected.extend_from_slice(&dna_bytes);
    blocks[end].encode_into(header, &mut projected)?;
    Blend::from_raw(projected).map(Some)
}
