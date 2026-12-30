use super::{Payload, Slab};
use crate::{Error, H, wire::{self, Entry}};
use blake3::hazmat::{HasherExt, Mode, left_subtree_len, merge_subtrees_non_root, merge_subtrees_root};
use im::{OrdMap, ordmap::DiffItem};
use std::{ops::Range, sync::{Arc, OnceLock}};

pub const PAGE: usize = 4096;
pub(super) const HASH_TREE_MIN: usize = 64 * 1024;

#[derive(Debug)]
pub(super) struct HashTree {
    cv: H,
    children: Option<[Arc<HashTree>; 2]>,
}

impl HashTree {
    pub(super) fn dense(entry: Entry, bytes: &[u8]) -> Arc<Self> {
        Self::build(entry, 0..wire::SLAB_HASH_PREFIX_LEN + bytes.len(), bytes)
    }

    fn build(entry: Entry, span: Range<usize>, bytes: &[u8]) -> Arc<Self> {
        if span.len() <= PAGE {
            let data = span.start.saturating_sub(wire::SLAB_HASH_PREFIX_LEN)
                ..span.end - wire::SLAB_HASH_PREFIX_LEN;
            return Self::leaf_bytes(entry, span.start, &bytes[data]);
        }
        let split = span.start + left_subtree_len(span.len() as u64) as usize;
        let left = span.start..split;
        let right = split..span.end;
        let (a, b) = if span.len() >= crate::PARALLEL_BYTES {
            rayon::join(|| Self::build(entry, left, bytes), || Self::build(entry, right, bytes))
        } else {
            (Self::build(entry, left, bytes), Self::build(entry, right, bytes))
        };
        Self::parent(a, b)
    }

    fn leaf(entry: Entry, span: Range<usize>, read: &impl Fn(usize, &mut [u8])) -> Arc<Self> {
        let start = span.start.saturating_sub(wire::SLAB_HASH_PREFIX_LEN);
        let end = span.end - wire::SLAB_HASH_PREFIX_LEN;
        let mut scratch = [0; PAGE];
        let bytes = &mut scratch[..end - start];
        read(start, bytes);
        Self::leaf_bytes(entry, span.start, bytes)
    }

    fn leaf_bytes(entry: Entry, offset: usize, bytes: &[u8]) -> Arc<Self> {
        let mut hasher = if offset == 0 {
            wire::slab_hasher(entry.kind, entry.format, entry.stride, entry.count, entry.byte_len)
        } else {
            let mut h = blake3::Hasher::new();
            h.set_input_offset(offset as u64);
            h
        };
        let cv = hasher.update(bytes).finalize_non_root();
        Arc::new(Self { cv, children: None })
    }

    fn parent(a: Arc<Self>, b: Arc<Self>) -> Arc<Self> {
        let cv = merge_subtrees_non_root(&a.cv, &b.cv, Mode::Hash);
        Arc::new(Self { cv, children: Some([a, b]) })
    }

    pub(super) fn root(&self) -> H {
        let [a, b] = self.children.as_ref().expect("large column has a BLAKE3 parent");
        merge_subtrees_root(&a.cv, &b.cv, Mode::Hash).into()
    }

    fn replace(tree: &Arc<Self>, entry: Entry, span: Range<usize>, dirty: &[usize], read: &impl Fn(usize, &mut [u8])) -> Arc<Self> {
        if dirty.is_empty() { return tree.clone(); }
        let Some([a, b]) = &tree.children else { return Self::leaf(entry, span, read) };
        let split = span.start + left_subtree_len(span.len() as u64) as usize;
        let mid = dirty.partition_point(|&at| at < split);
        Self::parent(
            Self::replace(a, entry, span.start..split, &dirty[..mid], read),
            Self::replace(b, entry, split..span.end, &dirty[mid..], read),
        )
    }
}

/// Immutable float column. Every page outside the overlay pins the original slab.
#[derive(Debug)]
pub(super) struct FloatPages {
    base: Arc<Slab>,
    overrides: OrdMap<usize, Arc<Vec<u8>>>,
    flat: OnceLock<Vec<u8>>,
}

impl FloatPages {
    pub(super) fn read_at(&self, offset: usize, mut dst: &mut [u8]) {
        let mut at = offset;
        while !dst.is_empty() {
            let page = at / PAGE * PAGE;
            let count = dst.len().min(PAGE - at % PAGE);
            let (head, tail) = dst.split_at_mut(count);
            let source = self.page(page);
            head.copy_from_slice(&source[at - page..at - page + count]);
            dst = tail;
            at += count;
        }
    }

    fn base_page(&self, page: usize) -> &[u8] {
        let bytes = self.base.bytes();
        &bytes[page..(page + PAGE).min(bytes.len())]
    }

    fn page(&self, page: usize) -> &[u8] {
        self.overrides.get(&page).map_or_else(|| self.base_page(page), |bytes| bytes)
    }

    pub(super) fn bytes(&self) -> &[u8] {
        self.flat.get_or_init(|| {
            let mut bytes = self.base.bytes().to_vec();
            for (&offset, page) in &self.overrides {
                bytes[offset..offset + page.len()].copy_from_slice(page);
            }
            bytes
        })
    }

