//! A byte-preserving block index. Payloads stay in file order; SDNA is
//! consulted only for typed access, never to reserialize unknown data.
use crate::{Block, Compression, Dna, Error, Header, Result, Value, compression};
use im::{OrdMap, OrdSet, Vector};
use rayon::prelude::*;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

mod references;
pub use references::{IdReferrers, PointerBlock};
use references::{ArrayState, ReferenceEdit, References, material_owner};
use std::{
    panic::{RefUnwindSafe, UnwindSafe},
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, IoSlice, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

type CowMap<K, V> = im::HashMap<K, V, FxBuildHasher>;
type CowSet<K> = im::HashSet<K, FxBuildHasher>;

fn equal_payloads<'a>(
    mut left: impl Iterator<Item = &'a [u8]>,
    mut right: impl Iterator<Item = &'a [u8]>,
) -> bool {
    let (mut a, mut b): (&[u8], &[u8]) = (&[], &[]);
    loop {
        if a.is_empty() {
            a = left.find(|part| !part.is_empty()).unwrap_or_default();
        }
        if b.is_empty() {
            b = right.find(|part| !part.is_empty()).unwrap_or_default();
        }
        let count = a.len().min(b.len());
        if count == 0 {
            return a.is_empty() && b.is_empty();
        }
        let (x, tail) = a.split_at(count);
        let (y, rest) = b.split_at(count);
        if !std::ptr::eq(x, y) && x != y {
            return false;
        }
        (a, b) = (tail, rest);
    }
}

fn next_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Parsed SDNA payloads are reused across edits of the same document. The
/// payload bytes are the cache key, so a changed schema is parsed afresh.
type CachedDna = (Weak<Dna>, Arc<[u8]>);
static DNA_CACHE: OnceLock<Mutex<Vec<CachedDna>>> = OnceLock::new();

pub(crate) fn parse_dna_cached(payload: &[u8], header: Header) -> Result<Arc<Dna>> {
    header.validate()?;
    let cache = DNA_CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|(weak, _)| weak.strong_count() > 0);
    for (weak, raw) in guard.iter() {
        if raw.as_ref() == payload
            && let Some(dna) = weak.upgrade()
        {
            return Ok(dna);
        }
    }
    let dna = Arc::new(Dna::parse(payload, header)?);
    guard.push((Arc::downgrade(&dna), Arc::from(payload)));
    Ok(dna)
}

fn dna_payload_cached(dna: &Arc<Dna>) -> Option<Arc<[u8]>> {
    let cache = DNA_CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|(weak, _)| weak.strong_count() > 0);
    for (weak, raw) in guard.iter() {
        if let Some(existing) = weak.upgrade()
            && Arc::ptr_eq(&existing, dna)
        {
            return Some(Arc::clone(raw));
        }
    }
    None
}

/// Indexed ID names and per-stem suffixes for O(1) datablock naming. Shared by
/// the revisions of one document and updated incrementally by edits.
#[derive(Default)]
pub struct NameIndex {
    inner: Mutex<NameInner>,
}

/// The imported names are immutable. Revisions share their compact table and
/// put only changed names (including deletions) in the persistent map.
#[derive(Clone)]
struct ByName {
    base: Arc<HashMap<Box<str>, NameEntries>>,
    changes: CowMap<String, Option<NameEntries>>,
    len: usize,
}

impl ByName {
    fn get(&self, name: &str) -> Option<&NameEntries> {
        match self.changes.get(name) {
            Some(value) => value.as_ref(),
            None => self.base.get(name),
        }
    }

    fn add(&mut self, name: &str, entry: NameEntry) {
        let entries = match self.get(name) {
            Some(existing) => {
                let mut existing = existing.clone();
                existing.push(entry);
                existing
            }
            None => {
                self.len += 1;
                NameEntries::One(entry)
            }
        };
        self.changes.insert(name.to_owned(), Some(entries));
    }

    fn remove(&mut self, name: &str, old: u64) {
        let Some(mut entries) = self.get(name).cloned() else { return; };
        if !entries.remove(old) {
            self.changes.insert(name.to_owned(), Some(entries));
        } else {
            self.len -= 1;
            if self.base.contains_key(name) {
                self.changes.insert(name.to_owned(), None);
            } else {
                self.changes.remove(name);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct NameEntry {
    old: u64,
    local: bool,
}

/// Most names identify one datablock. Only collisions need a shared list.
#[derive(Clone)]
enum NameEntries {
    One(NameEntry),
    Many(Arc<Vec<NameEntry>>),
}

impl NameEntries {
    fn as_slice(&self) -> &[NameEntry] {
        match self {
            Self::One(entry) => std::slice::from_ref(entry),
            Self::Many(entries) => entries,
        }
    }

    fn push(&mut self, entry: NameEntry) {
        match self {
            Self::One(first) => *self = Self::Many(Arc::new(vec![*first, entry])),
            Self::Many(entries) => Arc::make_mut(entries).push(entry),
        }
    }

    /// Remove an address and report whether the name has no remaining owners.
    fn remove(&mut self, old: u64) -> bool {
        match self {
            Self::One(entry) => entry.old == old,
            Self::Many(entries) => {
                let entries = Arc::make_mut(entries);
                entries.retain(|entry| entry.old != old);
                match entries.as_slice() {
                    [] => true,
                    [entry] => {
                        *self = Self::One(*entry);
                        false
                    }
                    _ => false,
                }
            }
        }
    }
}

#[derive(Clone)]
enum NameType {
    Probed { rna: bool, hit: Option<(u64, usize)> },
    Indexed(ByName),
}

#[derive(Clone, Default)]
struct NameInner {
    names: HashMap<[u8; 2], NameType>,
    hints: CowMap<([u8; 2], String), usize>,
}

impl Clone for NameIndex {
    fn clone(&self) -> Self {
        Self { inner: Mutex::new(self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()) }
    }
}

/// The ID code of a block: screens are written in `SN` blocks (`ID_SCRN`) but their IDs are
/// `SR`, so both index as one collection.
pub(crate) fn id_code(code: [u8; 4]) -> [u8; 4] {
    if code == *b"SN\0\0" { *b"SR\0\0" } else { code }
}

fn code_pair(code: &str) -> Option<[u8; 2]> {
    let bytes = code.as_bytes();
    (bytes.len() == 2).then(|| {
        let code = id_code([bytes[0], bytes[1], 0, 0]);
        [code[0], code[1]]
    })
}

fn exact_id_label(value: Value<'_>, rna: bool) -> &str {
    if rna && value.ty() == "ID" { value.string("name") } else { value.id_name() }
}

impl NameIndex {
    pub fn reset(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.names.clear();
        inner.hints.clear();
    }

    fn ensure<'b>(types: &'b mut HashMap<[u8; 2], NameType>, file: &Blend<'_>, key: [u8; 2]) -> &'b ByName {
        let build = || {
            let code = [key[0], key[1], 0, 0];
            let mut base = HashMap::<Box<str>, NameEntries>::with_capacity(file.id_rows_count(code));
            let mut lib_field = None;
            file.visit_index_rows(code, |value| {
                let sdna = value.sdna();
                let (record, offset) = lib_field.get_or_insert((sdna, None));
                if *record != sdna || offset.is_none() {
                    *record = sdna;
                    *offset = value.path_offset(if value.ty() == "ID" { "lib" } else { "id.lib" })
                        .and_then(|(offset, pointer)| pointer.then_some(offset));
                }
                let identity = IdName::from_value_with_local(value, offset.map_or_else(
                    || value.ptr(if value.ty() == "ID" { "lib" } else { "id.lib" }) == 0,
                    |offset| value.ptr_at(offset) == 0,
                ));
                for (name, entry) in identity.entries(value.old()) {
                    use std::collections::hash_map::Entry;
                    match base.entry(Box::from(name)) {
                        Entry::Vacant(slot) => { slot.insert(NameEntries::One(entry)); }
                        Entry::Occupied(mut slot) => slot.get_mut().push(entry),
                    }
                }
            });
            NameType::Indexed(ByName { len: base.len(), base: Arc::new(base), changes: CowMap::default() })
        };
        let state = types.entry(key).or_insert_with(&build);
        if matches!(state, NameType::Probed { .. }) {
            *state = build();
        }
        let NameType::Indexed(names) = state else { unreachable!() };
        names
    }

    fn local_used(names: &ByName, name: &str) -> bool {
        names.get(name).is_some_and(|entries| entries.as_slice().iter().any(|entry| entry.local))
    }

    /// Return whether `name` is currently used by any ID of `code` (O(1) after
    /// the lazy per-code index is built).
    pub fn contains(&self, file: &Blend<'_>, code: &str, name: &str) -> bool {
        let Some(key) = code_pair(code) else {
            return false;
        };
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::local_used(Self::ensure(&mut inner.names, file, key), name)
    }

    /// Return `name` if free for `code`, or the first free numeric suffix.
    pub fn unique_name(
        &self,
        file: &Blend<'_>,
        code: &str,
        name: &str,
        max: usize,
    ) -> Option<String> {
        self.unique_name_except(file, code, name, max, None)
    }

    fn unique_name_except(
        &self,
        file: &Blend<'_>,
        code: &str,
        name: &str,
        max: usize,
        exclude: Option<&str>,
    ) -> Option<String> {
        let key = code_pair(code)?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let NameInner { names, hints } = &mut *inner;
        let used = Self::ensure(names, file, key);
        if exclude == Some(name) || !Self::local_used(used, name) {
            return Some(name.to_owned());
        }
        let stem = name
            .rsplit_once('.')
            .filter(|(_, s)| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            .map_or(name, |(s, _)| s);
        let hint_key = (key, stem.to_owned());
        let mut start = hints.get(&hint_key).copied().unwrap_or(1);
        let candidate = |i| {
            let suffix = format!(".{i:03}");
            let end = stem.floor_char_boundary(max.saturating_sub(suffix.len()).min(stem.len()));
            format!("{}{suffix}", &stem[..end])
        };
        if let Some(existing) = exclude
            && let Some((_, suffix)) = existing.rsplit_once('.')
            && let Ok(i) = suffix.parse::<usize>()
            && i < start && i != 0 && candidate(i) == existing
        {
            start = i;
        }
        let limit = used.len + 1;
        let mut i = start.min(limit).max(1);
        while i <= limit {
            let candidate = candidate(i);
            if exclude == Some(candidate.as_str()) {
                return Some(candidate);
            }
            if !Self::local_used(used, &candidate) {
                // A checkpoint may share this index until the ID is added.
                // Keep the candidate itself available on a restored branch.
                hints.insert(hint_key, i);
                return Some(candidate);
            }
            i += 1;
        }
        None
    }

    fn add(&mut self, key: [u8; 2], identity: &IdName<'_>, old: u64) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        match inner.names.get_mut(&key) {
            Some(NameType::Indexed(names)) => {
                for (name, entry) in identity.entries(old) {
                    names.add(name, entry);
                }
            }
            Some(NameType::Probed { .. }) => { inner.names.remove(&key); }
            None => {}
        }
    }

    fn remove(&mut self, key: [u8; 2], identity: &IdName<'_>, old: u64) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        match inner.names.get_mut(&key) {
            Some(NameType::Indexed(names)) => {
                for (name, _) in identity.entries(old) {
                    names.remove(name, old);
                }
                if identity.local && identity.name.rsplit_once('.').is_some_and(|(_, suffix)| {
                    suffix.len() >= 3 && suffix.bytes().all(|b| b.is_ascii_digit())
                }) {
                    inner.hints.retain(|(code, _), _| *code != key);
                }
            }
            Some(NameType::Probed { .. }) => { inner.names.remove(&key); }
            None => {}
        }
    }
}

#[derive(Clone, Default)]
struct IdInner {
    object_users: Option<OrdMap<(u64, usize), u64>>,
    /// Objects whose modifier list is not empty.
    modifier_objects: Option<OrdSet<u64>>,
    scale_candidates: Option<(f32, OrdMap<usize, u64>)>,
}

/// Indexed ID block addresses by four-byte block code. Built lazily once per
/// code and appended/removed incrementally by edits.
#[derive(Default)]
pub struct IdIndex {
    inner: Mutex<IdInner>,
}

impl Clone for IdIndex {
    fn clone(&self) -> Self {
        Self { inner: Mutex::new(self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()) }
    }
}

impl IdIndex {
    pub fn reset(&self) {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = IdInner::default();
    }

}

/// Immutable file bytes held outside the heap, such as a mapped file.
pub trait Mapped:
    std::ops::Deref<Target = [u8]> + std::any::Any + Send + Sync + UnwindSafe + RefUnwindSafe
{
}
impl<T> Mapped for T where
    T: std::ops::Deref<Target = [u8]> + std::any::Any + Send + Sync + UnwindSafe + RefUnwindSafe
{
}

/// A decoded compressed stream with the frames it came from.
struct Framed {
    raw: Vec<u8>,
    compressed: Arc<Vec<u8>>,
    frames: Vec<compression::Frame>,
}

/// Shared immutable backing bytes. Only `Owned` is ever written to.
#[derive(Clone)]
enum Backing {
    Owned(Arc<Vec<u8>>),
    Mapped(Arc<dyn Mapped>),
    Framed(Arc<Framed>),
}

impl std::ops::Deref for Backing {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Mapped(bytes) => bytes,
            Self::Framed(framed) => &framed.raw,
        }
    }
}

impl From<Vec<u8>> for Backing {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Owned(Arc::new(bytes))
    }
}

enum BlendBytes<'a> {
    Borrowed(&'a [u8]),
    Shared(Backing),
}

impl<'a> BlendBytes<'a> {
    fn from_cow(cow: Cow<'a, [u8]>) -> Self {
        match cow {
            Cow::Borrowed(b) => Self::Borrowed(b),
            Cow::Owned(v) => Self::Shared(v.into()),
        }
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(b) => b,
            Self::Shared(v) => v,
        }
    }

    fn to_shared(&self) -> Backing {
        match self {
            Self::Borrowed(b) => b.to_vec().into(),
            Self::Shared(v) => v.clone(),
        }
    }

    fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Borrowed(b) => b.to_vec(),
            Self::Shared(Backing::Owned(bytes)) => Arc::unwrap_or_clone(bytes),
            Self::Shared(Backing::Framed(framed)) => {
                Arc::try_unwrap(framed).map_or_else(|shared| shared.raw.clone(), |framed| framed.raw)
            }
            Self::Shared(Backing::Mapped(bytes)) => bytes.to_vec(),
        }
    }

    /// The bytes as private heap memory. A mapping or a framed stream is left behind, with
    /// what a save could have reused of it.
    fn make_mut(&mut self) -> &mut Vec<u8> {
        if !matches!(self, Self::Shared(Backing::Owned(_))) {
            let bytes = std::mem::replace(self, Self::Borrowed(&[])).into_vec();
            *self = Self::Shared(bytes.into());
        }
        match self {
            Self::Shared(Backing::Owned(v)) => Arc::make_mut(v),
            _ => unreachable!(),
        }
    }
}

/// High-bit tag distinguishing overlay-allocated block tokens from base file
/// offsets inside `Blend` and `Value`. Never exposed as a serialized offset.
const OVERLAY_START_BIT: usize = 1usize << (usize::BITS - 1);

#[derive(PartialEq, Eq)]
struct IdName<'a> {
    name: Cow<'a, str>,
    placeholder_label: Option<Cow<'a, str>>,
    local: bool,
}

impl<'a> IdName<'a> {
    fn from_value(value: Value<'a>) -> Self {
        let local = value.ptr(if value.ty() == "ID" { "lib" } else { "id.lib" }) == 0;
        Self::from_value_with_local(value, local)
    }

    fn from_value_with_local(value: Value<'a>, local: bool) -> Self {
        let name = value.id_name();
        let placeholder = value.ty() == "ID";
        let label = if placeholder { value.string("name") } else { name };
        Self {
            name: Cow::Borrowed(name),
            placeholder_label: (placeholder && label != name).then_some(Cow::Borrowed(label)),
            local,
        }
    }

    fn entries(&self, old: u64) -> impl Iterator<Item = (&str, NameEntry)> {
        std::iter::once((self.name.as_ref(), NameEntry { old, local: self.local }))
            .chain(self.placeholder_label.as_deref().map(|label| (label, NameEntry { old, local: false })))
    }

    fn into_owned(self) -> IdName<'static> {
        IdName {
            name: Cow::Owned(self.name.into_owned()),
            placeholder_label: self.placeholder_label.map(|label| Cow::Owned(label.into_owned())),
            local: self.local,
        }
    }
}

fn id_identity(blend: &Blend<'_>, old: u64) -> Option<([u8; 4], IdName<'static>)> {
    let block = blend.id_block_meta(old)?;
    if !is_tracked_id(block.code, old) {
        return None;
    }
    Some((block.code, IdName::from_value(blend.get(old)?).into_owned()))
}

fn id_identity_changed(blend: &Blend<'_>, old: u64, payload: &[u8]) -> bool {
    let Some(value) = blend.get(old) else {
        return false;
    };
    let paths = if value.ty() == "ID" { ["name", "lib"] } else { ["id.name", "id.lib"] };
    paths.into_iter().any(|path| field_changed(value, path, payload))
}

fn field_changed(value: Value<'_>, path: &str, payload: &[u8]) -> bool {
    value.field(path).is_some_and(|field| {
        let start = field.offset() - value.offset();
        let before = field.bytes();
        payload.get(start..start + before.len()) != Some(before)
    })
}

fn object_data_user(value: Value<'_>) -> Option<((u64, usize), u64)> {
    let data = value.ptr("data");
    (data != 0).then(|| ((data, value.raw_start()), value.old()))
}

fn is_tracked_id(code: [u8; 4], old: u64) -> bool {
    old != 0 && !matches!(&code, b"REND" | b"TEST" | b"DNA1" | b"ENDB")
}

/// Block header metadata without its serialized file offset, allowing O(1)
/// lookups on documents carrying uncommitted structural edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockMeta {
    pub code: [u8; 4],
    pub old: u64,
    pub sdna: usize,
    pub count: usize,
    pub len: usize,
}

impl From<&Block> for BlockMeta {
    fn from(b: &Block) -> Self {
        Self {
            code: b.code,
            old: b.old,
            sdna: b.sdna,
            count: b.count,
            len: b.len,
        }
    }
}

/// Shared immutable block bytes. A copied DATA block can retain a range of
/// its source file without retaining the source ID or its relocation address.
#[derive(Clone)]
pub struct BlockPayload {
    // A zero-backed payload has a length but needs no allocation for untouched pages.
    bytes: Option<Backing>,
    range: std::ops::Range<usize>,
    pages: Option<Arc<PayloadPages>>,
}

const PAYLOAD_PAGE: usize = 4096;
static ZERO_PAYLOAD_PAGE: [u8; PAYLOAD_PAGE] = [0; PAYLOAD_PAGE];

struct PayloadPages {
    root: std::ops::Range<usize>,
    base_end: usize,
    overrides: OrdMap<usize, Arc<Vec<u8>>>,
    flat: OnceLock<Vec<u8>>,
}

impl Clone for PayloadPages {
    fn clone(&self) -> Self {
        Self { root: self.root.clone(), base_end: self.base_end, overrides: self.overrides.clone(), flat: OnceLock::new() }
    }
}

impl From<Vec<u8>> for BlockPayload {
    fn from(bytes: Vec<u8>) -> Self {
        let range = 0..bytes.len();
        Self { bytes: Some(bytes.into()), range, pages: None }
    }
}

impl BlockPayload {
    /// Retain immutable external storage as a sparse-write base.
    pub fn from_mapped(bytes: Arc<dyn Mapped>) -> Self {
        let range = 0..bytes.len();
        Self { bytes: Some(Backing::Mapped(bytes)), range, pages: None }
    }

    /// A zero-filled block without allocating unmodified pages.
    pub fn zeroed(len: usize) -> Self {
        let range = 0..len;
        Self {
            bytes: None, range: range.clone(),
            pages: Some(Arc::new(PayloadPages {
                base_end: 0, root: range, overrides: OrdMap::new(), flat: OnceLock::new(),
            })),
        }
    }

    pub fn len(&self) -> usize {
        self.range.len()
    }

    pub fn is_empty(&self) -> bool {
        self.range.is_empty()
    }

    /// Share a subrange of this payload without copying the backing bytes.
    pub fn slice(&self, range: std::ops::Range<usize>) -> Option<Self> {
        if range.start > range.end || range.end > self.len() {
            return None;
        }
        Some(Self {
            bytes: self.bytes.clone(),
            range: self.range.start + range.start..self.range.start + range.end,
            pages: self.pages.clone(),
        })
    }

    /// Contiguous spans in payload order, without flattening edited pages.
    pub fn chunks(&self) -> impl Iterator<Item = &[u8]> {
        self.chunks_at(self.range.clone())
    }

