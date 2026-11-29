use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use crabby_config::media;
use crabby_egress::Anonymous;
use crabby_usenet::{Connect, Media, Pool};

use crate::Error;
use crate::stop::Task;
use crate::window::{Sink, Upstream};

const MAX_FAILED_ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_millis(250);
const LONGEST_RATE_LIMIT_WAIT: Duration = Duration::from_secs(10);
const FIRST_PART_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Cdn {
    lanes: Arc<[Anonymous]>,
    turn: Arc<AtomicUsize>,
    url: Arc<str>,
    size: u64,
}

impl Cdn {
    pub fn new(lanes: Arc<[Anonymous]>, url: &str, size: u64) -> Self {
        Self {
            lanes,
            turn: Arc::new(AtomicUsize::new(0)),
            url: Arc::from(url),
            size,
        }
    }

    async fn range(&self, parts: &mut Vec<Bytes>, at: &mut u64, end: u64) -> Result<(), Error> {
        let lane = self.turn.fetch_add(1, Ordering::Relaxed) % self.lanes.len().max(1);
        let client = self.lanes.get(lane).ok_or(Error::Layout)?;
        let mut body = client.range(&self.url, *at, end, self.size).await?;
        while let Some(data) = body.next().await {
            let data = data?;
            *at += data.len() as u64;
            parts.push(data);
        }
        Ok(())
    }

    async fn part(self, start: u64, length: usize) -> Result<Vec<Bytes>, Error> {
        let end = start.saturating_add(length as u64);
        let mut parts = Vec::new();
        let mut at = start;
        let mut failures = 0;
        while at < end {
            let before = at;
            let error = match self.range(&mut parts, &mut at, end).await {
                Ok(()) if at > before => continue,
                Ok(()) => Error::Truncated,
                Err(Error::Stopped) => return Err(Error::Stopped),
                Err(_) if at > before => {
                    failures = 0;
                    continue;
                }
                Err(error) => error,
            };
            failures += 1;
            let wait = match error {
                Error::RateLimited(wait) if wait <= LONGEST_RATE_LIMIT_WAIT => wait,
                Error::RateLimited(_) => return Err(error),
                _ => RETRY_DELAY,
            };
            if failures >= MAX_FAILED_ATTEMPTS {
                return Err(error);
            }
            tokio::time::sleep(wait).await;
        }
        Ok(parts)
    }
}

impl Upstream for Cdn {
    fn size(&self) -> u64 {
        self.size
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        let first = sink.offset();
        let window = sink.window();
        ordered(
            sink,
            end,
            self.lanes.len(),
            |at| {
                let length = if at == first {
                    FIRST_PART_BYTES
                } else {
                    media::UPSTREAM_RANGE_BYTES
                };
                Ok(at.saturating_add(length.min(window)))
            },
            |at, length| self.clone().part(at, length),
        )
        .await
    }
}

pub struct Nntp<C: Connect> {
    pool: Arc<Pool<C>>,
    media: Arc<Media>,
}

impl<C: Connect> Nntp<C> {
    pub fn new(pool: Arc<Pool<C>>, media: Media) -> Self {
        Self {
            pool,
            media: Arc::new(media),
        }
    }
}

impl<C: Connect> Upstream for Nntp<C> {
    fn size(&self) -> u64 {
        self.media.size()
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        let media = &self.media;
        ordered(
            sink,
            end,
            self.pool.size(),
            |at| Ok(media.span_end(at)?),
            |at, length| {
                let pool = Arc::clone(&self.pool);
                let media = Arc::clone(&self.media);
                async move { Ok(std::iter::once(media.read(&pool, at, length).await?)) }
            },
        )
        .await
    }
}

pub(crate) async fn ordered<B, R, F, P>(
    sink: &mut Sink,
    end: u64,
    parallel: usize,
    boundary: B,
    read: R,
) -> Result<(), Error>
where
    B: Fn(u64) -> Result<u64, Error>,
    R: Fn(u64, usize) -> F,
    F: Future<Output = Result<P, Error>> + Send + 'static,
    P: IntoIterator<Item = Bytes> + Send + 'static,
    P::IntoIter: Clone,
{
    let parallel = parallel.max(1);
    let mut pending = VecDeque::with_capacity(parallel);
    let mut next = sink.offset();
    loop {
        while pending.len() < parallel && next < end {
            let stop = boundary(next)?.min(end);
            if stop <= next {
                return Err(Error::Layout);
            }
            let length = stop - next;
            let reservation = if pending.is_empty() {
                sink.reserve(length).await?
            } else if let Some(reservation) = sink.try_reserve(length) {
                reservation
            } else {
                break;
            };
            let size = usize::try_from(length).map_err(|_| Error::OutOfRange)?;
            pending.push_back((reservation, length, Task::spawn(read(next, size))));
            next = stop;
        }
        let Some((mut reservation, length, task)) = pending.pop_front() else {
            return Ok(());
        };
        let pieces = task
            .join()
            .await
            .ok_or_else(|| Error::Upstream("a read task failed".to_owned()))??
            .into_iter()
            .filter(|piece| !piece.is_empty());
        let received: u64 = pieces.clone().map(|piece| piece.len() as u64).sum();
        if received != length {
            return Err(Error::Truncated);
        }
        let mut pieces = pieces.peekable();
        while let Some(piece) = pieces.next() {
            if pieces.peek().is_none() {
                sink.send(reservation, piece).await?;
                break;
            }
            let share = reservation
                .split(piece.len() as u64)
                .ok_or(Error::OutOfRange)?;
            sink.send(share, piece).await?;
        }
    }
}
