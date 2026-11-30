//! Collection types for applications that run without the host standard library.

pub use alloc::collections::*;
use alloc::vec::Vec;
use core::{
    borrow::Borrow,
    hash::{Hash, Hasher},
};

/// A hash table for trusted in-kernel keys, using separate chaining.
/// The deterministic hash is suitable for kernel-owned keys.
pub struct HashMap<K, V> {
    buckets: Vec<Vec<(K, V)>>,
    len: usize,
}

impl<K, V> HashMap<K, V> {
    /// Construct a map without allocating any buckets.
    pub const fn new() -> Self {
        Self {
            buckets: Vec::new(),
            len: 0,
        }
    }

    /// Return the number of entries.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Return whether the map contains no entries.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Visit the entries in an unspecified order.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.buckets
            .iter()
            .flatten()
            .map(|(key, value)| (key, value))
    }
}

impl<K, V> Default for HashMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Eq + Hash, V> HashMap<K, V> {
    /// Insert a value and return the previous value if the key exists.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if !self.buckets.is_empty() {
            let index = bucket(&key, self.buckets.len());
            if let Some((_, old)) = self.buckets[index]
                .iter_mut()
                .find(|(stored, _)| stored == &key)
            {
                return Some(core::mem::replace(old, value));
            }
        }
        if self.len >= self.buckets.len() {
            let count = (2 * self.buckets.len()).max(8);
            let mut grown: Vec<Vec<(K, V)>> = (0..count).map(|_| Vec::new()).collect();
            for (key, value) in self.buckets.drain(..).flatten() {
                grown[bucket(&key, count)].push((key, value));
            }
            self.buckets = grown;
        }
        let index = bucket(&key, self.buckets.len());
        self.buckets[index].push((key, value));
        self.len += 1;
        None
    }

    /// Look up a value by an owned or borrowed key.
    pub fn get<Q: Eq + Hash + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        if self.buckets.is_empty() {
            return None;
        }
        self.buckets[bucket(key, self.buckets.len())]
            .iter()
            .find(|(stored, _)| stored.borrow() == key)
            .map(|(_, value)| value)
    }

    /// Remove and return the value associated with a key.
    pub fn remove<Q: Eq + Hash + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        if self.buckets.is_empty() {
            return None;
        }
        let index = bucket(key, self.buckets.len());
        let chain = &mut self.buckets[index];
        let slot = chain
            .iter()
            .position(|(stored, _)| stored.borrow() == key)?;
        self.len -= 1;
        Some(chain.swap_remove(slot).1)
    }
}

struct Fnv(u64);

impl Hasher for Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

fn bucket(key: &(impl Hash + ?Sized), count: usize) -> usize {
    let mut hasher = Fnv(0xcbf29ce484222325);
    key.hash(&mut hasher);
    hasher.finish() as usize & (count - 1)
}