    /// Return set-byte offsets without visiting untouched pages of zero-backed columns.
    pub fn nonzero_bytes(&self) -> impl Iterator<Item = usize> + '_ {
        let sparse = self.bytes.is_none().then(|| {
            self.pages.iter().flat_map(move |pages| {
                let first = pages.root.start + (self.range.start - pages.root.start) / PAYLOAD_PAGE * PAYLOAD_PAGE;
                pages.overrides.range(first..self.range.end.max(first))
            }).map(move |(&at, page)| {
                let start = at.max(self.range.start);
                let end = (at + page.len()).min(self.range.end);
                (start - self.range.start, &page[start - at..end - at])
            })
        });
        let mut start = 0;
        let dense = self.bytes.is_some().then(|| self.chunks().map(move |span| {
            let at = start;
            start += span.len();
            (at, span)
        }));
        sparse.into_iter().flatten().chain(dense.into_iter().flatten()).flat_map(|(at, span)| {
            span.chunks(8).enumerate().filter(|(_, bytes)| bytes.iter().any(|&b| b != 0))
                .flat_map(move |(word, bytes)| {
                    bytes.iter().enumerate().filter_map(move |(i, &b)| (b != 0).then_some(at + 8*word + i))
                })
        })
    }

    fn chunks_at(&self, range: std::ops::Range<usize>) -> impl Iterator<Item = &[u8]> {
        let mut start = range.start;
        let end = range.end;
        let mut pages = self.pages.as_ref().map(|pages| {
            let first = pages.root.start + (start - pages.root.start) / PAYLOAD_PAGE * PAYLOAD_PAGE;
            pages.overrides.range(first..end.max(first)).peekable()
        });
        std::iter::from_fn(move || {
            if start == end {
                return None;
            }
            if let Some(pages) = &mut pages
                && let Some(&(&at, _)) = pages.peek()
            {
                if start < at {
                    let span = self.base_span(start, at);
                    start += span.len();
                    return Some(span);
                }
                let (_, page) = pages.next().unwrap();
                let limit = (at + page.len()).min(end);
                let span = &page[start - at..limit - at];
                start = limit;
                return Some(span);
            }
            let span = self.base_span(start, end);
            start += span.len();
            Some(span)
        })
    }

    fn base_span(&self, start: usize, end: usize) -> &[u8] {
        let base_end=self.pages.as_ref().map_or(self.range.end,|p|p.base_end);
        if let Some(bytes)=&self.bytes && start<base_end {
            &bytes[start..end.min(base_end)]
        }else{
            &ZERO_PAYLOAD_PAGE[..(end-start).min(PAYLOAD_PAGE)]
        }
    }

    /// Extend a DATA column without touching pages before its former logical end.
    /// The suffix replaces any on-disk alignment padding at that end.
    pub fn append_column(&mut self, offset: usize, suffix: &[u8], alignment: usize) -> Option<()> {
        if offset > self.len() { return None; }
        let written = offset.checked_add(suffix.len())?;
        let len = written.checked_next_multiple_of(alignment)?;
        if len > self.len() {
            if self.pages.as_ref().is_some_and(|pages| pages.root != self.range) {
                *self = self.to_vec().into();
            }
            let old_end = self.range.end;
            let end = self.range.start.checked_add(len)?;
            let pages = Arc::make_mut(self.pages.get_or_insert_with(|| Arc::new(PayloadPages {
                root: self.range.clone(), base_end: old_end, overrides: OrdMap::new(), flat: OnceLock::new(),
            })));
            pages.flat.take();
            let remainder = (old_end - pages.root.start) % PAYLOAD_PAGE;
            if remainder != 0
                && let Some(last) = pages.overrides.get_mut(&(old_end - remainder))
            {
                Arc::make_mut(last).resize((end - old_end + remainder).min(PAYLOAD_PAGE), 0);
            }
            pages.root.end = end;
            self.range.end = end;
        }
        self.write_at(offset, suffix)?;
        if len > written {
            self.write_at(written, ZERO_PAYLOAD_PAGE.get(..len - written)?)?;
        }
        Some(())
    }

    /// Append bytes to the root payload or its prefix (without alignment padding),
    /// preserving all old pages except those touched by the append.
    pub fn append_padded(&mut self,suffix:&[u8])->Option<()> {
        let offset=self.len();
        let logical=offset.checked_add(suffix.len())?;
        let padded=logical.checked_next_multiple_of(4)?;
        let end=self.range.start.checked_add(padded)?;
        let pages=self.pages.get_or_insert_with(||Arc::new(PayloadPages {
            root:self.range.clone(),base_end:self.range.end,overrides:OrdMap::new(),flat:OnceLock::new(),
        }));
        if pages.root.start!=self.range.start||end<pages.root.end {return None;}
        let pages=Arc::make_mut(pages);
        if end>pages.root.end&&pages.root.end>pages.root.start {
            let last=pages.root.start+(pages.root.end-1-pages.root.start)/PAYLOAD_PAGE*PAYLOAD_PAGE;
            if let Some(page)=pages.overrides.get_mut(&last) {
                Arc::make_mut(page).resize((end-last).min(PAYLOAD_PAGE),0);
            }
        }
        pages.root.end=end;
        pages.flat.take();
        self.range.end=end;
        self.write_at(offset,suffix)?;
        self.write_at(logical,&[0;3][..padded-logical])
    }

    /// Compare revisions sharing a backing by walking only changed page-tree
    /// branches. The returned ranges are relative to this payload.
    /// `None` means the two bases do not share this page layout; `false`
    /// means the visitor stopped at a difference.
    pub fn visit_dirty_pages(
        &self, before: &Self, mut visit: impl FnMut(std::ops::Range<usize>) -> bool,
    ) -> Option<bool> {
        let shared = match (&self.bytes, &before.bytes) {
            (Some(a), Some(b)) => std::ptr::eq::<[u8]>(&**a, &**b),
            (None, None) => true,
            _ => false,
        };
        if !shared || self.range != before.range { return None; }
        if self.pages.as_ref().map_or(self.range.start, |p| p.root.start)
            != before.pages.as_ref().map_or(before.range.start, |p| p.root.start)
            || self.pages.as_ref().map_or(self.range.end, |p| p.base_end)
                != before.pages.as_ref().map_or(before.range.end, |p| p.base_end)
        {
            return None;
        }
        let mut compare = |at: usize| {
            let range = at.max(self.range.start)..at.saturating_add(PAYLOAD_PAGE).min(self.range.end);
            range.is_empty() || equal_payloads(self.chunks_at(range.clone()), before.chunks_at(range.clone()))
                || visit(range.start - self.range.start..range.end - self.range.start)
        };
        Some(match (&before.pages, &self.pages) {
            (None, None) => true,
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => true,
            (Some(a), Some(b)) => {
                use im::ordmap::DiffItem;
                a.overrides.diff(&b.overrides).all(|row| compare(match row {
                    DiffItem::Add(&key, _) | DiffItem::Remove(&key, _) => key,
                    DiffItem::Update { old: (&key, _), .. } => key,
                }))
            }
            (Some(pages), None) | (None, Some(pages)) => pages.overrides.keys().copied().all(compare),
        })
    }

    /// Read a bounded range without materializing any other bytes.
    pub fn read_at(&self, offset: usize, mut out: &mut [u8]) -> Option<()> {
        let end = offset.checked_add(out.len()).filter(|&end| end <= self.len())?;
        for span in self.chunks_at(self.range.start + offset..self.range.start + end) {
            let (head, tail) = out.split_at_mut(span.len());
            head.copy_from_slice(span);
            out = tail;
        }
        Some(())
    }

    /// Replace an equal-sized column, sharing its backing for sparse changes.
    /// A dense replacement takes ownership of the new buffer instead.
    pub fn replace_column(&mut self, bytes: Vec<u8>) -> bool {
        debug_assert_eq!(self.len(), bytes.len());
        let mut patches = [(0, 0); 8];
        let mut n = 0;
        let mut offset = 0;
        let mut sparse = true;
        'spans: for span in self.chunks() {
            for current in span.chunks(PAYLOAD_PAGE) {
                let end = offset + current.len();
                if current != &bytes[offset..end] {
                    if n == patches.len() {
                        sparse = false;
                        break 'spans;
                    }
                    patches[n] = (offset, end);
                    n += 1;
                }
                offset = end;
            }
        }
        if !sparse {
            *self = bytes.into();
        } else {
            for &(start, end) in &patches[..n] {
                self.write_at(start, &bytes[start..end]).unwrap();
            }
        }
        n != 0
    }

    /// Take ownership of one complete page, including a short final page.
    pub fn replace_page(&mut self, offset: usize, bytes: Vec<u8>) -> Option<()> {
        let at = self.range.start.checked_add(offset).filter(|&at| at < self.range.end)?;
        let root = self.pages.as_ref().map_or(&self.range, |pages| &pages.root);
        if !(at - root.start).is_multiple_of(PAYLOAD_PAGE)
            || bytes.len() != (root.end - at).min(PAYLOAD_PAGE)
            || at + bytes.len() > self.range.end
        {
            return None;
        }
        let pages = Arc::make_mut(self.pages.get_or_insert_with(|| Arc::new(PayloadPages {
            root: self.range.clone(),
            base_end: self.range.end,
            overrides: OrdMap::new(),
            flat: OnceLock::new(),
        })));
        pages.flat.take();
        pages.overrides.insert(at, Arc::new(bytes));
        Some(())
    }

    /// Replace bytes while sharing every unmodified page with existing copies.
    pub fn write_at(&mut self, offset: usize, mut input: &[u8]) -> Option<()> {
        offset.checked_add(input.len()).filter(|&end| end <= self.len())?;
        if input.is_empty() {
            return Some(());
        }
        let pages = Arc::make_mut(self.pages.get_or_insert_with(|| Arc::new(PayloadPages {
            root: self.range.clone(),
            base_end: self.range.end,
            overrides: OrdMap::new(),
            flat: OnceLock::new(),
        })));
        pages.flat.take();
        let mut at = self.range.start + offset;
        while !input.is_empty() {
            let start = pages.root.start + (at - pages.root.start) / PAYLOAD_PAGE * PAYLOAD_PAGE;
            let end = start.saturating_add(PAYLOAD_PAGE).min(pages.root.end);
            let base_end = end.min(pages.base_end);
            let page = pages.overrides.entry(start).or_insert_with(|| {
                let mut page=match &self.bytes {
                    Some(bytes) if start<base_end=>bytes[start..end.min(base_end)].to_vec(),
                    _=>Vec::new(),
                };
                page.resize(end-start,0);
                Arc::new(page)
            });
            let len = input.len().min(end - at);
            Arc::make_mut(page)[at - start..at - start + len].copy_from_slice(&input[..len]);
            at += len;
            input = &input[len..];
        }
        Some(())
    }
}

impl PartialEq for BlockPayload {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.visit_dirty_pages(other, |_| false)
            .unwrap_or_else(|| equal_payloads(self.chunks(), other.chunks()))
    }
}

impl std::ops::Deref for BlockPayload {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        let Some(pages) = &self.pages else {
            return &self.bytes.as_ref().unwrap()[self.range.clone()];
        };
        let flat = pages.flat.get_or_init(|| {
            let mut bytes=match &self.bytes {
                Some(bytes)=>bytes[pages.root.start..pages.base_end].to_vec(),
                None=>Vec::new(),
            };
            bytes.resize(pages.root.len(),0);
            for (&at, page) in &pages.overrides {
                let start = at - pages.root.start;
                bytes[start..start + page.len()].copy_from_slice(page);
            }
            bytes
        });
        &flat[self.range.start - pages.root.start..self.range.end - pages.root.start]
    }
}

/// One newly added block in a [`BlockDelta`].
pub struct AddedBlockSpec {
    /// Owning ID address for `DATA` blocks, or `None` for top-level ID blocks.
    pub owner: Option<u64>,
    pub code: [u8; 4],
    pub old: u64,
    pub sdna: usize,
    pub count: usize,
    pub payload: BlockPayload,
}

/// Equal-sized replacement payloads for an owner's contiguous DATA run.
pub struct SharedDataRun {
    pub owner: u64,
    pub first: u64,
    pub sdna: usize,
    pub rows: usize,
    pub payload: BlockPayload,
}

/// Packed, same-length replacements produced by changing a scalar field on
/// `Base` DATA owned by a Scene. The source revision guarantees that
/// the copied pointers still match the destination when the edit is applied.
pub struct BaseFlagColumn {
    owner: u64,
    source: (u64, u64),
    rows: Vec<(u64, usize)>,
    payload: BlockPayload,
    stride: usize,
}

impl BaseFlagColumn {
    pub fn addresses(&self) -> impl ExactSizeIterator<Item = (u64, u64)> + '_ {
        self.rows.iter().map(|&(old, _)| (self.owner, old))
    }

    pub fn replacements(&self) -> impl Iterator<Item = (u64, u64, &[u8])> + '_ {
        self.addresses().zip(self.payload.chunks_exact(self.stride))
            .map(|((owner, old), bytes)| (owner, old, bytes))
    }
}

/// Incremental structural and payload edit applied to a [`Blend`] in O(|delta|)
/// time without copying untouched blocks or flattening the `.blend` buffer.
#[derive(Default)]
pub struct BlockDelta {
    /// Added ID and DATA blocks in insertion order.
    pub added: Vec<AddedBlockSpec>,
    /// Deleted pre-existing ID block addresses.
    pub deleted_ids: Vec<u64>,
    /// Deleted pre-existing DATA blocks as `(owner_old, data_old)`.
    pub deleted_data: Vec<(u64, u64)>,
    /// Same-length payload replacements for surviving ID blocks: `(id_old, payload)`.
    pub changed_ids: Vec<(u64, Vec<u8>)>,
    /// Same-length payload replacements for surviving DATA blocks: `(owner_old, data_old, payload)`.
    pub changed_data: Vec<(u64, u64, Vec<u8>)>,
    /// Same-length DATA replacements, retaining shared backing or sparse pages.
    pub shared_data: Vec<(u64, u64, BlockPayload)>,
    /// Scalar replacements validated against the document that produced them.
    pub base_flags: Option<BaseFlagColumn>,
    /// Dense, address-ordered DATA updates. Every record gets the same payload.
    pub shared_data_runs: Vec<SharedDataRun>,
    /// Mesh IDs created by copying an existing local, shape-key-free mesh.
    pub mesh_copies: Vec<(u64, u64)>,
    /// Newly authored materials with the canonical default shader tree.
    pub default_materials: Vec<u64>,
}

impl BlockDelta {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.deleted_ids.is_empty()
            && self.deleted_data.is_empty()
            && self.changed_ids.is_empty()
            && self.changed_data.is_empty()
            && self.shared_data.is_empty()
            && self.base_flags.is_none()
            && self.shared_data_runs.is_empty()
    }
}

/// A bounded journal over one immutable block layout. Recent checkpoints can
/// compare only touched blocks; old or unrelated streams use the exact scan.
#[derive(Clone, Default)]
struct EditHistory {
    revision: u64,
    entries: Vector<Arc<EditStep>>,
    block_count: usize,
}

struct EditStep {
    parent: u64,
    blocks: Vec<(u64, Option<u64>, bool)>,
    order: OrderEdit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OrderEdit {
    Stable,
    Data,
    Owners,
}

/// A cursor into the bounded payload-edit journal. It does not retain the stream.
#[derive(Clone, Copy)]
pub struct PayloadRevision(u64, u64);

pub struct PayloadEdits {
    /// `(owner, local DATA address)`, with `None` for an owner payload.
    pub blocks: Vec<(u64, Option<u64>)>,
    pub offsets_changed: bool,
}

impl EditHistory {
    fn record(&mut self, revision: u64, delta: &BlockDelta) {
        const MAX_BLOCKS_PER_EDIT: usize = 256;
        let count = delta.added.len() + delta.deleted_ids.len() + delta.deleted_data.len()
            + delta.changed_ids.len() + delta.changed_data.len() + delta.shared_data.len()
            + delta.base_flags.as_ref().map_or(0, |column| column.rows.len())
            + delta.shared_data_runs.iter().map(|run| run.rows).sum::<usize>();
        let parent = std::mem::replace(&mut self.revision, revision);
        let order = if !delta.deleted_ids.is_empty() || delta.added.iter().any(|b| b.owner.is_none()) {
            OrderEdit::Owners
        } else if !delta.added.is_empty() || !delta.deleted_data.is_empty() {
            OrderEdit::Data
        } else {
            OrderEdit::Stable
        };
        if delta.added.iter().any(|block| {
            block.old == 0 || (block.owner.is_none() && !is_tracked_id(block.code, block.old))
        }) {
            self.reset(revision);
            return;
        }
        if count > MAX_BLOCKS_PER_EDIT {
            // Bulk columns may change thousands of blocks of one owner. Keep
            // the affected owners and let their payload comparison decide.
            let mut owners = Vec::new();
            owners.extend(delta.deleted_ids.iter().copied());
            owners.extend(delta.changed_ids.iter().map(|&(id, _)| id));
            owners.extend(delta.deleted_data.iter().map(|&(id, _)| id));
            owners.extend(delta.changed_data.iter().map(|&(id, _, _)| id));
            owners.extend(delta.shared_data.iter().map(|&(id, _, _)| id));
            owners.extend(delta.base_flags.iter().map(|column| column.owner));
            owners.extend(delta.shared_data_runs.iter().map(|run| run.owner));
            owners.extend(delta.added.iter().map(|block| block.owner.unwrap_or(block.old)));
            owners.sort_unstable();
            owners.dedup();
            let blocks = owners.into_iter().map(|owner| (owner, None, true)).collect();
            self.push(parent, blocks, order);
            return;
        }
        let mut blocks = Vec::with_capacity(count);
        blocks.extend(delta.deleted_ids.iter().map(|&id| (id, None, true)));
        blocks.extend(delta.changed_ids.iter().map(|&(id, _)| (id, None, false)));
        blocks.extend(delta.deleted_data.iter().map(|&(id, old)| (id, Some(old), true)));
        blocks.extend(delta.changed_data.iter().map(|&(id, old, _)| (id, Some(old), false)));
        blocks.extend(delta.shared_data.iter().map(|&(id, old, _)| (id, Some(old), false)));
        blocks.extend(delta.base_flags.iter().flat_map(|column| {
            column.addresses().map(|(id, old)| (id, Some(old), false))
        }));
        blocks.extend(delta.shared_data_runs.iter().flat_map(|run| {
            (0..run.rows).map(|i| (run.owner, Some(run.first + i as u64 * 8), false))
        }));
        blocks.extend(delta.added.iter().map(|block| match block.owner {
            Some(owner) => (owner, Some(block.old), true),
            None => (block.old, None, true),
        }));
        debug_assert_eq!(blocks.len(), count);
        self.push(parent, blocks, order);
    }

    fn push(&mut self, parent: u64, blocks: Vec<(u64, Option<u64>, bool)>, order: OrderEdit) {
        const MAX_HISTORY_BLOCKS: usize = 256 * 64;
        const MAX_EDITS: usize = 512;
        let count = blocks.len();
        // Many short writes can belong to one command. Retain their touched
        // blocks together without raising the previous worst-case block budget.
        if count > MAX_HISTORY_BLOCKS {
            self.entries.clear();
            self.block_count = 0;
            return;
        }
        while self.entries.len() == MAX_EDITS || self.block_count + count > MAX_HISTORY_BLOCKS {
            self.block_count -= self.entries.pop_front().expect("history length").blocks.len();
        }
        self.block_count += count;
        self.entries.push_back(Arc::new(EditStep { parent, blocks, order }));
    }

    fn reset(&mut self, revision: u64) {
        self.revision = revision;
        self.entries.clear();
        self.block_count = 0;
    }
}

const SMALL_OWNER_DATA: usize = 32;

type LocalDataIndex = FxHashMap<usize, OnceLock<FxHashMap<u64, usize>>>;

#[derive(Clone)]
struct BlockLayout {
    blocks: Vec<Block>,
    max_old: u64,
    index: FxHashMap<u64, usize>,
    unique_data: OnceLock<DataIndex>,
    local_data: OnceLock<LocalDataIndex>,
    ordered_data: FxHashMap<usize, std::ops::Range<usize>>,
    owners: Vec<usize>,
    owner_indices: Vec<usize>,
    ids_by_code: OnceLock<HashMap<[u8; 4], Vec<usize>>>,
    added_before: usize,
    typed_objects: Option<usize>,
    typed_sdna: Option<Vec<bool>>,
}

fn insertion_point(blocks: &[Block], owners: &[usize]) -> usize {
    owners.iter().map(|&i| &blocks[i]).find(|b| matches!(&b.code, b"DNA1" | b"ENDB"))
        .map_or(OVERLAY_START_BIT, |b| b.start)
}

impl BlockLayout {
    fn id_indices(&self, code: [u8; 4]) -> &[usize] {
        self.ids_by_code.get_or_init(|| {
            let mut by_code = HashMap::<_, Vec<_>>::new();
            for &index in &self.owner_indices {
                let block = &self.blocks[index];
                if block.old != 0 {
                    by_code.entry(id_code(block.code)).or_default().push(index);
                }
            }
            by_code
        }).get(&code).map_or(&[], Vec::as_slice)
    }
    fn owner_pos(&self, from: usize) -> Option<usize> {
        self.owners
            .partition_point(|&start| start <= from)
            .checked_sub(1)
    }

    fn owner_old(&self, from: usize) -> Option<u64> {
        Some(self.blocks[self.owner_indices[self.owner_pos(from)?]].old)
    }

    fn local_data(&self, from: usize, old: u64) -> Option<&Block> {
        if old == 0 { return None; }
        self.local_data_in_owner(self.owner_pos(from)?, old)
    }

    fn unique_data(&self) -> &DataIndex {
        self.unique_data.get_or_init(|| {
            let mut pairs = Vec::with_capacity(self.blocks.len() - self.owner_indices.len());
            pairs.extend(self.blocks.iter().enumerate()
                .filter(|(_, b)| b.code == *b"DATA" && b.old != 0)
                .map(|(i, b)| (b.old, i)));
            DataIndex::build(pairs, self.blocks.len())
        })
    }

    fn local_data_in_owner(&self, pos: usize, old: u64) -> Option<&Block> {
        if old == 0 { return None; }
        let start = self.owner_indices[pos] + 1;
        let end = self.owner_indices.get(pos + 1).copied().unwrap_or(self.blocks.len());
        let data = &self.blocks[start..end];
        if data.len() <= SMALL_OWNER_DATA {
            return data.iter().rev().find(|block| block.old == old);
        }
        let ordered = self.ordered_data.get(&start);
        let (left, right) = if let Some(run) = ordered {
            if let Ok(row) = self.blocks[run.clone()].binary_search_by_key(&old, |block| block.old) {
                return Some(&self.blocks[run.start + row]);
            }
            (&self.blocks[start..run.start], &self.blocks[run.end..end])
        } else {
            (data, &[][..])
        };
        if left.len() + right.len() <= 2 * SMALL_OWNER_DATA {
            return left.iter().chain(right).rev().find(|block| block.old == old);
        }
        // Scoped reads never build or search the global address directory.
        let groups = self.local_data.get_or_init(|| {
            self.owner_indices.iter().copied()
                .zip(self.owner_indices.iter().copied().skip(1).chain(std::iter::once(self.blocks.len())))
                .filter(|&(owner, end)| end - owner - 1 > SMALL_OWNER_DATA)
                .map(|(owner, _)| (owner + 1, OnceLock::new()))
                .collect()
        });
        let map = groups[&start].get_or_init(|| {
            let mut map = FxHashMap::with_capacity_and_hasher(left.len() + right.len(), Default::default());
            map.extend(left.iter().zip(0..).chain(right.iter().zip(data.len() - right.len()..))
                .filter(|(block, _)| block.old != 0).map(|(block, row)| (block.old, row)));
            map
        });
        data.get(*map.get(&old)?)
    }
}

/// DATA addresses, sorted by address. Addresses from ordinary files and their
/// 32-bit row numbers live in separate arrays so searches touch only addresses.
#[derive(Clone, Default)]
struct DataIndex {
    rows: DataRows,
    bands: Option<AddressBands>,
    repeated: bool,
}

#[derive(Clone)]
enum DataRows {
    Compact { addresses: Box<[u64]>, slots: Box<[u32]> },
    Wide(Vec<(u64, usize)>),
}

impl Default for DataRows {
    fn default() -> Self {
        Self::Wide(Vec::new())
    }
}

#[derive(Clone)]
struct AddressBands {
    base: u64,
    shift: u32,
    starts: Box<[usize]>,
}

impl AddressBands {
    fn build(addresses: impl ExactSizeIterator<Item = u64> + DoubleEndedIterator + Clone) -> Option<Self> {
        let len = addresses.len();
        if len < 4096 { return None; }
        let min = addresses.clone().next()?;
        let max = addresses.clone().next_back()?;
        let shift = (u64::BITS - (max ^ min).leading_zeros()).saturating_sub(12);
        let base = min >> shift;
        let bands = ((max >> shift) - base) as usize + 1;
        let mut starts = Vec::with_capacity(bands + 1);
        for (index, old) in addresses.enumerate() {
            let band = ((old >> shift) - base) as usize;
            if band >= starts.len() {
                starts.resize(band + 1, index);
            }
        }
        starts.push(len);
        Some(Self { base, shift, starts: starts.into_boxed_slice() })
    }

    fn locate(&self, old: u64) -> Option<std::ops::Range<usize>> {
        let index = usize::try_from((old >> self.shift).checked_sub(self.base)?).ok()?;
        let [start, end, ..] = self.starts.get(index..)? else { return None };
        Some(*start..*end)
    }
}

impl DataIndex {
    fn from_sorted(mut pairs: Vec<(u64, usize)>, repeated: bool, blocks: usize) -> Self {
        if pairs.len() >= 4096 && blocks <= u32::MAX as usize {
            // u32::MAX corresponds to a repeated address, not a live row.
            let slots = pairs.iter().map(|&(_, row)| row as u32).collect::<Vec<_>>().into_boxed_slice();
            let addresses = pairs.into_iter().map(|(old, _)| old).collect::<Vec<_>>().into_boxed_slice();
            let bands = AddressBands::build(addresses.iter().copied());
            Self { rows: DataRows::Compact { addresses, slots }, bands, repeated }
        } else {
            // Small files and very wide row numbers keep the paired layout.
            if pairs.len() < pairs.capacity() / 2 { pairs.shrink_to_fit(); }
            let bands = AddressBands::build(pairs.iter().map(|pair| pair.0));
            Self { rows: DataRows::Wide(pairs), bands, repeated }
        }
    }

    fn len(&self) -> usize {
        match &self.rows {
            DataRows::Compact { addresses, .. } => addresses.len(),
            DataRows::Wide(pairs) => pairs.len(),
        }
    }

    fn for_each_address(&self, visit: impl FnMut(u64)) {
        match &self.rows {
            DataRows::Compact { addresses, .. } => addresses.iter().copied().for_each(visit),
            DataRows::Wide(pairs) => pairs.iter().map(|pair| pair.0).for_each(visit),
        }
    }

    fn to_pairs(&self) -> Vec<(u64, usize)> {
        match &self.rows {
            DataRows::Compact { addresses, slots } => addresses.iter().copied()
                .zip(slots.iter().map(|&slot| Self::decode_slot(slot))).collect(),
            DataRows::Wide(pairs) => pairs.clone(),
        }
    }

    fn decode_slot(slot: u32) -> usize {
        if slot == u32::MAX { usize::MAX } else { slot as usize }
    }
    fn build(mut pairs: Vec<(u64, usize)>, blocks: usize) -> Self {
        let mut repeated = false;
        if !pairs.is_sorted_by(|a, b| {
            repeated |= a.0 == b.0;
            a.0 <= b.0
        }) {
            if pairs.len() >= 128 * 1024 {
                pairs.par_sort_unstable_by_key(|pair| pair.0);
            } else {
                pairs.sort_unstable_by_key(|pair| pair.0);
            }
            repeated = true;
        }
        let mut duplicates = false;
        if repeated {
            pairs.dedup_by(|next, kept| {
                let same = next.0 == kept.0;
                if same {
                    duplicates = true;
                    kept.1 = usize::MAX;
                }
                same
            });
        }
        Self::from_sorted(pairs, duplicates, blocks)
    }

