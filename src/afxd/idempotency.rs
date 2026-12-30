//! Bounded insertion-ordered idempotency cache.
//!
//! The store is in-memory only. A restart loses entries, so it cannot provide
//! durable exactly-once semantics; the design document requires callers and
//! operators to treat this as a bounded, best-effort retry dedup window.

use std::collections::{HashMap, VecDeque};

pub struct IdempotencyStore<V> {
    values: HashMap<String, V>,
    insertion_order: VecDeque<String>,
    capacity: usize,
    evictions: u64,
}

impl<V> IdempotencyStore<V> {
    pub fn new(capacity: usize) -> Self {
        assert!(
            capacity > 0,
            "idempotency capacity must be greater than zero"
        );
        Self {
            values: HashMap::new(),
            insertion_order: VecDeque::with_capacity(capacity),
            capacity,
            evictions: 0,
        }
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.values.get(key)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }

    pub fn insert(&mut self, key: impl Into<String>, value: V) {
        let key = key.into();
        if self.values.contains_key(&key) {
            if let Some(existing) = self.values.remove(&key) {
                drop(existing);
            }
            self.insertion_order.retain(|entry| entry != &key);
            self.values.insert(key.clone(), value);
            self.insertion_order.push_back(key);
            return;
        }
        while self.insertion_order.len() >= self.capacity {
            let Some(oldest) = self.insertion_order.pop_front() else {
                break;
            };
            self.values.remove(&oldest);
            self.evictions += 1;
        }
        self.values.insert(key.clone(), value);
        self.insertion_order.push_back(key);
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        self.insertion_order.retain(|entry| entry != key);
        self.values.remove(key)
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn evictions(&self) -> u64 {
        self.evictions
    }
}

#[cfg(test)]
mod tests {
    use super::IdempotencyStore;

    #[test]
    fn capacity_evicts_oldest_insertion() {
        let mut store = IdempotencyStore::new(2);
        store.insert("a", 1);
        store.insert("b", 2);
        store.insert("c", 3);

        assert_eq!(store.get("a"), None);
        assert_eq!(store.get("b"), Some(&2));
        assert_eq!(store.get("c"), Some(&3));
        assert_eq!(store.len(), 2);
        assert_eq!(store.evictions(), 1);
    }

    #[test]
    fn replacing_a_key_does_not_evict_or_reorder_beyond_that_key() {
        let mut store = IdempotencyStore::new(2);
        store.insert("a", 1);
        store.insert("b", 2);
        store.insert("a", 10);

        assert_eq!(store.get("a"), Some(&10));
        assert_eq!(store.get("b"), Some(&2));
        assert_eq!(store.len(), 2);
        assert_eq!(store.evictions(), 0);

        // "a" is now the newest, so inserting "c" evicts "b".
        store.insert("c", 3);
        assert_eq!(store.get("a"), Some(&10));
        assert_eq!(store.get("b"), None);
        assert_eq!(store.get("c"), Some(&3));
        assert_eq!(store.evictions(), 1);
    }

    #[test]
    fn remove_and_len() {
        let mut store = IdempotencyStore::new(3);
        store.insert("x", "value");
        assert!(!store.is_empty());
        assert_eq!(store.remove("x"), Some("value"));
        assert!(store.is_empty());
        assert_eq!(store.remove("missing"), None);
        assert_eq!(store.capacity(), 3);
    }
}