    pub(super) fn patch(previous: &Arc<Slab>, rows: &[(usize, [f32; 3])]) -> Result<Slab, Error> {
        let entry = previous.entry;
        let len = usize::try_from(entry.byte_len).map_err(|_| Error::Size)?;
        let (base, overrides) = match &previous.bytes {
            Payload::FloatPages(pages) => (pages.base.clone(), pages.overrides.clone()),
            _ => (previous.clone(), OrdMap::new()),
        };
        let mut pages = Self { base, overrides, flat: OnceLock::new() };
        let mut dirty = Vec::new();
        let mut hash_pages = Vec::new();
        for &(row, values) in rows {
            let offset = row.checked_mul(12).filter(|&at| at <= len.saturating_sub(12)).ok_or(Error::Size)?;
            if len < 12 || values.iter().any(|v| !v.is_finite()) {
                return Err(Error::Invalid("invalid float patch row"));
            }
            let words = values.map(|v| if v == 0. { 0f32.to_le_bytes() } else { v.to_le_bytes() });
            let canonical = words.as_flattened();
            let mut prior = [0; 12];
            pages.read_at(offset, &mut prior);
            if canonical == prior { continue; }
            let mut data = canonical;
            let mut at = offset;
            while !data.is_empty() {
                let page = at / PAGE * PAGE;
                let rel = at - page;
                let count = data.len().min(PAGE - rel);
                let (head, tail) = data.split_at(count);
                let base = &pages.base;
                let current = pages.overrides.entry(page).or_insert_with(|| {
                    let bytes = base.bytes();
                    Arc::new(bytes[page..(page + PAGE).min(bytes.len())].to_vec())
                });
                Arc::make_mut(current)[rel..rel + count].copy_from_slice(head);
                dirty.push(page);
                data = tail;
                at += count;
            }
            let start = (offset + wire::SLAB_HASH_PREFIX_LEN) / PAGE * PAGE;
            let end = (offset + wire::SLAB_HASH_PREFIX_LEN + 11) / PAGE * PAGE;
            hash_pages.extend([start, end]);
        }
        dirty.sort_unstable();
        dirty.dedup();
        for page in dirty {
            if pages.page(page) == pages.base_page(page) { pages.overrides.remove(&page); }
        }
        hash_pages.sort_unstable();
        hash_pages.dedup();
        let tree = previous.tree.get_or_init(|| HashTree::dense(entry, previous.bytes()));
        let tree = HashTree::replace(tree, entry, 0..len + wire::SLAB_HASH_PREFIX_LEN, &hash_pages,
            &|offset, out| pages.read_at(offset, out));
        let next = Entry { hash: tree.root(), ..entry };
        Ok(Slab { entry: next, bytes: Payload::FloatPages(pages), summary: OnceLock::from(0), tree: OnceLock::from(tree) })
    }

    pub(super) fn visit_changes(&self, old: &Slab, mut visit: impl FnMut(usize, &[u8]) -> bool) -> Option<bool> {
        let prior = match &old.bytes {
            Payload::FloatPages(prior) if prior.base.entry.hash == self.base.entry.hash => Some(prior),
            Payload::FloatPages(_) => return None,
            _ if old.entry.hash == self.base.entry.hash => None,
            _ => return None,
        };
        Some(if let Some(prior) = prior {
            prior.overrides.diff(&self.overrides).all(|row| {
                let page = *match row {
                    DiffItem::Add(k, _) | DiffItem::Remove(k, _) => k,
                    DiffItem::Update { old: (k, _), .. } => k,
                };
                let next = self.page(page);
                next == prior.page(page) || visit(page, next)
            })
        } else {
            self.overrides.iter().all(|(&page, bytes)| visit(page, bytes))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_float_pages_retain_standard_bsg1_wire_digest() {
        for len in [HASH_TREE_MIN + 8, 98_304, 131_064, 131_076] {
            let mut bytes = vec![0; len];
            let entry = Entry { kind: 13, format: 7, stride: 12, count: len as u64 / 12, byte_len: len as u64,
                hash: wire::slab_hash(13, 7, 12, len as u64 / 12, &bytes) };
            let original = Arc::new(Slab { entry, bytes: Payload::Bytes(bytes.clone()), summary: OnceLock::from(0), tree: OnceLock::new() });
            let last = len / 12 - 1;
            let first = Arc::new(FloatPages::patch(&original, &[(341, [-0., 3.5, -7.]), (last, [4., 5., 6.])]).unwrap());
            let next = FloatPages::patch(&first, &[(0, [9., 8., 7.]), (last, [0.; 3])]).unwrap();
            for (i, row) in [(0, [9f32, 8., 7.]), (341, [0., 3.5, -7.])] {
                bytes[i*12..i*12+12].copy_from_slice(row.map(f32::to_le_bytes).as_flattened());
            }
            assert_eq!(next.entry.hash, wire::slab_hash(13, 7, 12, entry.count, &bytes));
            assert_eq!(next.bytes(), bytes);
            let mut replay = first.bytes().to_vec();
            assert_eq!(next.visit_column_pages(&first, |start, data| {
                replay[start..start + data.len()].copy_from_slice(data);
                true
            }), Some(true));
            assert_eq!(replay, bytes);
        }
    }
}