    fn get(&self, old: u64) -> Option<usize> {
        if old == 0 {
            return None;
        }
        let range = match &self.bands {
            Some(bands) => bands.locate(old)?,
            None => 0..self.len(),
        };
        match &self.rows {
            DataRows::Compact { addresses, slots } => {
                let at = addresses[range.clone()].binary_search(&old).ok()?;
                Some(Self::decode_slot(slots[range.start + at]))
            }
            DataRows::Wide(pairs) => {
                let rows = &pairs[range];
                rows.binary_search_by_key(&old, |pair| pair.0).ok().map(|at| rows[at].1)
            }
        }
    }
}

#[derive(Clone)]
struct AddedBlock {
    /// Header with `start = OVERLAY_START_BIT | slot_idx`.
    block: Block,
    /// Owning ID `old` address (`block.old` for ID blocks).
    owner_old: u64,
    /// Shared payload so copy-on-write cloning of the overlay never copies
    /// mesh or packed-texture bytes.
    payload: BlockPayload,
}

/// Copy-on-write delta layer over an immutable base `.blend` buffer and layout.
#[derive(Clone, Default)]
struct BlockOverlay {
    /// Same-length payload overrides in file order. Checkpoints share untouched subtrees.
    base_overrides: OrdMap<usize, BlockPayload>,
    /// Deleted base ID block addresses.
    deleted_ids: CowSet<u64>,
    /// Deleted base DATA blocks as `(owner_old, data_old)`.
    deleted_data: CowSet<(u64, u64)>,
    /// Arena of added blocks; `None` once deleted so slot indices stay stable
    /// and deleted payloads are released immediately.
    added: Vector<Option<AddedBlock>>,
    /// Added ID slot indices in insertion order.
    added_id_order: Vector<usize>,
    added_ids_by_code: CowMap<[u8; 4], OrdSet<usize>>,
    deleted_ids_by_code: CowMap<[u8; 4], usize>,
    /// Added ID lookup: `id_old -> slot_idx`.
    added_ids: CowMap<u64, usize>,
    /// Added DATA slot indices per owning ID in insertion order.
    added_data_order: CowMap<u64, Vector<usize>>,
    /// DATA address to arena slot; `SCOPED_DATA` marks a collided address.
    added_data: CowMap<u64, usize>,
    scoped_added_data: CowMap<(u64, u64), usize>,
    /// Consecutive unique DATA addresses share one index entry per run.
    added_data_runs: OrdMap<u64, std::ops::Range<usize>>,
    highest_added_data: u64,
    /// Number of currently live added blocks.
    live_added_count: usize,
    /// True once any block has been added or deleted.
    structural: bool,
}

const SCOPED_DATA: usize = usize::MAX;

impl BlockOverlay {
    fn data_blocks(&self, owner: u64) -> impl Iterator<Item = &Block> {
        self.added_data_order.get(&owner).into_iter()
            .flat_map(|slots| slots.iter())
            .filter_map(|&slot| self.added[slot].as_ref().map(|entry| &entry.block))
    }

    fn id_entry(&self, old: u64) -> Option<&AddedBlock> {
        self.added.get(*self.added_ids.get(&old)?)?.as_ref()
    }

    fn run_data_slot(&self, old: u64) -> Option<usize> {
        let (&first, run) = self.added_data_runs.range(..=old).next_back()?;
        let offset = old - first;
        let index = usize::try_from(offset / 8).ok()?;
        (offset.is_multiple_of(8) && index < run.len()).then(|| run.start + index)
    }

    fn data_slot(&self, old: u64) -> Option<usize> {
        self.added_data.get(&old).copied().or_else(|| self.run_data_slot(old))
    }

    fn data_entry(&self, owner: u64, old: u64) -> Option<&AddedBlock> {
        let mut slot = self.data_slot(old)?;
        if slot == SCOPED_DATA {
            slot = *self.scoped_added_data.get(&(owner, old))?;
        }
        let entry = self.added.get(slot)?.as_ref()?;
        (entry.owner_old == owner).then_some(entry)
    }

    fn insert_data(&mut self, owner: u64, old: u64, slot: usize) {
        // `entry().insert()` walks the persistent map again to return a
        // mutable reference. A plain insert needs only one walk for new addresses.
        let previous = self.added_data.insert(old, slot).or_else(|| {
            let previous = self.run_data_slot(old)?;
            self.added.get(previous)?.as_ref()?;
            Some(previous)
        });
        if let Some(previous) = previous {
            if previous != SCOPED_DATA {
                let previous_owner = self.added[previous].as_ref().unwrap().owner_old;
                self.scoped_added_data.insert((previous_owner, old), previous);
            }
            self.added_data.insert(old, SCOPED_DATA);
            self.scoped_added_data.insert((owner, old), slot);
        }
    }

    fn remove_data(&mut self, owner: u64, old: u64, slot: usize) {
        match self.added_data.get(&old).copied() {
            Some(found) if found == slot => {
                self.added_data.remove(&old);
            }
            Some(SCOPED_DATA) if self.scoped_added_data.get(&(owner, old)) == Some(&slot) => {
                self.scoped_added_data.remove(&(owner, old));
            }
            _ => {}
        }
    }
}

/// Lazily computed file-order block directory with exact serialized `start`
/// offsets. Built without copying any block payload bytes.
struct MaterializedLayout {
    layout: Arc<BlockLayout>,
    /// Parallel to `layout.blocks`: maps each materialized index back to its
    /// internal raw token (base `block.start` or `OVERLAY_START_BIT | slot`).
    raw_starts: Vec<usize>,
    /// Reverse map from internal raw token to serialized `block.start`.
    raw_to_real: HashMap<usize, usize>,
}

/// Serialized block order of a structurally edited file, without the lookup
/// maps a full materialization also builds.
struct SerializedOrder {
    blocks: Vec<Block>,
    raw_starts: Vec<usize>,
}

pub struct Blend<'a> {
    header: Header,
    bytes: BlendBytes<'a>,
    /// Copy-on-write per-block payload and structural overlay. Lets edits,
    /// frame seeks and channel patches share the immutable base buffer in O(1)
    /// without copying multi-hundred-MB `.blend` files.
    overlay: Option<Arc<BlockOverlay>>,
    base_revision: u64,
    id_revisions: CowMap<u64, u64>,
    edit_history: EditHistory,
    mesh_origins: CowMap<u64, (u64, u64)>,
    default_materials: CowSet<u64>,
    materialized_layout: OnceLock<Arc<MaterializedLayout>>,
    serialized_order: OnceLock<Arc<SerializedOrder>>,
    materialized_bytes: OnceLock<Vec<u8>>,
    layout: Arc<BlockLayout>,
    dna: Arc<Dna>,
    names: Arc<NameIndex>,
    ids: Arc<IdIndex>,
    references: References,
    evaluation: crate::scene::InstanceMode,
    root_bound: Option<PathBuf>,
    pub(crate) kept_meshes: crate::mesh::KeptMeshes,
}

impl<'a> Blend<'a> {
    /// Parse without a caller-imposed decompression limit.
    pub fn parse(input: &'a [u8]) -> Result<Self> {
        Self::parse_with_limit(input, usize::MAX)
    }

    pub fn parse_with_limit(input: &'a [u8], max_inflated: usize) -> Result<Self> {
        Self::index(compression::decode(input, max_inflated)?, None)
    }

    /// Parse owned raw bytes while reusing `dna` when the DNA1 payload is
    /// unchanged; otherwise the payload is parsed into a fresh schema.
    pub fn from_bytes_with_dna(bytes: Vec<u8>, dna: Arc<Dna>) -> Result<Self> {
        Self::index(Cow::Owned(bytes), Some(dna))
    }

