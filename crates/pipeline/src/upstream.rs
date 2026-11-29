use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{Semaphore, SemaphorePermit, mpsc};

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

#[derive(Debug)]
pub struct Lanes {
    clients: Box<[Anonymous]>,
    free: Mutex<Vec<usize>>,
    permits: Semaphore,
}

pub struct Lane<'a> {
    lanes: &'a Lanes,
    index: usize,
    _permit: SemaphorePermit<'a>,
}

impl Lane<'_> {
    pub fn client(&self) -> &Anonymous {
        &self.lanes.clients[self.index]
    }
}

impl Drop for Lane<'_> {
    fn drop(&mut self) {
        self.lanes
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(self.index);
    }
}

impl Lanes {
    pub fn new(clients: Vec<Anonymous>) -> Self {
        let count = clients.len();
        Self {
            clients: clients.into_boxed_slice(),
            free: Mutex::new((0..count).rev().collect()),
            permits: Semaphore::new(count),
        }
    }

    pub fn len(&self) -> usize {
        self.clients.len()
    }

    pub fn is_empty(&self) -> bool {
        self.clients.is_empty()
    }

    pub async fn take(&self) -> Result<Lane<'_>, Error> {
        let permit = self.permits.acquire().await.map_err(|_| Error::Stopped)?;
        let index = self
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .ok_or(Error::Layout)?;
        Ok(Lane {
            lanes: self,
            index,
            _permit: permit,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Cdn {
    lanes: Arc<Lanes>,
    url: Arc<str>,
    size: u64,
}

impl Cdn {
    pub fn new(lanes: Arc<Lanes>, url: &str, size: u64) -> Self {
        Self {
            lanes,
            url: Arc::from(url),
            size,
        }
    }

    async fn range(&self, pieces: &Pieces, at: &mut u64, end: u64) -> Result<(), Error> {
        let lane = self.lanes.take().await?;
        let mut body = lane.client().range(&self.url, *at, end, self.size).await?;
        while let Some(data) = body.next().await {
            let data = data?;
            *at += data.len() as u64;
            pieces.send(data).map_err(|_| Error::Stopped)?;
        }
        Ok(())
    }

    async fn part(self, start: u64, length: usize, pieces: Pieces) -> Result<(), Error> {
        let end = start.saturating_add(length as u64);
        let mut at = start;
        let mut failures = 0;
        while at < end {
            let before = at;
            let error = match self.range(&pieces, &mut at, end).await {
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
        Ok(())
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
            self.lanes.len().max(1),
            |at| {
                let length = if at == first {
                    FIRST_PART_BYTES
                } else {
                    media::UPSTREAM_RANGE_BYTES
                };
                Ok(at.saturating_add(length.min(window)))
            },
            |at, length, pieces| self.clone().part(at, length, pieces),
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
            |at, length, pieces| {
                let pool = Arc::clone(&self.pool);
                let media = Arc::clone(&self.media);
                async move {
                    let data = media.read(&pool, at, length).await?;
                    pieces.send(data).map_err(|_| Error::Stopped)
                }
            },
        )
        .await
    }
}

pub(crate) type Pieces = mpsc::UnboundedSender<Bytes>;

pub(crate) async fn ordered<B, R, F>(
    sink: &mut Sink,
    end: u64,
    parallel: usize,
    boundary: B,
    read: R,
) -> Result<(), Error>
where
    B: Fn(u64) -> Result<u64, Error>,
    R: Fn(u64, usize, Pieces) -> F,
    F: Future<Output = Result<(), Error>> + Send + 'static,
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
            let (sender, receiver) = mpsc::unbounded_channel();
            pending.push_back((
                reservation,
                length,
                Task::spawn(read(next, size, sender)),
                receiver,
            ));
            next = stop;
        }
        let Some((reservation, length, task, mut pieces)) = pending.pop_front() else {
            return Ok(());
        };
        let mut reservation = Some(reservation);
        let mut received = 0u64;
        while received < length {
            let Some(piece) = pieces.recv().await else {
                task.join()
                    .await
                    .ok_or_else(|| Error::Upstream("a read task failed".to_owned()))??;
                return Err(Error::Truncated);
            };
            if piece.is_empty() {
                continue;
            }
            received += piece.len() as u64;
            if received > length {
                return Err(Error::Truncated);
            }
            let share = if received == length {
                reservation.take()
            } else {
                reservation
                    .as_mut()
                    .and_then(|whole| whole.split(piece.len() as u64))
            }
            .ok_or(Error::OutOfRange)?;
            sink.send(share, piece).await?;
        }
    }
}
