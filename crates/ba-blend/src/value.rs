//! Checked, borrowed SDNA field views (64-bit little-endian Blender 5.0+).
//! Dotted paths descend through inline structs only. Use `follow` to explicitly cross a pointer.
use crate::{Blend, Block, BlockMeta, Header, dna::{Field, Members}};
use rustc_hash::FxHashSet;

#[derive(Clone, Copy)]
pub struct Value<'a> {
    file: &'a Blend<'a>,
    old: u64,
    start: usize,
    offset: usize,
    data: &'a [u8],
    ty: &'a str,
    count: usize,
    sdna: u16,
    pointer: bool,
}
impl<'a> Value<'a> {
    // The SDNA type and structure tables are indexed by signed 16-bit values.
    const UNKNOWN_SDNA: u16 = u16::MAX;
    /// Construct a view from a block with a serialized (real) `start` offset
    /// (such as one returned by `Blend::blocks()`).
    pub(crate) fn new(file: &'a Blend<'a>, b: &Block, i: usize) -> Option<Self> {
        let raw_start = file.raw_start_of_real(b.start)?;
        Self::new_with_raw_start(file, b, raw_start, i)
    }
    /// Construct a view from an internal block whose `start` is already a raw token.
    pub(crate) fn from_raw(file: &'a Blend<'a>, b: &Block, i: usize) -> Option<Self> {
        Self::new_with_raw_start(file, b, b.start, i)
    }
    fn new_with_raw_start(
        file: &'a Blend<'a>,
        b: &Block,
        raw_start: usize,
        i: usize,
    ) -> Option<Self> {
        if b.sdna == 0 {
            return None;
        }
        Self::from_payload(file, b, raw_start, i, file.payload_by_raw_start(raw_start, b.len))
    }

    pub(crate) fn from_payload(
        file: &'a Blend<'a>,
        b: &Block,
        raw_start: usize,
        i: usize,
        payload: &'a [u8],
    ) -> Option<Self> {
        if b.sdna == 0 {
            return None;
        }
        let st = file.dna().structure(b.sdna)?;
        let offset = i.checked_mul(st.size)?;
        let data = payload.get(offset..)?.get(..st.size)?;
        Some(Self {
            file,
            old: b.old,
            start: raw_start,
            offset,
            data,
            ty: &st.name,
            count: 1,
            sdna: b.sdna as u16,
            pointer: false,
        })
    }
    pub(crate) fn raw_start(self) -> usize {
        self.start
    }
    pub fn block_start(self) -> usize {
        self.file.real_start(self.start)
    }
    /// Byte offset of this value in its serialized stream, including for COW payloads.
    pub fn file_offset(self) -> usize {
        self.block_start() + self.offset
    }
    /// Owning stream. Serialized addresses are meaningful only in this file.
    pub fn file(self) -> &'a Blend<'a> {
        self.file
    }