    /// O(1) shallow clone into an owned `Blend<'static>` sharing the base byte
    /// buffer, layout, and copy-on-write overlay.
    pub fn clone_shared(&self) -> Blend<'static> {
        Blend {
            header: self.header,
            bytes: BlendBytes::Shared(self.bytes.to_shared()),
            overlay: self.overlay.clone(),
            base_revision: self.base_revision,
            id_revisions: self.id_revisions.clone(),
            edit_history: self.edit_history.clone(),
            mesh_origins: self.mesh_origins.clone(),
            default_materials: self.default_materials.clone(),
            materialized_layout: self.materialized_layout.clone(),
            serialized_order: self.serialized_order.clone(),
            materialized_bytes: OnceLock::new(),
            layout: Arc::clone(&self.layout),
            dna: Arc::clone(&self.dna),
            names: Arc::clone(&self.names),
            ids: Arc::clone(&self.ids),
            references: self.references.clone(),
            evaluation: self.evaluation,
            root_bound: self.root_bound.clone(),
            kept_meshes: Default::default(),
        }
    }

    /// Construct an owned `Blend<'static>` from `bytes` produced by in-place
    /// scalar payload edits on `self` (identical length, block layout, headers,
    /// IDs, and DNA). Reuses every parsed index without rescanning block headers.
    pub fn with_in_place_bytes(&self, bytes: Vec<u8>) -> Result<Blend<'static>> {
        let layout = if self.is_structural() {
            let ml = self.materialize_layout();
            let expected = ml
                .layout
                .blocks
                .last()
                .map_or(self.header.len_bytes(), |b| b.start + b.len);
            if bytes.len() != expected {
                return Err(Error::Invalid("in-place blend byte length mismatch"));
            }
            Arc::clone(&ml.layout)
        } else {
            if bytes.len() != self.bytes.as_slice().len() {
                return Err(Error::Invalid("in-place blend byte length mismatch"));
            }
            Arc::clone(&self.layout)
        };
        Ok(Blend {
            header: self.header,
            bytes: BlendBytes::Shared(bytes.into()),
            overlay: None,
            base_revision: next_revision(),
            id_revisions: CowMap::default(),
            edit_history: EditHistory::default(),
            mesh_origins: CowMap::default(),
            default_materials: CowSet::default(),
            materialized_layout: OnceLock::new(),
            serialized_order: OnceLock::new(),
            materialized_bytes: OnceLock::new(),
            layout,
            dna: Arc::clone(&self.dna),
            names: Arc::clone(&self.names),
            ids: Arc::default(),
            references: References::default(),
            evaluation: self.evaluation,
            root_bound: self.root_bound.clone(),
            kept_meshes: Default::default(),
        })
    }

    /// Construct an owned `Blend<'static>` sharing the base byte buffer and
    /// block layout, applying only per-block payload overrides keyed by
    /// serialized `block.start`. Each entry's byte length must match the target
    /// block's exact length.
    pub fn with_block_overrides(
        &self,
        patches: impl IntoIterator<Item = (usize, Vec<u8>)>,
    ) -> Result<Blend<'static>> {
        let mut next = self.clone_shared();
        let mut resolved = HashMap::new();
        if self.is_structural() {
            let ml = self.materialize_layout();
            for (start, data) in patches {
                let idx = ml
                    .layout
                    .blocks
                    .binary_search_by_key(&start, |b| b.start)
                    .map_err(|_| Error::Invalid("block override offset not found"))?;
                if ml.layout.blocks[idx].len != data.len() {
                    return Err(Error::Invalid("block override length mismatch"));
                }
                resolved.insert(ml.raw_starts[idx], data);
            }
        } else {
            for (start, data) in patches {
                let idx = self
                    .layout
                    .blocks
                    .binary_search_by_key(&start, |b| b.start)
                    .map_err(|_| Error::Invalid("block override offset not found"))?;
                if self.layout.blocks[idx].len != data.len() {
                    return Err(Error::Invalid("block override length mismatch"));
                }
                resolved.insert(start, data);
            }
        }
        resolved.retain(|&start, data| self.payload_by_raw_start(start, data.len()) != data.as_slice());
        if resolved.is_empty() {
            return Ok(next);
        }
        next.mesh_origins.clear();
        next.default_materials.clear();
        let owner_at = |raw_start| {
            if raw_start & OVERLAY_START_BIT == 0 {
                self.layout.owner_old(raw_start)
            } else {
                Some(self.overlay.as_ref()?.added.get(raw_start & !OVERLAY_START_BIT)?.as_ref()?.owner_old)
            }
        };
        if resolved.iter().any(|(start, payload)| {
            owner_at(*start).is_some_and(|owner| {
                self.global_raw(owner).is_some_and(|b| b.start == *start)
                    && (id_identity_changed(self, owner, payload)
                        || self.get(owner).is_some_and(|value| value.ty() == "Object"
                            && (field_changed(value, "data", payload)
                                || field_changed(value, "scale", payload)
                                || field_changed(value, "size", payload))))
            })
        }) {
            next.names = Arc::default();
            next.ids = Arc::default();
        }
        let arrays = next.material_array_snapshots(resolved.keys().filter_map(|&start| {
            let owner = owner_at(start)?;
            let root = self.global_raw(owner)?;
            let affects_array = root.start == start || self.material_array_link(owner)
                .and_then(|(old, _)| self.local_data_by_owner_raw(owner, old))
                .is_some_and(|array| array.start == start);
            (material_owner(root.code) && affects_array).then_some(owner)
        }));
        let revision = next_revision();
        next.edit_history.reset(revision);
        let revisions = &mut next.id_revisions;
        let ref_cx = ReferenceEdit { header: next.header, dna: &next.dna, layout: &next.layout, bytes: next.bytes.as_slice() };
        let ov_arc = next
            .overlay
            .get_or_insert_with(|| Arc::new(BlockOverlay::default()));
        let ov = Arc::make_mut(ov_arc);
        for (raw_start, data) in resolved {
            let shared = BlockPayload::from(data);
            next.references.replace(&ref_cx, ov, raw_start, &shared);
            if raw_start & OVERLAY_START_BIT != 0 {
                let slot = raw_start & !OVERLAY_START_BIT;
                if let Some(Some(entry)) = ov.added.get_mut(slot) {
                    revisions.insert(entry.owner_old, revision);
                    entry.payload = shared;
                } else {
                    return Err(Error::Invalid("block override offset not found"));
                }
            } else {
                if let Some(owner) = next.layout.owner_old(raw_start) {
                    revisions.insert(owner, revision);
                }
                ov.base_overrides.insert(raw_start, shared);
            }
        }
        next.finish_material_arrays(arrays);
        Ok(next)
    }

    fn material_array_snapshots(&self, owners: impl Iterator<Item = u64>) -> Vec<(u64, Option<ArrayState>)> {
        let mut seen = HashSet::new();
        owners.filter(|&owner| seen.insert(owner))
            .map(|owner| (owner, self.material_array_state(owner))).collect()
    }

    fn material_arrays_for_delta(&self, delta: &BlockDelta) -> Vec<(u64, Option<ArrayState>)> {
        let ids = delta.deleted_ids.iter().copied().chain(delta.changed_ids.iter().map(|&(old, _)| old))
            .filter(|&old| self.global_raw(old).is_some_and(|block| material_owner(block.code)))
            .chain(delta.added.iter().filter(|spec| spec.owner.is_none() && material_owner(spec.code)).map(|spec| spec.old));
        let mut last = None;
        let data = delta.deleted_data.iter().copied()
            .chain(delta.changed_data.iter().map(|&(owner, old, _)| (owner, old)))
            .chain(delta.shared_data.iter().map(|&(owner, old, _)| (owner, old)))
            .chain(delta.added.iter().filter_map(|spec| Some((spec.owner?, spec.old))))
            .filter_map(|(owner, old)| {
                let array = match last {
                    Some((previous, array)) if previous == owner => array,
                    _ => {
                        let array = self.material_array_link(owner).map(|(old, _)| old);
                        last = Some((owner, array));
                        array
                    }
                };
                (array == Some(old)).then_some(owner)
            });
        let runs = delta.shared_data_runs.iter().filter_map(|run| {
            let (old, _) = self.material_array_link(run.owner)?;
            let offset = old.checked_sub(run.first)?;
            (offset % 8 == 0 && offset / 8 < run.rows as u64).then_some(run.owner)
        });
        self.material_array_snapshots(ids.chain(data).chain(runs))
    }

    fn finish_material_arrays(&mut self, arrays: Vec<(u64, Option<ArrayState>)>) {
        for (owner, before) in arrays {
            let after = self.material_array_state(owner);
            self.references.update_array(self.header, before, after);
        }
    }

    /// Stage packed Base flag edits. Masked selection updates leave the
    /// independently evaluated flags on the same record unchanged.
    pub fn base_flag_column(
        &self, owner: u64, field: &str, selection_only: bool, changes: impl Iterator<Item = (u64, u64)>,
    ) -> Result<Option<BaseFlagColumn>> {
        let mut changes = changes.peekable();
        let Some(&(first, _)) = changes.peek() else { return Ok(None); };
        let source = self.global_raw(owner).filter(|block| block.code == *b"SC\0\0")
            .ok_or(Error::Invalid("Base flags need a Scene owner"))?;
        let sdna = self.dna.find("Base").ok_or(Error::Invalid("missing Base SDNA"))?;
        let pos = (source.start & OVERLAY_START_BIT == 0).then(|| self.layout.owner_pos(source.start)).flatten();
        let overlay = self.overlay.as_deref().filter(|ov| ov.structural);
        let resolve = |old| {
            let block = match pos {
                Some(pos) => {
                    if let Some(entry) = overlay.and_then(|ov| ov.data_entry(owner, old)) {
                        Some(&entry.block)
                    } else if overlay.is_some_and(|ov| ov.deleted_data.contains(&(owner, old))) {
                        None
                    } else {
                        self.layout.local_data_in_owner(pos, old)
                    }
                }
                None => self.local_data_raw(source.start, old),
            }?;
            (block.sdna == sdna).then_some(block)
        };
        let first = resolve(first).ok_or(Error::Invalid("invalid Base DATA for flag edit"))?;
        let stride = first.len;
        let field = self.dna.field(sdna, field)
            .filter(|field| !field.pointer && field.count == 1 && matches!(field.size, 1 | 2 | 4 | 8)
                && self.dna.find(self.dna.type_name(field.ty)).is_none())
            .ok_or(Error::Invalid("invalid Base flag SDNA"))?;
        let little = self.header.endian == crate::Endian::Little;
        let (offset, size) = if selection_only {
            (field.offset + if little { 0 } else { field.size - 1 }, 1)
        } else {
            (field.offset, field.size)
        };
        let range = offset..offset + size;
        let mut rows = Vec::new();
        let mut payload = Vec::new();
        for (row, (old, flag)) in changes.enumerate() {
            let block = if row == 0 { first } else {
                resolve(old).filter(|block| block.len == stride)
                    .ok_or(Error::Invalid("invalid Base DATA for flag edit"))?
            };
            let current = self.payload_raw(block);
            let word = current.get(range.clone()).ok_or(Error::Invalid("Base flag outside DATA"))?;
            let write = if selection_only {
                (u64::from(word[0] & !1) | (flag & 1)).to_le_bytes()
            } else if little {
                flag.to_le_bytes()
            } else {
                (flag << (64 - 8 * size)).to_be_bytes()
            };
            if word != &write[..size] {
                let start = payload.len();
                payload.extend_from_slice(current);
                payload[start + offset..start + range.end].copy_from_slice(&write[..size]);
                rows.push((old, block.start));
            }
        }
        Ok((!rows.is_empty()).then(|| BaseFlagColumn {
            owner, source: (self.base_revision, self.edit_history.revision),
            rows, payload: payload.into(), stride,
        }))
    }

    /// Return a new `Blend<'static>` with `delta` applied via copy-on-write,
    /// leaving `self` untouched.
    pub fn with_delta(&self, delta: BlockDelta) -> Result<Blend<'static>> {
        let mut next = self.clone_shared();
        next.apply_delta_in_place(delta)?;
        Ok(next)
    }

    /// Apply `delta` in place in O(|delta|) time when the overlay is uniquely
    /// owned (copy-on-write cloning only overlay metadata, never payload bytes,
    /// when shared with a checkpoint). All entries are validated before any
    /// mutation so `self` is unchanged on error.
    pub fn apply_delta_in_place(&mut self, delta: BlockDelta) -> Result<()> {
        if delta.is_empty() {
            return Ok(());
        }
        let existing_slots = self.overlay.as_ref().map_or(0, |ov| ov.added.len());
        if existing_slots
            .checked_add(delta.added.len())
            .is_none_or(|total| total >= OVERLAY_START_BIT)
        {
            return Err(Error::Invalid("overlay block index overflow"));
        }

        // Validate everything before mutating `self.overlay` or cached views.
        if delta.base_flags.as_ref().is_some_and(|column| {
            column.source != (self.base_revision, self.edit_history.revision)
        }) {
            return Err(Error::Invalid("Base flags were staged against a different revision"));
        }
        let mut new_ids: HashSet<u64> = HashSet::new();
        for spec in &delta.added {
            let probe = Block {
                code: spec.code,
                old: spec.old,
                sdna: spec.sdna,
                count: spec.count,
                len: spec.payload.len(),
                start: 0,
            };
            probe.validate_header(self.header)?;
            if spec.owner.is_none() {
                new_ids.insert(spec.old);
            }
        }
        let deleted_id_set: Option<HashSet<u64>> = (delta.deleted_ids.len() > 8)
            .then(|| delta.deleted_ids.iter().copied().collect());
        let mut last_owner = None;
        for spec in &delta.added {
            if let Some(owner_old) = spec.owner {
                if spec.code != *b"DATA" {
                    return Err(Error::Invalid("owned block must have DATA code"));
                }
                if last_owner == Some(owner_old) {
                    continue;
                }
                let deleted = match &deleted_id_set {
                    Some(set) => set.contains(&owner_old),
                    None => delta.deleted_ids.contains(&owner_old),
                };
                if deleted || (!new_ids.contains(&owner_old) && self.global_raw(owner_old).is_none())
                {
                    return Err(Error::Invalid("unknown DATA owner"));
                }
                last_owner = Some(owner_old);
            }
        }
        let mut resolved_changed_ids = Vec::with_capacity(delta.changed_ids.len());
        for (id_old, payload) in &delta.changed_ids {
            let b = self
                .global_raw(*id_old)
                .ok_or(Error::Invalid("missing edited ID block"))?;
            if b.len != payload.len() {
                return Err(Error::Invalid("edited ID block length mismatch"));
            }
            resolved_changed_ids.push(b.start);
        }
        let mut resolved_changed_data = Vec::with_capacity(delta.changed_data.len());
        for (owner_old, data_old, payload) in &delta.changed_data {
            let b = self
                .local_data_by_owner_raw(*owner_old, *data_old)
                .ok_or(Error::Invalid("missing edited DATA block"))?;
            if b.len != payload.len() {
                return Err(Error::Invalid("edited DATA block length mismatch"));
            }
            resolved_changed_data.push(b.start);
        }

        let mut resolved_shared_data = Vec::with_capacity(delta.shared_data.len());
        for (owner, old, payload) in &delta.shared_data {
            let block = self.local_data_by_owner_raw(*owner, *old)
                .ok_or(Error::Invalid("missing edited DATA block"))?;
            if block.len != payload.len() {
                return Err(Error::Invalid("shared replacement needs same-length DATA"));
            }
            resolved_shared_data.push(block.start);
        }

        let mut resolved_runs = Vec::with_capacity(delta.shared_data_runs.len());
        for run in &delta.shared_data_runs {
            let start = self.overlay_data_run(run.owner, run.first, run.sdna, run.rows, run.payload.len(), |_| true)
                .ok_or(Error::Invalid("missing shared DATA run"))?;
            resolved_runs.push(start);
        }

        let identity = |old| id_identity(self, old);
        let removed: Vec<_> = delta.deleted_ids.iter().filter_map(|&old| {
            Some((old, identity(old)?))
        }).collect();
        let changed: Vec<_> = delta.changed_ids.iter().filter_map(|(old, payload)| {
            if !id_identity_changed(self, *old, payload) {
                return None;
            }
            Some((*old, identity(*old)?))
        }).collect();
        let added: Vec<_> = delta.added.iter().filter_map(|spec| {
            (spec.owner.is_none() && is_tracked_id(spec.code, spec.old)).then_some(spec.old)
        }).collect();

        let mut removed_users: Vec<_> = removed.iter().filter_map(|(old, (code, _))| {
            if code != b"OB\0\0" {
                return None;
            }
            object_data_user(self.get(*old)?).map(|(key, _)| key)
        }).collect();
        let mut changed_users = Vec::new();
        let mut changed_scale = Vec::new();
        let mut changed_objects = Vec::new();
        for (old, payload) in &delta.changed_ids {
            if let Some(value) = self.get(*old).filter(|value| value.ty() == "Object") {
                if field_changed(value, "modifiers", payload) {
                    changed_objects.push(*old);
                }
                if field_changed(value, "data", payload) {
                    removed_users.extend(object_data_user(value).map(|(key, _)| key));
                    changed_users.push(*old);
                }
                if field_changed(value, "scale", payload) || field_changed(value, "size", payload) {
                    changed_scale.push(*old);
                }
            }
        }
        let removed_objects: Vec<_> = removed.iter()
            .filter_map(|(old, (code, _))| (code == b"OB\0\0").then_some(*old))
            .collect();
        let removed_scale: Vec<_> = removed.iter().filter_map(|(old, (code, _))| {
            (*code == *b"OB\0\0").then(|| self.global_raw(*old).map(|block| block.start)).flatten()
        }).collect();

        // Infallible mutation phase.
        let arrays = self.material_arrays_for_delta(&delta);
        self.update_authoring_identity(&delta);
        let ref_cx = ReferenceEdit { header: self.header, dna: &self.dna, layout: &self.layout, bytes: self.bytes.as_slice() };
        let revision = next_revision();
        self.edit_history.record(revision, &delta);
        let revisions = &mut self.id_revisions;
        for old in &delta.deleted_ids {
            revisions.remove(old);
        }
        for &(old, _) in &delta.deleted_data {
            revisions.insert(old, revision);
        }
        for (old, _) in &delta.changed_ids {
            revisions.insert(*old, revision);
        }
        for (old, _, _) in &delta.changed_data {
            revisions.insert(*old, revision);
        }
        for (old, _, _) in &delta.shared_data {
            revisions.insert(*old, revision);
        }
        if let Some(column) = &delta.base_flags {
            revisions.insert(column.owner, revision);
        }
        for run in &delta.shared_data_runs {
            revisions.insert(run.owner, revision);
        }
        let mut last_owner = None;
        for spec in &delta.added {
            let owner = spec.owner.unwrap_or(spec.old);
            if last_owner != Some(owner) {
                revisions.insert(owner, revision);
                last_owner = Some(owner);
            }
        }
        let has_structural = !delta.added.is_empty()
            || !delta.deleted_ids.is_empty()
            || !delta.deleted_data.is_empty();
        let ov_arc = self
            .overlay
            .get_or_insert_with(|| Arc::new(BlockOverlay::default()));
        let ov = Arc::make_mut(ov_arc);
        if has_structural {
            ov.structural = true;
        }
        if let Some(column) = delta.base_flags {
            // The constructor changed only a scalar in a Scene-owned record.
            // Publish before generic replacements so they still compare pointers
            // against the exact payload preceding each of those edits.
            for (row, (_, start)) in column.rows.into_iter().enumerate() {
                let offset = row * column.stride;
                let payload = column.payload.slice(offset..offset + column.stride).unwrap();
                if start & OVERLAY_START_BIT != 0 {
                    if let Some(Some(entry)) = ov.added.get_mut(start & !OVERLAY_START_BIT) {
                        entry.payload = payload;
                    }
                } else {
                    ov.base_overrides.insert(start, payload);
                }
            }
        }

        for id_old in delta.deleted_ids {
            if let Some(&slot) = ov.added_ids.get(&id_old) {
                self.references.remove_added(&ref_cx, ov, slot);
            }
            if let Some(slots) = ov.added_data_order.get(&id_old) {
                for &slot in slots {
                    self.references.remove_added(&ref_cx, ov, slot);
                }
            }
            if let Some(slot) = ov.added_ids.remove(&id_old) {
                if let Some(entry) = ov.added.get_mut(slot).and_then(Option::take) {
                    ov.live_added_count -= 1;
                    let code = id_code(entry.block.code);
                    if let Some(slots) = ov.added_ids_by_code.get_mut(&code) {
                        slots.remove(&slot);
                    }
                }
                if ov.added_id_order.back() == Some(&slot) {
                    ov.added_id_order.pop_back();
                }
            } else {
                let previous = ov.deleted_ids.insert(id_old);
                if let Some(&idx) = self.layout.index.get(&id_old) {
                    let block = &self.layout.blocks[idx];
                    if previous.is_none() {
                        let code = id_code(block.code);
                        let count = ov.deleted_ids_by_code.get(&code).copied().unwrap_or(0);
                        ov.deleted_ids_by_code.insert(code, count + 1);
                    }
                    ov.base_overrides.remove(&block.start);
                }
            }
            if let Some(dslots) = ov.added_data_order.remove(&id_old) {
                for &dslot in dslots.iter() {
                    if let Some(entry) = ov.added.get_mut(dslot).and_then(Option::take) {
                        ov.remove_data(id_old, entry.block.old, dslot);
                        ov.live_added_count -= 1;
                    }
                }
            }
        }

        for (owner_old, data_old) in delta.deleted_data {
            if let Some(entry) = ov.data_entry(owner_old, data_old) {
                let slot = entry.block.start & !OVERLAY_START_BIT;
                self.references.remove_added(&ref_cx, ov, slot);
                ov.remove_data(owner_old, data_old, slot);
                if ov.added.get_mut(slot).and_then(Option::take).is_some() {
                    ov.live_added_count -= 1;
                }
            } else {
                ov.deleted_data.insert((owner_old, data_old));
                if let Some(&id_idx) = self.layout.index.get(&owner_old)
                    && let Some(b) = self
                        .layout
                        .local_data(self.layout.blocks[id_idx].start, data_old)
                {
                    ov.base_overrides.remove(&b.start);
                }
            }
        }

        for (raw_start, (_, payload)) in resolved_changed_ids.into_iter().zip(delta.changed_ids) {
            let shared = BlockPayload::from(payload);
            self.references.replace(&ref_cx, ov, raw_start, &shared);
            if raw_start & OVERLAY_START_BIT != 0 {
                let slot = raw_start & !OVERLAY_START_BIT;
                if let Some(Some(entry)) = ov.added.get_mut(slot) {
                    entry.payload = shared;
                }
            } else {
                ov.base_overrides.insert(raw_start, shared);
            }
        }

        let data = resolved_changed_data.into_iter().zip(delta.changed_data)
            .map(|(start, (_, _, payload))| (start, BlockPayload::from(payload)))
            .chain(resolved_shared_data.into_iter().zip(delta.shared_data)
                .map(|(start, (_, _, payload))| (start, payload)));
        for (raw_start, payload) in data {
            self.references.replace(&ref_cx, ov, raw_start, &payload);
            if raw_start & OVERLAY_START_BIT != 0 {
                let slot = raw_start & !OVERLAY_START_BIT;
                if let Some(Some(entry)) = ov.added.get_mut(slot) {
                    entry.payload = payload;
                }
            } else {
                ov.base_overrides.insert(raw_start, payload);
            }
        }

        for (start, run) in resolved_runs.into_iter().zip(delta.shared_data_runs) {
            let end = start + run.rows;
            if self.references.records_pointers(&ref_cx, run.sdna) {
                for slot in start..end {
                    self.references.replace(&ref_cx, ov, OVERLAY_START_BIT | slot, &run.payload);
                }
            }
            let mut slot = start;
            let mut focus = ov.added.focus_mut();
            while slot < end {
                let (range, entries) = focus.chunk_at(slot);
                let next = end.min(range.end);
                for entry in entries[slot - range.start..next - range.start].iter_mut().flatten() {
                    entry.payload = run.payload.clone();
                }
                slot = next;
            }
        }

        let mut start = ov.added.len();
        let mut indexed_runs = Vec::new();
        for run in delta.added.chunk_by(|a, b| {
            a.owner.is_some() && a.owner == b.owner && a.old.checked_add(8) == Some(b.old)
        }) {
            let end = start + run.len();
            if let Some(owner) = run[0].owner {
                let first = run[0].old;
                let last = run[run.len() - 1].old;
                if run.len() >= 64 && first > ov.highest_added_data {
                    let slots = start..end;
                    ov.added_data_runs.insert(first, slots.clone());
                    indexed_runs.push(slots);
                }
                ov.highest_added_data = ov.highest_added_data.max(last);
                if let Some(order) = ov.added_data_order.get_mut(&owner) {
                    order.extend(start..end);
                } else {
                    ov.added_data_order.insert(owner, (start..end).collect());
                }
            }
            start = end;
        }
        let mut indexed_runs = indexed_runs.into_iter().peekable();
        for spec in delta.added {
            let slot = ov.added.len();
            if indexed_runs.peek().is_some_and(|run| run.end == slot) {
                indexed_runs.next();
            }
            let raw_start = OVERLAY_START_BIT | slot;
            let len = spec.payload.len();
            let block = Block {
                code: spec.code,
                old: spec.old,
                sdna: spec.sdna,
                count: spec.count,
                len,
                start: raw_start,
            };
            let (owner_old, is_data) = match spec.owner {
                Some(owner) => (owner, true),
                None => (spec.old, false),
            };
            ov.added.push_back(Some(AddedBlock {
                block,
                owner_old,
                payload: spec.payload,
            }));
            if is_data {
                if spec.old != 0 && !indexed_runs.peek().is_some_and(|run| run.contains(&slot)) {
                    ov.insert_data(owner_old, spec.old, slot);
                }
            } else {
                ov.added_id_order.push_back(slot);
                let code = id_code(spec.code);
                if let Some(slots) = ov.added_ids_by_code.get_mut(&code) {
                    slots.insert(slot);
                } else {
                    ov.added_ids_by_code.insert(code, std::iter::once(slot).collect());
                }
                if is_tracked_id(spec.code, spec.old) {
                    ov.added_ids.insert(spec.old, slot);
                }
            }
            ov.live_added_count += 1;
        }
        for slot in existing_slots..ov.added.len() {
            self.references.added(&ref_cx, ov, slot);
        }
        self.finish_material_arrays(arrays);

        if has_structural {
            self.materialized_layout = OnceLock::new();
            self.serialized_order = OnceLock::new();
        }
        self.materialized_bytes = OnceLock::new();
        let inserted = added.into_iter().filter_map(|old| Some((old, id_identity(self, old)?))).collect::<Vec<_>>();
        let renamed = changed.into_iter().filter_map(|(old, before)| {
            let after = id_identity(self, old)?;
            (before != after).then_some((old, before, after))
        }).collect::<Vec<_>>();
        let new_users: Vec<_> = changed_users.into_iter()
            .chain(inserted.iter().filter_map(|(old, (code, _))| (code == b"OB\0\0").then_some(*old)))
            .filter_map(|old| object_data_user(self.get(old)?))
            .collect();
        if !removed_users.is_empty() || !new_users.is_empty() {
            let inner = Arc::make_mut(&mut self.ids).inner.get_mut().unwrap_or_else(|e| e.into_inner());
            if let Some(users) = &mut inner.object_users {
                for key in removed_users {
                    users.remove(&key);
                }
                users.extend(new_users);
            }
        }
        if self.ids.inner.lock().unwrap_or_else(|e| e.into_inner()).modifier_objects.is_some() {
            let touched: Vec<_> = changed_objects.into_iter()
                .chain(inserted.iter().filter_map(|(old, (code, _))| (code == b"OB\0\0").then_some(*old)))
                .filter_map(|old| Some((old, self.get(old)?.ptr("modifiers.first") != 0)))
                .collect();
            if !touched.is_empty() || !removed_objects.is_empty() {
                let inner = Arc::make_mut(&mut self.ids).inner.get_mut().unwrap_or_else(|e| e.into_inner());
                if let Some(objects) = &mut inner.modifier_objects {
                    for old in removed_objects {
                        objects.remove(&old);
                    }
                    for (old, modified) in touched {
                        if modified {
                            objects.insert(old);
                        } else {
                            objects.remove(&old);
                        }
                    }
                }
            }
        }
        if !removed_scale.is_empty() || !changed_scale.is_empty()
            || inserted.iter().any(|(_, (code, _))| *code == *b"OB\0\0")
        {
            let ids = Arc::make_mut(&mut self.ids);
            let candidates = ids.inner.get_mut().unwrap_or_else(|e| e.into_inner())
                .scale_candidates.take();
            if let Some((threshold, mut candidates)) = candidates {
                for position in removed_scale {
                    candidates.remove(&position);
                }
                for owner in changed_scale.into_iter().chain(inserted.iter().filter_map(
                    |(old, (code, _))| (*code == *b"OB\0\0").then_some(*old),
                )) {
                    if let Some(value) = self.get(owner) {
                        let scale = crate::scene::object_scale(value);
                        if scale.iter().any(|axis| axis.abs() <= threshold) {
                            candidates.insert(value.raw_start(), owner);
                        } else {
                            candidates.remove(&value.raw_start());
                        }
                    }
                }
                self.ids.inner.lock().unwrap_or_else(|e| e.into_inner())
                    .scale_candidates = Some((threshold, candidates));
            }
        }
        if !inserted.is_empty() || !removed.is_empty() || !renamed.is_empty() {
            let names = Arc::make_mut(&mut self.names);
            let pair = |code: [u8; 4]| {
                let code = id_code(code);
                [code[0], code[1]]
            };
            for (old, (code, name)) in &removed {
                names.remove(pair(*code), name, *old);
            }
            for (old, (code, name)) in &inserted {
                names.add(pair(*code), name, *old);
            }
            for (old, (code, name), (new_code, new_name)) in &renamed {
                names.remove(pair(*code), name, *old);
                names.add(pair(*new_code), new_name, *old);
            }
        }
        Ok(())
    }

    /// Parse owned raw bytes of an edit, sharing the cached DNA, name index
    /// and ID index with the document it was edited from.
    pub fn from_edit_bytes(bytes: Vec<u8>, previous: &Blend<'_>) -> Result<Self> {
        let hint = previous.layout.blocks.len()
            + previous.overlay.as_ref().map_or(0, |ov| ov.live_added_count)
            + 8;
        Self::from_indexed(
            BlendBytes::Shared(bytes.into()),
            Some(Arc::clone(&previous.dna)),
            Some(Arc::clone(&previous.names)),
            Some(Arc::clone(&previous.ids)),
            true,
            hint,
        )
    }

    /// Rebuild a blend from an edit's already encoded block directory and byte
    /// stream, reusing the previous revision's maps instead of reparsing every
    /// block header. `old_to_new` maps previous block indices to the new list;
    /// `added` lists (block address, new index) for blocks the edit appended.
    pub fn from_edit_parts(
        previous: &Blend<'_>,
        bytes: Vec<u8>,
        blocks: Vec<Block>,
        owners: Vec<usize>,
        old_to_new: Vec<Option<usize>>,
        added: Vec<(u64, usize)>,
    ) -> Result<Self> {
        if previous.is_structural() || previous.layout.unique_data().repeated {
            return Self::from_indexed(
                BlendBytes::Shared(bytes.into()),
                Some(Arc::clone(&previous.dna)),
                Some(Arc::clone(&previous.names)),
                None,
                true,
                blocks.len() + 8,
            );
        }
        let mut index = previous.layout.index.clone();
        index.retain(|_, slot| {
            if let Some(new) = old_to_new.get(*slot).and_then(|value| *value) {
                *slot = new;
                true
            } else {
                false
            }
        });
        let mut data = previous.layout.unique_data().to_pairs();
        data.retain_mut(|(_, slot)| {
            if let Some(new) = old_to_new.get(*slot).and_then(|value| *value) {
                *slot = new;
                true
            } else {
                false
            }
        });
        for &(_old, new_index) in &added {
            let Some(block) = blocks.get(new_index) else {
                return Err(Error::Invalid("edit block index out of range"));
            };
            if block.code == *b"DATA" {
                if block.old != 0 {
                    data.push((block.old, new_index));
                }
            } else if is_tracked_id(block.code, block.old) {
                index.insert(block.old, new_index);
            }
        }
        // An added block replaces an older entry for its address.
        data.sort_by_key(|pair| pair.0);
        data.dedup_by(|next, kept| {
            let same = next.0 == kept.0;
            if same {
                kept.1 = next.1;
            }
            same
        });
        let mut max_old: u64 = 0;
        let owner_indices: Vec<_> = blocks.iter().enumerate()
            .filter_map(|(i, b)| {
                max_old = max_old.max(b.old);
                (b.code != *b"DATA").then_some(i)
            })
            .collect();
        let unique_data = DataIndex::from_sorted(data, false, blocks.len());
        Ok(Self {
            header: previous.header,
            bytes: BlendBytes::Shared(bytes.into()),
            overlay: None,
            base_revision: next_revision(),
            id_revisions: CowMap::default(),
            edit_history: EditHistory::default(),
            mesh_origins: CowMap::default(),
            default_materials: CowSet::default(),
            materialized_layout: OnceLock::new(),
            serialized_order: OnceLock::new(),
            materialized_bytes: OnceLock::new(),
            layout: Arc::new(BlockLayout {
                added_before: insertion_point(&blocks, &owner_indices),
                ids_by_code: OnceLock::new(),
                blocks,
                max_old,
                index,
                unique_data: OnceLock::from(unique_data),
                local_data: OnceLock::new(),
                ordered_data: FxHashMap::default(),
                owners,
                owner_indices,
                typed_objects: None,
                typed_sdna: None,
            }),
            dna: Arc::clone(&previous.dna),
            names: Arc::clone(&previous.names),
            ids: Arc::default(),
            references: References::default(),
            evaluation: previous.evaluation,
            root_bound: previous.root_bound.clone(),
            kept_meshes: Default::default(),
        })
    }

    fn index(bytes: Cow<'a, [u8]>, pre_dna: Option<Arc<Dna>>) -> Result<Self> {
        Self::from_indexed(BlendBytes::from_cow(bytes), pre_dna, None, None, false, 16)
    }

    #[allow(clippy::too_many_arguments)]
    fn from_indexed(
        backing: BlendBytes<'a>,
        pre_dna: Option<Arc<Dna>>,
        names: Option<Arc<NameIndex>>,
        ids: Option<Arc<IdIndex>>,
        trusted: bool,
        reserve_hint: usize,
    ) -> Result<Self> {
        Self::index_stream(backing, pre_dna, names, ids, trusted, reserve_hint, |_, _| {})
    }

    fn index_stream(
        backing: BlendBytes<'a>,
        mut pre_dna: Option<Arc<Dna>>,
        names: Option<Arc<NameIndex>>,
        ids: Option<Arc<IdIndex>>,
        trusted: bool,
        reserve_hint: usize,
        mut consumed: impl FnMut(usize, usize),
    ) -> Result<Self> {
        let bytes = backing.as_slice();
        let header = Header::parse(bytes)?;
        let mut offset = header.len_bytes();
        let mut blocks = Vec::with_capacity(reserve_hint);
        let mut dna: Option<Arc<Dna>> = None;
        let mut index = FxHashMap::default();
        let mut owners = Vec::new();
        let mut owner_indices = Vec::new();
        let mut typed_objects = 0;
        let mut max_old: u64 = 0;
        let mut ordered_data = FxHashMap::default();
        let (mut group_start, mut run_start, mut previous_old) = (0, 0, 0);
        let mut longest = 0..0;
        let mut released = 0;
        const SCAN_WINDOW: usize = 4 << 20;
        loop {
            if offset - released >= SCAN_WINDOW {
                let through = offset / SCAN_WINDOW * SCAN_WINDOW;
                consumed(released, through - released);
                released = through;
            }
            let Some(block) = Block::scan(bytes, offset) else {
                return Err(Block::scan_error(bytes, offset, header));
            };
            offset = block.start + block.len;
            if blocks.len() == 4096 {
                // Sample real block density without a second walk of the
                // mapped file. Packed payloads otherwise make byte size a
                // poor predictor of the number of header records.
                let estimate = bytes.len().div_ceil(offset.div_ceil(blocks.len() + 1));
                if estimate > blocks.capacity().saturating_mul(2) {
                    blocks.reserve_exact(estimate - blocks.len());
                }
            }
            max_old = max_old.max(block.old);
            if block.code == *b"DATA" {
                if owners.is_empty() {
                    return Err(Error::Invalid("orphan DATA block"));
                }
                if block.old <= previous_old {
                    let row = blocks.len();
                    if row - run_start > longest.len() {
                        longest = run_start..row;
                    }
                    run_start = row;
                }
                previous_old = block.old;
                blocks.push(block);
                continue;
            }
            let row = blocks.len();
            let data_len = row.saturating_sub(group_start);
            if data_len > SMALL_OWNER_DATA {
                if row - run_start > longest.len() {
                    longest = run_start..row;
                }
                if data_len - longest.len() <= data_len / 8 {
                    ordered_data.insert(group_start, longest);
                }
            }
            group_start = row + 1;
            run_start = group_start;
            previous_old = 0;
            longest = run_start..run_start;
            let last = block.code == *b"ENDB";
            if last && (block.len != 0 || offset != bytes.len()) {
                return Err(Error::Invalid("bad end block"));
            }
            if block.code == *b"DNA1" {
                if dna.is_some() {
                    return Err(Error::Invalid("duplicate DNA1"));
                }
                let payload = &bytes[block.start..offset];
                let loaded = match pre_dna.take() {
                    Some(cached) if trusted => cached,
                    Some(cached) => {
                        let same = match dna_payload_cached(&cached) {
                            Some(raw) => raw.as_ref() == payload,
                            None => cached
                                .encode()
                                .map(|encoded| encoded == payload)
                                .unwrap_or(false),
                        };
                        if same {
                            cached
                        } else {
                            parse_dna_cached(payload, header)?
                        }
                    }
                    None => parse_dna_cached(payload, header)?,
                };
                dna = Some(loaded);
            }
            // Blender uses separate libmap and datamap namespaces. The
            // stack address of REND can even be identical to GLOB.
            owners.push(block.start);
            owner_indices.push(blocks.len());
            if is_tracked_id(block.code, block.old)
                && index.insert(block.old, blocks.len()).is_some()
            {
                return Err(Error::Invalid("duplicate ID address"));
            }
            typed_objects += usize::from(block.code == *b"OB\0\0" && block.old != 0 && block.sdna != 0);
            blocks.push(block);
            if last {
                break;
            }
        }
        let dna = dna.ok_or(Error::Invalid("missing DNA1"))?;
        let sizes = if trusted {
            Vec::new()
        } else {
            dna.structures().iter().map(|st| st.size).collect::<Vec<_>>()
        };
        let mut typed_sdna = vec![false; sizes.len()];
        let mut validate_size = |b: &Block| -> Result<()> {
            if !trusted && b.sdna != 0 {
                let &size = sizes.get(b.sdna).ok_or(Error::Invalid("bad SDNA index"))?;
                if size == 0 || b.count == 0 || size.checked_mul(b.count) != Some(b.len) {
                    return Err(Error::Invalid("inconsistent typed block size"));
                }
                typed_sdna[b.sdna] = true;
            }
            Ok(())
        };
        // DATA addresses only have to be distinct inside one owner. Keep
        // validation in file order, without sorting unrelated groups.
        let mut seen = FxHashSet::default();
        let mut small = [0; SMALL_OWNER_DATA];
        let ends = owner_indices.iter().copied().skip(1).chain(std::iter::once(blocks.len()));
        for (&owner, end) in owner_indices.iter().zip(ends) {
            validate_size(&blocks[owner])?;
            let data = &blocks[owner + 1..end];
            if data.len() <= small.len() {
                let mut used = 0;
                for b in data {
                    if b.old != 0 {
                        if small[..used].contains(&b.old) {
                            return Err(Error::Invalid("duplicate DATA address within ID"));
                        }
                        small[used] = b.old;
                        used += 1;
                    }
                    validate_size(b)?;
                }
            } else if let Some(run) = ordered_data.get(&(owner + 1)) {
                // A dominant monotone span (usually a bulk array) proves its
                // own uniqueness. Only addresses outside it need checking.
                let mut duplicate = end;
                if run.len() != data.len() {
                    seen.clear();
                    let ordered = &blocks[run.clone()];
                    for row in (owner + 1..run.start).chain(run.end..end) {
                        let old = blocks[row].old;
                        if old == 0 { continue; }
                        if !seen.insert(old) {
                            duplicate = duplicate.min(row);
                        }
                        if let Ok(found) = ordered.binary_search_by_key(&old, |block| block.old) {
                            duplicate = duplicate.min(row.max(run.start + found));
                        }
                    }
                }
                blocks[owner + 1..duplicate].iter().try_for_each(&mut validate_size)?;
                if duplicate != end {
                    return Err(Error::Invalid("duplicate DATA address within ID"));
                }
            } else {
                seen.clear();
                for b in data {
                    if b.old != 0 && !seen.insert(b.old) {
                        return Err(Error::Invalid("duplicate DATA address within ID"));
                    }
                    validate_size(b)?;
                }
            }
        }
        Ok(Self {
            header,
            bytes: backing,
            overlay: None,
            base_revision: next_revision(),
            id_revisions: CowMap::default(),
            edit_history: EditHistory::default(),
            mesh_origins: CowMap::default(),
            default_materials: CowSet::default(),
            materialized_layout: OnceLock::new(),
            serialized_order: OnceLock::new(),
            materialized_bytes: OnceLock::new(),
            layout: Arc::new(BlockLayout {
                added_before: insertion_point(&blocks, &owner_indices),
                ids_by_code: OnceLock::new(),
                blocks,
                max_old,
                index,
                unique_data: OnceLock::new(),
                local_data: OnceLock::new(),
                ordered_data,
                owners,
                owner_indices,
                typed_objects: (!trusted).then_some(typed_objects),
                typed_sdna: (!trusted).then_some(typed_sdna),
            }),
            dna,
            names: names.unwrap_or_default(),
            ids: ids.unwrap_or_default(),
            references: References::default(),
            evaluation: crate::scene::InstanceMode::Render,
            root_bound: None,
            kept_meshes: Default::default(),
        })
    }

    #[inline]
    fn is_structural(&self) -> bool {
        self.overlay.as_ref().is_some_and(|ov| ov.structural)
    }

    /// Traverse file-order owners and their DATA without computing serialized
    /// offsets. Each iterator yields the owner first, then its DATA. It is
    /// lazy, so a cached owner need not read any of those payloads.
    /// Returns the number of live blocks, including the owners themselves.
    pub fn visit_file_owners<'b>(
        &'b self,
        mut visit: impl FnMut(BlockMeta, &mut dyn Iterator<Item = (BlockMeta, &'b [u8])>),
    ) -> usize {
        // A zero-address DATA block survives deletion of its base owner and
        // then belongs to the preceding group in the serialized stream.
        if let Some(ov) = self.overlay.as_ref().filter(|ov| ov.structural)
            && (ov.deleted_ids.iter().any(|old| {
                let Some(&index) = self.layout.index.get(old) else { return false; };
                self.layout.blocks[index + 1..].iter().take_while(|b| b.code == *b"DATA")
                    .any(|b| b.old == 0)
            }) || ov.added_id_order.iter().any(|&slot| {
                ov.added[slot].as_ref().is_some_and(|entry| entry.block.code == *b"DATA")
            }))
        {
            let layout = self.materialize_layout();
            let blocks = &layout.layout.blocks;
            for group in blocks.chunk_by(|_, next| next.code == *b"DATA") {
                let mut iter = group.iter().map(|b| (BlockMeta::from(b), self.payload(b)));
                visit(BlockMeta::from(&group[0]), &mut iter);
            }
            return blocks.len();
        }
        let mut count = 0;
        self.visit_owner_groups(|owner, base, overlay, added| {
            let deleted = |b: &&Block| {
                b.old != 0 && overlay.is_some_and(|ov| ov.deleted_data.contains(&(owner.old, b.old)))
            };
            let added_blocks = || added.into_iter().flat_map(Vector::iter).filter_map(|&slot| {
                Some(&overlay?.added.get(slot)?.as_ref()?.block)
            });
            count += 1 + if overlay.is_none_or(|ov| ov.deleted_data.is_empty()) {
                base.len()
            } else {
                base.iter().filter(|b| !deleted(b)).count()
            } + added_blocks().count();
            let mut blocks = std::iter::once(owner)
                .chain(base.iter().filter(|b| !deleted(b)))
                .chain(added_blocks())
                .map(|b| (BlockMeta::from(b), self.payload_raw(b)));
            visit(BlockMeta::from(owner), &mut blocks);
        });
        count
    }

    /// Process immutable owner groups in parallel without materializing
    /// block metadata or payload slices. Structural overlays use the ordered
    /// visitor instead, which knows how to reassign surviving zero DATA.
    pub fn par_filter_map_file_owners<'b, T: Send>(
        &'b self,
        visit: impl Fn(BlockMeta, &mut dyn Iterator<Item = (BlockMeta, &'b [u8])>) -> Option<T> + Sync,
    ) -> Option<Vec<T>> {
        if self.is_structural() {
            return None;
        }
        let owners = &self.layout.owner_indices;
        let blocks = &self.layout.blocks;
        Some(owners.par_iter().enumerate().with_min_len(128).filter_map(|(i, &start)| {
            let end = owners.get(i + 1).copied().unwrap_or(blocks.len());
            let mut group = blocks[start..end].iter().map(|b| (BlockMeta::from(b), self.payload_raw(b)));
            visit(BlockMeta::from(&blocks[start]), &mut group)
        }).collect())
    }

    fn visit_owner_groups<'b>(
        &'b self,
        mut visit: impl FnMut(&'b Block, &'b [Block], Option<&'b BlockOverlay>, Option<&'b Vector<usize>>),
    ) {
        let ov = self.overlay.as_deref().filter(|ov| ov.structural);
        let owners = &self.layout.owner_indices;
        let blocks = &self.layout.blocks;
        let mut ids_emitted = false;
        for (i, &index) in owners.iter().enumerate() {
            let owner = &blocks[index];
            let end = owners.get(i + 1).copied().unwrap_or(blocks.len());
            if let Some(ov) = ov {
                if !ids_emitted && matches!(&owner.code, b"DNA1" | b"ENDB") {
                    ids_emitted = true;
                    for &slot in &ov.added_id_order {
                        if let Some(entry) = &ov.added[slot] {
                            let block = &entry.block;
                            let added = ov.added_data_order.get(&block.old);
                            visit(block, &[], Some(ov), added);
                        }
                    }
                }
                if is_tracked_id(owner.code, owner.old) {
                    if ov.deleted_ids.contains(&owner.old) {
                        continue;
                    }
                    let added = ov.added_data_order.get(&owner.old);
                    visit(owner, &blocks[index + 1..end], Some(ov), added);
                    continue;
                }
            }
            visit(owner, &blocks[index + 1..end], None, None);
        }
    }

    fn materialize_layout(&self) -> &MaterializedLayout {
        self.materialized_layout.get_or_init(|| {
            let ov = self
                .overlay
                .as_deref()
                .expect("materialize_layout requires an overlay");
            let h = self.header;
            let head_size = h.block_size();
            let cap = self.layout.blocks.len() + ov.live_added_count;
            let mut blocks = Vec::with_capacity(cap);
            let mut raw_starts = Vec::with_capacity(cap);
            let mut raw_to_real = HashMap::with_capacity(cap);
            let mut index = FxHashMap::with_capacity_and_hasher(
                self.layout.index.len() + ov.added_ids.len(), Default::default(),
            );
            let mut owners = Vec::with_capacity(self.layout.owners.len() + ov.added_ids.len());
            let mut owner_indices = Vec::with_capacity(self.layout.owners.len() + ov.added_ids.len());
            let mut cursor = h.len_bytes();
            let mut max_old: u64 = 0;

            let mut push_block = |src: Block, raw_start: usize| {
                max_old = max_old.max(src.old);
                let start = cursor + head_size;
                cursor = start + src.len;
                let idx = blocks.len();
                if src.code != *b"DATA" {
                    owners.push(start);
                    owner_indices.push(idx);
                    if is_tracked_id(src.code, src.old) {
                        index.insert(src.old, idx);
                    }
                }
                blocks.push(Block { start, ..src });
                raw_starts.push(raw_start);
                raw_to_real.insert(raw_start, start);
            };

            let Ok(()) = self.for_each_live_block::<std::convert::Infallible>(|block, raw_start| {
                push_block(block, raw_start);
                Ok(())
            });

            Arc::new(MaterializedLayout {
                layout: Arc::new(BlockLayout {
                    added_before: insertion_point(&blocks, &owner_indices),
                    ids_by_code: OnceLock::new(),
                    blocks,
                    max_old,
                    index,
                    unique_data: OnceLock::new(),
                    local_data: OnceLock::new(),
                    ordered_data: FxHashMap::default(),
                    owners,
                    owner_indices,
                    typed_objects: None,
                    typed_sdna: None,
                }),
                raw_starts,
                raw_to_real,
            })
        })
    }

    /// Traverse raw block headers in serialized order without materializing offsets.
    fn live_blocks(&self) -> impl Iterator<Item = &Block> {
        let blocks = &self.layout.blocks;
        let owners = &self.layout.owner_indices;
        let ov = self.overlay.as_deref().filter(|ov| ov.structural);
        let prefix = &blocks[..owners.first().copied().unwrap_or(blocks.len())];
        prefix.iter().chain(owners.iter().enumerate().flat_map(move |(i, &index)| {
            let owner = &blocks[index];
            let next = owners.get(i + 1).copied();
            let tracked = is_tracked_id(owner.code, owner.old);
            let live = !tracked || !ov.is_some_and(|ov| ov.deleted_ids.contains(&owner.old));
            let inserted = ov.filter(|_| owner.start == self.layout.added_before)
                .into_iter().flat_map(|ov| ov.added_id_order.iter().filter_map(|&slot| ov.added[slot].as_ref())
                    .flat_map(move |entry| {
                        std::iter::once(&entry.block).chain(ov.data_blocks(entry.block.old))
                    }));
            let base = blocks[index..next.unwrap_or(blocks.len())].iter().filter(move |block| {
                if !tracked || !is_tracked_id(block.code, block.old) {
                    return true;
                }
                live && (block.code != *b"DATA" || !ov.is_some_and(|ov| {
                    ov.deleted_data.contains(&(owner.old, block.old))
                }))
            });
            let tail = ov.filter(|_| tracked && live && next.is_some()).into_iter()
                .flat_map(move |ov| ov.data_blocks(owner.old));
            inserted.chain(base).chain(tail)
        }))
    }

    fn for_each_live_block<E>(
        &self, mut visit: impl FnMut(Block, usize) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        for block in self.live_blocks() {
            visit(*block, block.start)?;
        }
        Ok(())
    }

    fn flatten_in_place(&mut self) {
        let Some(ov) = self.overlay.as_ref() else {
            return;
        };
        if ov.structural {
            let bytes = if let Some(bytes) = self.materialized_bytes.take() {
                bytes
            } else {
                let mut out = Vec::with_capacity(self.serialized_len());
                self.write_to(&mut out)
                    .expect("validated overlay block serialization");
                out
            };
            let _ = self.materialize_layout();
            let ml = self
                .materialized_layout
                .take()
                .expect("as_bytes populated materialized_layout");
            self.bytes = BlendBytes::Shared(bytes.into());
            self.layout = Arc::clone(&ml.layout);
            self.overlay = None;
            self.serialized_order = OnceLock::new();
            self.ids = Arc::default();
            self.references = References::default();
            return;
        }
        let ov_arc = self.overlay.take().unwrap();
        if !ov_arc.base_overrides.is_empty() {
            self.references = References::default();
            let buf = self.bytes.make_mut();
            for (&start, data) in &ov_arc.base_overrides {
                if let Some(dst) = buf.get_mut(start..start + data.len()) {
                    dst.copy_from_slice(data);
                }
            }
        }
        self.materialized_layout = OnceLock::new();
        self.serialized_order = OnceLock::new();
        self.materialized_bytes = OnceLock::new();
    }

    /// Select the dependency graph for consumers evaluating this document.
    /// Authored records and the byte-preserving writer are mode independent.
    pub fn with_evaluation(mut self, mode: crate::scene::InstanceMode) -> Self {
        self.evaluation = mode;
        self
    }

    pub fn evaluation(&self) -> crate::scene::InstanceMode {
        self.evaluation
    }

    /// Canonical directory confining relative paths that traverse `..`.
    /// Linked documents inherit the root document's directory.
    pub fn root_bound(&self) -> Option<&std::path::Path> {
        self.root_bound.as_deref()
    }

    pub fn with_root_bound(mut self, root: Option<PathBuf>) -> Self {
        self.root_bound = root;
        self
    }

    pub fn header(&self) -> Header {
        self.header
    }
    pub fn dna(&self) -> &Dna {
        &self.dna
    }
    pub fn dna_arc(&self) -> Arc<Dna> {
        Arc::clone(&self.dna)
    }
    /// Whether `name` is already used by any datablock of `code` (O(1) via the shared name index).
    pub fn has_id_name(&self, code: &str, name: &str) -> bool {
        self.names.contains(self, code, name)
    }
    /// First free datablock name for `code`, from the shared name index.
    pub fn unique_name(&self, code: &str, name: &str, max: usize) -> Option<String> {
        self.names.unique_name(self, code, name, max)
    }
    /// First free local datablock name, treating the ID being renamed as free.
    pub fn unique_rename(&self, code: &str, name: &str, max: usize, old: &str) -> Option<String> {
        self.names.unique_name_except(self, code, name, max, Some(old))
    }
    pub fn reset_indexes(&self) {
        self.names.reset();
        self.ids.reset();
    }
    pub fn blocks(&self) -> &[Block] {
        if self.is_structural() {
            return self.serialized_order().0;
        }
        &self.layout.blocks
    }

    /// Upper bound on serialized owner groups, excluding owned DATA.
    pub fn owner_count_hint(&self) -> usize {
        self.layout.owner_indices.len()
            + self.overlay.as_ref().map_or(0, |overlay| overlay.added_id_order.len())
    }

    /// Highest serialized old address, including non-ID records such as REND.
    pub fn max_block_address(&self) -> u64 {
        if !self.is_structural() {
            self.layout.max_old
        } else if let Some(ml) = self.materialized_layout.get() {
            ml.layout.max_old
        } else {
            self.blocks().iter().map(|block| block.old).max().unwrap_or(0)
        }
    }

    /// `blocks` and their raw starts for a structurally edited file.
    fn serialized_order(&self) -> (&[Block], &[usize]) {
        if let Some(ml) = self.materialized_layout.get() {
            return (&ml.layout.blocks, &ml.raw_starts);
        }
        let order = self.serialized_order.get_or_init(|| {
            let ov = self.overlay.as_deref().expect("structural overlay");
            let head_size = self.header.block_size();
            let cap = self.layout.blocks.len() + ov.live_added_count;
            let mut blocks = Vec::with_capacity(cap);
            let mut raw_starts = Vec::with_capacity(cap);
            let mut cursor = self.header.len_bytes();
            let Ok(()) = self.for_each_live_block::<std::convert::Infallible>(|block, raw_start| {
                let start = cursor + head_size;
                cursor = start + block.len;
                blocks.push(Block { start, ..block });
                raw_starts.push(raw_start);
                Ok(())
            });
            Arc::new(SerializedOrder { blocks, raw_starts })
        });
        (&order.blocks, &order.raw_starts)
    }

    pub(crate) fn real_start(&self, raw_start: usize) -> usize {
        if !self.is_structural() {
            return raw_start;
        }
        self.materialize_layout()
            .raw_to_real
            .get(&raw_start)
            .copied()
            .unwrap_or(raw_start)
    }

    pub(crate) fn raw_start_of_real(&self, real_start: usize) -> Option<usize> {
        if !self.is_structural() {
            return Some(real_start);
        }
        let (blocks, raw_starts) = self.serialized_order();
        let idx = blocks.binary_search_by_key(&real_start, |b| b.start).ok()?;
        Some(raw_starts[idx])
    }

    /// FileGlobal is metadata, not an ID, and need not have a serialized address.
    pub(crate) fn replace_file_global(&mut self, payload: Vec<u8>) -> Result<()> {
        let block = self.live_blocks().find(|b| b.code == *b"GLOB")
            .ok_or(Error::Invalid("missing FileGlobal"))?;
        if payload.len() != block.len {
            return Err(Error::Invalid("invalid FileGlobal payload length"));
        }
        let start = block.start;
        let payload = BlockPayload::from(payload);
        let ref_cx = ReferenceEdit { header: self.header, dna: &self.dna, layout: &self.layout, bytes: self.bytes.as_slice() };
        let overlay = self.overlay.get_or_insert_with(|| Arc::new(BlockOverlay::default()));
        let overlay = Arc::make_mut(overlay);
        self.references.replace(&ref_cx, overlay, start, &payload);
        if start & OVERLAY_START_BIT != 0 {
            overlay.added[start & !OVERLAY_START_BIT].as_mut().expect("live FileGlobal").payload = payload;
        } else {
            overlay.base_overrides.insert(start, payload);
        }
        self.edit_history.reset(next_revision());
        self.materialized_bytes = OnceLock::new();
        Ok(())
    }

    pub(crate) fn global_raw(&self, old: u64) -> Option<&Block> {
        if let Some(ov) = &self.overlay {
            if let Some(entry) = ov.id_entry(old) {
                return Some(&entry.block);
            }
            if ov.deleted_ids.contains(&old) {
                return None;
            }
        }
        self.layout.blocks.get(*self.layout.index.get(&old)?)
    }

    fn local_data_by_owner_raw(&self, owner_old: u64, old: u64) -> Option<&Block> {
        let owner_block = self.global_raw(owner_old)?;
        self.local_data_raw(owner_block.start, old)
    }

    pub(crate) fn local_data_raw(&self, from_raw: usize, old: u64) -> Option<&Block> {
        let Some(ov) = self.overlay.as_deref().filter(|ov| ov.structural) else {
            return self.layout.local_data(from_raw, old);
        };
        if from_raw & OVERLAY_START_BIT != 0 {
            let slot = from_raw & !OVERLAY_START_BIT;
            let owner = ov.added.get(slot)?.as_ref()?.owner_old;
            if ov.added_ids.contains_key(&owner) {
                return ov.data_entry(owner, old).map(|entry| &entry.block);
            }
            if ov.deleted_ids.contains(&owner) {
                return None;
            }
            if let Some(entry) = ov.data_entry(owner, old) {
                return Some(&entry.block);
            }
            if ov.deleted_data.contains(&(owner, old)) {
                return None;
            }
            let base = self.layout.blocks.get(*self.layout.index.get(&owner)?)?;
            return self.layout.local_data(base.start, old);
        }
        let pos = self.layout.owner_pos(from_raw)?;
        let owner = self.layout.blocks[self.layout.owner_indices[pos]].old;
        if ov.deleted_ids.contains(&owner) {
            return None;
        }
        if let Some(entry) = ov.data_entry(owner, old) {
            return Some(&entry.block);
        }
        if ov.deleted_data.contains(&(owner, old)) {
            return None;
        }
        self.layout.local_data_in_owner(pos, old)
    }

    pub(crate) fn local_data_real(&self, from_raw: usize, old: u64) -> Option<&Block> {
        if !self.is_structural() {
            return self.layout.local_data(from_raw, old);
        }
        let raw = self.local_data_raw(from_raw, old)?;
        let ml = self.materialize_layout();
        let &real_start = ml.raw_to_real.get(&raw.start)?;
        let idx = ml
            .layout
            .blocks
            .binary_search_by_key(&real_start, |b| b.start)
            .ok()?;
        ml.layout.blocks.get(idx)
    }

    fn base_unique_data_live(&self, old: u64) -> Option<&Block> {
        if old > self.layout.max_old {
            return None;
        }
        let i = self.layout.unique_data().get(old)?;
        let b = self.layout.blocks.get(i)?;
        if let Some(ov) = self.overlay.as_deref().filter(|ov| ov.structural)
            && let Some(owner_old) = self.layout.owner_old(b.start)
            && (ov.deleted_ids.contains(&owner_old) || ov.deleted_data.contains(&(owner_old, old)))
        {
            return None;
        }
        Some(b)
    }

    fn unique_data_raw(&self, old: u64) -> Option<&Block> {
        if old == 0 { return None; }
        if let Some(ov) = self.overlay.as_deref().filter(|ov| ov.structural)
            && let Some(slot) = ov.data_slot(old)
        {
            if slot == SCOPED_DATA {
                return None;
            }
            if let Some(Some(added)) = ov.added.get(slot) {
                return self.base_unique_data_live(old).is_none().then_some(&added.block);
            }
        }
        self.base_unique_data_live(old)
    }

    pub(crate) fn block_raw(&self, old: u64) -> Option<&Block> {
        self.global_raw(old).or_else(|| self.unique_data_raw(old))
    }

    pub(crate) fn resolve_raw(&self, from_raw: usize, old: u64) -> Option<&Block> {
        self.local_data_raw(from_raw, old)
            .or_else(|| self.global_raw(old))
            .or_else(|| self.globmap_raw(old))
    }

    pub(crate) fn globmap_raw(&self, old: u64) -> Option<&Block> {
        let b = self.unique_data_raw(old)?;
        // These DATA types are also published in Blender's globmap.
        matches!(
            self.dna.structure(b.sdna)?.name.as_str(),
            "ViewLayer" | "WorkSpaceInstanceHook" | "WorkSpaceLayout"
        ).then_some(b)
    }

    pub(crate) fn payload_by_raw_start(&self, raw_start: usize, len: usize) -> &[u8] {
        if raw_start & OVERLAY_START_BIT != 0 {
            let slot = raw_start & !OVERLAY_START_BIT;
            return self
                .overlay
                .as_ref()
                .and_then(|ov| ov.added.get(slot))
                .and_then(|entry| entry.as_ref())
                .map_or(&[], |entry| &*entry.payload);
        }
        if let Some(ov) = &self.overlay
            && let Some(data) = ov.base_overrides.get(&raw_start)
            && data.len() == len
        {
            return data;
        }
        self.bytes
            .as_slice()
            .get(raw_start..raw_start.saturating_add(len))
            .unwrap_or_default()
    }

    pub(crate) fn payload_raw(&self, block: &Block) -> &[u8] {
        self.payload_by_raw_start(block.start, block.len)
    }

    /// O(1) metadata lookup (global IDs first, then unique DATA) without
    /// materializing serialized file offsets.
    pub fn block_meta(&self, old: u64) -> Option<BlockMeta> {
        self.block_raw(old).map(BlockMeta::from)
    }

    /// O(1) metadata lookup for a tracked top-level ID block without
    /// materializing serialized file offsets.
    pub fn id_block_meta(&self, old: u64) -> Option<BlockMeta> {
        self.global_raw(old).map(BlockMeta::from)
    }

    /// Relative serialized order of a top-level ID without rebuilding the block
    /// directory. The second component distinguishes IDs at the append point.
    pub fn id_order_key(&self, old: u64) -> Option<(usize, usize)> {
        let block = self.global_raw(old)?;
        Some(if block.start & OVERLAY_START_BIT == 0 {
            (block.start, 0)
        } else {
            (self.layout.added_before - 1, (block.start & !OVERLAY_START_BIT) + 1)
        })
    }

    /// Whether this ID is present only in the edit overlay.
    pub fn id_is_added(&self, old: u64) -> bool {
        self.overlay.as_ref().is_some_and(|ov| ov.added_ids.contains_key(&old))
    }

    /// O(1) payload lookup for a tracked top-level ID block.
    pub fn id_payload(&self, old: u64) -> Option<&[u8]> {
        Some(self.payload_raw(self.global_raw(old)?))
    }

    /// Revision of the ID's payload and all of its owned DATA blocks. Scoped
    /// to the specified ID, it is preserved by snapshots and unaffected by
    /// edits to other IDs. A different revision does not imply different
    /// bytes, but the same ID and revision always imply the same content.
    /// Referenced IDs have independent revisions.
    pub fn id_revision(&self, old: u64) -> Option<u64> {
        self.global_raw(old)?;
        Some(self.id_revisions.get(&old).copied().unwrap_or(self.base_revision))
    }

    /// O(1) metadata lookup for a DATA block owned by `owner` without
    /// materializing serialized file offsets.
    pub fn local_block_meta(&self, owner: u64, old: u64) -> Option<BlockMeta> {
        self.local_data_by_owner_raw(owner, old)
            .map(BlockMeta::from)
    }

    fn overlay_data_run(
        &self, owner: u64, first: u64, sdna: usize, rows: usize, len: usize,
        mut matches: impl FnMut(&[u8]) -> bool,
    ) -> Option<usize> {
        let overlay = self.overlay.as_deref()?;
        let start = overlay.data_entry(owner, first)?.block.start & !OVERLAY_START_BIT;
        let end = start.checked_add(rows)?;
        if rows == 0 || end > overlay.added.len() {
            return None;
        }
        let mut focus = overlay.added.focus();
        let mut slot = start;
        while slot < end {
            let (range, entries) = focus.chunk_at(slot);
            let next = end.min(range.end);
            for (i, entry) in entries[slot - range.start..next - range.start].iter().enumerate() {
                let entry = entry.as_ref()?;
                let old = first.checked_add((slot - start + i) as u64 * 8)?;
                if entry.owner_old != owner || entry.block.old != old || entry.block.sdna != sdna
                    || entry.block.len != len || entry.block.code != *b"DATA" || !matches(&entry.payload)
                {
                    return None;
                }
            }
            slot = next;
        }
        Some(start)
    }

    /// Test a contiguous editor-owned run in arena order without looking up each address.
    pub fn shared_data_run_matches(
        &self, owner: u64, first: u64, sdna: usize, rows: usize, len: usize,
        matches: impl FnMut(&[u8]) -> bool,
    ) -> bool {
        self.overlay_data_run(owner, first, sdna, rows, len, matches).is_some()
    }

    /// O(1) payload lookup for a DATA block owned by `owner`.
    pub fn local_payload(&self, owner: u64, old: u64) -> Option<&[u8]> {
        Some(self.payload_raw(self.local_data_by_owner_raw(owner, old)?))
    }

    /// Visit a single owner's DATA in serialized order without building a
    /// file-wide layout. Raw blocks (including address zero) are preserved.
    pub fn owned_data(&self, owner: u64) -> impl Iterator<Item = (BlockMeta, &[u8])> {
        self.owned_data_blocks(owner).map(|block| (BlockMeta::from(block), self.payload_raw(block)))
    }

    /// Visit an owner's DATA bytes without flattening shared or patched blocks.
    pub fn owned_data_chunks(&self, owner: u64) -> impl Iterator<Item = &[u8]> {
        self.owned_data_blocks(owner).flat_map(|block| {
            let shared = self.overlay_payload(block.start);
            shared.into_iter().flat_map(BlockPayload::chunks)
                .chain(shared.is_none().then(|| self.payload_raw(block)))
        })
    }

    fn owned_data_blocks(&self, owner: u64) -> impl Iterator<Item = &Block> {
        let ov = self.overlay.as_deref().filter(|ov| ov.structural);
        // A materialized library ID replaces its placeholder at the same address.
        // The deletion hides only the base block, not the replacement or its DATA.
        let base = self.layout.index.get(&owner)
            .filter(|_| !ov.is_some_and(|ov| ov.deleted_ids.contains(&owner) || ov.added_ids.contains_key(&owner)))
            .map_or(&[][..], |&index| &self.layout.blocks[index + 1..]);
        let base = base.iter().take_while(|b| b.code == *b"DATA").filter(move |b| {
            !ov.is_some_and(|ov| ov.deleted_data.contains(&(owner, b.old)))
        });
        base.chain(ov.into_iter().flat_map(move |ov| ov.data_blocks(owner)))
    }

    /// Address and revision of the original mesh arrays retained by this copy.
    pub fn mesh_origin(&self, old: u64) -> Option<(u64, u64)> {
        self.mesh_origins.get(&old).copied()
    }

    /// The core authored this exact default tree and its shader fields are unchanged.
    pub fn is_default_material(&self, old: u64) -> bool {
        self.default_materials.contains(&old)
    }

    fn update_authoring_identity(&mut self, delta: &BlockDelta) {
        let mut invalidate = |old| {
            self.mesh_origins.remove(&old);
            self.default_materials.remove(&old);
        };
        for &old in &delta.deleted_ids {
            invalidate(old);
        }
        for &(old, _) in &delta.deleted_data {
            invalidate(old);
        }
        for (old, _, _) in &delta.changed_data {
            invalidate(*old);
        }
        for (old, _, _) in &delta.shared_data {
            invalidate(*old);
        }
        for run in &delta.shared_data_runs {
            invalidate(run.owner);
        }
        for spec in &delta.added {
            if let Some(owner) = spec.owner {
                invalidate(owner);
            }
        }
        for (old, bytes) in &delta.changed_ids {
            if !self.mesh_origins.contains_key(old) && !self.default_materials.contains(old) {
                continue;
            }
            // The ID header contains identity, links, user counts and ID properties.
            // Material ID properties can affect graph resolution, so preserve
            // the tag only across a user-count change.
            let unchanged = self.get(*old).and_then(|v| {
                let header = if self.default_materials.contains(old) { v.field("id.us")? } else { v.field("id")? };
                let i = header.offset() - v.offset();
                let end = i + header.bytes().len();
                let original = v.bytes();
                Some(bytes.get(..i) == original.get(..i) && bytes.get(end..) == original.get(end..))
            }).unwrap_or(false);
            if !unchanged {
                self.mesh_origins.remove(old);
                self.default_materials.remove(old);
            }
        }
        for &(copy, source) in &delta.mesh_copies {
            let origin = self.mesh_origins.get(&source).copied().or_else(|| {
                Some((source, self.id_revision(source)?))
            });
            if let Some(origin) = origin {
                self.mesh_origins.insert(source, origin);
                self.mesh_origins.insert(copy, origin);
            }
        }
        self.default_materials.extend(delta.default_materials.iter().copied());
    }

    fn overlay_payload(&self, start: usize) -> Option<&BlockPayload> {
        let overlay = self.overlay.as_ref()?;
        if start & OVERLAY_START_BIT != 0 {
            Some(&overlay.added.get(start & !OVERLAY_START_BIT)?.as_ref()?.payload)
        } else {
            overlay.base_overrides.get(&start)
        }
    }

    fn shared_raw_payload(&self, start: usize, len: usize) -> BlockPayload {
        self.overlay_payload(start).cloned().unwrap_or_else(|| match &self.bytes {
            BlendBytes::Shared(bytes) => BlockPayload {
                bytes: Some(bytes.clone()),
                range: start..start + len,
                pages: None,
            },
            BlendBytes::Borrowed(_) => self.payload_by_raw_start(start, len).to_vec().into(),
        })
    }

    pub(crate) fn shared_payload_at(&self, index: usize) -> Option<BlockPayload> {
        let (start, len) = if self.is_structural() {
            let (blocks, raw_starts) = self.serialized_order();
            (*raw_starts.get(index)?, blocks.get(index)?.len)
        } else {
            let block = self.layout.blocks.get(index)?;
            (block.start, block.len)
        };
        Some(self.shared_raw_payload(start, len))
    }

    /// Share one scoped block, including any unflattened replacement pages.
    pub fn shared_local_payload(&self, owner: u64, old: u64) -> Option<BlockPayload> {
        let block = self.local_data_by_owner_raw(owner, old)?;
        Some(self.shared_raw_payload(block.start, block.len))
    }

    /// Retain existing storage without making borrowed file bytes owned.
    pub(crate) fn retain_local_payload(&self, owner: u64, old: u64) -> Option<BlockPayload> {
        let block = self.local_data_by_owner_raw(owner, old)?;
        if let Some(payload) = self.overlay_payload(block.start) {
            return Some(payload.clone());
        }
        matches!(&self.bytes, BlendBytes::Shared(_))
            .then(|| self.shared_raw_payload(block.start, block.len))
    }

    /// Read a range from a scoped DATA block without flattening it.
    pub fn read_local_payload(&self, owner: u64, old: u64, offset: usize, out: &mut [u8]) -> Option<()> {
        let block = self.local_data_by_owner_raw(owner, old)?;
        if let Some(payload) = self.overlay_payload(block.start) {
            return payload.read_at(offset, out);
        }
        let end = offset.checked_add(out.len())?;
        out.copy_from_slice(self.payload_raw(block).get(offset..end)?);
        Some(())
    }

    /// Owned blocks and the original shared backing for byte-preserving copies.
    /// Blocks whose address `keep` rejects are skipped without sharing them.
    pub fn shared_owned_data<'s>(
        &'s self, owner: u64, mut keep: impl FnMut(u64) -> bool + 's,
    ) -> impl Iterator<Item = (BlockMeta, BlockPayload)> + 's {
        self.owned_data_blocks(owner)
            .filter(move |block| keep(block.old))
            .map(|block| (BlockMeta::from(block), self.shared_raw_payload(block.start, block.len)))
    }

    /// Collect all live `DATA` block addresses owned by `owner` in O(|owned|).
    pub fn owned_data_olds(&self, owner: u64) -> Vec<u64> {
        self.owned_data(owner).filter_map(|(b, _)| (b.old != 0).then_some(b.old)).collect()
    }

    /// Global IDs have priority. For DATA addresses reused across IDs,
    /// use Value::follow, Value::array or Value::data on the owner.
    pub fn block(&self, old: u64) -> Option<&Block> {
        if old == 0 { return None; }
        if self.is_structural() {
            let layout = &self.materialize_layout().layout;
            return layout
                .index
                .get(&old)
                .and_then(|&i| layout.blocks.get(i))
                .or_else(|| layout.blocks.get(layout.unique_data().get(old)?));
        }
        self.block_raw(old)
    }

    /// Return the payload at the same index as [`Self::blocks`] without
    /// resolving its serialized offset back to an overlay slot.
    pub fn block_payload_at(&self, index: usize) -> Option<&[u8]> {
        if self.is_structural() {
            let (blocks, raw_starts) = self.serialized_order();
            let block = blocks.get(index)?;
            return Some(self.payload_by_raw_start(raw_starts[index], block.len));
        }
        Some(self.payload_raw(self.layout.blocks.get(index)?))
    }

    pub fn payload(&self, block: &Block) -> &[u8] {
        if self.is_structural() && (block.start & OVERLAY_START_BIT) == 0 {
            let Some(raw_start) = self.raw_start_of_real(block.start) else {
                return &[];
            };
            return self.payload_by_raw_start(raw_start, block.len);
        }
        self.payload_raw(block)
    }

    pub fn data(&self, old: u64) -> Option<&[u8]> {
        Some(self.payload_raw(self.block_raw(old)?))
    }
    /// Fixed-length edits keep BHeads, relocation addresses and file offsets stable.
    /// The first mutation of a borrowed file makes a private copy.
    pub fn data_mut(&mut self, old: u64) -> Result<&mut [u8]> {
        self.data_mut_in(0, old)
    }
    /// Edit a DATA payload in the specified owning ID. Zero owner uses
    /// unscoped lookup, as in data_mut.
    pub fn data_mut_in(&mut self, owner: u64, old: u64) -> Result<&mut [u8]> {
        // Validate existence before flattening any overlay.
        if owner == 0 {
            if self.block_raw(old).is_none() {
                return Err(Error::Invalid("missing block"));
            }
        } else {
            let id = self
                .global_raw(owner)
                .ok_or(Error::Invalid("unknown DATA owner"))?;
            if self.local_data_raw(id.start, old).is_none() {
                return Err(Error::Invalid("missing block"));
            }
        }
        self.flatten_in_place();
        let (range, affected_owner, is_id) = {
            let b = if owner == 0 {
                self.block_raw(old)
            } else {
                let id = self
                    .global_raw(owner)
                    .ok_or(Error::Invalid("unknown DATA owner"))?;
                self.local_data_raw(id.start, old)
            }
            .ok_or(Error::Invalid("missing block"))?;
            (b.start..b.start + b.len, self.layout.owner_old(b.start), b.code != *b"DATA")
        };
        let revision = next_revision();
        self.edit_history.reset(revision);
        if let Some(owner) = affected_owner {
            self.id_revisions.insert(owner, revision);
        }
        if is_id {
            self.names = Arc::default();
            self.ids = Arc::default();
        }
        self.references = References::default();
        if let Some(owner) = affected_owner {
            self.mesh_origins.remove(&owner);
            self.default_materials.remove(&owner);
        }
        Ok(&mut self.bytes.make_mut()[range])
    }
    pub fn patch_f32(&mut self, old: u64, offset: usize, values: &[f32]) -> Result<()> {
        self.patch_in(0, old, offset, values)
    }
    pub fn patch_in(&mut self, owner: u64, old: u64, offset: usize, values: &[f32]) -> Result<()> {
        let dest = self
            .data_mut_in(owner, old)?
            .get_mut(offset..)
            .and_then(|s| s.get_mut(..values.len().checked_mul(4)?))
            .ok_or(Error::Invalid("edit outside block"))?;
        for (chunk, &v) in dest.as_chunks_mut::<4>().0.iter_mut().zip(values) {
            chunk.copy_from_slice(&v.to_le_bytes());
        }
        Ok(())
    }
    fn visit_index_rows(&self, key: [u8; 4], visit: impl FnMut(Value<'_>)) {
        self.id_rows(key).for_each(visit);
    }

    fn id_rows(&self, code: [u8; 4]) -> impl Iterator<Item = Value<'_>> {
        let key = id_code(code);
        let data = (key == *b"DATA").then_some(self.layout.blocks.iter()).into_iter().flatten()
            .filter(|b| b.code == *b"DATA").filter_map(|b| self.get(b.old));
        self.id_blocks(key).filter_map(|block| Value::from_raw(self, block, 0)).chain(data)
    }

    fn id_blocks(&self, key: [u8; 4]) -> impl Iterator<Item = &Block> {
        let ov = self.overlay.as_deref().filter(|ov| ov.structural);
        let base = self.layout.id_indices(key).iter().map(|&i| &self.layout.blocks[i])
            .filter(move |b| !ov.is_some_and(|ov| ov.deleted_ids.contains(&b.old)));
        let added = ov.into_iter().flat_map(move |ov| {
            ov.added_ids_by_code.get(&key).into_iter().flat_map(|slots| slots.iter())
                .filter_map(|&slot| ov.added[slot].as_ref().map(|entry| &entry.block))
        });
        base.chain(added)
    }

    /// Whether the live stream contains a typed record with this SDNA, even
    /// if no ID refers to it. Avoid following payloads or grouping DATA.
    pub fn has_block_sdna(&self, sdna: usize) -> bool {
        let base_has = self.layout.typed_sdna.as_ref().filter(|_| sdna != 0)
            .map_or_else(|| self.layout.blocks.iter().any(|block| block.sdna == sdna),
                |seen| seen.get(sdna).copied().unwrap_or(false));
        let Some(overlay) = self.overlay.as_ref().filter(|overlay| overlay.structural) else {
            return base_has;
        };
        if overlay.added.iter().flatten().any(|entry| entry.block.sdna == sdna) {
            return true;
        }
        if !base_has || overlay.deleted_ids.is_empty() && overlay.deleted_data.is_empty() {
            return base_has;
        }
        // A zero-address DATA record can outlive its original owner. Only
        // the serialized stream knows its surviving placement.
        let mut found = false;
        self.visit_file_owners(|_, mut records| {
            found |= !found && (&mut records).any(|(block, _)| block.sdna == sdna);
        });
        found
    }

    /// Visit Object IDs with at least one non-null pointer at the given paths,
    /// in file order. Unsaved payload overrides are included.
    pub fn objects_with_any_pointer<const N: usize>(&self, paths: [&'static str; N]) -> impl Iterator<Item = Value<'_>> {
        self.id_blocks(*b"OB\0\0").filter_map(self.id_pointer_filter(paths))
    }

    /// Visit candidate IDs in file order without enumerating unrelated DATA.
    pub fn visit_ids_with_any_pointer<const N: usize>(
        &self, paths: [&'static str; N], mut visit: impl FnMut(Value<'_>),
    ) {
        let mut candidates = self.id_pointer_filter(paths);
        self.visit_owner_groups(|block, _, _, _| {
            if block.code[2] == 0 && block.old != 0 && let Some(value) = candidates(block) {
                visit(value);
            }
        });
    }

    fn id_pointer_filter<'b, const N: usize>(
        &'b self, paths: [&'static str; N],
    ) -> impl FnMut(&Block) -> Option<Value<'b>> + use<'a, 'b, N> {
        let mut sdna = None;
        let mut layout = None;
        move |block: &Block| -> Option<Value<'b>> {
            if sdna != Some(block.sdna) {
                sdna = Some(block.sdna);
                layout = (self.header.pointer_size == 8 && self.header.endian == crate::Endian::Little
                    && block.sdna != 0 && u16::try_from(block.sdna).is_ok()).then(|| {
                    let Some(st) = self.dna.structure(block.sdna) else { return (0, [None; N]); };
                    (st.size, paths.map(|path| self.dna.path_layout(block.sdna, path).and_then(
                        |(offset, size, pointer)| (size >= 8 && pointer && offset.checked_add(size)? <= st.size).then_some(offset),
                    )))
                });
            }
            if let Some((size, offsets)) = layout {
                let data = self.payload_raw(block).get(..size)?;
                if !offsets.iter().flatten().any(|&offset| {
                    data[offset..offset + 8] != [0; 8]
                }) {
                    return None;
                }
                Value::from_payload(self, block, block.start, 0, data)
            } else {
                Value::from_raw(self, block, 0).filter(|value| paths.iter().any(|path| value.ptr(path) != 0))
            }
        }
    }

    /// Test ID records without materializing the ordered address index.
    pub fn any_id(&self, code: &str, predicate: impl FnMut(Value<'_>) -> bool) -> bool {
        code_pair(code).is_some_and(|[a, b]| self.id_rows([a, b, 0, 0]).any(predicate))
    }

    /// Iterate ID blocks, e.g. `ids("OB")`. Embedded IDs reside in DATA blocks.
    pub fn ids(&self, code: &str) -> impl Iterator<Item = Value<'_>> {
        let mut key = [0; 4];
        let valid = !code.is_empty() && key.get_mut(..code.len()).is_some_and(|dst| {
            dst.copy_from_slice(code.as_bytes());
            true
        });
        valid.then(|| self.id_rows(key)).into_iter().flatten()
    }

    /// Candidates for the zero-scale check in file order. Animation still
    /// needs checking by the caller, even when the object's scale has not changed.
    pub fn near_zero_scale_objects(&self, threshold: f32) -> impl Iterator<Item = (Value<'_>, [f32; 3])> {
        let cached = self.ids.inner.lock().unwrap_or_else(|e| e.into_inner())
            .scale_candidates.as_ref()
            .filter(|(epsilon, _)| *epsilon == threshold)
            .map(|(_, candidates)| candidates.clone());
        let candidates = cached.unwrap_or_else(|| {
            let mut candidates = OrdMap::new();
            let mut layout = None;
            let mut scale_offset = None;
            self.visit_index_rows(*b"OB\0\0", |value| {
                if layout != Some(value.sdna()) {
                    layout = Some(value.sdna());
                    scale_offset = value.path_layout("scale").or_else(|| value.path_layout("size"))
                        .and_then(|(offset, size, pointer)| (size == 12 && !pointer).then_some(offset));
                }
                let scale = scale_offset.map_or_else(
                    || crate::scene::object_scale(value),
                    |offset| [0, 4, 8].map(|axis| f32::from_bits(value.u32_at(offset + axis))),
                );
                if scale.iter().any(|axis| axis.abs() <= threshold) {
                    candidates.insert(value.raw_start(), value.old());
                }
            });
            self.ids.inner.lock().unwrap_or_else(|e| e.into_inner())
                .scale_candidates = Some((threshold, candidates.clone()));
            candidates
        });
        candidates.into_iter().filter_map(move |(_, old)| {
            let value = self.get(old)?;
            Some((value, crate::scene::object_scale(value)))
        })
    }

    fn id_rows_count(&self, key: [u8; 4]) -> usize {
        if key == *b"DATA" {
            return self.layout.blocks.iter().filter(|b| b.code == *b"DATA").count();
        }
        let total = self.layout.id_indices(key).len();
        self.overlay.as_ref().map_or(total, |ov| {
            total - ov.deleted_ids_by_code.get(&key).copied().unwrap_or(0)
                + ov.added_ids_by_code.get(&key).map_or(0, OrdSet::len)
        })
    }

    /// Number of ID blocks `ids(code)` visits, without visiting them.
    pub fn id_count(&self, code: &str) -> usize {
        let mut key = [0; 4];
        match key.get_mut(..code.len()) {
            Some(dst) if !code.is_empty() => {
                dst.copy_from_slice(code.as_bytes());
                self.id_rows_count(id_code(key))
            }
            _ => 0,
        }
    }

    /// Number of readable Object datablocks, including unsaved structural edits.
    pub fn object_count(&self) -> usize {
        if let Some(count) = self.layout.typed_objects
            && !self.is_structural()
        {
            return count;
        }
        self.ids("OB").count()
    }

    /// Objects with at least one modifier, in no particular order.
    pub fn objects_with_modifiers(&self) -> impl Iterator<Item = Value<'_>> {
        let cached = self.ids.inner.lock().unwrap_or_else(|e| e.into_inner()).modifier_objects.clone();
        let objects = cached.unwrap_or_else(|| {
            let built: OrdSet<u64> = self.objects_with_any_pointer(["modifiers.first"])
                .map(|value| value.old())
                .collect();
            self.ids.inner.lock().unwrap_or_else(|e| e.into_inner()).modifier_objects.get_or_insert(built).clone()
        });
        objects.into_iter().filter_map(|old| self.get(old))
    }

    /// Objects using one data ID, in file order (the order of slot updates).
    pub fn object_data_users(&self, data: u64) -> Vec<u64> {
        {
            let inner = self.ids.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(users) = &inner.object_users {
                return users.range((data, 0)..=(data, usize::MAX)).map(|(_, &old)| old).collect();
            }
        }
        let built = self.ids("OB").filter_map(object_data_user).collect();
        let mut inner = self.ids.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.object_users.get_or_insert(built)
            .range((data, 0)..=(data, usize::MAX)).map(|(_, &old)| old).collect()
    }

    /// Prepare the object name table alongside the active view layer on open.
    pub fn index_object_names(&self) {
        let mut names = self.names.inner.lock().unwrap_or_else(|e| e.into_inner());
        NameIndex::ensure(&mut names.names, self, *b"OB");
    }

    /// Find an exact ID name, preferring a local ID to a linked one and
    /// preserving the ID iteration order for identical names.
    pub fn find_id(&self, code: &str, name: &str) -> Option<Value<'_>> {
        self.find_id_inner(code, name, false)
    }

    /// RNA's linked placeholders expose their full serialized ID names.
    pub fn find_rna_id(&self, code: &str, name: &str) -> Option<Value<'_>> {
        self.find_id_inner(code, name, true)
    }

    fn find_id_inner(&self, code: &str, name: &str, rna: bool) -> Option<Value<'_>> {
        let key = code_pair(code)?;
        let mut names = self.names.inner.lock().unwrap_or_else(|e| e.into_inner());
        match names.names.get(&key) {
            None => {
                drop(names);
                // One exact lookup need not allocate names for the entire ID type.
                // Preserve local/placeholder preference and file order.
                let best = self.id_rows([key[0], key[1], 0, 0]).filter_map(|value| {
                    if exact_id_label(value, rna) != name {
                        return None;
                    }
                    let linked = value.ty() != "ID" && value.ptr("id.lib") != 0;
                    Some(((linked, value.raw_start()), value))
                }).min_by_key(|(order, _)| *order).map(|(_, value)| value);
                self.names.inner.lock().unwrap_or_else(|e| e.into_inner()).names.entry(key)
                    .or_insert_with(|| NameType::Probed {
                        rna, hit: best.map(|value| (value.old(), value.raw_start())),
                    });
                return best;
            }
            // Repeating the same lookup needs no full index either. Resolve the
            // owner against this revision rather than keeping a borrowed payload.
            Some(&NameType::Probed { rna: mode, hit: Some((old, start)) }) if mode == rna => {
                if let Some(value) = self.get_id(old).filter(|value| value.raw_start() == start)
                    && exact_id_label(value, rna) == name
                {
                    return Some(value);
                }
            }
            _ => {}
        }
        NameIndex::ensure(&mut names.names, self, key).get(name)?.as_slice().iter().filter_map(|entry| {
            let block = self.global_raw(entry.old)?;
            let value = Value::from_raw(self, block, 0)?;
            let linked = !(entry.local || value.ty() == "ID");
            (exact_id_label(value, rna) == name).then_some(((linked, block.start), value))
        }).min_by_key(|(order, _)| *order).map(|(_, value)| value)
    }
    /// Resolve only a top-level ID, excluding similarly addressed DATA.
    pub fn get_id(&self, old: u64) -> Option<Value<'_>> {
        Value::from_raw(self, self.global_raw(old)?, 0)
    }

    pub fn get(&self, old: u64) -> Option<Value<'_>> {
        // The overlay lookup already found both header and payload. Looking
        // up the payload by token again repeats the persistent-vector walk.
        if let Some(overlay) = &self.overlay {
            if let Some(entry) = overlay.id_entry(old) {
                return Value::from_payload(self, &entry.block, entry.block.start, 0, &entry.payload);
            }
            if overlay.deleted_ids.contains(&old) {
                return Value::from_raw(self, self.unique_data_raw(old)?, 0);
            }
        }
        let block = self.layout.index.get(&old)
            .and_then(|&index| self.layout.blocks.get(index))
            .or_else(|| self.unique_data_raw(old))?;
        Value::from_raw(self, block, 0)
    }
    pub fn array(&self, old: u64) -> impl Iterator<Item = Value<'_>> {
        self.block_raw(old)
            .into_iter()
            .filter(|b| b.sdna != 0)
            .flat_map(move |b| (0..b.count).filter_map(move |i| Value::from_raw(self, b, i)))
    }
    fn edited_blocks_since(&self, before: &Blend<'_>) -> Option<Vec<(u64, Option<u64>, bool)>> {
        if !Arc::ptr_eq(&self.layout, &before.layout)
            || !std::ptr::eq(self.bytes.as_slice(), before.bytes.as_slice())
        {
            return None;
        }
        let after = &self.edit_history;
        let revision = before.edit_history.revision;
        if after.revision == revision {
            return Some(Vec::new());
        }
        let count = after.entries.iter().rev().position(|edit| edit.parent == revision)? + 1;
        let mut keys: Vec<_> = after.entries.iter().rev().take(count)
            .flat_map(|edit| edit.blocks.iter().copied()).collect();
        keys.sort_unstable();
        keys.dedup();
        Some(keys)
    }

    fn block_for_edit(&self, owner: u64, data: Option<u64>) -> Option<&Block> {
        match data {
            Some(old) => self.local_data_by_owner_raw(owner, old),
            None => self.global_raw(owner),
        }
    }

    fn compare_edited_block(
        &self, before: &Blend<'_>, owner: u64, data: Option<u64>,
    ) -> Option<bool> {
        let a = before.block_for_edit(owner, data);
        let b = self.block_for_edit(owner, data);
        let (a, b) = match (a, b) {
            (Some(a), Some(b)) if a == b => (a, b),
            (None, None) => return Some(true),
            _ => return None,
        };
        let old = before.overlay_payload(a.start);
        let new = self.overlay_payload(b.start);
        if old.is_none() && new.is_none() {
            // Both blocks point into the same immutable layout and byte buffer.
            return Some(true);
        }
        if let Some(equal) = match (old, new, &self.bytes) {
            (Some(old), Some(new), _) => new.visit_dirty_pages(old, |_| false),
            (_, _, BlendBytes::Shared(_)) => self.shared_raw_payload(b.start, b.len)
                .visit_dirty_pages(&before.shared_raw_payload(a.start, a.len), |_| false),
            _ => None,
        } {
            return Some(equal);
        }
        let old = old.into_iter().flat_map(BlockPayload::chunks)
            .chain(old.is_none().then(|| before.payload_raw(a)));
        let new = new.into_iter().flat_map(BlockPayload::chunks)
            .chain(new.is_none().then(|| self.payload_raw(b)));
        Some(equal_payloads(old, new))
    }

    /// Remember the current edit position without sharing the document or its overlay.
    pub fn payload_revision(&self) -> PayloadRevision {
        PayloadRevision(self.base_revision, self.edit_history.revision)
    }

    /// Distinct touched blocks since `before`, allowing DATA additions and
    /// removals but no change to the owner directory.
    pub fn payload_edits_since(&self, before: PayloadRevision) -> Option<PayloadEdits> {
        if before.0 != self.base_revision {
            return None;
        }
        let history = &self.edit_history;
        let mut blocks = Vec::new();
        let mut offsets_changed = false;
        if before.1 == history.revision {
            return Some(PayloadEdits { blocks, offsets_changed });
        }
        for step in history.entries.iter().rev() {
            if step.order == OrderEdit::Owners {
                break;
            }
            offsets_changed |= step.order == OrderEdit::Data;
            blocks.extend(step.blocks.iter().map(|&(owner, data, _)| (owner, data)));
            if step.parent == before.1 {
                blocks.sort_unstable();
                blocks.dedup();
                return Some(PayloadEdits { blocks, offsets_changed });
            }
        }
        None
    }

    /// Distinct owners touched since a recent checkpoint, without comparing
    /// their payloads. No answer is available across a reload or journal gap.
    pub fn touched_owners_since(&self, before: &Blend<'_>) -> Option<impl Iterator<Item = u64>> {
        let blocks = self.edited_blocks_since(before)?;
        let mut previous = None;
        Some(blocks.into_iter().filter_map(move |(owner, _, _)| {
            (previous.replace(owner) != Some(owner)).then_some(owner)
        }))
    }

    /// Compare the owner revisions when a command has outgrown the block journal.
    /// Only edits and tombstones are visited, not the immutable block payloads.
    pub fn owner_revision_changes(&self, before: &Blend<'_>) -> Option<Vec<u64>> {
        if self.base_revision != before.base_revision || !Arc::ptr_eq(&self.layout, &before.layout)
            || !std::ptr::eq(self.bytes.as_slice(), before.bytes.as_slice())
        {
            return None;
        }
        let candidates: rustc_hash::FxHashSet<_> = self.id_revisions.keys().chain(before.id_revisions.keys())
            .chain(self.overlay.iter().flat_map(|overlay| overlay.deleted_ids.iter()))
            .chain(before.overlay.iter().flat_map(|overlay| overlay.deleted_ids.iter()))
            .copied().collect();
        Some(candidates.into_iter().filter(|&old| self.id_revision(old) != before.id_revision(old)).collect())
    }

    /// Owners touched since a recent checkpoint and whether their contents
    /// changed. `None` per owner means its block layout may have changed;
    /// compare its full stream if block boundaries are not significant.
    pub fn changed_owners_since(&self, before: &Blend<'_>) -> Option<BTreeMap<u64, Option<bool>>> {
        let keys = self.edited_blocks_since(before)?;
        let mut owners = BTreeMap::new();
        for (owner, group) in keys.chunk_by(|a, b| a.0 == b.0)
            .map(|keys| (keys[0].0, keys))
        {
            let mut changed = Some(false);
            for &(_, data, structural) in group {
                if structural {
                    changed = None;
                    break;
                }
                match self.compare_edited_block(before, owner, data) {
                    Some(true) => {}
                    Some(false) => changed = Some(true),
                    None => {
                        changed = None;
                        break;
                    }
                }
            }
            owners.insert(owner, changed);
        }
        Some(owners)
    }

    /// Visit matching ID names, passing the file-order key alongside each value.
    /// Callers may additionally distinguish IDs from different libraries.
    pub fn visit_named_ids(&self, code: &str, name: &str, mut visit: impl FnMut(Value<'_>, usize)) {
        let Some(key) = code_pair(code) else { return; };
        let mut names = self.names.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = NameIndex::ensure(&mut names.names, self, key).get(name) {
            for entry in list.as_slice() {
                if let Some(block) = self.global_raw(entry.old)
                    && let Some(value) = Value::from_raw(self, block, 0)
                {
                    visit(value, block.start);
                }
            }
        }
    }

    /// On a journal descendant, tombstones only grow and previously
    /// allocated overlay slots can only be retired, never reused.
    fn same_block_order_since(&self, before: &Blend<'_>) -> bool {
        let overlay_counts = |file: &Blend<'_>| file.overlay.as_ref().map_or((0, 0, 0, 0), |ov| {
            (ov.deleted_ids.len(), ov.deleted_data.len(), ov.live_added_count, ov.added.len())
        });
        let (del_ids, del_data, live, slots) = overlay_counts(self);
        let (old_ids, old_data, old_live, old_slots) = overlay_counts(before);
        (del_ids, del_data, live) == (old_ids, old_data, old_live)
            && (slots == old_slots || self.overlay.as_ref().is_some_and(|ov| {
                (old_slots..slots).all(|slot| ov.added[slot].is_none())
            }))
    }

    /// Compare exact raw streams without serializing either document.
    pub fn same_bytes(&self, other: &Blend<'_>) -> bool {
        let a = self.bytes.as_slice();
        let b = other.bytes.as_slice();
        match (&self.overlay, &other.overlay) {
            (None, None) => return std::ptr::eq(a, b) || a == b,
            (Some(a_overlay), Some(b_overlay))
                if std::ptr::eq(a, b) && Arc::ptr_eq(a_overlay, b_overlay) => return true,
            _ => {}
        }
        if self.file_header_bytes() != other.file_header_bytes() {
            return false;
        }
        let journal = self.edited_blocks_since(other).map(|keys| (self.same_block_order_since(other), keys))
            .or_else(|| other.edited_blocks_since(self).map(|keys| (other.same_block_order_since(self), keys)));
        if let Some((same_order, keys)) = journal {
            if same_order && keys.iter().any(|&(_, data, incomplete)| incomplete && data.is_none()) {
                return self.same_ordered_payloads(other);
            }
            let compatible = keys.chunk_by(|a, b| a.0 == b.0).all(|group| {
                let owner = group[0].0;
                if group.iter().any(|&(_, data, incomplete)| incomplete && data.is_none()) {
                    let a = self.global_raw(owner).into_iter().chain(self.owned_data_blocks(owner));
                    let b = other.global_raw(owner).into_iter().chain(other.owned_data_blocks(owner));
                    self.same_raw_blocks(other, a, b)
                } else {
                    group.iter().all(|&(id, data, _)| {
                        self.compare_edited_block(other, id, data).unwrap_or_else(|| {
                            self.same_raw_blocks(other,
                                self.block_for_edit(id, data).into_iter(),
                                other.block_for_edit(id, data).into_iter())
                        })
                    })
                }
            });
            if same_order || !compatible {
                return compatible;
            }
        }

        // Additions with no deletions give an exact block count without visiting
        // the stream, even when there is no common journal.
        let count = |file: &Blend<'_>| {
            match &file.overlay {
                None => Some(file.layout.blocks.len()),
                Some(ov) if ov.deleted_ids.is_empty() && ov.deleted_data.is_empty() => {
                    Some(file.layout.blocks.len() + ov.live_added_count)
                }
                _ => None,
            }
        };
        if count(self).zip(count(other)).is_some_and(|(a, b)| a != b) {
            return false;
        }

        // With no ordering edits, even unrelated checkpoints over the same
        // backing differ only in the payloads present in their override maps.
        if std::ptr::eq(a, b) && !self.is_structural() && !other.is_structural() {
            return self.same_ordered_payloads(other);
        }

        self.same_raw_blocks(other, self.live_blocks(), other.live_blocks())
    }

    fn same_ordered_payloads(&self, other: &Blend<'_>) -> bool {
        use im::ordmap::DiffItem;
        let a = self.overlay.as_deref();
        let b = other.overlay.as_deref();
        let bytes = self.bytes.as_slice();
        let original = |start: usize, payload: &BlockPayload| {
            equal_payloads(payload.chunks(), std::iter::once(&bytes[start..start + payload.len()]))
        };
        let (a, b) = match (a, b) {
            (None, None) => return true,
            (Some(a), None) | (None, Some(a)) => {
                return a.base_overrides.iter().all(|(&start, data)| original(start, data));
            }
            (Some(a), Some(b)) => (a, b),
        };
        if !a.base_overrides.diff(&b.base_overrides).all(|diff| match diff {
            DiffItem::Add(&start, data) | DiffItem::Remove(&start, data) => original(start, data),
            DiffItem::Update { .. } => false,
        }) {
            return false;
        }
        if a.added.ptr_eq(&b.added) {
            return true;
        }
        // Same order proves slots live in both revisions or retired in both,
        // and that any extra trailing slots are retired. Skip shared leaves.
        let end = a.added.len().min(b.added.len());
        let mut left = a.added.focus();
        let mut right = b.added.focus();
        let mut slot = 0;
        while slot < end {
            let (a_range, a) = left.chunk_at(slot);
            let (b_range, b) = right.chunk_at(slot);
            let next = end.min(a_range.end.min(b_range.end));
            let a = &a[slot - a_range.start..next - a_range.start];
            let b = &b[slot - b_range.start..next - b_range.start];
            if !std::ptr::eq(a, b) && !a.iter().zip(b).all(|(a, b)| match (a, b) {
                (Some(a), Some(b)) => a.payload == b.payload,
                (None, None) => true,
                _ => false,
            }) {
                return false;
            }
            slot = next;
        }
        true
    }

    fn same_raw_blocks<'x, 'y>(
        &self,
        other: &Blend<'_>,
        mut a: impl Iterator<Item = &'x Block>,
        mut b: impl Iterator<Item = &'y Block>,
    ) -> bool {
        loop {
            let (a, b) = match (a.next(), b.next()) {
                (None, None) => return true,
                (Some(a), Some(b)) => (a, b),
                _ => return false,
            };
            if a.code != b.code || a.old != b.old || a.sdna != b.sdna || a.count != b.count || a.len != b.len {
                return false;
            }
            if !self.raw_block_header(a).zip(other.raw_block_header(b)).is_some_and(|(a, b)| a.as_ref() == b.as_ref()) {
                return false;
            }
            let old = self.overlay_payload(a.start);
            let new = other.overlay_payload(b.start);
            let x = old.into_iter().flat_map(BlockPayload::chunks)
                .chain(old.is_none().then(|| self.payload_raw(a)));
            let y = new.into_iter().flat_map(BlockPayload::chunks)
                .chain(new.is_none().then(|| other.payload_raw(b)));
            if !equal_payloads(x, y) {
                return false;
            }
        }
    }

    fn raw_block_header(&self, block: &Block) -> Option<SerializedChunk<'_>> {
        if block.start & OVERLAY_START_BIT == 0 {
            Some(SerializedChunk::Bytes(&self.bytes.as_slice()[block.start - self.header.block_size()..block.start]))
        } else {
            block.encoded(self.header).ok().map(SerializedChunk::Header)
        }
    }

    /// Whether both streams share the same immutable bytes and edit overlay.
    pub fn same_backing(&self, other: &Blend<'_>) -> bool {
        std::ptr::eq(self.bytes.as_slice(), other.bytes.as_slice())
            && match (&self.overlay, &other.overlay) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    /// The mapping the unchanged ranges of this stream are slices of, if it is mapped.
    pub fn mapping(&self) -> Option<&Arc<dyn Mapped>> {
        match &self.bytes {
            BlendBytes::Shared(Backing::Mapped(bytes)) => Some(bytes),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        let Some(ov) = self.overlay.as_deref() else {
            return self.bytes.as_slice();
        };
        if !ov.structural && ov.base_overrides.is_empty() {
            return self.bytes.as_slice();
        }
        self.materialized_bytes.get_or_init(|| {
            let size = if ov.structural {
                self.materialize_layout().layout.blocks.last().map_or(self.header.len_bytes(), |b| b.start + b.len)
            } else {
                self.bytes.as_slice().len()
            };
            let mut out = Vec::with_capacity(size);
            self.write_raw(&mut out).expect("validated overlay writes to memory");
            out
        }).as_slice()
    }

    pub(crate) fn file_header_bytes(&self) -> &[u8] {
        &self.bytes.as_slice()[..self.header.len_bytes()]
    }

    fn raw_start_at(&self, i: usize, block: &Block) -> usize {
        if self.is_structural() { self.serialized_order().1[i] } else { block.start }
    }

    pub(crate) fn serialized_block_header(&self, i: usize) -> Result<SerializedChunk<'_>> {
        let block = &self.blocks()[i];
        let raw_start = self.raw_start_at(i, block);
        if raw_start & OVERLAY_START_BIT != 0 {
            Ok(SerializedChunk::Header(block.encoded(self.header)?))
        } else {
            Ok(SerializedChunk::Bytes(&self.bytes.as_slice()[raw_start - self.header.block_size()..raw_start]))
        }
    }

    pub(crate) fn append_serialized_blocks<'s>(
        &'s self,
        range: std::ops::Range<usize>,
        chunks: &mut Vec<SerializedChunk<'s>>,
    ) -> Result<()> {
        for i in range {
            let block = &self.blocks()[i];
            chunks.push(self.serialized_block_header(i)?);
            let raw_start = self.raw_start_at(i, block);
            if let Some(overlay) = self.overlay.as_ref() {
                let payload = if raw_start & OVERLAY_START_BIT != 0 {
                    overlay.added[raw_start & !OVERLAY_START_BIT].as_ref().map(|entry| &entry.payload)
                } else {
                    overlay.base_overrides.get(&raw_start)
                };
                if let Some(payload) = payload {
                    chunks.extend(payload.chunks().map(SerializedChunk::Bytes));
                    continue;
                }
            }
            if block.len != 0 {
                chunks.push(SerializedChunk::Bytes(&self.bytes.as_slice()[raw_start..raw_start + block.len]));
            }
        }
        Ok(())
    }

    /// Write the uncompressed stream without materializing it in memory.
    pub fn write_to(&self, out: &mut impl Write) -> Result<()> {
        self.write_raw(out)
    }

    /// Whether the serialized overlay has been materialized.
    pub fn has_materialized_bytes(&self) -> bool {
        self.materialized_bytes.get().is_some()
    }

    fn write_raw(&self, mut out: impl Write) -> Result<()> {
        self.raw_chunks(self.mapping().is_some(), |chunk| Ok(out.write_all(chunk.as_ref())?))
    }

    /// Write sorted, nonoverlapping replacements and unchanged payloads in
    /// bounded batches. Both the payload and splice bytes remain borrowed.
    pub fn write_raw_spliced<'s>(
        &'s self,
        mut out: impl Write,
        splices: impl Iterator<Item = (std::ops::Range<usize>, &'s [u8])>,
    ) -> Result<()> {
        fn send(out: &mut impl Write, mut slices: &mut [IoSlice<'_>]) -> io::Result<()> {
            while !slices.is_empty() {
                match out.write_vectored(slices) {
                    Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write whole buffer")),
                    Ok(n) => IoSlice::advance_slices(&mut slices, n),
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(err) => return Err(err),
                }
            }
            Ok(())
        }
        const BATCH: usize = 128;
        fn push<'a>(
            out: &mut impl Write, slices: &mut [IoSlice<'a>], used: &mut usize, bytes: &'a [u8],
        ) -> io::Result<()> {
            if !bytes.is_empty() {
                slices[*used] = IoSlice::new(bytes);
                *used += 1;
                if *used == slices.len() {
                    send(out, slices)?;
                    *used = 0;
                }
            }
            Ok(())
        }
        let mut splices = splices.peekable();
        let mapped = self.mapping().is_some();
        if splices.peek().is_none() && (self.overlay.as_ref().is_none_or(|ov|
            !ov.structural && ov.base_overrides.is_empty()
        ) || !mapped && self.materialized_bytes.get().is_some()) {
            return self.write_raw(out);
        }
        let mut offset = 0;
        let mut batch = Vec::with_capacity(BATCH);
        let mut flush = |batch: &[SerializedChunk<'s>]| -> Result<()> {
            let mut slices = [IoSlice::new(&[]); BATCH];
            let mut used = 0;
            for chunk in batch {
                let chunk = chunk.as_ref();
                let end = offset + chunk.len();
                let mut pos = offset;
                while let Some((range, replacement)) = splices.peek().filter(|(range, _)| range.start < end) {
                    if pos <= range.start {
                        push(&mut out, &mut slices, &mut used, &chunk[pos - offset..range.start - offset])?;
                        push(&mut out, &mut slices, &mut used, replacement)?;
                    }
                    pos = range.end;
                    if range.end > end {
                        break;
                    }
                    splices.next();
                }
                if pos < end {
                    push(&mut out, &mut slices, &mut used, &chunk[pos - offset..])?;
                }
                offset = end;
            }
            Ok(send(&mut out, &mut slices[..used])?)
        };
        self.raw_chunks(mapped, |chunk| {
            if !chunk.as_ref().is_empty() {
                batch.push(chunk);
                if batch.len() == BATCH {
                    flush(&batch)?;
                    batch.clear();
                }
            }
            Ok(())
        })?;
        flush(&batch)?;
        if splices.next().is_some() {
            return Err(Error::Invalid("blend splice exceeds stream"));
        }
        Ok(())
    }

    fn raw_chunks<'s>(
        &'s self,
        use_source: bool,
        mut emit: impl FnMut(SerializedChunk<'s>) -> Result<()>,
    ) -> Result<()> {
        let bytes = |bytes: &'s [u8]| SerializedChunk::Bytes(bytes);
        // A contiguous copy no longer aliases the mapped source. For raw writes,
        // preserve the unchanged slices so the file can share their extents.
        if !use_source && let Some(raw) = self.materialized_bytes.get() {
            return emit(bytes(raw));
        }
        let raw = self.bytes.as_slice();
        let Some(ov) = self.overlay.as_deref() else {
            return emit(bytes(raw));
        };
        if !ov.structural {
            let mut start = 0;
            for (&block, data) in &ov.base_overrides {
                emit(bytes(&raw[start..block]))?;
                for chunk in data.chunks() {
                    emit(bytes(chunk))?;
                }
                start = block + data.len();
            }
            return emit(bytes(&raw[start..]));
        }
        let h = self.header;
        let head_size = h.block_size();
        let mut run = 0..h.len_bytes();
        self.for_each_live_block(|block, raw_start| {
            if raw_start & OVERLAY_START_BIT != 0 {
                emit(bytes(&raw[run.clone()]))?;
                run = 0..0;
                let slot = raw_start & !OVERLAY_START_BIT;
                let entry = ov.added[slot].as_ref().expect("live overlay slot");
                emit(SerializedChunk::Header(block.encoded(h)?))?;
                for chunk in entry.payload.chunks() {
                    emit(bytes(chunk))?;
                }
                return Ok(());
            }
            let old_head = raw_start - head_size;
            if run.end != old_head {
                emit(bytes(&raw[run.clone()]))?;
                run = old_head..old_head;
            }
            if let Some(data) = ov.base_overrides.get(&raw_start) {
                emit(bytes(&raw[run.start..raw_start]))?;
                run = 0..0;
                for chunk in data.chunks() {
                    emit(bytes(chunk))?;
                }
            } else {
                run.end = raw_start + block.len;
            }
            Ok::<_, Error>(())
        })?;
        emit(bytes(&raw[run]))
    }
    pub fn into_bytes(mut self, mode: Compression) -> Result<Vec<u8>> {
        if mode != Compression::Raw {
            return self.to_bytes(mode);
        }
        self.flatten_in_place();
        Ok(self.bytes.into_vec())
    }

    /// The length of the uncompressed stream, without serializing it.
    pub fn serialized_len(&self) -> usize {
        if self.is_structural() {
            self.blocks().last().map_or(self.header.len_bytes(), |b| b.start + b.len)
        } else {
            self.bytes.as_slice().len()
        }
    }

    /// Whether the uncompressed stream is exactly `bytes`, compared without serializing it.
    pub fn eq_bytes(&self, bytes: &[u8]) -> bool {
        struct Rest<'b>(&'b [u8]);
        impl Write for Rest<'_> {
            fn write(&mut self, chunk: &[u8]) -> std::io::Result<usize> {
                self.0 = self.0.strip_prefix(chunk).ok_or(std::io::ErrorKind::InvalidData)?;
                Ok(chunk.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut rest = Rest(bytes);
        self.serialized_len() == bytes.len() && self.write_raw(&mut rest).is_ok() && rest.0.is_empty()
    }

    pub fn to_bytes(&self, mode: Compression) -> Result<Vec<u8>> {
        let capacity = match mode {
            Compression::Raw => self.serialized_len(),
            Compression::Zstd => 0,
        };
        let mut bytes = Vec::with_capacity(capacity);
        self.write(&mut bytes, mode)?;
        Ok(bytes)
    }

    pub fn write(&self, out: impl Write, mode: Compression) -> Result<()> {
        match mode {
            Compression::Raw => self.write_raw(out),
            Compression::Zstd => self.write_zstd_spliced(out, std::iter::empty()),
        }
    }

    /// Compress the exact stream with sorted, nonoverlapping ranges replaced
    /// by the supplied bytes. Only headers and slice descriptors are staged.
    pub fn write_zstd_spliced<'s>(
        &'s self,
        out: impl Write,
        splices: impl Iterator<Item = (std::ops::Range<usize>, &'s [u8])>,
    ) -> Result<()> {
        let reuse = match &self.bytes {
            BlendBytes::Shared(Backing::Framed(framed)) => Some(compression::Reuse {
                decoded: &framed.raw,
                frames: &framed.frames,
                compressed: &framed.compressed,
            }),
            _ => None,
        };
        // A large block gets frames of its own, as in Blender's files: the headers around it
        // stay in small frames, which is all a partial load has to decode.
        let cuts: Vec<usize> = self.blocks().iter()
            .filter(|block| block.len > compression::FRAME)
            .flat_map(|block| [block.start, block.start + block.len])
            .collect();
        let mut splices = splices.peekable();
        if splices.peek().is_none() {
            if let Some(bytes) = self.materialized_bytes.get() {
                return compression::write_zstd_chunks(std::iter::once(bytes.as_slice()), None, &cuts, out);
            }
            if self.overlay.as_ref().is_none_or(|ov| !ov.structural && ov.base_overrides.is_empty()) {
                let bytes = std::iter::once(self.bytes.as_slice());
                return compression::write_zstd_chunks(bytes, reuse, &cuts, out);
            }
        }
        let mut chunks = Vec::new();
        self.raw_chunks(false, |chunk| {
            if !chunk.as_ref().is_empty() {
                chunks.push(chunk);
            }
            Ok(())
        })?;
        if splices.peek().is_none() {
            return compression::write_zstd_chunks(chunks.iter().map(SerializedChunk::as_ref), reuse, &cuts, out);
        }
        let mut filtered = Vec::new();
        let mut offset = 0;
        for chunk in &chunks {
            let chunk = chunk.as_ref();
            let end = offset + chunk.len();
            let mut pos = offset;
            while let Some((range, replacement)) = splices.peek().filter(|(range, _)| range.start < end) {
                if pos <= range.start {
                    filtered.push(&chunk[pos - offset..range.start - offset]);
                    filtered.push(*replacement);
                }
                pos = range.end;
                if range.end > end {
                    break;
                }
                splices.next();
            }
            if pos < end {
                filtered.push(&chunk[pos - offset..]);
            }
            offset = end;
        }
        if splices.next().is_some() {
            return Err(Error::Invalid("blend splice exceeds stream"));
        }
        compression::write_zstd_chunks(filtered.into_iter(), reuse, &cuts, out)
    }
}

#[test]
fn raw_and_compressed_splices_preserve_bytes_across_overlay_boundaries() -> Result<()> {
    let mut file = Blend::from_raw(crate::writer::Scene::default().encode(Compression::Raw)?)?;
    let owner = file.ids("SC").next().unwrap().old();
    let old = file.blocks().iter().map(|b| b.old).max().unwrap() + 8;
    file.apply_delta_in_place(BlockDelta {
        added: vec![AddedBlockSpec {
            owner: Some(owner),
            code: *b"DATA",
            old,
            count: 1,
            sdna: 0,
            payload: vec![17; 270_000].into(),
        }],
        ..Default::default()
    })?;
    let added = file.blocks().iter().find(|b| b.old == old).unwrap();
    let at = added.start - 2;
    let end = added.start + added.len - 9;
    let mut expected = Vec::new();
    file.write(&mut expected, Compression::Raw)?;
    expected.splice(at..end, [8, 9, 10]);
    let splices = || std::iter::once((at..end, &[8, 9, 10][..]));
    struct PartialOutput(Vec<u8>);
    impl Write for PartialOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let n = bytes.len().min(127);
            self.0.extend_from_slice(&bytes[..n]);
            Ok(n)
        }
        fn write_vectored(&mut self, slices: &[IoSlice<'_>]) -> io::Result<usize> {
            let mut remaining = 127;
            for slice in slices {
                let n = slice.len().min(remaining);
                self.0.extend_from_slice(&slice[..n]);
                remaining -= n;
                if remaining == 0 { break; }
            }
            Ok(127 - remaining)
        }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }
    let mut raw = PartialOutput(Vec::new());
    file.write_raw_spliced(&mut raw, splices())?;
    assert_eq!(raw.0, expected);
    let mut compressed = Vec::new();
    file.write_zstd_spliced(&mut compressed, splices())?;
    assert_eq!(compressed, compression::encode(&expected, Compression::Zstd)?);
    Ok(())
}

