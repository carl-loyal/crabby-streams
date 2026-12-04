use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use crabby_config::media;
use crabby_media::{Segment, Session};
use tokio::sync::{Semaphore, mpsc};

use crate::Error;
use crate::stop::{Stop, Task};

const RECENT_SEGMENTS: usize = 2;
const SEGMENT_BYTES_AHEAD: usize = 64 * 1024 * 1024;
const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(100);

pub trait SegmentSource: Send + 'static {
    fn next_segment(&mut self) -> Result<Option<Segment>, Error>;
}

impl SegmentSource for Session {
    fn next_segment(&mut self) -> Result<Option<Segment>, Error> {
        Ok(Session::next_segment(self)?)
    }
}

#[derive(Clone, Debug)]
pub struct Transcoders {
    permits: Arc<Semaphore>,
    ahead: usize,
    bytes_ahead: usize,
}

#[derive(Debug, Default)]
struct Queued {
    bytes: Mutex<usize>,
    changed: Condvar,
}

impl Queued {
    fn wait_for_room(&self, budget: usize, next: usize, stop: &Stop) {
        let mut bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        while *bytes > 0 && bytes.saturating_add(next) > budget && !stop.is_stopped() {
            bytes = match self.changed.wait_timeout(bytes, STOP_CHECK_INTERVAL) {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    fn add(&self, length: usize) {
        let mut bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        *bytes = bytes.saturating_add(length);
    }

    fn remove(&self, length: usize) {
        let mut bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        *bytes = bytes.saturating_sub(length);
        self.changed.notify_all();
    }

    fn wake(&self) {
        let _bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        self.changed.notify_all();
    }
}

impl Default for Transcoders {
    fn default() -> Self {
        Self::new(media::TRANSCODES, media::SEGMENTS_AHEAD)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    Ready(Segment),
    Restart,
    Skipped,
    End,
}

#[derive(Debug)]
pub struct Transcode {
    receiver: mpsc::Receiver<Result<Segment, Error>>,
    first: usize,
    next: usize,
    ahead: usize,
    recent: VecDeque<Segment>,
    queued: Arc<Queued>,
    stop: Arc<Stop>,
    parent: Arc<Stop>,
    _link: Task<()>,
}

impl Transcoders {
    pub fn new(transcodes: usize, ahead: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(transcodes.max(1))),
            ahead: ahead.max(1),
            bytes_ahead: SEGMENT_BYTES_AHEAD,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_bytes_ahead(mut self, bytes: usize) -> Self {
        self.bytes_ahead = bytes;
        self
    }

    pub fn available(&self) -> usize {
        self.permits.available_permits()
    }

    pub async fn replace<S, F>(
        &self,
        old: Transcode,
        make: F,
        first: usize,
        parent: Arc<Stop>,
    ) -> Result<Transcode, Error>
    where
        S: SegmentSource,
        F: FnOnce(Arc<Stop>) -> Result<S, Error> + Send + 'static,
    {
        drop(old);
        self.start(make, first, parent).await
    }

    pub async fn start<S, F>(
        &self,
        make: F,
        first: usize,
        parent: Arc<Stop>,
    ) -> Result<Transcode, Error>
    where
        S: SegmentSource,
        F: FnOnce(Arc<Stop>) -> Result<S, Error> + Send + 'static,
    {
        let permit = tokio::select! {
            biased;
            () = parent.stopped() => return Err(Error::Stopped),
            permit = Arc::clone(&self.permits).acquire_owned() => permit.map_err(|_| Error::Stopped)?,
        };
        let stop = Stop::new();
        let linked = Arc::clone(&stop);
        let watched = Arc::clone(&parent);
        let link = Task::spawn(async move {
            watched.stopped().await;
            linked.stop();
        });
        let (sender, receiver) = mpsc::channel(self.ahead);
        let worker_stop = Arc::clone(&stop);
        let queued = Arc::new(Queued::default());
        let worker_queued = Arc::clone(&queued);
        let budget = self.bytes_ahead;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut segments = match make(Arc::clone(&worker_stop)) {
                Ok(segments) => segments,
                Err(error) => {
                    let _ = sender.blocking_send(Err(error));
                    return;
                }
            };
            let mut last_length = 0;
            while !worker_stop.is_stopped() {
                worker_queued.wait_for_room(budget, last_length, &worker_stop);
                if worker_stop.is_stopped() {
                    return;
                }
                let item = match segments.next_segment() {
                    Ok(Some(segment)) => {
                        last_length = segment.data.len();
                        worker_queued.add(last_length);
                        Ok(segment)
                    }
                    Ok(None) => return,
                    Err(error) => Err(error),
                };
                let failed = item.is_err();
                if sender.blocking_send(item).is_err() || failed {
                    return;
                }
            }
        });
        Ok(Transcode {
            receiver,
            first,
            next: first,
            ahead: self.ahead,
            recent: VecDeque::with_capacity(RECENT_SEGMENTS),
            queued,
            stop,
            parent,
            _link: link,
        })
    }
}

impl Transcode {
    pub fn next_index(&self) -> usize {
        self.next
    }

    pub fn ended(&self) -> bool {
        self.receiver.is_closed()
    }

    fn remember(&mut self, segment: &Segment) {
        if self.recent.len() == RECENT_SEGMENTS {
            self.recent.pop_front();
        }
        self.recent.push_back(segment.clone());
    }

    pub async fn segment(&mut self, index: usize) -> Result<Lookup, Error> {
        if let Some(segment) = self.recent.iter().find(|segment| segment.index == index) {
            return Ok(Lookup::Ready(segment.clone()));
        }
        if index < self.next || index - self.next > self.ahead {
            return Ok(Lookup::Restart);
        }
        loop {
            let item = tokio::select! {
                biased;
                () = self.stop.stopped() => return Err(Error::Stopped),
                () = self.parent.stopped() => return Err(Error::Stopped),
                item = self.receiver.recv() => item,
            };
            let Some(item) = item else {
                return Ok(Lookup::End);
            };
            let segment = item?;
            self.queued.remove(segment.data.len());
            self.next = segment.index + 1;
            self.remember(&segment);
            if segment.index == index {
                return Ok(Lookup::Ready(segment));
            }
            if segment.index > index {
                return Ok(if index >= self.first {
                    Lookup::Skipped
                } else {
                    Lookup::Restart
                });
            }
        }
    }
}

impl Drop for Transcode {
    fn drop(&mut self) {
        self.stop.stop();
        self.queued.wake();
    }
}
