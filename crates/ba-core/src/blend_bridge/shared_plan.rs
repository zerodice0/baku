use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
};

struct Entry<K, V> {
    key: K,
    result: Arc<OnceLock<(V, usize)>>,
}

/// Share an immutable plan across workers. Each key is built only once at a
/// time, and a costly build does not hold the lock for unrelated keys.
pub(super) struct SharedPlans<K, V> {
    entries: Mutex<VecDeque<Entry<K, V>>>,
    max_bytes: usize,
    max_entries: usize,
}

impl<K, V: Clone> SharedPlans<K, V> {
    pub(super) const fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self { entries: Mutex::new(VecDeque::new()), max_bytes, max_entries }
    }

    pub(super) fn get(
        &self,
        matches: impl Fn(&K) -> bool,
        key: impl FnOnce() -> K,
        build: impl FnOnce() -> (V, usize),
    ) -> V {
        let result = {
            let mut entries = self.entries.lock().unwrap_or_else(|err| err.into_inner());
            let entry = if let Some(index) = entries.iter().position(|entry| matches(&entry.key)) {
                let entry = entries.remove(index).unwrap();
                if let Some((value, _)) = entry.result.get() {
                    let value = value.clone();
                    entries.push_front(entry);
                    return value;
                }
                entry
            } else {
                Entry { key: key(), result: Arc::new(OnceLock::new()) }
            };
            let result = Arc::clone(&entry.result);
            entries.push_front(entry);
            result
        };
        let value = &result.get_or_init(build).0;
        {
            let mut entries = self.entries.lock().unwrap_or_else(|err| err.into_inner());
            let mut count = 0;
            let mut bytes = 0usize;
            entries.retain(|entry| {
                let Some((_, size)) = entry.result.get() else { return true };
                if count == self.max_entries || *size > self.max_bytes - bytes {
                    return false;
                }
                count += 1;
                bytes += size;
                true
            });
        }
        value.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, atomic::{AtomicUsize, Ordering}};

    #[test]
    fn concurrent_requests_share_one_build_until_evicted() {
        let plans = SharedPlans::new(1, 2);
        let builds = AtomicUsize::new(0);
        let start = Barrier::new(8);
        let get = |key| plans.get(|&id| id == key, || key, || {
            builds.fetch_add(1, Ordering::Relaxed);
            (Arc::new(key), 1)
        });
        std::thread::scope(|scope| {
            let requests: Vec<_> = (0..8).map(|_| scope.spawn(|| {
                start.wait();
                get(1)
            })).collect();
            let shared = requests.into_iter().map(|job| job.join().unwrap()).collect::<Vec<_>>();
            assert!(shared.iter().all(|value| Arc::ptr_eq(value, &shared[0])));
        });
        assert_eq!(builds.load(Ordering::Relaxed), 1);
        let first = get(1);
        assert_eq!(*get(2), 2);
        assert!(!Arc::ptr_eq(&first, &get(1)));
    }
}
