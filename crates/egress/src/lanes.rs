use std::future::poll_fn;
use std::num::NonZeroU32;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::{Semaphore, SemaphorePermit, TryAcquireError, mpsc, watch};
use tokio::time::Instant;

use crate::client::{Anonymous, Body, Error, Persona, parse};
use crate::limiter::{RateLimiter, acquire_leaving, try_acquire_leaving};
use crate::line::{Line, Rank, Stage, Turn};

const BACKGROUND_SHARE_DIVISOR: usize = 2;
const MIN_BACKGROUND_LANES: usize = 1;
const CDN_REQUESTS_PER_WINDOW: NonZeroU32 = NonZeroU32::new(6).unwrap();
const CDN_REQUEST_WINDOW: Duration = Duration::from_secs(1);
const BACKGROUND_REQUEST_SHARE_DIVISOR: u32 = 3;
pub(crate) const LONGEST_DRAINED_REST: u64 = 8 * 1024 * 1024;
pub(crate) const LONGEST_DRAIN_TIME: Duration = Duration::from_secs(4);
const LONGEST_SHARED_PAUSE_WAIT: Duration = Duration::from_secs(10);
pub(crate) const PAUSE_CHECK_INTERVAL: Duration = Duration::from_secs(1);
const SHORTEST_RATE_SAMPLE: Duration = Duration::from_millis(500);
pub(crate) const SPARE_RESERVE_LANES: usize = 2;
pub(crate) const SMALLEST_YIELDED_REST: u64 = 512 * 1024;
pub(crate) const PLAYBACK_RESERVED_REQUESTS: usize = 2;
pub(crate) const PLAYBACK_START_WINDOWS: u32 = 2;
pub(crate) const RESCUE_RESERVED_REQUESTS: usize = 1;

type Make = fn(Persona) -> Result<Anonymous, Error>;

pub type Received = mpsc::UnboundedReceiver<Result<Bytes, Error>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Playback,
    Background,
    Spare,
}

struct Slot {
    origin: Option<String>,
    client: Anonymous,
}

pub struct Lanes {
    persona: Persona,
    make: Make,
    count: usize,
    pace: (NonZeroU32, Duration),
    free: Mutex<Vec<Slot>>,
    permits: Semaphore,
    background: Semaphore,
    spare: Semaphore,
    limiter: RateLimiter,
    background_limiter: RateLimiter,
    busy: watch::Sender<usize>,
    spares: AtomicUsize,
    share: usize,
    waiting: AtomicUsize,
    owed: AtomicUsize,
    playing: AtomicUsize,
    awaiting_start: AtomicUsize,
    played_from: Mutex<Option<Instant>>,
    rescuing: AtomicBool,
    line: Arc<Line>,
}

struct Starting<'a>(&'a Lanes);

impl<'a> Starting<'a> {
    fn new(lanes: &'a Lanes) -> Self {
        lanes.awaiting_start.fetch_add(1, Ordering::SeqCst);
        lanes.busy.send_modify(|_| {});
        Self(lanes)
    }
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.awaiting_start.fetch_sub(1, Ordering::SeqCst);
        self.0.busy.send_modify(|_| {});
    }
}

struct Rescuing<'a>(&'a Lanes);

impl<'a> Rescuing<'a> {
    fn claim(lanes: &'a Lanes) -> Option<Self> {
        lanes
            .rescuing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self(lanes))
    }
}

impl Drop for Rescuing<'_> {
    fn drop(&mut self) {
        self.0.rescuing.store(false, Ordering::SeqCst);
    }
}

pub struct Playing<'a>(&'a Lanes);

impl Drop for Playing<'_> {
    fn drop(&mut self) {
        self.0.playing.fetch_sub(1, Ordering::SeqCst);
        self.0.busy.send_modify(|_| {});
    }
}

struct Waiting<'a>(&'a Lanes);

impl<'a> Waiting<'a> {
    fn new(lanes: &'a Lanes) -> Self {
        lanes.waiting.fetch_add(1, Ordering::SeqCst);
        lanes.owed.fetch_add(1, Ordering::SeqCst);
        lanes.busy.send_modify(|_| {});
        Self(lanes)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let lanes = self.0;
        lanes.waiting.fetch_sub(1, Ordering::SeqCst);
        let _ = lanes
            .owed
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |owed| {
                let left = lanes.waiting.load(Ordering::SeqCst);
                (owed > left).then_some(left)
            });
    }
}