    pub(crate) fn is_pointer(self) -> bool {
        self.pointer
    }
    pub fn old(self) -> u64 {
        self.old
    }
    pub fn offset(self) -> usize {
        self.offset
    }
    pub fn ty(self) -> &'a str {
        self.ty
    }
    pub fn bytes(self) -> &'a [u8] {
        self.data
    }
    pub fn sdna(self) -> u16 {
        self.sdna
    }
    /// Byte offset and pointer kind of a field path resolved once for a loop.
    pub fn path_offset(&self, path: &str) -> Option<(usize, bool)> {
        self.path_layout(path).map(|(offset, _, pointer)| (offset, pointer))
    }
    /// Byte offset, size and pointer kind of a field path resolved once.
    pub fn path_layout(&self, path: &str) -> Option<(usize, usize, bool)> {
        if self.pointer {
            return None;
        }
        let sdna = if self.sdna == Self::UNKNOWN_SDNA {
            self.file.dna().find(self.ty)?
        } else {
            usize::from(self.sdna)
        };
        self.file.dna().path_layout(sdna, path)
    }
    /// Little-endian pointer at a byte offset inside this value.
    pub fn ptr_at(self, offset: usize) -> u64 {
        offset.checked_add(8)
            .and_then(|end| self.data.get(offset..end))
            .and_then(Self::address)
            .unwrap_or_default()
    }
    /// Little-endian 32-bit word at a byte offset inside this value.
    pub fn u32_at(self, offset: usize) -> u32 {
        self.uint_at(offset, 4) as u32
    }
    /// Little-endian unsigned integer of `size` bytes at a byte offset.
    pub fn uint_at(self, offset: usize, size: usize) -> u64 {
        if size == 0 || size > 8 {
            return 0;
        }
        let Some(bytes) = offset.checked_add(size).and_then(|end| self.data.get(offset..end)) else {
            return 0;
        };
        let mut raw = [0u8; 8];
        raw[..size].copy_from_slice(bytes);
        u64::from_le_bytes(raw)
    }
    /// The ID code stored in `id.name`, with the name after it.
    pub fn id_code_name(self) -> Option<(&'a str, &'a str)> {
        let full = self.file.dna().id_name_range(usize::from(self.sdna))
            .filter(|_| !self.pointer)
            .and_then(|range| self.data.get(range))
            .map(Self::c_string)
            .unwrap_or_else(|| self.string(if self.ty == "ID" { "name" } else { "id.name" }));
        (full.len() >= 2).then(|| (&full[..2], &full[2..]))
    }
    pub fn header(self) -> Header {
        self.file.header()
    }
    pub(crate) fn member_layout(self, name: &str) -> Option<Field> {
        if self.pointer { return None; }
        let dna = self.file.dna();
        let sdna = if self.sdna == Self::UNKNOWN_SDNA { dna.find(self.ty)? } else { usize::from(self.sdna) };
        dna.field(sdna, name).copied()
    }

    pub(crate) fn with_members<const N: usize, T>(
        self, cache: &Members<N>, names: [&str; N], read: impl FnOnce(&[Option<Field>; N]) -> T,
    ) -> T {
        if self.pointer || self.sdna == Self::UNKNOWN_SDNA {
            return read(&names.map(|name| self.member_layout(name)));
        }
        let (sdna, fields) = cache.get_or_init(|| (self.sdna, names.map(|name| self.member_layout(name))));
        if self.sdna == *sdna {
            read(fields)
        } else {
            read(&names.map(|name| self.member_layout(name)))
        }
    }

    pub(crate) fn member_int(self, f: Option<Field>) -> i64 {
        f.and_then(|f| self.member(f)).map_or(0, |v| v.int(""))
    }

    pub(crate) fn member_ptr(self, f: Option<Field>) -> u64 {
        if let Some(f) = f.filter(|f| f.pointer && f.size >= 8) {
            self.data.get(f.offset..).and_then(|bytes| bytes.get(..f.size))
                .and_then(Self::address).unwrap_or_default()
        } else {
            0
        }
    }

    pub(crate) fn member_floats<const N: usize>(self, field: Option<Field>, default: [f32; N]) -> [f32; N] {
        let Some(field) = field else { return default };
        let Some(bytes) = self.data.get(field.offset..).and_then(|b| b.get(..field.size)) else {
            return default;
        };
        let mut out = [0.; N];
        if !field.pointer {
            for (value, word) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
                *value = f32::from_le_bytes(*word);
            }
        }
        out
    }

    pub(crate) fn member_int_or(self, field: Option<Field>, default: i64) -> i64 {
        field.and_then(|f| self.member(f)).map_or(default, |v| v.int(""))
    }

    pub(crate) fn member(mut self, f: Field) -> Option<Self> {
        let dna = self.file.dna();
        self.data = self.data.get(f.offset..)?.get(..f.size)?;
        self.offset += f.offset;
        self.count = f.count;
        self.ty = dna.type_name(f.ty);
        self.sdna = dna.structure_index_for_type(f.ty).map_or(Self::UNKNOWN_SDNA, |sdna| sdna as u16);
        self.pointer = f.pointer;
        Some(self)
    }

    pub fn field(mut self, name: &str) -> Option<Self> {
        if !name.is_empty() {
            for segment in name.split('.') {
                self = self.member(self.member_layout(segment)?)?;
            }
        }
        Some(self)
    }
    pub fn at(self, index: usize) -> Option<Self> {
        if index >= self.count {
            return None;
        }
        let size = self.data.len() / self.count;
        let start = size * index;
        Some(Self {
            offset: self.offset + start,
            data: self.data.get(start..start + size)?,
            count: 1,
            ..self
        })
    }
    fn address(bytes: &[u8]) -> Option<u64> {
        Some(u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?))
    }
    pub fn ptr(self, name: &str) -> u64 {
        self.field(name)
            .filter(|v| v.pointer)
            .and_then(|v| Self::address(v.data))
            .unwrap_or_default()
    }
    /// Scalar accessors default to zero for fields absent in this file version.
    pub fn int(self, name: &str) -> i64 {
        let Some(v) = self
            .field(name)
            .filter(|v| !v.pointer)
            .and_then(|v| v.at(0))
        else {
            return 0;
        };
        let unsigned = v.ty.starts_with('u') || matches!(v.ty, "bool" | "char");
        match v.data.len() {
            1 if unsigned => v.data[0] as i64,
            1 => v.data[0] as i8 as i64,
            2 => {
                let x = u16::from_le_bytes(v.data.try_into().unwrap());
                if unsigned { x as i64 } else { x as i16 as i64 }
            }
            4 => {
                let x = u32::from_le_bytes(v.data.try_into().unwrap());
                if unsigned { x as i64 } else { x as i32 as i64 }
            }
            8 => u64::from_le_bytes(v.data.try_into().unwrap()) as i64,
            _ => 0,
        }
    }
    pub fn float(self, name: &str) -> f32 {
        self.floats::<1>(name)[0]
    }
    pub fn floats<const N: usize>(self, name: &str) -> [f32; N] {
        let mut out = [0.; N];
        if let Some(v) = self.field(name).filter(|v| !v.pointer) {
            for (x, chunk) in out.iter_mut().zip(v.data.as_chunks::<4>().0) {
                *x = f32::from_le_bytes(*chunk);
            }
        }
        out
    }
    /// Read a C string within its owning field or pointed-to block.
    pub fn string(self, name: &str) -> &'a str {
        self.field(name).map_or("", Self::string_value)
    }
    pub(crate) fn string_value(self) -> &'a str {
        let data = if self.pointer { self.data("").unwrap_or_default() } else { self.data };
        Self::c_string(data)
    }
    fn c_string(data: &'a [u8]) -> &'a str {
        let len = data.iter().position(|&x| x == 0).unwrap_or(data.len());
        std::str::from_utf8(&data[..len]).unwrap_or_default()
    }
    pub fn id_name(self) -> &'a str {
        let name = self.file.dna().id_name_range(usize::from(self.sdna))
            .filter(|_| !self.pointer)
            .and_then(|range| self.data.get(range))
            .map(Self::c_string)
            .unwrap_or_else(|| self.string(if self.ty == "ID" { "name" } else { "id.name" }));
        name.get(2..).unwrap_or_default()
    }
    /// Resolve an address in this ID's DATA namespace with its serialized file offset.
    pub fn block(self, old: u64) -> Option<&'a Block> {
        self.file.local_data_real(self.start, old)
    }
    /// Resolve a DATA block's metadata in this ID's namespace in O(1) without
    /// materializing serialized file offsets.
    pub fn local_block_meta(self, old: u64) -> Option<BlockMeta> {
        self.file.local_data_raw(self.start, old).map(BlockMeta::from)
    }
    /// Whether a DATA block exists in this ID's namespace (O(1), no layout materialization).
    pub fn has_local_block(self, old: u64) -> bool {
        self.file.local_data_raw(self.start, old).is_some()
    }
    /// Resolve a typed DATA value strictly inside this ID's DATA namespace in O(1).
    pub fn local_get(self, old: u64) -> Option<Self> {
        Self::from_raw(self.file, self.file.local_data_raw(self.start, old)?, 0)
    }
    pub fn get(self, old: u64) -> Option<Self> {
        Self::from_raw(self.file, self.file.resolve_raw(self.start, old)?, 0)
    }
    /// Read an element of an owned typed DATA block.
    pub fn owned_at(self, old: u64, index: usize) -> Option<Self> {
        let block = self.file.local_data_raw(self.start, old)?;
        if index >= block.count {
            return None;
        }
        Self::from_raw(self.file, block, index)
    }
    pub fn follow(self, name: &str) -> Option<Self> {
        self.field(name)?.follow_pointer()
    }
    pub(crate) fn follow_pointer(self) -> Option<Self> {
        let old = self.ptr("");
        if old == 0 { return None; }
        let global = self.file.global_raw(old);
        let target = global.and_then(|b| Self::from_raw(self.file, b, 0));
        if target.is_some_and(|v| v.ty() == self.ty || self.ty == "ID" || v.ty() == "ID") {
            return target;
        }
        if let Some(local) = self.file.local_data_raw(self.start, old) {
            return Self::from_raw(self.file, local, 0);
        }
        if global.is_some() { return target; }
        Self::from_raw(self.file, self.file.globmap_raw(old)?, 0)
    }
    /// The bytes of a DATA block in this ID's namespace. Unlike `block` followed by
    /// `Blend::payload`, this never computes serialized file offsets, which costs time
    /// proportional to the whole file after every structural edit.
    pub fn local_payload(self, old: u64) -> Option<&'a [u8]> {
        Some(self.file.payload_raw(self.file.local_data_raw(self.start, old)?))
    }

    pub fn data(self, name: &str) -> Option<&'a [u8]> {
        self.local_payload(self.ptr(name))
    }
    pub fn array(self, name: &str) -> impl ExactSizeIterator<Item = Self> + Clone {
        self.array_at(self.ptr(name))
    }

    pub(crate) fn array_at(self, old: u64) -> impl ExactSizeIterator<Item = Self> + Clone {
        let (first, bytes, size, count) = self.file.local_data_raw(self.start, old).and_then(|b| {
            let bytes = self.file.payload_raw(b);
            let first = Self::from_payload(self.file, b, b.start, 0, bytes)?;
            let size = first.data.len();
            let count = bytes.len().checked_div(size).map_or(b.count, |n| n.min(b.count));
            Some((first, bytes, size, count))
        }).unwrap_or((self, &[], 0, 0));
        (0..count).map(move |i| {
            let offset = size * i;
            Self { offset, data: &bytes[offset..offset + size], ..first }
        })
    }
    pub fn pointers(self, name: &str) -> impl Iterator<Item = u64> {
        self.data(name)
            .unwrap_or_default()
            .as_chunks::<8>()
            .0
            .iter()
            .map(|&b| u64::from_le_bytes(b))
    }
    pub fn list(self, name: &str) -> impl Iterator<Item = Self> {
        Self::linked_list(self.field(name).and_then(|v| v.follow("first")))
    }

    pub(crate) fn linked_list(mut next: Option<Self>) -> impl Iterator<Item = Self> {
        let mut seen = FxHashSet::default();
        std::iter::from_fn(move || {
            let item = next.take()?;
            if !seen.insert(item.old) {
                return None;
            }
            // Link can be embedded as the first member of a derived struct.
            next = Self::address(item.data).and_then(|old| item.get(old));
            Some(item)
        })
    }
}
