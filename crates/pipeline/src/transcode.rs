use std::collections::VecDeque;
use std::sync::Arc;

use crabby_config::media;
use crabby_media::{Segment, Session};
use tokio::sync::{Semaphore, mpsc};

use crate::Error;
use crate::stop::{Stop, Task};

const RECENT_SEGMENTS: usize = 2;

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
    stop: Arc<Stop>,
    parent: Arc<Stop>,
    _link: Task<()>,
}

impl Transcoders {
    pub fn new(transcodes: usize, ahead: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(transcodes.max(1))),
            ahead: ahead.max(1),
        }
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
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut segments = match make(Arc::clone(&worker_stop)) {
                Ok(segments) => segments,
                Err(error) => {
                    let _ = sender.blocking_send(Err(error));
                    return;
                }
            };
            while !worker_stop.is_stopped() {
                let item = match segments.next_segment() {
                    Ok(Some(segment)) => Ok(segment),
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
    }
}