#[test]
fn saving_compressed_again_copies_the_unchanged_frames() -> Result<()> {
    let mut file = Blend::from_raw(crate::writer::Scene::default().encode(Compression::Raw)?)?;
    let owner = file.ids("SC").next().unwrap().old();
    let old = file.blocks().iter().map(|b| b.old).max().unwrap() + 8;
    // Noise does not compress, so every frame stays large.
    let mut state = 1u64;
    let noise: Vec<u8> = (0..3 << 20)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    file.apply_delta_in_place(BlockDelta {
        added: vec![AddedBlockSpec {
            owner: Some(owner),
            code: *b"DATA",
            old,
            count: 1,
            sdna: 0,
            payload: noise.into(),
        }],
        ..Default::default()
    })?;
    let compressed = Arc::new(file.to_bytes(Compression::Zstd)?);
    let opened = Blend::from_compressed(Arc::clone(&compressed))?;
    assert_eq!(opened.to_bytes(Compression::Zstd)?, *compressed);

    let mut expected = opened.to_bytes(Compression::Raw)?;
    let at = expected.len() / 2;
    expected[at..at + 3].copy_from_slice(&[1, 2, 3]);
    let mut edited = Vec::new();
    opened.write_zstd_spliced(&mut edited, std::iter::once((at..at + 3, &[1, 2, 3][..])))?;
    assert_eq!(compression::decode(&edited, usize::MAX)?.as_ref(), expected.as_slice());
    assert_eq!(edited[..500_000], compressed[..500_000], "the first frame is carried over");
    assert!(compression::seek_table(&edited).is_some());
    Ok(())
}

