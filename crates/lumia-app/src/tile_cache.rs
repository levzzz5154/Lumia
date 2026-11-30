use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use lumia_core::TileCoordinate;

pub(crate) struct TileCache<T> {
    entries: HashMap<TileCoordinate, CacheEntry<T>>,
    max_bytes: usize,
    used_bytes: usize,
    clock: AtomicU64,
}

struct CacheEntry<T> {
    value: T,
    bytes: usize,
    last_used: AtomicU64,
}

impl<T> TileCache<T> {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_bytes,
            used_bytes: 0,
            clock: AtomicU64::new(0),
        }
    }

    fn next_tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    }

    pub(crate) fn insert(&mut self, key: TileCoordinate, value: T, bytes: usize) -> Vec<T> {
        let mut evicted = Vec::new();
        if bytes > self.max_bytes {
            evicted.push(value);
            return evicted;
        }
        if let Some(previous) = self.entries.remove(&key) {
            self.used_bytes -= previous.bytes;
            evicted.push(previous.value);
        }
        let tick = self.next_tick();
        self.used_bytes += bytes;
        self.entries.insert(
            key,
            CacheEntry {
                value,
                bytes,
                last_used: AtomicU64::new(tick),
            },
        );
        while self.used_bytes > self.max_bytes {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used.load(Ordering::Relaxed))
                .map(|(key, _)| *key)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.used_bytes -= removed.bytes;
                evicted.push(removed.value);
            }
        }
        evicted
    }

    pub(crate) fn get(&self, key: &TileCoordinate) -> Option<&T> {
        let entry = self.entries.get(key)?;
        entry.last_used.store(self.next_tick(), Ordering::Relaxed);
        Some(&entry.value)
    }

    pub(crate) fn clear(&mut self) -> Vec<T> {
        let values = self.entries.drain().map(|(_, entry)| entry.value).collect();
        self.used_bytes = 0;
        values
    }

    pub(crate) fn contains(&self, key: &TileCoordinate) -> bool {
        self.entries.contains_key(key)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) const fn used_bytes(&self) -> usize {
        self.used_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumia_core::TileCoordinate;

    #[test]
    fn lru_evicts_oldest_tiles_to_stay_within_budget() {
        let mut cache = TileCache::new(10);
        let first = TileCoordinate::new(0, 0, 0);
        let second = TileCoordinate::new(0, 1, 0);
        let third = TileCoordinate::new(0, 2, 0);
        cache.insert(first, 1_u8, 4);
        cache.insert(second, 2_u8, 4);
        assert_eq!(cache.get(&first), Some(&1));
        cache.insert(third, 3_u8, 4);
        assert!(cache.contains(&first));
        assert!(!cache.contains(&second));
        assert!(cache.contains(&third));
        assert_eq!(cache.used_bytes(), 8);
    }

    #[test]
    fn touching_visible_tile_via_shared_ref_keeps_it_over_newer_prefetch_tile() {
        let mut cache = TileCache::new(8);
        let visible = TileCoordinate::new(0, 0, 0);
        let prefetch = TileCoordinate::new(0, 1, 0);
        let newer = TileCoordinate::new(0, 2, 0);
        cache.insert(visible, 10_u8, 4);
        cache.insert(prefetch, 20_u8, 4);

        // Production render reads via `&self` without `&mut self`.
        let shared: &TileCache<u8> = &cache;
        assert_eq!(shared.get(&visible), Some(&10));

        let evicted = cache.insert(newer, 30_u8, 4);
        assert_eq!(evicted, vec![20]);
        assert!(cache.contains(&visible));
        assert!(!cache.contains(&prefetch));
        assert!(cache.contains(&newer));
    }

    #[test]
    fn oversized_item_is_not_cached() {
        let mut cache = TileCache::new(4);
        cache.insert(TileCoordinate::new(0, 0, 0), 1_u8, 5);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.used_bytes(), 0);
    }
}