struct Busy<'a>(&'a Lanes);

impl<'a> Busy<'a> {
    fn new(lanes: &'a Lanes) -> Self {
        lanes.busy.send_modify(|count| *count += 1);
        Self(lanes)
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0
            .busy
            .send_modify(|count| *count = count.saturating_sub(1));
    }
}

struct Spare<'a>(&'a Lanes);

impl<'a> Spare<'a> {
    fn claim(lanes: &'a Lanes) -> Option<Self> {
        lanes
            .spares
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |spares| {
                lanes.room_beside(spares).then_some(spares + 1)
            })
            .ok()
            .map(|_| Self(lanes))
    }
}

impl Drop for Spare<'_> {
    fn drop(&mut self) {
        self.0.spares.fetch_sub(1, Ordering::SeqCst);
        self.0.busy.send_modify(|_| {});
    }
}

pub struct Lane<'a> {
    lanes: &'a Lanes,
    slot: Option<Slot>,
    _permit: SemaphorePermit<'a>,
    background: Option<SemaphorePermit<'a>>,
    _busy: Option<Busy<'a>>,
    spare: Option<Spare<'a>>,
    gave_way: bool,
    retired: bool,
}

impl std::fmt::Debug for Lanes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Lanes")
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn origin(url: &str) -> Result<String, Error> {
    let url = parse(url)?;
    let host = url
        .host_str()
        .ok_or_else(|| Error::InvalidUrl("the address has no host".to_owned()))?;
    let port = url.port_or_known_default().unwrap_or_default();
    Ok(format!("{}://{host}:{port}", url.scheme()))
}

impl Lanes {
    pub fn new(persona: Persona, count: usize) -> Result<Self, Error> {
        let pace = (CDN_REQUESTS_PER_WINDOW, CDN_REQUEST_WINDOW);
        Self::with(persona, count, Anonymous::lane, pace)
    }

    #[cfg(test)]
    pub(crate) fn for_plain_http_tests(
        persona: Persona,
        count: usize,
        pace: (NonZeroU32, Duration),
    ) -> Result<Self, Error> {
        Self::with(persona, count, Anonymous::lane_for_plain_http_tests, pace)
    }

    fn with(
        persona: Persona,
        count: usize,
        make: Make,
        (requests, window): (NonZeroU32, Duration),
    ) -> Result<Self, Error> {
        let free = (0..count)
            .map(|_| {
                Ok(Slot {
                    origin: None,
                    client: make(persona)?,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let background = (count / BACKGROUND_SHARE_DIVISOR).max(MIN_BACKGROUND_LANES);
        let background_requests =
            NonZeroU32::new(requests.get() / BACKGROUND_REQUEST_SHARE_DIVISOR)
                .unwrap_or(NonZeroU32::MIN);
        Ok(Self {
            persona,
            make,
            count,
            pace: (requests, window),
            free: Mutex::new(free),
            permits: Semaphore::new(count),
            background: Semaphore::new(background),
            spare: Semaphore::new(count),
            limiter: RateLimiter::new(requests, window),
            background_limiter: RateLimiter::new(background_requests, window),
            busy: watch::Sender::new(0),
            spares: AtomicUsize::new(0),
            share: background,
            waiting: AtomicUsize::new(0),
            owed: AtomicUsize::new(0),
            playing: AtomicUsize::new(0),
            awaiting_start: AtomicUsize::new(0),
            played_from: Mutex::new(None),
            rescuing: AtomicBool::new(false),
            line: Arc::default(),
        })
    }

    pub fn playing(&self) -> Playing<'_> {
        if self.playing.fetch_add(1, Ordering::SeqCst) == 0 {
            *lock(&self.played_from) = Some(Instant::now());
        }
        self.busy.send_modify(|_| {});
        Playing(self)
    }

    pub fn line_up(&self) -> Turn {
        self.line.join()
    }

    pub fn line_up_at(&self, rank: Rank) -> Turn {
        self.line.join_at(rank)
    }

    pub fn turns_in_line(&self) -> usize {
        self.line.len()
    }

    pub fn lowest_rank_in_line(&self) -> Option<Rank> {
        self.line.lowest_rank()
    }

    #[cfg(test)]
    pub(crate) fn owed_and_waiting(&self) -> (usize, usize) {
        (
            self.owed.load(Ordering::SeqCst),
            self.waiting.load(Ordering::SeqCst),
        )
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::SeqCst) > 0
    }

    pub fn pace(&self) -> (NonZeroU32, Duration) {
        self.pace
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[cfg(test)]
    pub(crate) async fn take(&self, url: &str, priority: Priority) -> Result<Lane<'_>, Error> {
        self.take_in_line(url, priority, None).await
    }

    pub(crate) async fn take_in_line(
        &self,
        url: &str,
        priority: Priority,
        turn: Option<&Turn>,
    ) -> Result<Lane<'_>, Error> {
        let origin = origin(url)?;
        let playback = priority == Priority::Playback;
        let fresh = (playback && turn.is_none()).then(|| self.line_up());
        let turn = turn.or(fresh.as_ref()).filter(|_| playback);
        loop {
            if let Some(lane) = self.take_once(&origin, priority, turn).await? {
                return Ok(lane);
            }
        }
    }

    fn room_beside(&self, spares: usize) -> bool {
        let busy = *self.busy.borrow();
        let within_share = spares < self.share || !self.is_playing();
        let beside = if busy == 0 {
            spares == 0 || spares + SPARE_RESERVE_LANES < self.count
        } else {
            busy + spares + SPARE_RESERVE_LANES < self.count
        };
        within_share && beside
    }

    fn room_for_spare(&self) -> bool {
        self.room_beside(self.spares.load(Ordering::SeqCst))
    }

    fn claim_an_owed_lane(&self) -> bool {
        self.owed
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |owed| {
                owed.checked_sub(1)
            })
            .is_ok()
    }

