use std::collections::VecDeque;
use std::sync::Arc;

use crabby_config::media;
use crabby_media::{Segment, Session};
use tokio::sync::{Semaphore, mpsc};

use crate::Error;
use crate::stop::Stop;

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
    End,
}

#[derive(Debug)]
pub struct Transcode {
    receiver: mpsc::Receiver<Result<Segment, Error>>,
    next: usize,
    ahead: usize,
    recent: VecDeque<Segment>,
    stop: Arc<Stop>,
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

    pub async fn start<S: SegmentSource>(
        &self,
        mut segments: S,
        first: usize,
        stop: Arc<Stop>,
    ) -> Result<Transcode, Error> {
        let permit = tokio::select! {
            biased;
            () = stop.stopped() => return Err(Error::Stopped),
            permit = Arc::clone(&self.permits).acquire_owned() => permit.map_err(|_| Error::Stopped)?,
        };
        let (sender, receiver) = mpsc::channel(self.ahead);
        let worker_stop = Arc::clone(&stop);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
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
            next: first,
            ahead: self.ahead,
            recent: VecDeque::with_capacity(RECENT_SEGMENTS),
            stop,
        })
    }
}

impl Transcode {
    pub fn next_index(&self) -> usize {
        self.next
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
                return Ok(Lookup::Restart);
            }
        }
    }
}

impl Drop for Transcode {
    fn drop(&mut self) {
        self.stop.stop();
    }
}
