use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::{Mutex, MutexGuard, PoisonError};

use bytes::Bytes;

#[derive(Debug, Default)]
struct Inner {
    spans: BTreeMap<u64, Bytes>,
    total: u64,
}

#[derive(Debug)]
pub struct Spans {
    inner: Mutex<Inner>,
    budget: u64,
}

impl Spans {
    pub fn new(budget: u64) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            budget,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn bytes(&self) -> u64 {
        self.lock().total
    }

    pub fn is_full(&self) -> bool {
        self.lock().total >= self.budget
    }

    pub fn get(&self, at: u64) -> Option<Bytes> {
        let inner = self.lock();
        let (&start, data) = inner.spans.range(..=at).next_back()?;
        let skip = usize::try_from(at - start).ok()?;
        (skip < data.len()).then(|| data.slice(skip..))
    }

    pub fn next_start(&self, at: u64) -> Option<u64> {
        self.lock()
            .spans
            .range((Bound::Excluded(at), Bound::Unbounded))
            .next()
            .map(|(&start, _)| start)
    }

    pub fn insert(&self, offset: u64, mut data: Bytes) -> bool {
        let mut inner = self.lock();
        let mut offset = offset;
        if let Some((&start, previous)) = inner.spans.range(..=offset).next_back() {
            let covered = (start + previous.len() as u64).saturating_sub(offset);
            if covered >= data.len() as u64 {
                return true;
            }
            data = data.slice(usize::try_from(covered).unwrap_or(usize::MAX)..);
            offset += covered;
        }
        if let Some((&next, _)) = inner
            .spans
            .range((Bound::Excluded(offset), Bound::Unbounded))
            .next()
        {
            let room = usize::try_from(next - offset).unwrap_or(usize::MAX);
            data.truncate(room);
        }
        if data.is_empty() {
            return true;
        }
        let length = data.len() as u64;
        if inner.total.saturating_add(length) > self.budget {
            return false;
        }
        inner.total += length;
        inner.spans.insert(offset, data);
        true
    }
}
