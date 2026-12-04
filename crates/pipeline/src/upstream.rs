use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::{Instant, Interval, MissedTickBehavior};

use bytes::Bytes;
use crabby_config::media;
use crabby_egress::{Lanes, Priority, Rank, Turn};
use crabby_usenet::{Connect, Media, Pool};

use crate::Error;
use crate::inflight::{Inflight, Owner, Part};
use crate::stop::Task;
use crate::window::{Parts, Reservation, Sink, Upstream};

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
const RESCUE_CHECK: Duration = Duration::from_millis(250);
const RESCUE_RATE_WINDOW: Duration = Duration::from_secs(1);
const RESCUE_SAMPLES: usize = 8;
const HEAD_WARMUP: Duration = Duration::from_millis(1500);
const LAG_FACTOR: u64 = 4;
const SMALLEST_RESCUED_REST: u64 = 1024 * 1024;
const LONGEST_HEAD_LAG_SECONDS: u64 = 2;
const SMALLEST_PEER_SAMPLE: u64 = 1024 * 1024;
const SHORTEST_PEER_SPAN: Duration = Duration::from_millis(100);
const RESCUE_CONFIRMATIONS: u32 = 2;

fn per_second(bytes: u64, elapsed: Duration) -> u64 {
    let nanos = elapsed.as_nanos().max(1);
    u64::try_from(u128::from(bytes) * NANOS_PER_SECOND / nanos).unwrap_or(u64::MAX)
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Own {
    bytes: u64,
    first: Option<Instant>,
    last: Option<Instant>,
}

#[derive(Debug, Default)]
pub(crate) struct Progress {
    own: Mutex<Own>,
    retire: Arc<AtomicBool>,
    busy: AtomicBool,
    rank: OnceLock<Rank>,
}

impl Progress {
    fn lock(&self) -> MutexGuard<'_, Own> {
        self.own.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn record(&self, bytes: u64) {
        let now = Instant::now();
        let mut own = self.lock();
        own.bytes += bytes;
        own.first.get_or_insert(now);
        own.last = Some(now);
    }

    fn own(&self) -> Own {
        *self.lock()
    }

    pub(crate) fn retire(&self) {
        self.retire.store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn is_retired(&self) -> bool {
        self.retire.load(Ordering::SeqCst)
    }

    pub(crate) fn mark_busy(&self) {
        self.busy.store(true, Ordering::SeqCst);
    }

    fn was_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    pub(crate) fn rank(&self) -> Option<Rank> {
        self.rank.get().copied()
    }

    pub(crate) fn keep_rank(&self, rank: Rank) {
        let _ = self.rank.set(rank);
    }
}

pub(crate) fn line_up(lanes: &Lanes, progress: &Progress) -> Turn {
    let turn = progress
        .rank()
        .map_or_else(|| lanes.line_up(), |rank| lanes.line_up_at(rank));
    progress.keep_rank(turn.rank());
    turn
}

#[derive(Clone, Debug)]
pub(crate) struct Pieces {
    sender: mpsc::UnboundedSender<Bytes>,
    progress: Arc<Progress>,
}

impl Pieces {
    #[cfg(test)]
    pub(crate) fn new(sender: mpsc::UnboundedSender<Bytes>) -> Self {
        Self {
            sender,
            progress: Arc::default(),
        }
    }

    pub(crate) fn send(&self, data: Bytes) -> Result<(), mpsc::error::SendError<Bytes>> {
        self.sender.send(data)
    }

    pub(crate) fn progress(&self) -> &Arc<Progress> {
        &self.progress
    }
}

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
        (priority, turn): (Priority, Option<Turn>),
    ) -> Result<(), Error> {
        let retire = Arc::clone(&pieces.progress().retire);
        let received =
            self.lanes
                .stream_retiring(&self.url, (*at, end), self.size, priority, retire, turn);
        self.receive(received, (pieces, owner), at).await
    }

    async fn receive(
        &self,
        mut received: crabby_egress::Received,
        (pieces, owner): (&Pieces, Option<&Owner>),
        at: &mut u64,
    ) -> Result<(), Error> {
        let mut first = None;
        let mut bytes = 0;
        while let Some(data) = received.recv().await {
            let data = match data {
                Err(crabby_egress::Error::Busy) => {
                    pieces.progress().mark_busy();
                    return Ok(());
                }
                other => other?,
            };
            first.get_or_insert_with(Instant::now);
            bytes += data.len() as u64;
            *at += data.len() as u64;
            pieces.progress().record(data.len() as u64);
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

    async fn rescue(self, start: u64, length: usize, pieces: Pieces) -> Result<(), Error> {
        let end = start.saturating_add(length as u64);
        let retire = Arc::clone(&pieces.progress().retire);
        let received = self
            .lanes
            .rescue(&self.url, (start, end), self.size, retire);
        let mut at = start;
        self.receive(received, (&pieces, None), &mut at).await
    }

    pub(crate) fn part(
        self,
        start: u64,
        length: usize,
        pieces: Pieces,
        priority: Priority,
    ) -> impl Future<Output = Result<(), Error>> + Send + 'static {
        let turn =
            (priority == Priority::Playback).then(|| line_up(&self.lanes, pieces.progress()));
        self.read_part(start, length, pieces, (priority, turn))
    }

    async fn read_part(
        self,
        start: u64,
        length: usize,
        pieces: Pieces,
        (priority, mut turn): (Priority, Option<Turn>),
    ) -> Result<(), Error> {
        let end = start.saturating_add(length as u64);
        let mut at = start;
        let mut owner = match self.inflight.part(start, end, priority) {
            Part::Follow(shared) => {
                drop(turn.take());
                at = shared.follow(start, end, &pieces).await?;
                None
            }
            Part::Own(owner) => Some(owner),
        };
        let mut failures = 0;
        while at < end {
            let before = at;
            let next = turn.take().or_else(|| {
                (priority == Priority::Playback).then(|| line_up(&self.lanes, pieces.progress()))
            });
            let result = self
                .range((&pieces, owner.as_ref()), &mut at, end, (priority, next))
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
        let rescue = |at, length, pieces| self.clone().rescue(at, length, pieces);
        ramped(
            sink,
            (first_end, end),
            parallel,
            |at, delivered| Ok(part_end(start, (at, delivered), window, (parts, largest()))),
            (
                |at, length, pieces| self.clone().part(at, length, pieces, priority),
                (priority == Priority::Playback).then_some(&rescue),
            ),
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
            NO_RESCUE,
        )
        .await
    }
}

pub(crate) type NoRescue = fn(u64, usize, Pieces) -> std::future::Ready<Result<(), Error>>;
pub(crate) const NO_RESCUE: Option<&NoRescue> = None;

pub(crate) async fn ramped<B, R, F, S, G>(
    sink: &mut Sink,
    (first_end, end): (u64, u64),
    parallel: usize,
    boundary: B,
    (read, rescue): (R, Option<&S>),
) -> Result<(), Error>
where
    B: Fn(u64, u64) -> Result<u64, Error>,
    R: Fn(u64, usize, Pieces) -> F,
    F: Future<Output = Result<(), Error>> + Send + 'static,
    S: Fn(u64, usize, Pieces) -> G,
    G: Future<Output = Result<(), Error>> + Send + 'static,
{
    let start = sink.offset();
    let unread_before = sink.unread();
    ordered(sink, first_end, 1, |_, _| Ok(first_end), &read, None::<&S>).await?;
    if sink.offset() >= end {
        return Ok(());
    }
    let first_part_left = first_end.saturating_sub(start) / RAMP_UNREAD_DIVISOR;
    sink.unread_at_most(unread_before.saturating_add(first_part_left))
        .await?;
    ordered(sink, end, parallel, boundary, read, rescue).await
}

struct Copy {
    task: Task<Result<(), Error>>,
    pieces: mpsc::UnboundedReceiver<Bytes>,
    progress: Arc<Progress>,
    at: u64,
}

impl Copy {
    fn spawn<W>(work: W, at: u64, rank: Option<Rank>) -> Self
    where
        W: FnOnce(Pieces) -> Task<Result<(), Error>>,
    {
        let (sender, pieces) = mpsc::unbounded_channel();
        let progress = Arc::new(Progress::default());
        if let Some(rank) = rank {
            progress.keep_rank(rank);
        }
        let task = work(Pieces {
            sender,
            progress: Arc::clone(&progress),
        });
        Self {
            task,
            pieces,
            progress,
            at,
        }
    }

    async fn failure(self) -> Error {
        match self.task.join().await {
            None => Error::Upstream("a read task failed".to_owned()),
            Some(Err(error)) => error,
            Some(Ok(())) => Error::Truncated,
        }
    }
}

struct Pending {
    reservation: Reservation,
    start: u64,
    length: u64,
    copy: Copy,
}

pub(crate) async fn ordered<B, R, F, S, G>(
    sink: &mut Sink,
    end: u64,
    parallel: usize,
    boundary: B,
    read: R,
    rescue: Option<&S>,
) -> Result<(), Error>
where
    B: Fn(u64, u64) -> Result<u64, Error>,
    R: Fn(u64, usize, Pieces) -> F,
    F: Future<Output = Result<(), Error>> + Send + 'static,
    S: Fn(u64, usize, Pieces) -> G,
    G: Future<Output = Result<(), Error>> + Send + 'static,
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
            let start = next;
            pending.push_back(Pending {
                reservation,
                start,
                length,
                copy: Copy::spawn(|pieces| Task::spawn(read(start, size, pieces)), 0, None),
            });
            next = stop;
        }
        let Some(head) = pending.pop_front() else {
            return Ok(());
        };
        let mut watch = rescue.map(|rescue| (Watch::new(), rescue));
        deliver_head(sink, (head, &pending), &read, watch.as_mut()).await?;
    }
}

