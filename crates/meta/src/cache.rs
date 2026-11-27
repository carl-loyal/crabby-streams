use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard};

struct Inner<K, V> {
    entries: HashMap<K, (V, i64)>,
    order: VecDeque<(K, i64)>,
}

pub struct Cache<K, V> {
    inner: Mutex<Inner<K, V>>,
    capacity: usize,
    lifetime: i64,
}

impl<K: Clone + Eq + Hash, V: Clone> Cache<K, V> {
    pub fn new(capacity: usize, lifetime: i64) -> Self {
        Self {
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                order: VecDeque::new(),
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

    pub fn get(&self, key: &K, now: i64) -> Option<V> {
        let inner = self.inner();
        let (value, stored) = inner.entries.get(key)?;
        (now - stored < self.lifetime).then(|| value.clone())
    }

    pub fn insert(&self, key: K, value: V, now: i64) {
        let mut inner = self.inner();
        inner.entries.insert(key.clone(), (value, now));
        inner.order.push_back((key, now));
        let Inner { entries, order } = &mut *inner;
        let current = |entries: &HashMap<K, (V, i64)>, key: &K, stored: i64| {
            entries
                .get(key)
                .is_some_and(|(_, inserted)| *inserted == stored)
        };
        while entries.len() > self.capacity {
            let Some((oldest, stored)) = order.pop_front() else {
                break;
            };
            if current(entries, &oldest, stored) {
                entries.remove(&oldest);
            }
        }
        if order.len() > self.capacity.saturating_mul(2) {
            order.retain(|(key, stored)| current(entries, key, *stored));
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner().entries.len()
    }
}