pub(crate) enum SerializedChunk<'a> {
    Bytes(&'a [u8]),
    Header([u8; 32]),
    Owned(Vec<u8>),
}

impl AsRef<[u8]> for SerializedChunk<'_> {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Header(bytes) => bytes,
            Self::Owned(bytes) => bytes,
        }
    }
}

impl Blend<'static> {
    /// Parse owned input, reusing its allocation for a raw file. A compressed
    /// file shares the one decoded buffer across the indexed blocks instead.
    pub fn from_owned(bytes: Vec<u8>) -> Result<Self> {
        if bytes.starts_with(b"BLENDER") {
            return Self::from_raw(bytes);
        }
        let decoded = compression::decode(&bytes, usize::MAX)?.into_owned();
        Self::from_raw(decoded)
    }

    /// Parse an owned, uncompressed stream without copying its backing bytes.
    pub fn from_raw(bytes: Vec<u8>) -> Result<Self> {
        Self::index(Cow::Owned(bytes), None)
    }

    /// Stream from a file or buffered source, retaining only the decoded
    /// backing store. The byte budget here applies to raw streams too.
    pub(crate) fn from_writer(bytes: Vec<u8>, dna: Arc<Dna>, block_count: usize) -> Result<Self> {
        Self::from_indexed(BlendBytes::Shared(bytes.into()), Some(dna), None, None, true, block_count)
    }

    /// Index an uncompressed stream held outside the heap, without copying it.
    pub fn from_mapped(bytes: Arc<dyn Mapped>) -> Result<Self> {
        Self::from_indexed(BlendBytes::Shared(Backing::Mapped(bytes)), None, None, None, false, 16)
    }

    /// Report completed chunks of a mapped scan so the mapping's owner can
    /// release their resident pages without invalidating the indexed bytes.
    pub fn from_mapped_releasing(
        bytes: Arc<dyn Mapped>, release: impl FnMut(usize, usize),
    ) -> Result<Self> {
        Self::index_stream(BlendBytes::Shared(Backing::Mapped(bytes)), None, None, None, false, 16, release)
    }

    /// Decode a compressed stream. When it has a seek table its frames are kept, so that
    /// saving compressed again copies the frames of unchanged ranges.
    pub fn from_compressed(compressed: Arc<Vec<u8>>) -> Result<Self> {
        let raw = compression::decode(&compressed, usize::MAX)?.into_owned();
        let backing = match compression::seek_table(&compressed) {
            Some(frames) if frames.last().is_some_and(|frame| frame.end() == raw.len()) => {
                Backing::Framed(Arc::new(Framed { raw, compressed, frames }))
            }
            _ => raw.into(),
        };
        Self::from_indexed(BlendBytes::Shared(backing), None, None, None, false, 16)
    }

    pub fn from_reader(source: impl std::io::Read, limit: usize) -> Result<Self> {
        Self::index(Cow::Owned(compression::read(source, limit)?), None)
    }

    /// Parse from an owned byte buffer, taking ownership directly with zero
    /// copy when the input is an uncompressed `BLENDER` stream.
    pub fn from_owned_bytes(bytes: Vec<u8>, limit: usize) -> Result<Self> {
        if bytes.starts_with(b"BLENDER") {
            if bytes.len() > limit {
                return Err(Error::Invalid("decompression limit exceeded"));
            }
            return Self::index(Cow::Owned(bytes), None);
        }
        let decoded = compression::decode(&bytes, limit)?.into_owned();
        drop(bytes);
        Self::index(Cow::Owned(decoded), None)
    }


}

