//! A small capped LRU map. Capacities here are tens of entries, so a deque scan
//! is cheaper than maintaining a hash index next to it.

use std::collections::VecDeque;

pub(super) struct Lru<K, V> {
    capacity: usize,
    entries: VecDeque<(K, V)>,
}

impl<K: PartialEq, V> Lru<K, V> {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: VecDeque::new(),
        }
    }

    /// The value of `key`, marked as most recently used.
    pub(super) fn get(&mut self, key: &K) -> Option<&mut V> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos)?;
        self.entries.push_back(entry);
        self.entries.back_mut().map(|(_, v)| v)
    }

    pub(super) fn insert(&mut self, key: K, value: V) {
        self.remove(&key);
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back((key, value));
    }

    pub(super) fn get_or_insert_with(&mut self, key: &K, make: impl FnOnce() -> V) -> &mut V
    where
        K: Clone,
    {
        if self.get(key).is_none() {
            self.insert(key.clone(), make());
        }
        &mut self.entries.back_mut().expect("just inserted or touched").1
    }

    /// All entries, without changing their recency.
    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = (&K, &mut V)> {
        self.entries.iter_mut().map(|(k, v)| (&*k, v))
    }

    pub(super) fn remove(&mut self, key: &K) {
        self.entries.retain(|(k, _)| k != key);
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_the_least_recently_used() {
        let mut lru = Lru::new(2);
        lru.insert("a", 1);
        lru.insert("b", 2);
        assert!(lru.get(&"a").is_some());
        lru.insert("c", 3);
        assert!(lru.get(&"b").is_none());
        assert_eq!(*lru.get_or_insert_with(&"a", || 9), 1);
        lru.clear();
        assert_eq!(*lru.get_or_insert_with(&"a", || 9), 9);
    }
}
