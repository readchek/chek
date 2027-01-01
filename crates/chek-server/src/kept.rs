//! Answers kept for a while, so asking twice doesn't make two trips to a
//! source's site.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Up to `N` values by key, each for its own time. The oldest goes first.
pub struct Kept<K, V, const N: usize> {
    /// When each value was read, how long it's kept, and the value.
    entries: Mutex<HashMap<K, (Instant, Duration, V)>>,
}

impl<K, V, const N: usize> Default for Kept<K, V, N> {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
        }
    }
}

impl<K: Hash + Eq + Clone, V: Clone, const N: usize> Kept<K, V, N> {
    pub fn get(&self, key: &K) -> Option<V> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .get(key)
            .filter(|(read, ttl, _)| read.elapsed() < *ttl)
            .map(|(_, _, value)| value.clone())
    }

    pub fn insert(&self, key: K, ttl: Duration, value: V) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|_, (read, ttl, _)| read.elapsed() < *ttl);
        if entries.len() >= N
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, (read, _, _))| *read)
                .map(|(key, _)| key.clone())
        {
            entries.remove(&oldest);
        }
        entries.insert(key, (Instant::now(), ttl, value));
    }
}