#[cfg(test)]
#[test]
fn extended_column_keeps_prefix_patches_and_replaces_alignment_padding() {
    let mut original=BlockPayload::from(vec![17;PAYLOAD_PAGE]);
    original.write_at(PAYLOAD_PAGE-3,&[22]).unwrap();
    let mut grow=original.slice(0..PAYLOAD_PAGE-2).unwrap();
    grow.append_padded(&[3,4,5]).unwrap();
    let mut tail=[0;5];
    grow.read_at(PAYLOAD_PAGE-3,&mut tail).unwrap();
    assert_eq!(tail,[22,3,4,5,0]);
    let snapshot=grow.clone();
    let mut grow=grow.slice(0..PAYLOAD_PAGE+1).unwrap();
    grow.append_padded(&[6,7,8,9]).unwrap();
    assert_eq!(&grow[PAYLOAD_PAGE-3..PAYLOAD_PAGE+5],&[22,3,4,5,6,7,8,9]);
    assert_eq!(&original[PAYLOAD_PAGE-3..],&[22,17,17]);
    assert_eq!(&snapshot[PAYLOAD_PAGE-3..PAYLOAD_PAGE+2],&[22,3,4,5,0]);
}

#[cfg(test)]
#[test]
fn payload_range_writes_cross_pages_without_changing_existing_copies() {
    let mut sparse = BlockPayload::zeroed(PAYLOAD_PAGE * 9);
    sparse.write_at(PAYLOAD_PAGE * 7 + 1, &[2, 3]).unwrap();
    let spans = sparse.chunks().collect::<Vec<_>>();
    assert_eq!(spans.iter().map(|span| span.len()).sum::<usize>(), PAYLOAD_PAGE * 9);
    assert_eq!(sparse.iter().filter(|&&byte| byte != 0).copied().collect::<Vec<_>>(), [2, 3]);

    let original = BlockPayload::from(vec![19; PAYLOAD_PAGE * 3]);
    let mut edited = original.clone();
    edited.write_at(PAYLOAD_PAGE - 2, &[1, 2, 3, 4]).unwrap();
    let mut sample = [0; 6];
    edited.read_at(PAYLOAD_PAGE - 3, &mut sample).unwrap();
    assert_eq!(sample, [19, 1, 2, 3, 4, 19]);
    let mut slice = edited.slice(PAYLOAD_PAGE - 3..PAYLOAD_PAGE + 3).unwrap();
    slice.write_at(1, &[7]).unwrap();
    assert_eq!(&*slice, &[19, 7, 2, 3, 4, 19]);
    assert_eq!(&edited[PAYLOAD_PAGE - 3..PAYLOAD_PAGE + 3], &sample);
    assert_eq!(&original[PAYLOAD_PAGE - 3..PAYLOAD_PAGE + 3], &[19; 6]);
}