    async fn until_a_lane_is_owed(&self) {
        let mut changed = self.busy.subscribe();
        while !self.claim_an_owed_lane() {
            if changed.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    async fn take_once(
        &self,
        origin: &str,
        priority: Priority,
        turn: Option<&Turn>,
    ) -> Result<Option<Lane<'_>>, Error> {
        let spare = priority == Priority::Spare;
        self.refuse_a_long_pause()?;
        let busy = match priority {
            Priority::Playback | Priority::Background => Some(Busy::new(self)),
            Priority::Spare => {
                self.until_room().await;
                None
            }
        };
        let background = match priority {
            Priority::Playback => None,
            Priority::Background => {
                Some(self.background.acquire().await.map_err(|_| Error::Closed)?)
            }
            Priority::Spare => Some(self.spare.acquire().await.map_err(|_| Error::Closed)?),
        };
        let permit = if let Some(turn) = turn {
            self.permit_in_line(turn).await?
        } else {
            match self.permits.try_acquire() {
                Ok(permit) => permit,
                Err(TryAcquireError::Closed) => return Err(Error::Closed),
                Err(TryAcquireError::NoPermits) => {
                    let waiting = (!spare).then(|| Waiting::new(self));
                    let permit = self.permits.acquire().await.map_err(|_| Error::Closed)?;
                    drop(waiting);
                    permit
                }
            }
        };
        let claimed = if spare {
            let Some(claimed) = Spare::claim(self) else {
                return Ok(None);
            };
            Some(claimed)
        } else {
            None
        };
        self.refuse_a_long_pause()?;
        let mut lane = Lane {
            lanes: self,
            slot: Some(self.free_slot(origin)?),
            _permit: permit,
            background,
            _busy: busy,
            spare: claimed,
            gave_way: false,
            retired: false,
        };
        self.aim(&mut lane, origin)?;
        let shared = lane.background.is_some();
        let granted = async {
            if shared {
                self.until_a_shared_start().await
            } else {
                self.until_a_playback_start(turn).await
            }
        };
        if spare {
            tokio::select! {
                biased;
                () = self.until_a_lane_is_owed() => {
                    lane.gave_way = true;
                    return Ok(None);
                }
                granted = granted => granted?,
            }
        } else {
            granted.await?;
        }
        Ok(Some(lane))
    }

    async fn permit_in_line(&self, turn: &Turn) -> Result<SemaphorePermit<'_>, Error> {
        self.until_in_turn(|| turn.may_ask_for_a_lane()).await?;
        let permit = match self.permits.try_acquire() {
            Ok(permit) => permit,
            Err(TryAcquireError::Closed) => return Err(Error::Closed),
            Err(TryAcquireError::NoPermits) => {
                let waiting = Waiting::new(self);
                let mut acquire = pin!(self.permits.acquire());
                let asked = tokio::task::coop::unconstrained(poll_fn(|context| {
                    Poll::Ready(acquire.as_mut().poll(context))
                }))
                .await;
                let permit = match asked {
                    Poll::Ready(permit) => permit,
                    Poll::Pending => {
                        turn.reach(Stage::Queued);
                        acquire.await
                    }
                };
                drop(waiting);
                permit.map_err(|_| Error::Closed)?
            }
        };
        turn.reach(Stage::Start);
        Ok(permit)
    }