struct Head {
    reservation: Option<Reservation>,
    length: u64,
    emitted: u64,
}

impl Head {
    async fn emit(&mut self, sink: &mut Sink, at: &mut u64, piece: Bytes) -> Result<(), Error> {
        let from = *at;
        *at += piece.len() as u64;
        if *at > self.length {
            return Err(Error::Truncated);
        }
        if *at <= self.emitted {
            return Ok(());
        }
        let skipped = usize::try_from(self.emitted.checked_sub(from).ok_or(Error::Layout)?)
            .map_err(|_| Error::OutOfRange)?;
        let piece = piece.slice(skipped..);
        self.emitted += piece.len() as u64;
        let share = if self.emitted == self.length {
            self.reservation.take()
        } else {
            self.reservation
                .as_mut()
                .and_then(|whole| whole.split(piece.len() as u64))
        }
        .ok_or(Error::OutOfRange)?;
        sink.send(share, piece).await
    }
}

enum Event {
    Original(Option<Bytes>),
    Rescued(Option<Bytes>),
    Tick,
}

async fn next_piece(copy: &mut Option<Copy>) -> Option<Bytes> {
    match copy {
        Some(copy) => copy.pieces.recv().await,
        None => std::future::pending().await,
    }
}

async fn deliver_head<R, F, S, G>(
    sink: &mut Sink,
    (head, peers): (Pending, &VecDeque<Pending>),
    read: &R,
    mut watch: Option<&mut (Watch, &S)>,
) -> Result<(), Error>
where
    R: Fn(u64, usize, Pieces) -> F,
    F: Future<Output = Result<(), Error>> + Send + 'static,
    S: Fn(u64, usize, Pieces) -> G,
    G: Future<Output = Result<(), Error>> + Send + 'static,
{
    let Pending {
        reservation,
        start,
        length,
        copy,
    } = head;
    let mut part = Head {
        reservation: Some(reservation),
        length,
        emitted: 0,
    };
    let rank = copy.progress.rank();
    let mut original = Some(copy);
    let mut rescued: Option<Copy> = None;
    let mut failure = None;
    let mut retired = false;
    while part.emitted < length {
        let event = tokio::select! {
            biased;
            piece = next_piece(&mut original) => Event::Original(piece),
            piece = next_piece(&mut rescued) => Event::Rescued(piece),
            () = Watch::tick(watch.as_deref_mut()) => Event::Tick,
        };
        match event {
            Event::Original(Some(piece)) => {
                let copy = original.as_mut().ok_or(Error::Layout)?;
                part.emit(sink, &mut copy.at, piece).await?;
            }
            Event::Original(None) => {
                if let Some(copy) = original.take() {
                    failure = Some(copy.failure().await);
                }
            }
            Event::Rescued(Some(piece)) => {
                let overrun = rescued
                    .as_ref()
                    .is_none_or(|copy| copy.at + piece.len() as u64 > length);
                if overrun {
                    rescued = None;
                } else if let Some(copy) = rescued.as_mut() {
                    part.emit(sink, &mut copy.at, piece).await?;
                    let ahead = copy.at;
                    if original
                        .as_ref()
                        .is_some_and(|original| ahead > original.at)
                        && let Some(original) = original.take()
                    {
                        original.progress.retire();
                        retired = true;
                    }
                }
            }
            Event::Rescued(None) => {
                if let Some(copy) = rescued.take() {
                    if copy.progress.was_busy() {
                        if let Some((watch, _)) = watch.as_deref_mut() {
                            watch.spent = false;
                        }
                    } else if original.is_none() {
                        failure = Some(copy.failure().await);
                    }
                }
            }
            Event::Tick => {
                if let (Some((watch, rescue)), Some(copy)) =
                    (watch.as_deref_mut(), original.as_ref())
                    && watch.wants_rescue(&copy.progress.own(), peers, length - part.emitted)
                {
                    watch.spent = true;
                    let at = part.emitted;
                    let size = usize::try_from(length - at).map_err(|_| Error::OutOfRange)?;
                    rescued = Some(Copy::spawn(
                        |pieces| Task::spawn(rescue(start + at, size, pieces)),
                        at,
                        None,
                    ));
                }
            }
        }
        if retired && original.is_none() && rescued.is_none() && part.emitted < length {
            retired = false;
            let at = part.emitted;
            let size = usize::try_from(length - at).map_err(|_| Error::OutOfRange)?;
            original = Some(Copy::spawn(
                |pieces| Task::spawn(read(start + at, size, pieces)),
                at,
                rank,
            ));
        }
        if original.is_none() && rescued.is_none() && part.emitted < length {
            return Err(failure.unwrap_or(Error::Truncated));
        }
    }
    Ok(())
}

