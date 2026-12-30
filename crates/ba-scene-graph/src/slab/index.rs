use super::Slab;
use crate::H;
use im::{OrdMap, Vector};
use std::{iter::FusedIterator, sync::Arc};

pub(super) type Item = (H, Arc<Slab>);

#[derive(Clone, Debug, Default)]
pub(crate) struct Slabs {
    small: OrdMap<H, Arc<Slab>>,
    buckets: Vector<Option<Bucket>>,
    len: usize,
}

#[derive(Clone, Debug)]
enum Bucket {
    Sorted(Arc<Vec<Item>>),
    Tree(OrdMap<H, Arc<Slab>>),
}

// Bucket by the first 12 digest bits. Unusually clustered digests still use
// a persistent tree, so a patch never needs to copy an unbounded bucket.
const BUCKET_SIZE: usize = 128;
fn prefix(h: &H) -> usize {
    usize::from(u16::from_be_bytes([h[0], h[1]]) >> 4)
}

impl Slabs {
    pub(super) fn from_bulk(mut items: Vec<Item>) -> Self {
        use rayon::prelude::*;
        let len = items.len();
        if len < super::BATCH_ROWS {
            return Self { small: items.into_iter().collect(), len, ..Self::default() };
        }
        items.par_sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        let mut items = items.into_iter().peekable();
        let mut buckets = vec![None; 1 << 12];
        while let Some(first) = items.next() {
            let key = prefix(&first.0);
            let mut bucket = vec![first];
            while let Some(item) = items.next_if(|(hash, _)| prefix(hash) == key) {
                bucket.push(item);
            }
            buckets[key] = Some(Bucket::new(bucket));
        }
        Self { small: OrdMap::new(), buckets: buckets.into_iter().collect(), len }
    }

    pub(crate) fn len(&self) -> usize { self.len }

    pub(crate) fn get(&self, hash: &H) -> Option<&Arc<Slab>> {
        if self.buckets.is_empty() {
            return self.small.get(hash);
        }
        match self.buckets.get(prefix(hash))?.as_ref()? {
            Bucket::Sorted(items) => Some(&items[search(items, hash).ok()?].1),
            Bucket::Tree(items) => items.get(hash),
        }
    }

    pub(super) fn contains_key(&self, hash: &H) -> bool { self.get(hash).is_some() }

    pub(super) fn insert(&mut self, hash: H, slab: Arc<Slab>) {
        if self.buckets.is_empty() {
            self.len += usize::from(self.small.insert(hash, slab).is_none());
            return;
        }
        let key = prefix(&hash);
        let bucket = self.buckets.get_mut(key).unwrap().get_or_insert_with(|| Bucket::new(Vec::new()));
        let added = match bucket {
            Bucket::Sorted(items) => match search(items, &hash) {
                Ok(at) => { Arc::make_mut(items)[at].1 = slab; false }
                Err(at) => {
                    Arc::make_mut(items).insert(at, (hash, slab));
                    if items.len() > BUCKET_SIZE {
                        *bucket = Bucket::Tree(std::mem::take(Arc::make_mut(items)).into_iter().collect());
                    }
                    true
                }
            },
            Bucket::Tree(items) => items.insert(hash, slab).is_none(),
        };
        self.len += usize::from(added);
    }

    pub(super) fn or_insert_with(&mut self, hash: H, make: impl FnOnce() -> Arc<Slab>) {
        if self.buckets.is_empty() {
            let before = self.small.len();
            self.small.entry(hash).or_insert_with(make);
            self.len += self.small.len() - before;
        } else if !self.contains_key(&hash) {
            self.insert(hash, make());
        }
    }

    pub(super) fn remove(&mut self, hash: &H) -> Option<Arc<Slab>> {
        let removed = if self.buckets.is_empty() {
            self.small.remove(hash)?
        } else {
            let key = prefix(hash);
            let bucket = self.buckets.get_mut(key)?;
            let (slab, empty) = match bucket.as_mut()? {
                Bucket::Sorted(items) => {
                    let at = search(items, hash).ok()?;
                    let slab = Arc::make_mut(items).remove(at).1;
                    (slab, items.is_empty())
                }
                Bucket::Tree(items) => (items.remove(hash)?, items.is_empty()),
            };
            if empty { *bucket = None; }
            slab
        };
        self.len -= 1;
        Some(removed)
    }

    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = (&H, &Arc<Slab>)> {
        let buckets = self.buckets.iter().flatten().flat_map(|bucket| match bucket {
            Bucket::Sorted(items) => rayon::iter::Either::Left(items.iter().map(|(h, slab)| (h, slab))),
            Bucket::Tree(items) => rayon::iter::Either::Right(items.iter()),
        });
        Counted(self.small.iter().chain(buckets), self.len)
    }

    pub(crate) fn keys(&self) -> impl ExactSizeIterator<Item = &H> {
        self.iter().map(|(hash, _)| hash)
    }

    pub(super) fn into_items(self) -> impl Iterator<Item = Item> {
        self.small.into_iter().chain(self.buckets.into_iter().flatten().flat_map(|bucket| match bucket {
            Bucket::Sorted(items) => rayon::iter::Either::Left(Arc::unwrap_or_clone(items).into_iter()),
            Bucket::Tree(items) => rayon::iter::Either::Right(items.into_iter()),
        }))
    }
}

impl Bucket {
    fn new(items: Vec<Item>) -> Self {
        if items.len() <= BUCKET_SIZE {
            Self::Sorted(Arc::new(items))
        } else {
            Self::Tree(items.into_iter().collect())
        }
    }
}

fn search(items: &[Item], hash: &H) -> Result<usize, usize> {
    items.binary_search_by(|(key, _)| key.cmp(hash))
}

struct Counted<I>(I, usize);
impl<I: Iterator> Iterator for Counted<I> {
    type Item = I::Item;
    fn next(&mut self) -> Option<Self::Item> {
        let item = self.0.next()?;
        self.1 -= 1;
        Some(item)
    }
    fn size_hint(&self) -> (usize, Option<usize>) { (self.1, Some(self.1)) }
}
impl<I: Iterator> ExactSizeIterator for Counted<I> {}
impl<I: FusedIterator> FusedIterator for Counted<I> {}