    async fn until_in_turn(&self, in_turn: impl Fn() -> bool) -> Result<(), Error> {
        loop {
            let mut changed = self.line.subscribe();
            if in_turn() {
                return Ok(());
            }
            let _ = tokio::time::timeout(PAUSE_CHECK_INTERVAL, changed.changed()).await;
            self.refuse_a_long_pause()?;
        }
    }

    fn free_slot(&self, origin: &str) -> Result<Slot, Error> {
        let mut free = lock(&self.free);
        let position = free
            .iter()
            .position(|slot| slot.origin.as_deref() == Some(origin))
            .or_else(|| free.iter().position(|slot| slot.origin.is_none()))
            .or_else(|| (!free.is_empty()).then_some(0))
            .ok_or(Error::Closed)?;
        Ok(free.remove(position))
    }

    fn aim(&self, lane: &mut Lane<'_>, origin: &str) -> Result<(), Error> {
        if let Some(slot) = lane.slot.as_mut()
            && slot.origin.as_deref() != Some(origin)
        {
            slot.client = (self.make)(self.persona)?;
            slot.origin = Some(origin.to_owned());
        }
        Ok(())
    }

    fn take_a_rescue_lane(&self, origin: &str) -> Result<Option<Lane<'_>>, Error> {
        let permit = match self.permits.try_acquire() {
            Ok(permit) => permit,
            Err(TryAcquireError::Closed) => return Err(Error::Closed),
            Err(TryAcquireError::NoPermits) => return Ok(None),
        };
        if !try_acquire_leaving(&[(&self.limiter, RESCUE_RESERVED_REQUESTS)]) {
            return Ok(None);
        }
        let mut lane = Lane {
            lanes: self,
            slot: Some(self.free_slot(origin)?),
            _permit: permit,
            background: None,
            _busy: Some(Busy::new(self)),
            spare: None,
            gave_way: false,
            retired: false,
        };
        self.aim(&mut lane, origin)?;
        Ok(Some(lane))
    }

    async fn until_a_playback_start(&self, turn: Option<&Turn>) -> Result<(), Error> {
        let _starting = Starting::new(self);
        let capacity = usize::try_from(self.pace.0.get()).unwrap_or(usize::MAX);
        loop {
            let mut changed = self.line.subscribe();
            let owed_before = turn.map_or(0, Turn::starts_owed_before);
            let limiters = [(&self.limiter, owed_before)];
            let granted = async {
                if owed_before >= capacity {
                    let _ = changed.changed().await;
                    return false;
                }
                tokio::select! {
                    biased;
                    _ = changed.changed() => false,
                    () = acquire_leaving(&limiters) => true,
                }
            };
            if let Ok(true) = tokio::time::timeout(PAUSE_CHECK_INTERVAL, granted).await {
                return Ok(());
            }
            self.refuse_a_long_pause()?;
        }
    }

    async fn until_a_shared_start(&self) -> Result<(), Error> {
        loop {
            let mut changed = self.busy.subscribe();
            let playing = self.is_playing();
            let starting_time = self.left_of_playback_start();
            let watches_starts = !starting_time.is_zero();
            let playback_waits = watches_starts && self.playback_waits_for_a_start();
            let left_for_playback = (&self.limiter, PLAYBACK_RESERVED_REQUESTS);
            let limiters = if playing && watches_starts {
                [(&self.background_limiter, 0), left_for_playback]
            } else if playing {
                [(&self.background_limiter, 0), (&self.limiter, 0)]
            } else {
                [left_for_playback, left_for_playback]
            };
            let playback_changed = async {
                while changed.changed().await.is_ok() {
                    let start_phase_began =
                        !watches_starts && !self.left_of_playback_start().is_zero();
                    if self.is_playing() != playing
                        || start_phase_began
                        || (watches_starts && self.playback_waits_for_a_start() != playback_waits)
                    {
                        return;
                    }
                }
                std::future::pending::<()>().await;
            };
            let check = if watches_starts {
                PAUSE_CHECK_INTERVAL.min(starting_time)
            } else {
                PAUSE_CHECK_INTERVAL
            };
            if playback_waits {
                let _ = tokio::time::timeout(check, playback_changed).await;
            } else {
                tokio::select! {
                    biased;
                    () = playback_changed => {}
                    granted = tokio::time::timeout(check, acquire_leaving(&limiters)) => {
                        if granted.is_ok() {
                            return Ok(());
                        }
                    }
                }
            }
            self.refuse_a_long_pause()?;
        }
    }

    fn left_of_playback_start(&self) -> Duration {
        lock(&self.played_from).map_or(Duration::ZERO, |from| {
            (from + self.pace.1 * PLAYBACK_START_WINDOWS).saturating_duration_since(Instant::now())
        })
    }

    fn playback_waits_for_a_start(&self) -> bool {
        self.awaiting_start.load(Ordering::SeqCst) > 0
    }

    async fn until_room(&self) {
        let mut changed = self.busy.subscribe();
        while !self.room_for_spare() {
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    fn refuse_a_long_pause(&self) -> Result<(), Error> {
        let paused = self.limiter.paused_for();
        if paused > LONGEST_SHARED_PAUSE_WAIT {
            return Err(Error::RateLimited(paused));
        }
        Ok(())
    }

    pub fn stream(
        self: &Arc<Self>,
        url: &str,
        range: (u64, u64),
        size: u64,
        priority: Priority,
    ) -> Received {
        self.stream_retiring(url, range, size, priority, Arc::default(), None)
    }

    pub fn stream_retiring(
        self: &Arc<Self>,
        url: &str,
        range: (u64, u64),
        size: u64,
        priority: Priority,
        retire: Arc<AtomicBool>,
        turn: Option<Turn>,
    ) -> Received {
        let turn = match priority {
            Priority::Playback => Some(turn.unwrap_or_else(|| self.line_up())),
            Priority::Background | Priority::Spare => None,
        };
        let (sender, receiver) = mpsc::unbounded_channel();
        let lanes = Arc::clone(self);
        let url = url.to_owned();
        tokio::spawn(async move {
            let ask = (range, size, priority);
            if let Err(error) = lanes.deliver(&url, ask, (&sender, &retire), turn).await {
                let _ = sender.send(Err(error));
            }
        });
        receiver
    }

    pub fn rescue(
        self: &Arc<Self>,
        url: &str,
        (start, end): (u64, u64),
        size: u64,
        retire: Arc<AtomicBool>,
    ) -> Received {
        let (sender, receiver) = mpsc::unbounded_channel();
        let lanes = Arc::clone(self);
        let url = url.to_owned();
        tokio::spawn(async move {
            let result = async {
                let origin = origin(&url)?;
                let Some(_rescuing) = Rescuing::claim(&lanes) else {
                    return Err(Error::Busy);
                };
                let Some(mut lane) = lanes.take_a_rescue_lane(&origin)? else {
                    return Err(Error::Busy);
                };
                let body = lane.range(&url, start, end, size).await?;
                if let Sent::Retired = lanes.send(body, false, &sender, &retire).await? {
                    lane.retired = true;
                }
                Ok(())
            }
            .await;
            if let Err(error) = result {
                let _ = sender.send(Err(error));
            }
        });
        receiver
    }

    async fn deliver(
        &self,
        url: &str,
        ((start, end), size, priority): ((u64, u64), u64, Priority),
        (sender, retire): (&mpsc::UnboundedSender<Result<Bytes, Error>>, &AtomicBool),
        mut turn: Option<Turn>,
    ) -> Result<(), Error> {
        loop {
            let mut lane = tokio::select! {
                biased;
                () = sender.closed() => return Ok(()),
                lane = self.take_in_line(url, priority, turn.as_ref()) => lane?,
            };
            drop(turn.take());
            if sender.is_closed() {
                return Ok(());
            }
            let body = if lane.spare.is_some() {
                let answered = tokio::select! {
                    biased;
                    () = self.until_a_lane_is_owed() => None,
                    body = lane.range(url, start, end, size) => Some(body?),
                };
                let Some(body) = answered else {
                    lane.gave_way = true;
                    continue;
                };
                body
            } else {
                lane.range(url, start, end, size).await?
            };
            match self
                .send(body, lane.spare.is_some(), sender, retire)
                .await?
            {
                Sent::YieldedBeforeAnyByte => lane.gave_way = true,
                Sent::GaveWay => {
                    lane.gave_way = true;
                    return Ok(());
                }
                Sent::Retired => {
                    lane.retired = true;
                    return Ok(());
                }
                Sent::Done => return Ok(()),
            }
        }
    }

    async fn send(
        &self,
        mut body: Body,
        spare: bool,
        sender: &mpsc::UnboundedSender<Result<Bytes, Error>>,
        retire: &AtomicBool,
    ) -> Result<Sent, Error> {
        let started = Instant::now();
        let mut received = 0_u64;
        let mut drain_until = None;
        loop {
            if drain_until.is_some() && retire.load(Ordering::SeqCst) {
                return Ok(Sent::Retired);
            }
            if drain_until.is_some() && body.remaining() > LONGEST_DRAINED_REST {
                return Ok(Sent::Done);
            }
            let chunk = if let Some(until) = drain_until {
                match tokio::time::timeout_at(until, body.next()).await {
                    Ok(chunk) => chunk,
                    Err(_) => return Ok(Sent::Done),
                }
            } else {
                let may_yield = spare && body.remaining() > SMALLEST_YIELDED_REST;
                tokio::select! {
                    biased;
                    () = self.until_a_lane_is_owed(), if may_yield => {
                        if received == 0 {
                            return Ok(Sent::YieldedBeforeAnyByte);
                        }
                        return Ok(Sent::GaveWay);
                    }
                    chunk = body.next() => chunk,
                    () = sender.closed() => {
                        if let Some(left) = leave(retire, received, started.elapsed(), body.remaining()) {
                            return Ok(left);
                        }
                        drain_until = Some(Instant::now() + LONGEST_DRAIN_TIME);
                        continue;
                    }
                }
            };
            let Some(chunk) = chunk else {
                return Ok(Sent::Done);
            };
            let chunk = chunk?;
            received += chunk.len() as u64;
            if drain_until.is_some() {
                if too_slow_to_drain(received, started.elapsed(), body.remaining()) {
                    return Ok(Sent::Done);
                }
                continue;
            }
            if sender.send(Ok(chunk)).is_err() {
                if let Some(left) = leave(retire, received, started.elapsed(), body.remaining()) {
                    return Ok(left);
                }
                drain_until = Some(Instant::now() + LONGEST_DRAIN_TIME);
            }
        }
    }
}

enum Sent {
    Done,
    Retired,
    YieldedBeforeAnyByte,
    GaveWay,
}

fn leave(retire: &AtomicBool, received: u64, elapsed: Duration, remaining: u64) -> Option<Sent> {
    if retire.load(Ordering::SeqCst) {
        return Some(Sent::Retired);
    }
    too_slow_to_drain(received, elapsed, remaining).then_some(Sent::Done)
}

fn too_slow_to_drain(received: u64, elapsed: Duration, remaining: u64) -> bool {
    elapsed >= SHORTEST_RATE_SAMPLE
        && elapsed.as_nanos() * u128::from(remaining)
            > LONGEST_DRAIN_TIME.as_nanos() * u128::from(received)
}

impl Lane<'_> {
    pub(crate) async fn range(
        &self,
        url: &str,
        start: u64,
        end: u64,
        size: u64,
    ) -> Result<Body, Error> {
        let slot = self.slot.as_ref().ok_or(Error::Closed)?;
        let wanted = origin(url)?;
        if slot.origin.as_deref() != Some(wanted.as_str()) {
            return Err(Error::ForbiddenHost(wanted));
        }
        let result = slot.client.range(url, start, end, size).await;
        if let Err(Error::RateLimited(wait)) = &result {
            self.lanes.limiter.block_for(*wait);
        }
        result
    }
}

impl Drop for Lane<'_> {
    fn drop(&mut self) {
        if let Some(mut slot) = self.slot.take() {
            if self.retired {
                slot.origin = None;
            }
            lock(&self.lanes.free).push(slot);
        }
        if !self.gave_way {
            self.lanes.claim_an_owed_lane();
        }
    }
}
