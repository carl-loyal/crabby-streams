use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use crabby_egress::Priority;
use futures_core::Stream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use crate::Error;
use crate::spans::Spans;
use crate::stop::Task;

const MAX_QUEUED_CHUNKS: usize = 4096;

pub trait Upstream: Send + Sync + 'static {
    fn size(&self) -> u64;

    fn fetch(&self, sink: &mut Sink, end: u64) -> impl Future<Output = Result<(), Error>> + Send;
}

#[derive(Debug)]
pub struct Chunk {
    pub offset: u64,
    pub data: Bytes,
    _permit: OwnedSemaphorePermit,
}

impl Chunk {
    pub fn end(&self) -> u64 {
        self.offset + self.data.len() as u64
    }
}

#[derive(Debug)]
pub struct Reservation(OwnedSemaphorePermit);

impl Reservation {
    pub(crate) fn split(&mut self, length: u64) -> Option<Self> {
        let permits = usize::try_from(length).ok()?;
        self.0.split(permits).map(Self)
    }
}

type Item = Result<Chunk, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Parts {
    Long,
    ShortFirst,
}

#[derive(Debug)]
pub struct Sink {
    sender: mpsc::Sender<Item>,
    budget: Arc<Semaphore>,
    window: u64,
    offset: u64,
    end: u64,
    priority: Priority,
    parts: Parts,
}

impl Sink {
    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn priority(&self) -> Priority {
        self.priority
    }

    pub(crate) fn window(&self) -> u64 {
        self.window
    }

    pub(crate) fn parts(&self) -> Parts {
        self.parts
    }

    fn permits(&self, length: u64) -> u32 {
        u32::try_from(length.clamp(1, self.window)).unwrap_or(u32::MAX)
    }

    pub async fn reserve(&self, length: u64) -> Result<Reservation, Error> {
        Arc::clone(&self.budget)
            .acquire_many_owned(self.permits(length))
            .await
            .map(Reservation)
            .map_err(|_| Error::Stopped)
    }

    pub(crate) fn unread(&self) -> u64 {
        self.window
            .saturating_sub(self.budget.available_permits() as u64)
    }

    pub(crate) async fn unread_at_most(&self, left: u64) -> Result<(), Error> {
        self.reserve(self.window.saturating_sub(left))
            .await
            .map(drop)
    }

    pub fn try_reserve(&self, length: u64) -> Option<Reservation> {
        Arc::clone(&self.budget)
            .try_acquire_many_owned(self.permits(length))
            .ok()
            .map(Reservation)
    }

    pub async fn send(&mut self, reservation: Reservation, mut data: Bytes) -> Result<(), Error> {
        let room = self.end.saturating_sub(self.offset);
        if data.len() as u64 > room {
            data.truncate(usize::try_from(room).unwrap_or(usize::MAX));
        }
        if data.is_empty() {
            return Ok(());
        }
        let chunk = Chunk {
            offset: self.offset,
            data,
            _permit: reservation.0,
        };
        self.offset = chunk.end();
        self.sender
            .send(Ok(chunk))
            .await
            .map_err(|_| Error::Stopped)
    }

    pub async fn push(&mut self, data: Bytes) -> Result<(), Error> {
        let reservation = self.reserve(data.len() as u64).await?;
        self.send(reservation, data).await
    }
}

struct Notice(Box<dyn FnOnce(&Error) + Send>);

impl std::fmt::Debug for Notice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Notice")
    }
}

#[derive(Debug)]
pub struct Feed {
    receiver: mpsc::Receiver<Item>,
    next: u64,
    end: u64,
    ended: bool,
    failure: Option<Notice>,
    _task: Task<()>,
}

impl Feed {
    pub fn start<U: Upstream>(
        upstream: Arc<U>,
        spans: Option<Arc<Spans>>,
        start: u64,
        end: u64,
        window: u64,
    ) -> Self {
        Self::start_with_priority(upstream, spans, (start, end), window, Priority::Playback)
    }

    pub fn start_with_priority<U: Upstream>(
        upstream: Arc<U>,
        spans: Option<Arc<Spans>>,
        range: (u64, u64),
        window: u64,
        priority: Priority,
    ) -> Self {
        Self::start_with_parts(upstream, spans, range, window, (priority, Parts::Long))
    }

    pub(crate) fn start_with_parts<U: Upstream>(
        upstream: Arc<U>,
        spans: Option<Arc<Spans>>,
        (start, end): (u64, u64),
        window: u64,
        (priority, parts): (Priority, Parts),
    ) -> Self {
        let end = end.min(upstream.size());
        let start = start.min(end);
        let (sender, receiver) = mpsc::channel(MAX_QUEUED_CHUNKS);
        let window = window.max(1);
        let permits = usize::try_from(window)
            .unwrap_or(usize::MAX)
            .min(Semaphore::MAX_PERMITS);
        let mut sink = Sink {
            sender,
            budget: Arc::new(Semaphore::new(permits)),
            window: window.min(permits as u64),
            offset: start,
            end,
            priority,
            parts,
        };
        let task = Task::spawn(async move {
            if let Err(error) = run(upstream.as_ref(), spans.as_deref(), &mut sink).await {
                let _ = sink.sender.send(Err(error)).await;
            }
        });
        Self {
            receiver,
            next: start,
            end,
            ended: false,
            failure: None,
            _task: task,
        }
    }

    #[must_use]
    pub fn on_failure(mut self, notice: impl FnOnce(&Error) + Send + 'static) -> Self {
        self.failure = Some(Notice(Box::new(notice)));
        self
    }

    pub fn next_offset(&self) -> u64 {
        self.next
    }

    pub fn end(&self) -> u64 {
        self.end
    }

    fn accept(&mut self, item: Option<Item>) -> Option<Item> {
        if self.ended {
            return None;
        }
        let accepted = match item {
            Some(Ok(chunk)) if chunk.offset != self.next => Some(Err(Error::Layout)),
            Some(Ok(chunk)) => {
                self.next = chunk.end();
                Some(Ok(chunk))
            }
            None if self.next < self.end => Some(Err(Error::Truncated)),
            other => other,
        };
        if !matches!(accepted, Some(Ok(_))) {
            self.ended = true;
            self.receiver.close();
        }
        if let Some(Err(error)) = &accepted
            && !matches!(error, Error::Stopped)
            && let Some(Notice(notice)) = self.failure.take()
        {
            notice(error);
        }
        accepted
    }

    pub async fn recv(&mut self) -> Option<Item> {
        let item = self.receiver.recv().await;
        self.accept(item)
    }
}

impl Stream for Feed {
    type Item = Result<Bytes, Error>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.ended {
            return Poll::Ready(None);
        }
        self.receiver
            .poll_recv(context)
            .map(|item| self.accept(item).map(|item| item.map(|chunk| chunk.data)))
    }
}

async fn run<U: Upstream>(
    upstream: &U,
    spans: Option<&Spans>,
    sink: &mut Sink,
) -> Result<(), Error> {
    while sink.offset < sink.end {
        let at = sink.offset;
        if let Some(data) = spans.and_then(|spans| spans.get(at)) {
            sink.push(data).await?;
            continue;
        }
        let stop = spans
            .and_then(|spans| spans.next_start(at))
            .map_or(sink.end, |next| next.min(sink.end));
        upstream.fetch(sink, stop).await?;
        if sink.offset < stop {
            return Err(Error::Truncated);
        }
    }
    Ok(())
}
