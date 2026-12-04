use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rank(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Lane,
    Queued,
    Start,
}

type Key = (u64, u64);

#[derive(Debug)]
pub(crate) struct Line {
    next_rank: AtomicU64,
    next_entry: AtomicU64,
    entries: Mutex<BTreeMap<Key, Stage>>,
    changed: watch::Sender<()>,
}

impl Default for Line {
    fn default() -> Self {
        Self {
            next_rank: AtomicU64::new(0),
            next_entry: AtomicU64::new(0),
            entries: Mutex::new(BTreeMap::new()),
            changed: watch::Sender::new(()),
        }
    }
}

impl Line {
    fn entries(&self) -> MutexGuard<'_, BTreeMap<Key, Stage>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self) {
        self.changed.send_modify(|()| {});
    }

    pub(crate) fn join(self: &Arc<Self>) -> Turn {
        let rank = Rank(self.next_rank.fetch_add(1, Ordering::SeqCst));
        self.join_at(rank)
    }

    pub(crate) fn join_at(self: &Arc<Self>, rank: Rank) -> Turn {
        let key = (rank.0, self.next_entry.fetch_add(1, Ordering::SeqCst));
        self.entries().insert(key, Stage::Lane);
        self.tell();
        Turn {
            line: Arc::clone(self),
            key,
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries().len()
    }

    pub(crate) fn lowest_rank(&self) -> Option<Rank> {
        self.entries().keys().next().map(|(rank, _)| Rank(*rank))
    }

    fn before(&self, key: Key, stage: Stage) -> usize {
        self.entries()
            .range(..key)
            .filter(|(_, at)| **at == stage)
            .count()
    }
}

pub struct Turn {
    line: Arc<Line>,
    key: Key,
}

impl std::fmt::Debug for Turn {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Turn")
            .field("rank", &self.key.0)
            .finish_non_exhaustive()
    }
}

impl Turn {
    pub fn rank(&self) -> Rank {
        Rank(self.key.0)
    }

    pub(crate) fn reach(&self, stage: Stage) {
        if let Some(at) = self.line.entries().get_mut(&self.key) {
            *at = stage;
        }
        self.line.tell();
    }

    pub(crate) fn may_ask_for_a_lane(&self) -> bool {
        self.line.before(self.key, Stage::Lane) == 0
    }

    pub(crate) fn starts_owed_before(&self) -> usize {
        self.line.before(self.key, Stage::Start)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.line.entries().remove(&self.key);
        self.line.tell();
    }
}
