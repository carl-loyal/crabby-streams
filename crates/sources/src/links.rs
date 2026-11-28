use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use crabby_store::DownloadKind;

use crate::model::{Identity, Wanted};

pub type LinkKey = (Identity, Wanted);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub url: String,
    pub expires: i64,
    pub size: u64,
    pub name: String,
    pub kind: DownloadKind,
    pub download: i64,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<LinkKey, (Link, u64)>,
    order: VecDeque<(LinkKey, u64)>,
    next: u64,
}

pub struct Links {
    inner: Mutex<Inner>,
    capacity: usize,
}

fn current(entries: &HashMap<LinkKey, (Link, u64)>, key: &LinkKey, sequence: u64) -> bool {
    entries
        .get(key)
        .is_some_and(|(_, stored)| *stored == sequence)
}

impl Links {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            capacity: capacity.max(1),
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn get(&self, key: &LinkKey, now: i64) -> Option<Link> {
        let mut inner = self.inner();
        let (link, _) = inner.entries.get(key)?;
        if link.expires > now {
            return Some(link.clone());
        }
        inner.entries.remove(key);
        None
    }

    pub fn remove(&self, key: &LinkKey) {
        self.inner().entries.remove(key);
    }

    pub fn insert(&self, key: LinkKey, link: Link) {
        let mut inner = self.inner();
        let Inner {
            entries,
            order,
            next,
        } = &mut *inner;
        *next += 1;
        entries.insert(key.clone(), (link, *next));
        order.push_back((key, *next));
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

    pub fn forget(&self, kind: DownloadKind, download: i64) {
        self.inner()
            .entries
            .retain(|_, (link, _)| link.kind != kind || link.download != download);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner().entries.len()
    }
}
