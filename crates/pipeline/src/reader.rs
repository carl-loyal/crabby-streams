use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use bytes::{Buf, Bytes};
use crabby_config::media;
use crabby_egress::Priority;
use tokio::runtime::Handle;

use crate::spans::Spans;
use crate::stop::{Stop, Task};
use crate::window::{Chunk, Feed, Parts, Upstream};
use crate::{Cause, Error};

const SKIP_BYTES: u64 = 1024 * 1024;

struct Tail {
    start: u64,
    task: Task<()>,
}

pub struct Reader<U: Upstream> {
    upstream: Arc<U>,
    spans: Arc<Spans>,
    record: bool,
    runtime: Handle,
    stop: Arc<Stop>,
    size: u64,
    position: u64,
    current: Bytes,
    feed: Option<Feed>,
    cause: Option<Arc<Cause>>,
    reported: bool,
    priority: Priority,
    tail: Option<Tail>,
}

impl<U: Upstream> Reader<U> {
    pub fn new(upstream: Arc<U>, spans: Arc<Spans>, stop: Arc<Stop>, runtime: Handle) -> Self {
        let size = upstream.size();
        Self {
            upstream,
            spans,
            record: false,
            runtime,
            stop,
            size,
            position: 0,
            current: Bytes::new(),
            feed: None,
            cause: None,
            reported: false,
            priority: Priority::Playback,
            tail: None,
        }
    }

    pub fn prefetching(mut self, length: u64) -> Self {
        let start = self.size.saturating_sub(length);
        if length == 0 || start < length || self.spans.get(start).is_some() {
            return self;
        }
        let _context = self.runtime.enter();
        let mut feed = Feed::start_with_parts(
            Arc::clone(&self.upstream),
            Some(Arc::clone(&self.spans)),
            (start, self.size),
            length,
            (self.priority, Parts::Long),
        );
        let spans = Arc::clone(&self.spans);
        let task = Task::spawn(async move {
            while let Some(Ok(chunk)) = feed.recv().await {
                if !spans.insert(chunk.offset, chunk.data) {
                    return;
                }
            }
        });
        self.tail = Some(Tail { start, task });
        self
    }

    fn await_tail(&mut self) {
        let Some(tail) = self.tail.take_if(|tail| self.position >= tail.start) else {
            return;
        };
        let stop = &self.stop;
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                () = stop.stopped() => {}
                _ = tail.task.join() => {}
            }
        });
    }

    pub fn background(mut self) -> Self {
        self.priority = Priority::Background;
        self
    }

    pub fn spare(mut self) -> Self {
        self.priority = Priority::Spare;
        self
    }

    pub fn reporting(mut self, cause: Arc<Cause>) -> Self {
        self.cause = Some(cause);
        self
    }

    pub fn recording(mut self) -> Self {
        self.record = true;
        self
    }

    pub fn position(&self) -> u64 {
        self.position
    }

    fn usable(&self, feed: &Feed) -> bool {
        let next = feed.next_offset();
        next <= self.position && self.position - next <= SKIP_BYTES
    }

    fn receive(&mut self) -> Result<Chunk, Error> {
        if !self.feed.as_ref().is_some_and(|feed| self.usable(feed)) {
            self.feed = None;
            let _context = self.runtime.enter();
            let parts = if self.record {
                Parts::ShortFirst
            } else {
                Parts::Long
            };
            self.feed = Some(Feed::start_with_parts(
                Arc::clone(&self.upstream),
                Some(Arc::clone(&self.spans)),
                (self.position, self.size),
                media::READ_AHEAD_BYTES,
                (self.priority, parts),
            ));
        }
        let feed = self.feed.as_mut().ok_or(Error::Stopped)?;
        let stop = &self.stop;
        let item = self.runtime.block_on(async {
            tokio::select! {
                biased;
                () = stop.stopped() => Some(Err(Error::Stopped)),
                item = feed.recv() => item,
            }
        });
        match item {
            Some(Ok(chunk)) => {
                if self.reported {
                    self.reported = false;
                    if let Some(cause) = &self.cause {
                        cause.take();
                    }
                }
                Ok(chunk)
            }
            Some(Err(error)) => {
                self.feed = None;
                if let Some(cause) = &self.cause {
                    cause.record(&error);
                    self.reported = true;
                }
                Err(error)
            }
            None => {
                self.feed = None;
                Err(Error::Truncated)
            }
        }
    }

    fn fill(&mut self) -> Result<(), Error> {
        if let Some(data) = self.spans.get(self.position) {
            self.current = data;
            return Ok(());
        }
        if self.tail.is_some() {
            self.await_tail();
            if let Some(data) = self.spans.get(self.position) {
                self.current = data;
                return Ok(());
            }
        }
        loop {
            let chunk = self.receive()?;
            if chunk.end() > self.position {
                let skip =
                    usize::try_from(self.position - chunk.offset).map_err(|_| Error::Layout)?;
                self.current = chunk.data.slice(skip..);
                if self.record {
                    self.spans.insert(self.position, self.current.clone());
                }
                return Ok(());
            }
        }
    }
}

impl<U: Upstream> Read for Reader<U> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.size {
            return Ok(0);
        }
        if self.stop.is_stopped() {
            return Err(Error::Stopped.into());
        }
        if self.current.is_empty() {
            self.fill()?;
        }
        let count = buffer.len().min(self.current.len());
        buffer[..count].copy_from_slice(&self.current[..count]);
        self.current.advance(count);
        self.position += count as u64;
        Ok(count)
    }
}

impl<U: Upstream> Seek for Reader<U> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::from(Error::OutOfRange))?;
        let ahead = target.checked_sub(self.position);
        match ahead {
            Some(step) if step < self.current.len() as u64 => {
                self.current
                    .advance(usize::try_from(step).unwrap_or(usize::MAX));
            }
            _ => self.current = Bytes::new(),
        }
        self.position = target;
        Ok(target)
    }
}
