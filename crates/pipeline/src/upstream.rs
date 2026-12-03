use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

use bytes::Bytes;
use crabby_config::media;
use crabby_egress::{Lanes, Priority};
use crabby_usenet::{Connect, Media, Pool};

use crate::Error;
use crate::inflight::{Inflight, Owner, Part};
use crate::stop::Task;
use crate::window::{Parts, Sink, Upstream};

const MAX_FAILED_ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_millis(250);
const LONGEST_RATE_LIMIT_WAIT: Duration = Duration::from_secs(10);
const FIRST_PART_BYTES: u64 = 1024 * 1024;
const RAMP_UNREAD_DIVISOR: u64 = 2;
const SHORT_PART_BYTES: u64 = 2 * 1024 * 1024;
const FIRST_PART_LANES: usize = 1;
const RATE_RISE_DIVISOR: u64 = 4;
const PART_SIZE_STEP: u64 = 1024 * 1024;
pub(crate) const LARGEST_PART_BYTES: u64 = 6 * PART_SIZE_STEP;
pub(crate) const WINDOW_SLACK_BYTES: u64 = 8 * PART_SIZE_STEP;
const SLOW_START_DIVISOR: u64 = 2;
const NANOS_PER_SECOND: u128 = 1_000_000_000;

#[derive(Debug, Default)]
pub(crate) struct Rate(AtomicU64);

impl Rate {
    pub(crate) fn record(&self, bytes: u64, elapsed: Duration) {
        if bytes < media::UPSTREAM_RANGE_BYTES {
            return;
        }
        let nanos = elapsed.as_nanos().max(1);
        let sample =
            u64::try_from(u128::from(bytes) * NANOS_PER_SECOND / nanos).unwrap_or(u64::MAX);
        let _ = self
            .0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |known| {
                Some(if known == 0 || sample <= known {
                    sample
                } else {
                    known.saturating_add(((sample - known) / RATE_RISE_DIVISOR).min(known))
                })
            });
    }

    pub(crate) fn bytes_per_second(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Debug)]
pub struct Cdn {
    lanes: Arc<Lanes>,
    url: Arc<str>,
    size: u64,
    rate: Arc<Rate>,
    inflight: Arc<Inflight>,
}

impl Cdn {
    pub fn new(lanes: Arc<Lanes>, url: &str, size: u64) -> Self {
        Self {
            lanes,
            url: Arc::from(url),
            size,
            rate: Arc::default(),
            inflight: Arc::default(),
        }
    }

    async fn range(
        &self,
        (pieces, owner): (&Pieces, Option<&Owner>),
        at: &mut u64,
        end: u64,
        priority: Priority,
    ) -> Result<(), Error> {
        let mut received = self
            .lanes
            .stream(&self.url, (*at, end), self.size, priority);
        let mut first = None;
        let mut bytes = 0;
        while let Some(data) = received.recv().await {
            let data = data?;
            first.get_or_insert_with(Instant::now);
            bytes += data.len() as u64;
            *at += data.len() as u64;
            if let Some(owner) = owner {
                owner.publish(&data);
            }
            pieces.send(data).map_err(|_| Error::Stopped)?;
        }
        if let Some(first) = first {
            self.rate.record(bytes, first.elapsed());
        }
        Ok(())
    }

