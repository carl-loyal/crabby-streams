use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard};

struct Entry<V> {
    value: V,
    stored: i64,
    sequence: u64,
}

struct Inner<K, V> {
    entries: HashMap<K, Entry<V>>,
    order: VecDeque<(K, u64)>,
    next: u64,
}

pub struct Cache<K, V> {
    inner: Mutex<Inner<K, V>>,
    capacity: usize,
    lifetime: i64,
}

fn current<K: Eq + Hash, V>(entries: &HashMap<K, Entry<V>>, key: &K, sequence: u64) -> bool {
    entries
        .get(key)
        .is_some_and(|entry| entry.sequence == sequence)
}

impl<K: Clone + Eq + Hash, V: Clone> Cache<K, V> {
    pub fn new(capacity: usize, lifetime: i64) -> Self {
        Self {
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                order: VecDeque::new(),
                next: 0,
            }),
            capacity,
            lifetime,
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner<K, V>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn compact(&self, inner: &mut Inner<K, V>) {
        let Inner { entries, order, .. } = inner;
        while entries.len() > self.capacity {
            let Some((oldest, sequence)) = order.pop_front() else {
                break;
            };
            if current(entries, &oldest, sequence) {
                entries.remove(&oldest);
            }
        }
        if order.len() > self.capacity.saturating_mul(2) {
            order.retain(|(key, sequence)| current(entries, key, *sequence));
        }
    }

    pub fn get(&self, key: &K, now: i64) -> Option<V> {
        let mut inner = self.inner();
        let Inner {
            entries,
            order,
            next,
        } = &mut *inner;
        let entry = entries.get_mut(key)?;
        if now - entry.stored >= self.lifetime {
            entries.remove(key);
            return None;
        }
        *next += 1;
        entry.sequence = *next;
        let value = entry.value.clone();
        order.push_back((key.clone(), *next));
        self.compact(&mut inner);
        Some(value)
    }

    pub fn age(&self, key: &K, now: i64) -> Option<i64> {
        let inner = self.inner();
        let entry = inner.entries.get(key)?;
        self.fresh(entry.stored, now).then_some(now - entry.stored)
    }

    pub fn insert(&self, key: K, value: V, now: i64) {
        let mut inner = self.inner();
        inner.next += 1;
        let sequence = inner.next;
        inner.entries.insert(
            key.clone(),
            Entry {
                value,
                stored: now,
                sequence,
            },
        );
        inner.order.push_back((key, sequence));
        self.compact(&mut inner);
    }

    pub fn entries(&self, now: i64) -> Vec<(K, V, i64)> {
        let inner = self.inner();
        let mut live: Vec<(&K, &Entry<V>)> = inner
            .entries
            .iter()
            .filter(|(_, entry)| self.fresh(entry.stored, now))
            .collect();
        live.sort_unstable_by_key(|(_, entry)| entry.sequence);
        live.into_iter()
            .map(|(key, entry)| (key.clone(), entry.value.clone(), entry.stored))
            .collect()
    }

    pub fn restore(&self, entries: impl IntoIterator<Item = (K, V, i64)>, now: i64) -> usize {
        let mut restored = 0;
        for (key, value, stored) in entries {
            if self.fresh(stored, now) {
                self.insert(key, value, stored);
                restored += 1;
            }
        }
        restored
    }

    fn fresh(&self, stored: i64, now: i64) -> bool {
        stored <= now && now - stored < self.lifetime
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner().entries.len()
    }
}
