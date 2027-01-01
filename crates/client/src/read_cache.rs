//! Bounded session data which can be fetched again from Steam.
//! Recency here is only an eviction order, not authority, TTL or freshness.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Debug)]
pub struct ReadCache<K, V, const LIMIT: usize> {
    entries: HashMap<K, (V, AtomicU64)>,
    clock: AtomicU64,
    // get_or_default returns a mutable reference even for a disabled cache.
    // Keep at most one temporary, unkeyed value rather than admitting entries.
    disabled_default: Option<Box<V>>,
}

fn remember_touch(touched: &AtomicU64, tick: u64) {
    // A reader can acquire its tick before another reader and publish it
    // afterwards. Never let that delayed touch make the entry older again.
    touched.fetch_max(tick, Relaxed);
}

impl<K, V, const LIMIT: usize> Default for ReadCache<K, V, LIMIT> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            clock: AtomicU64::new(0),
            disabled_default: None,
        }
    }
}

impl<K: Clone + Eq + Hash, V: Clone, const LIMIT: usize> Clone for ReadCache<K, V, LIMIT> {
    fn clone(&self) -> Self {
        let mut next = 0_u64;
        let entries = self.entries.iter()
            .map(|(key, (value, touched))| {
                let tick = touched.load(Relaxed);
                next = next.max(tick.saturating_add(1));
                (key.clone(), (value.clone(), AtomicU64::new(tick)))
            })
            .collect();
        Self {
            entries,
            // Relaxed observations of the counters need not form one
            // snapshot. The clone must still issue ticks above copied ones.
            clock: AtomicU64::new(next.max(self.clock.load(Relaxed))),
            disabled_default: None,
        }
    }
}

impl<K: Clone + Eq + Hash, V, const LIMIT: usize> ReadCache<K, V, LIMIT> {
    pub fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where K: Borrow<Q> {
        let (value, touched) = self.entries.get(key)?;
        remember_touch(touched, self.clock.fetch_add(1, Relaxed));
        Some(value)
    }

    pub fn contains_key<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where K: Borrow<Q> {
        self.entries.contains_key(key)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let (value, touched) = self.entries.get_mut(key)?;
        touched.store(self.clock.fetch_add(1, Relaxed), Relaxed);
        Some(value)
    }

    /// Inspect or maintain entry state without recording a cache hit.
    pub(crate) fn get_mut_without_touch(&mut self, key: &K) -> Option<&mut V> {
        self.entries.get_mut(key).map(|(value, _)| value)
    }

    // Only a new key at capacity can evict. Below capacity the insertion
    // or entry lookup below is the only hash-table probe.
    fn make_room(&mut self, key: &K) {
        if self.entries.len() >= LIMIT && !self.entries.contains_key(key)
            && let Some(oldest) = self.entries.iter()
                .min_by_key(|(_, (_, touched))| touched.load(Relaxed))
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
    }

    pub fn insert(&mut self, key: K, value: V) {
        if LIMIT == 0 {
            return;
        }
        self.make_room(&key);
        self.entries.insert(key, (value, AtomicU64::new(self.clock.fetch_add(1, Relaxed))));
    }

    pub fn get_or_default(&mut self, key: K) -> &mut V
    where V: Default {
        if LIMIT == 0 {
            return self.disabled_default.insert(Box::new(V::default())).as_mut();
        }
        self.make_room(&key);
        let tick = self.clock.fetch_add(1, Relaxed);
        let (value, touched) = self.entries
            .entry(key)
            .or_insert_with(|| (V::default(), AtomicU64::new(tick)));
        touched.store(tick, Relaxed);
        value
    }

    pub fn remove<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<V>
    where K: Borrow<Q> {
        self.entries.remove(key).map(|(value, _)| value)
    }