struct Watch {
    interval: Interval,
    samples: [Option<(Instant, u64)>; RESCUE_SAMPLES],
    next: usize,
    confirmed: u32,
    spent: bool,
}

impl Watch {
    fn new() -> Self {
        let mut interval = tokio::time::interval(RESCUE_CHECK);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            interval,
            samples: [None; RESCUE_SAMPLES],
            next: 0,
            confirmed: 0,
            spent: false,
        }
    }

    async fn tick<S>(watch: Option<&mut (Self, S)>) {
        match watch {
            Some((watch, _)) if !watch.spent => {
                watch.interval.tick().await;
            }
            _ => std::future::pending().await,
        }
    }

    fn wants_rescue(&mut self, head: &Own, peers: &VecDeque<Pending>, remaining: u64) -> bool {
        let now = Instant::now();
        let lags = self.lags(now, head, peers, remaining);
        self.samples[self.next] = Some((now, head.bytes));
        self.next = (self.next + 1) % RESCUE_SAMPLES;
        self.confirmed = if lags { self.confirmed + 1 } else { 0 };
        self.confirmed >= RESCUE_CONFIRMATIONS
    }

    fn lags(&self, now: Instant, head: &Own, peers: &VecDeque<Pending>, remaining: u64) -> bool {
        let Some(first) = head.first else {
            return false;
        };
        let lived = now.saturating_duration_since(first);
        if lived < HEAD_WARMUP || remaining < SMALLEST_RESCUED_REST {
            return false;
        }
        let Some((then, bytes_then)) = self
            .samples
            .iter()
            .flatten()
            .filter(|(at, _)| now.saturating_duration_since(*at) >= RESCUE_RATE_WINDOW)
            .max_by_key(|(at, _)| *at)
        else {
            return false;
        };
        let recent = per_second(
            head.bytes.saturating_sub(*bytes_then),
            now.saturating_duration_since(*then),
        );
        let whole = per_second(head.bytes, lived);
        let Some(peer) = peers
            .iter()
            .filter_map(|peer| finished_rate(peer.length, &peer.copy.progress.own()))
            .max()
        else {
            return false;
        };
        peer >= recent.saturating_mul(LAG_FACTOR)
            && peer >= whole.saturating_mul(LAG_FACTOR)
            && remaining >= recent.saturating_mul(LONGEST_HEAD_LAG_SECONDS)
    }
}

fn finished_rate(length: u64, own: &Own) -> Option<u64> {
    if length < SMALLEST_PEER_SAMPLE || own.bytes < length {
        return None;
    }
    let span = own.last?.saturating_duration_since(own.first?);
    Some(per_second(own.bytes, span.max(SHORTEST_PEER_SPAN)))
}
