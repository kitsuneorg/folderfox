//! Byte-budgeted RAM LRU cache for thumbnails (`FEN-030.1`).
//!
//! Cache key incorporates file identity, modification time, byte size, target
//! thumbnail pixel size, and decoder version so stale thumbnails are never
//! served after edits or decoder upgrades.

use std::collections::{HashMap, VecDeque};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub identity: String,
    pub mtime_secs: u64,
    pub file_size: u64,
    pub target_px: u32,
    pub decoder_version: u16,
}

struct Entry<V> {
    value: V,
    bytes: usize,
    stamp: u64,
}

/// Bounded RAM LRU cache with strict byte budget.
pub struct ByteLruCache<V> {
    max_bytes: usize,
    used_bytes: usize,
    clock: u64,
    map: HashMap<ThumbKey, Entry<V>>,
    order: VecDeque<(ThumbKey, u64)>,
}

impl<V> ByteLruCache<V> {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            used_bytes: 0,
            clock: 0,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get(&mut self, key: &ThumbKey) -> Option<&V> {
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        if let Some(e) = self.map.get_mut(key) {
            e.stamp = stamp;
            self.order.push_back((key.clone(), stamp));
            if self.order.len() > self.map.len().saturating_mul(2).saturating_add(64) {
                self.compact_order();
            }
            return self.map.get(key).map(|e| &e.value);
        }
        None
    }

    /// Inserts `value` with weight `bytes`, evicting least-recently-used entries
    /// until `used_bytes <= max_bytes`. Items larger than `max_bytes` are ignored.
    pub fn insert(&mut self, key: ThumbKey, value: V, bytes: usize) {
        if bytes > self.max_bytes {
            return;
        }
        if let Some(old) = self.map.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
        }
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        self.map.insert(key.clone(), Entry { value, bytes, stamp });
        self.used_bytes += bytes;
        self.order.push_back((key, stamp));
        self.evict_over_budget();
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.used_bytes = 0;
    }

    fn compact_order(&mut self) {
        let map = &self.map;
        self.order.retain(|(k, stamp)| map.get(k).is_some_and(|e| e.stamp == *stamp));
    }

    fn evict_over_budget(&mut self) {
        while self.used_bytes > self.max_bytes {
            let Some((k, stamp)) = self.order.pop_front() else {
                break;
            };
            if self.map.get(&k).is_some_and(|e| e.stamp == stamp)
                && let Some(removed) = self.map.remove(&k)
            {
                self.used_bytes = self.used_bytes.saturating_sub(removed.bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, mtime: u64, ver: u16) -> ThumbKey {
        ThumbKey {
            identity: name.into(),
            mtime_secs: mtime,
            file_size: 1024,
            target_px: 128,
            decoder_version: ver,
        }
    }

    #[test]
    fn repeated_hits_compact_order_queue() {
        let mut cache = ByteLruCache::new(1024);
        let k = key("a.png", 1, 1);
        cache.insert(k.clone(), 42usize, 64);
        for _ in 0..500 {
            assert_eq!(cache.get(&k), Some(&42));
        }
        assert!(cache.order.len() <= 128, "order queue leaked: {}", cache.order.len());
    }

    #[test]
    fn enforces_byte_budget_and_lru_order() {
        let mut cache = ByteLruCache::new(100);
        let k1 = key("a.png", 1, 1);
        let k2 = key("b.png", 1, 1);
        let k3 = key("c.png", 1, 1);

        cache.insert(k1.clone(), 1, 40);
        cache.insert(k2.clone(), 2, 40);
        // Touch k1 so k2 becomes least recently used.
        assert_eq!(cache.get(&k1), Some(&1));
        cache.insert(k3.clone(), 3, 40);

        assert!(cache.used_bytes() <= 100);
        assert_eq!(cache.get(&k1), Some(&1));
        assert_eq!(cache.get(&k2), None);
        assert_eq!(cache.get(&k3), Some(&3));
    }

    #[test]
    fn invalidates_on_mtime_or_decoder_change() {
        let mut cache = ByteLruCache::new(256);
        cache.insert(key("photo.jpg", 100, 1), "old", 32);
        assert_eq!(cache.get(&key("photo.jpg", 101, 1)), None);
        assert_eq!(cache.get(&key("photo.jpg", 100, 2)), None);
        assert_eq!(cache.get(&key("photo.jpg", 100, 1)), Some(&"old"));
    }
}
