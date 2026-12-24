use std::{collections::{BTreeMap, HashMap}, hash::Hash};

/// Process-wide caches account for both entry count and retained payload bytes.
pub struct Lru<K, V> {
    entries: HashMap<K, (usize, u64, V)>,
    age: BTreeMap<u64, K>,
    clock: u64,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl<K: Copy + Eq + Hash, V: Clone> Lru<K, V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            age: BTreeMap::new(),
            clock: 0,
            bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    pub fn get(&mut self, key: &K) -> Option<V> {
        let (_, age, value) = self.entries.get_mut(key)?;
        self.age.remove(age);
        self.clock += 1;
        *age = self.clock;
        self.age.insert(*age, *key);
        Some(value.clone())
    }

    pub fn insert(&mut self, key: K, value: V, bytes: usize) {
        if bytes > self.max_bytes || self.get(&key).is_some() {
            return;
        }
        while self.entries.len() >= self.max_entries || bytes > self.max_bytes - self.bytes {
            let (_, oldest) = self.age.pop_first().expect("nonempty cache");
            let (size, _, _) = self.entries.remove(&oldest).expect("indexed cache entry");
            self.bytes -= size;
        }
        self.clock += 1;
        self.age.insert(self.clock, key);
        self.entries.insert(key, (bytes, self.clock, value));
        self.bytes += bytes;
    }
}