#[cfg(test)]
#[test]
fn dirty_payload_pages_skip_restored_bytes_and_clip_slices() {
    let mut original = BlockPayload::from(vec![19; 5 * PAYLOAD_PAGE]);
    original.write_at(2 * PAYLOAD_PAGE, &[40]).unwrap();
    let mut edited = original.clone();
    edited.write_at(PAYLOAD_PAGE - 1, &[10, 11]).unwrap();
    edited.write_at(2 * PAYLOAD_PAGE, &[41]).unwrap();
    edited.write_at(2 * PAYLOAD_PAGE, &[40]).unwrap();
    edited.write_at(4 * PAYLOAD_PAGE, &[31, 32, 33]).unwrap();
    let range = PAYLOAD_PAGE - 2..4 * PAYLOAD_PAGE + 2;
    let (base, new) = (original.slice(range.clone()).unwrap(), edited.slice(range).unwrap());
    let mut updated = base.to_vec();
    let mut visited = Vec::new();
    assert_eq!(new.visit_dirty_pages(&base, |r| {
        new.read_at(r.start, &mut updated[r.clone()]).unwrap();
        visited.push(r);
        true
    }), Some(true));
    assert_eq!(visited, [0..2, 2..PAYLOAD_PAGE + 2, 3 * PAYLOAD_PAGE + 2..3 * PAYLOAD_PAGE + 4]);
    assert_eq!(updated, &*new);
    assert_eq!(&updated[..4], &[19, 10, 11, 19]);
    assert_eq!(&updated[updated.len() - 2..], &[31, 32]);
}

#[cfg(test)]
#[test]
fn id_revision_tracks_owned_payloads_and_distinguishes_checkpoint_branches() {
    let bytes = include_bytes!("../tests/instances.blend");
    let blend = Blend::parse(bytes).unwrap();
    let owner = blend.ids("OB").next().unwrap().old();
    let other = blend.ids("SC").next().unwrap().old();
    let data = blend.owned_data_olds(other).into_iter().next().unwrap();
    let mut payload = blend.local_payload(other, data).unwrap().to_vec();
    payload[0] ^= 1;
    let first = blend.with_delta(BlockDelta {
        changed_data: vec![(other, data, payload.clone())],
        ..Default::default()
    }).unwrap();
    payload[0] ^= 2;
    let second = blend.with_delta(BlockDelta {
        changed_data: vec![(other, data, payload)],
        ..Default::default()
    }).unwrap();
    assert_eq!(blend.id_revision(owner), first.id_revision(owner));
    assert_eq!(blend.id_revision(owner), second.id_revision(owner));
    assert_ne!(blend.id_revision(other), first.id_revision(other));
    assert_ne!(first.id_revision(other), second.id_revision(other));
    assert_eq!(second.owner_revision_changes(&first), Some(vec![other]));
    let deleted = blend.with_delta(BlockDelta { deleted_ids: vec![owner], ..Default::default() }).unwrap();
    assert_eq!(deleted.owner_revision_changes(&blend), Some(vec![owner]));
    assert_eq!(blend.owner_revision_changes(&deleted), Some(vec![owner]));
    let reopened = Blend::parse(first.as_bytes()).unwrap();
    assert_ne!(first.id_revision(other), reopened.id_revision(other));
    assert_eq!(first.owner_revision_changes(&reopened), None);
    let mut mutated = first.clone_shared();
    mutated.data_mut_in(other, data).unwrap()[0] ^= 4;
    assert_ne!(first.id_revision(other), mutated.id_revision(other));
    assert_eq!(first.id_revision(owner), mutated.id_revision(owner));
}

#[cfg(test)]
#[test]
fn overlay_data_addresses_are_scoped_and_checkpoints_keep_their_payloads() {
    let blend = Blend::parse(include_bytes!("../tests/instances.blend")).unwrap();
    let object = blend.ids("OB").next().unwrap().old();
    let scene = blend.ids("SC").next().unwrap().old();
    let address = u64::MAX;
    assert!(blend.get(address).is_none());
    assert!(blend.layout.unique_data.get().is_none());
    let added = [(object, 1), (scene, 2)].into_iter().map(|(owner, byte)| AddedBlockSpec {
        owner: Some(owner),
        code: *b"DATA",
        old: address,
        sdna: 0,
        count: 1,
        payload: vec![byte].into(),
    }).collect();
    let mut edited = blend.with_delta(BlockDelta { added, ..Default::default() }).unwrap();
    let checkpoint = edited.clone_shared();
    let stream = Blend::from_raw(edited.to_bytes(Compression::Raw).unwrap()).unwrap();
    let groups = |file: &Blend<'_>| {
        let mut groups = Vec::new();
        let count = file.visit_file_owners(|owner, group| {
            groups.push((owner, group.map(|(b, p)| (b, p.to_vec())).collect::<Vec<_>>()));
        });
        (count, groups)
    };
    assert_eq!(groups(&checkpoint), groups(&stream));
    assert!(edited.same_bytes(&stream));
    assert!(!edited.same_bytes(&blend));
    assert_eq!(edited.local_payload(object, address), Some([1].as_slice()));
    assert_eq!(edited.local_payload(scene, address), Some([2].as_slice()));
    assert_eq!(stream.local_payload(object, address), Some([1].as_slice()));
    assert_eq!(stream.local_payload(scene, address), Some([2].as_slice()));
    assert!(stream.get(0).is_none());
    assert!(stream.layout.unique_data.get().is_none());
    assert_eq!(stream.data(address), None);

    edited.apply_delta_in_place(BlockDelta {
        deleted_data: vec![(object, address)],
        ..Default::default()
    }).unwrap();
    assert_eq!(edited.local_payload(object, address), None);
    assert_eq!(edited.local_payload(scene, address), Some([2].as_slice()));
    assert_eq!(checkpoint.local_payload(object, address), Some([1].as_slice()));
    assert!(checkpoint.same_bytes(&stream));
    assert!(!checkpoint.same_bytes(&edited));
    let reopened = Blend::from_raw(edited.to_bytes(Compression::Raw).unwrap()).unwrap();
    assert_eq!(groups(&edited), groups(&reopened));
}

#[test]
fn duplicate_data_in_one_owner_reports_the_original_error() {
    let blend = Blend::parse(include_bytes!("../tests/instances.blend")).unwrap();
    let owner = blend.ids("OB").next().unwrap().old();
    for count in [2, 128] {
        let old = u64::MAX - count;
        let added = (old..old + count).map(|old| AddedBlockSpec {
            owner: Some(owner),
            code: *b"DATA",
            old,
            sdna: 0,
            count: 1,
            payload: vec![1].into(),
        }).collect();
        let edited = blend.with_delta(BlockDelta { added, ..Default::default() }).unwrap();
        let offset = edited.blocks().iter()
            .find(|block| block.old == old + count - 1).unwrap().start
            - edited.header().block_size();
        let mut bytes = edited.to_bytes(Compression::Raw).unwrap();
        {
            let reopened = Blend::parse(&bytes).unwrap();
            assert_eq!(reopened.local_payload(owner, old + count - 1), Some([1].as_slice()));
            assert!(reopened.layout.unique_data.get().is_none());
            if count > 2 {
                assert!(!reopened.layout.ordered_data.is_empty());
            }
        }
        bytes[offset + 8..offset + 16].copy_from_slice(&old.to_le_bytes());
        assert!(matches!(Blend::parse(&bytes), Err(Error::Invalid("duplicate DATA address within ID"))));
    }
}

#[test]
fn address_bands_keep_sparse_endpoints_and_scoped_duplicates() {
    let mut rows: Vec<_> = (1..=4096).map(|i| (u64::MAX - 2 * i, i as usize)).collect();
    rows.extend([(1, 4097), (1, 4098), (u64::MAX, 4099)]);
    let index = DataIndex::build(rows, 4100);
    assert_eq!(index.get(0), None);
    assert_eq!(index.get(1), Some(usize::MAX));
    assert_eq!(index.get(2), None);
    assert_eq!(index.get(u64::MAX - 42), Some(21));
    assert_eq!(index.get(u64::MAX - 41), None);
    assert_eq!(index.get(u64::MAX), Some(4099));
    assert!(index.repeated);
}

#[test]
fn stream_comparison_after_transient_data_edits_preserves_distinct_owners() -> Result<()> {
    let file = Blend::parse(include_bytes!("../tests/instances.blend"))?;
    let object = file.ids("OB").next().unwrap().old();
    let scene = file.ids("SC").next().unwrap().old();
    let address = file.blocks().iter().map(|block| block.old).max().unwrap() + 8;
    let data = |owner, old| AddedBlockSpec {
        owner: Some(owner), code: *b"DATA", old, count: 1, sdna: 0, payload: vec![71].into(),
    };
    let before = file.with_delta(BlockDelta { added: vec![data(object, address)], ..Default::default() })?;
    let added = before.with_delta(BlockDelta { added: vec![data(scene, address + 8)], ..Default::default() })?;
    let restored = added.with_delta(BlockDelta {
        deleted_data: vec![(scene, address + 8)], ..Default::default()
    })?;
    assert!(before.same_bytes(&restored) && restored.same_bytes(&before));
    assert_eq!(before.as_bytes(), restored.as_bytes());

    let moved = added.with_delta(BlockDelta {
        deleted_data: vec![(object, address)], ..Default::default()
    })?;
    assert!(!before.same_bytes(&moved) && !moved.same_bytes(&before));
    assert_ne!(before.as_bytes(), moved.as_bytes());
    Ok(())
}

#[test]
fn dense_data_addresses_survive_collisions_deletions_and_reload() -> Result<()> {
    let mut blend = Blend::parse(include_bytes!("../tests/instances.blend"))?;
    let object = blend.ids("OB").next().unwrap().old();
    let scene = blend.ids("SC").next().unwrap().old();
    let first = blend.blocks().iter().map(|block| block.old).max().unwrap() + 8;
    let data = |owner, old, byte| AddedBlockSpec {
        owner: Some(owner), code: *b"DATA", old, count: 1, sdna: 0, payload: vec![byte; 4].into(),
    };
    blend.apply_delta_in_place(BlockDelta {
        added: (0..96).map(|i| data(object, first + i * 8, i as u8)).collect(),
        ..Default::default()
    })?;
    let checkpoint = blend.clone_shared();
    let collision = first + 64 * 8;
    let deleted = first + 65 * 8;
    blend.apply_delta_in_place(BlockDelta {
        added: vec![data(scene, collision, 99)],
        deleted_data: vec![(object, deleted)],
        ..Default::default()
    })?;
    let reopened = Blend::from_raw(blend.to_bytes(Compression::Raw)?)?;
    for file in [&blend, &reopened] {
        assert_eq!(file.local_payload(object, collision), Some(&[64; 4][..]));
        assert_eq!(file.local_payload(scene, collision), Some(&[99; 4][..]));
        assert_eq!(file.local_payload(object, deleted), None);
        assert_eq!(file.local_payload(object, first + 66 * 8), Some(&[66; 4][..]));
    }
    assert_eq!(checkpoint.local_payload(object, deleted), Some(&[65; 4][..]));
    assert_eq!(checkpoint.local_payload(scene, collision), None);
    Ok(())
}

#[cfg(test)]
#[test]
fn pbt_no_arbitrary_caps_compressed_blend() {
    use flate2::{Compression, write::GzEncoder};
    let header = Header::parse(b"BLENDER17-01v0503").unwrap();
    let dna = compression::decode(include_bytes!("dna.bin.gz"), usize::MAX).unwrap();
    let mut out = GzEncoder::new(Vec::new(), Compression::fast());
    out.write_all(&header.encode().unwrap()).unwrap();
    for (code, len) in [(*b"TEST", 512 << 20), (*b"DNA1", dna.len()), (*b"ENDB", 0)] {
        let block = Block {
            code,
            old: 0,
            len,
            sdna: 0,
            count: usize::from(len > 0),
            start: 0,
        };
        out.write_all(&block.encode(header).unwrap()).unwrap();
        if &code == b"DNA1" {
            out.write_all(&dna).unwrap();
        } else if len > 0 {
            use std::io::Read;
            std::io::copy(&mut std::io::repeat(0).take(len as u64), &mut out).unwrap();
        }
    }
    let bytes = out.finish().unwrap();
    assert!(Blend::parse_with_limit(&bytes, 4096).is_err());
    let file = Blend::parse(&bytes).unwrap();
    assert!(file.as_bytes().len() > 512 << 20);
    assert_eq!(file.blocks()[0].len, 512 << 20);
}

#[cfg(test)]
#[test]
fn write_to_matches_as_bytes_without_materializing() {
    let header = Header::parse(b"BLENDER17-01v0503").unwrap();
    let dna = compression::decode(include_bytes!("dna.bin.gz"), usize::MAX).unwrap();
    let mut raw = Vec::new();
    raw.extend_from_slice(&header.encode().unwrap());
    let blocks: [([u8; 4], u64, Vec<u8>); 5] = [
        (*b"TX\0\0", 0x1000, vec![0x11; 32]),
        (*b"TX\0\0", 0x2000, vec![0x22; 48]),
        (*b"TX\0\0", 0x3000, vec![0x33; 16]),
        (*b"DNA1", 0, dna.into_owned()),
        (*b"ENDB", 0, Vec::new()),
    ];
    for (code, old, payload) in &blocks {
        let block = Block {
            code: *code,
            old: *old,
            len: payload.len(),
            sdna: 0,
            count: usize::from(!payload.is_empty()),
            start: 0,
        };
        raw.extend_from_slice(&block.encode(header).unwrap());
        raw.extend_from_slice(payload);
    }

    // Owned raw parse avoids copying and keeps the exact byte pointer.
    let owned_copy = raw.clone();
    let ptr = owned_copy.as_ptr();
    let base = Blend::from_owned_bytes(owned_copy, usize::MAX).unwrap();
    assert_eq!(base.as_bytes().as_ptr(), ptr);
    assert!(!base.has_materialized_bytes());
    assert_eq!(base.serialized_len(), raw.len());
    assert!(base.eq_bytes(&raw));
    assert!(base.same_backing(&base.clone_shared()));

    // Non-structural overlay (multiple out-of-order base overrides).
    let b0 = base.blocks()[0].start;
    let b2 = base.blocks()[2].start;
    let patched = base
        .with_block_overrides([(b2, vec![0xCC; 16]), (b0, vec![0xAA; 32])])
        .unwrap();
    assert!(!patched.has_materialized_bytes());
    assert!(!patched.same_backing(&base));
    let mut streamed = Vec::new();
    patched.write_to(&mut streamed).unwrap();
    assert!(!patched.has_materialized_bytes());
    assert_eq!(streamed.len(), patched.serialized_len());
    assert!(patched.eq_bytes(&streamed));
    assert!(!patched.eq_bytes(&raw));
    let mut flipped = streamed.clone();
    flipped[b2 + 3] ^= 0x01;
    assert!(!patched.eq_bytes(&flipped));
    assert!(!patched.has_materialized_bytes());
    // to_bytes(Raw) and write(Raw) must not populate materialized_bytes either.
    assert_eq!(patched.to_bytes(Compression::Raw).unwrap(), streamed);
    assert!(!patched.has_materialized_bytes());
    // Compare against as_bytes() and an independent reference copy.
    let mut expected = raw.clone();
    expected[b0..b0 + 32].fill(0xAA);
    expected[b2..b2 + 16].fill(0xCC);
    assert_eq!(streamed, expected);
    assert_eq!(streamed.as_slice(), patched.as_bytes());
    assert!(patched.has_materialized_bytes());

    // Structural overlay: override + delete + add.
    let structural = base
        .with_delta(BlockDelta {
            added: vec![AddedBlockSpec {
                owner: None,
                code: *b"TX\0\0",
                old: 0x4000,
                sdna: 0,
                count: 1,
                payload: vec![0x44; 24].into(),
            }],
            deleted_ids: vec![0x2000],
            changed_ids: vec![(0x1000, vec![0x55; 32])],
            ..Default::default()
        })
        .unwrap();
    assert!(!structural.has_materialized_bytes());
    let mut s_out = Vec::new();
    structural.write_to(&mut s_out).unwrap();
    assert!(!structural.has_materialized_bytes());
    assert_eq!(s_out.len(), structural.serialized_len());
    assert!(structural.eq_bytes(&s_out));
    assert!(!structural.eq_bytes(&raw));
    assert!(!structural.has_materialized_bytes());
    assert_eq!(s_out.as_slice(), structural.as_bytes());
    assert!(structural.has_materialized_bytes());
    // Re-parse the streamed structural output to verify valid block framing.
    let reparsed = Blend::from_owned_bytes(s_out, usize::MAX).unwrap();
    let test_olds: Vec<u64> = reparsed
        .blocks()
        .iter()
        .filter(|b| &b.code == b"TX\0\0")
        .map(|b| b.old)
        .collect();
    assert_eq!(test_olds, vec![0x1000, 0x3000, 0x4000]);
}