    pub fn retain(&mut self, mut f: impl FnMut(&K, &mut V) -> bool) {
        self.entries.retain(|key, (value, _)| f(key, value));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.disabled_default = None;
        *self.clock.get_mut() = 0;
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|(key, (value, _))| (key, value))
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.values().map(|(value, _)| value)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.entries.values_mut().map(|(value, _)| value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_replacements_keep_entries_recent() {
        let mut cache = ReadCache::<_, _, 2>::default();
        cache.insert(1, "one");
        cache.insert(2, "two");
        assert_eq!(cache.get(&1), Some(&"one"));
        cache.insert(3, "three");
        assert_eq!(cache.get(&2), None);
        cache.insert(1, "ONE");
        cache.insert(4, "four");
        assert_eq!(cache.get(&3), None);
        assert_eq!(cache.get(&1), Some(&"ONE"));
        assert_eq!(cache.get(&4), Some(&"four"));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn get_or_default_enforces_limit_without_panicking() {
        let mut cache = ReadCache::<u32, Vec<u32>, 2>::default();
        cache.get_or_default(1).push(10);
        cache.get_or_default(2).push(20);
        // Touch 1 so 2 becomes the oldest entry.
        assert_eq!(cache.get(&1).map(Vec::as_slice), Some(&[10][..]));
        cache.get_or_default(3).push(30);
        assert_eq!(cache.len(), 2);
        assert!(!cache.contains_key(&2));
        assert_eq!(cache.get(&1).map(Vec::as_slice), Some(&[10][..]));
        assert_eq!(cache.get(&3).map(Vec::as_slice), Some(&[30][..]));
    }

    #[test]
    fn zero_limit_cache_never_stores_inserted_entries() {
        let mut cache = ReadCache::<u32, &'static str, 0>::default();
        cache.insert(1, "dropped");
        assert!(cache.is_empty());
        assert_eq!(cache.get(&1), None);
    }

    #[test]
    fn default_access_still_respects_a_zero_limit_under_bulk_load() {
        let mut cache = ReadCache::<u32, Vec<u32>, 0>::default();
        for key in 0..4096 {
            let value = cache.get_or_default(key);
            assert!(value.is_empty());
            value.push(key);
            assert!(!cache.contains_key(&key));
            assert!(cache.get(&key).is_none());
        }
        assert!(cache.get_or_default(4095).is_empty());
        assert!(cache.is_empty());
        assert_eq!(cache.iter().count(), 0);
        assert!(cache.clone().disabled_default.is_none());
        cache.clear();
        assert!(cache.disabled_default.is_none());
    }

    #[test]
    fn a_delayed_reader_cannot_make_a_recent_entry_the_eviction_victim() {
        let mut cache = ReadCache::<u32, &str, 2>::default();
        cache.insert(1, "one");
        cache.insert(2, "two");

        let delayed = cache.clock.fetch_add(1, Relaxed);
        assert_eq!(cache.get(&2), Some(&"two"));
        assert_eq!(cache.get(&1), Some(&"one"));
        // Finish an older read of 1 after both newer touches.
        remember_touch(&cache.entries[&1].1, delayed);

        cache.insert(3, "three");
        assert!(cache.contains_key(&1));
        assert!(!cache.contains_key(&2));
    }

    #[test]
    fn cloned_clock_starts_after_every_observed_touch_and_clear_is_isolated() {
        let mut original = ReadCache::<u32, &str, 2>::default();
        original.insert(1, "old");
        original.insert(2, "kept");
        // Model a copy that observes a stamp ahead of its relaxed clock load.
        original.entries[&1].1.store(100, Relaxed);
        let mut snapshot = original.clone();
        assert_eq!(snapshot.clock.load(Relaxed), 101);
        assert_eq!(snapshot.get(&2), Some(&"kept"));
        snapshot.insert(3, "new");
        assert!(!snapshot.contains_key(&1));

        original.clear();
        assert_eq!(original.clock.load(Relaxed), 0);
        original.insert(2, "different session");
        assert_eq!(original.get(&2), Some(&"different session"));
        assert_eq!(snapshot.get(&2), Some(&"kept"));
    }

    #[test]
    fn concurrent_reads_are_lock_free_and_poison_free() {
        use std::sync::Arc;
        let mut cache = ReadCache::<u32, &'static str, 4>::default();
        cache.insert(1, "alpha");
        cache.insert(2, "beta");
        let shared = Arc::new(cache);
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let c = Arc::clone(&shared);
                std::thread::spawn(move || {
                    for _ in 0..64 {
                        assert_eq!(c.get(&1), Some(&"alpha"));
                        assert_eq!(c.get(&2), Some(&"beta"));
                        assert!(c.contains_key(&(1 + (i % 2))));
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("reader thread should never panic");
        }
    }

    #[test]
    fn full_cache_keeps_hot_keys_after_concurrent_hits_and_repeated_misses() {
        use std::sync::{Arc, Barrier};

        let mut cache = ReadCache::<Arc<str>, u8, 4>::default();
        let hot_a = Arc::<str>::from("hot-a");
        let hot_b = Arc::<str>::from("hot-b");
        let absent = Arc::<str>::from("absent");
        cache.insert(Arc::clone(&hot_a), 1);
        cache.insert(Arc::clone(&hot_b), 2);
        cache.insert(Arc::from("cold-a"), 3);
        cache.insert(Arc::from("cold-b"), 4);
        let key_owners = || [&hot_a, &hot_b, &absent].map(Arc::strong_count);
        let owners_before = key_owners();

        let start = Barrier::new(3);
        std::thread::scope(|scope| {
            let (cache, start) = (&cache, &start);
            for (key, expected) in [(&hot_a, Some(1)), (&hot_b, Some(2)), (&absent, None)] {
                scope.spawn(move || {
                    start.wait();
                    for _ in 0..4096 {
                        assert_eq!(cache.get(key).copied(), expected);
                    }
                });
            }
        });
        assert_eq!(key_owners(), owners_before, "reads retained key owners");
        let before_misses = cache.clock.load(Relaxed);
        for _ in 0..4096 {
            assert!(cache.get("absent").is_none());
        }
        assert_eq!(
            cache.clock.load(Relaxed),
            before_misses,
            "misses issued touches"
        );

        cache.insert(Arc::from("next"), 5);
        assert!(!cache.contains_key("cold-a"));
        // A presence probe must not refresh the remaining cold thumbnail.
        assert!(cache.contains_key("cold-b"));
        *cache.get_or_default(Arc::from("last")) = 6;
        assert!(!cache.contains_key("cold-b"));
        assert_eq!(cache.iter().count(), 4);
        for (key, value) in [("hot-a", 1), ("hot-b", 2), ("next", 5), ("last", 6)] {
            assert_eq!(cache.get(key), Some(&value));
        }
    }

    #[test]
    fn late_reads_of_a_cleared_snapshot_do_not_refresh_a_reused_key() {
        let mut cache = ReadCache::<u32, &str, 2>::default();
        cache.insert(7, "old");
        cache.insert(8, "old sibling");
        for _ in 0..512 {
            assert_eq!(cache.get(&7), Some(&"old"));
        }
        // clear needs exclusive access. The reader that can finish later owns
        // a snapshot, not a reference into the cache being cleared.
        let old = cache.clone();
        std::thread::scope(|scope| {
            let (release, after_reopen) = std::sync::mpsc::sync_channel(0);
            scope.spawn(move || {
                after_reopen.recv().unwrap();
                for _ in 0..512 {
                    assert_eq!(old.get(&7), Some(&"old"));
                }
            });
            cache.clear();
            assert!(cache.is_empty());
            assert!(cache.get(&7).is_none());
            cache.insert(7, "new");
            cache.insert(9, "new sibling");
            release.send(()).unwrap();
        });

        // Key 7 was hottest in the old snapshot but coldest in the new cache.
        cache.insert(10, "incoming");
        assert!(cache.get(&7).is_none());
        assert!(cache.get(&8).is_none());
        assert_eq!(cache.get(&9), Some(&"new sibling"));
        assert_eq!(cache.get(&10), Some(&"incoming"));
    }
}