    async fn part(
        self,
        start: u64,
        length: usize,
        pieces: Pieces,
        priority: Priority,
    ) -> Result<(), Error> {
        let end = start.saturating_add(length as u64);
        let mut at = start;
        let mut owner = match self.inflight.part(start, end, priority) {
            Part::Follow(shared) => {
                at = shared.follow(start, end, &pieces).await?;
                None
            }
            Part::Own(owner) => Some(owner),
        };
        let mut failures = 0;
        while at < end {
            let before = at;
            let result = self
                .range((&pieces, owner.as_ref()), &mut at, end, priority)
                .await;
            if at < end {
                owner = None;
            }
            let error = match result {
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

pub(crate) fn part_end(
    start: u64,
    (at, delivered): (u64, u64),
    window: u64,
    (parts, largest): (Parts, u64),
) -> u64 {
    let base = media::UPSTREAM_RANGE_BYTES;
    let length = if parts == Parts::ShortFirst && at.saturating_sub(start) < media::PROBE_BYTES {
        SHORT_PART_BYTES.min(base)
    } else {
        let read = delivered.saturating_sub(start);
        let grown = read / SLOW_START_DIVISOR / PART_SIZE_STEP * PART_SIZE_STEP;
        largest.min(grown).max(base)
    };
    at.saturating_add(length.min(window))
}

pub(crate) fn largest_part(
    bytes_per_second: u64,
    (window, parallel): (u64, usize),
    (requests, period): (NonZeroU32, Duration),
    held_back: bool,
) -> u64 {
    let base = media::UPSTREAM_RANGE_BYTES;
    if held_back {
        return base;
    }
    let parallel = u64::try_from(parallel.max(1)).unwrap_or(u64::MAX);
    let paced = u128::from(bytes_per_second)
        .saturating_mul(u128::from(parallel))
        .saturating_mul(period.as_nanos())
        / (u128::from(requests.get()) * NANOS_PER_SECOND);
    let paced = u64::try_from(paced).unwrap_or(u64::MAX);
    let room = window.saturating_sub(WINDOW_SLACK_BYTES) / parallel;
    (paced.min(room).min(LARGEST_PART_BYTES) / PART_SIZE_STEP * PART_SIZE_STEP).max(base)
}

fn parallel_parts(lanes: usize, parts: Parts) -> usize {
    match parts {
        Parts::Long => lanes,
        Parts::ShortFirst => lanes.saturating_sub(FIRST_PART_LANES),
    }
    .max(1)
}

impl Upstream for Cdn {
    fn size(&self) -> u64 {
        self.size
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        let window = sink.window();
        let priority = sink.priority();
        let _playing = (priority == Priority::Playback).then(|| self.lanes.playing());
        let start = sink.offset();
        let parts = sink.parts();
        let first_end = start.saturating_add(FIRST_PART_BYTES.min(window)).min(end);
        let parallel = parallel_parts(self.lanes.len(), parts);
        let beside_playback = priority != Priority::Playback;
        let largest = || {
            let held_back = beside_playback && self.lanes.is_playing();
            largest_part(
                self.rate.bytes_per_second(),
                (window, parallel),
                self.lanes.pace(),
                held_back,
            )
        };
        ramped(
            sink,
            (first_end, end),
            parallel,
            |at, delivered| Ok(part_end(start, (at, delivered), window, (parts, largest()))),
            |at, length, pieces| self.clone().part(at, length, pieces, priority),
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
            |at, _| Ok(media.span_end(at)?),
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

pub(crate) async fn ramped<B, R, F>(
    sink: &mut Sink,
    (first_end, end): (u64, u64),
    parallel: usize,
    boundary: B,
    read: R,
) -> Result<(), Error>
where
    B: Fn(u64, u64) -> Result<u64, Error>,
    R: Fn(u64, usize, Pieces) -> F,
    F: Future<Output = Result<(), Error>> + Send + 'static,
{
    let start = sink.offset();
    let unread_before = sink.unread();
    ordered(sink, first_end, 1, |_, _| Ok(first_end), &read).await?;
    if sink.offset() >= end {
        return Ok(());
    }
    let first_part_left = first_end.saturating_sub(start) / RAMP_UNREAD_DIVISOR;
    sink.unread_at_most(unread_before.saturating_add(first_part_left))
        .await?;
    ordered(sink, end, parallel, boundary, read).await
}

pub(crate) async fn ordered<B, R, F>(
    sink: &mut Sink,
    end: u64,
    parallel: usize,
    boundary: B,
    read: R,
) -> Result<(), Error>
where
    B: Fn(u64, u64) -> Result<u64, Error>,
    R: Fn(u64, usize, Pieces) -> F,
    F: Future<Output = Result<(), Error>> + Send + 'static,
{
    let parallel = parallel.max(1);
    let mut pending = VecDeque::with_capacity(parallel);
    let mut next = sink.offset();
    loop {
        while pending.len() < parallel && next < end {
            let stop = boundary(next, sink.offset())?.min(end);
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
