use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::time::{Instant, sleep_until};
use wreq::StatusCode;
use wreq::header::{HeaderMap, RETRY_AFTER};

use crate::client::{Error, Request, Response};

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
pub(crate) const BACKOFF_WITHOUT_RETRY_AFTER: Duration = Duration::from_secs(5);
pub(crate) const SHORTEST_RETRY_WAIT: Duration = Duration::from_secs(1);
const LONGEST_RETRY_WAIT: Duration = Duration::from_secs(30);
const ATTEMPTS_WHEN_LIMITED: usize = 3;
const LONGEST_BLOCK: Duration = Duration::from_secs(86_400);

#[derive(Debug)]
struct State {
    granted: VecDeque<Instant>,
    blocked_until: Option<Instant>,
}

#[derive(Debug)]
pub struct RateLimiter {
    capacity: usize,
    period: Duration,
    state: Mutex<State>,
}

impl RateLimiter {
    pub fn new(capacity: NonZeroU32, period: Duration) -> Self {
        let capacity = usize::try_from(capacity.get()).unwrap_or(usize::MAX);
        Self {
            capacity,
            period,
            state: Mutex::new(State {
                granted: VecDeque::with_capacity(capacity),
                blocked_until: None,
            }),
        }
    }

    pub fn per_minute(capacity: NonZeroU32) -> Self {
        Self::new(capacity, MINUTE)
    }

    pub fn per_hour(capacity: NonZeroU32) -> Self {
        Self::new(capacity, HOUR)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ready_at(&self, state: &mut State, now: Instant, reserve: usize) -> Option<Instant> {
        if let Some(until) = state.blocked_until {
            if until > now {
                return Some(until);
            }
            state.blocked_until = None;
        }
        while state
            .granted
            .front()
            .is_some_and(|granted| *granted + self.period <= now)
        {
            state.granted.pop_front();
        }
        let allowed = self.capacity.saturating_sub(reserve).max(1);
        let granted = state.granted.len();
        if granted < allowed {
            return None;
        }
        state
            .granted
            .get(granted - allowed)
            .map(|freed| *freed + self.period)
    }

    pub fn ready_in(&self) -> Duration {
        let mut state = self.state();
        let now = Instant::now();
        self.ready_at(&mut state, now, 0)
            .map_or(Duration::ZERO, |ready| ready - now)
    }

    pub async fn acquire(&self) {
        acquire_all(&[self]).await;
    }

    pub fn paused_for(&self) -> Duration {
        let mut state = self.state();
        let now = Instant::now();
        match state.blocked_until {
            Some(until) if until > now => until - now,
            Some(_) => {
                state.blocked_until = None;
                Duration::ZERO
            }
            None => Duration::ZERO,
        }
    }

    pub fn block_for(&self, duration: Duration) {
        let until = Instant::now() + duration.min(LONGEST_BLOCK);
        let mut state = self.state();
        state.blocked_until = Some(state.blocked_until.map_or(until, |known| known.max(until)));
    }
}

fn grant_all(limiters: &[(&RateLimiter, usize)], now: Instant) -> Option<Instant> {
    let mut ordered = limiters.to_vec();
    ordered.sort_by_key(|(limiter, _)| std::ptr::from_ref(*limiter));
    ordered.dedup_by(|later, kept| {
        let same = std::ptr::eq(later.0, kept.0);
        if same {
            kept.1 = kept.1.max(later.1);
        }
        same
    });
    let mut states: Vec<MutexGuard<'_, State>> =
        ordered.iter().map(|(limiter, _)| limiter.state()).collect();
    let ready = ordered
        .iter()
        .zip(states.iter_mut())
        .filter_map(|((limiter, reserve), state)| limiter.ready_at(state, now, *reserve))
        .max();
    if ready.is_none() {
        for state in &mut states {
            state.granted.push_back(now);
        }
    }
    ready
}

fn without_reserve<'a>(limiters: &[&'a RateLimiter]) -> Vec<(&'a RateLimiter, usize)> {
    limiters.iter().map(|limiter| (*limiter, 0)).collect()
}

pub async fn acquire_all(limiters: &[&RateLimiter]) {
    acquire_leaving(&without_reserve(limiters)).await;
}

pub async fn acquire_leaving(limiters: &[(&RateLimiter, usize)]) {
    while let Some(ready) = grant_all(limiters, Instant::now()) {
        sleep_until(ready).await;
    }
}

pub fn try_acquire_all(limiters: &[&RateLimiter]) -> bool {
    try_acquire_leaving(&without_reserve(limiters))
}

pub(crate) fn try_acquire_leaving(limiters: &[(&RateLimiter, usize)]) -> bool {
    grant_all(limiters, Instant::now()).is_none()
}

pub fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(now).unwrap_or(Duration::ZERO))
}

pub async fn send_limited<'a>(
    limiters: &[&RateLimiter],
    request: impl Fn() -> Result<Request<'a>, Error>,
) -> Result<Response, Error> {
    let mut wait = BACKOFF_WITHOUT_RETRY_AFTER;
    for _ in 0..ATTEMPTS_WHEN_LIMITED {
        acquire_all(limiters).await;
        let response = request()?.send().await?;
        if response.status() != StatusCode::TOO_MANY_REQUESTS {
            return Ok(response);
        }
        wait = retry_after(response.headers(), SystemTime::now())
            .unwrap_or(BACKOFF_WITHOUT_RETRY_AFTER)
            .max(SHORTEST_RETRY_WAIT);
        for limiter in limiters {
            limiter.block_for(wait);
        }
        if wait > LONGEST_RETRY_WAIT {
            break;
        }
    }
    Err(Error::RateLimited(wait))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wreq::header::HeaderValue;

    fn capacity(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).expect("a capacity above zero")
    }

    #[tokio::test(start_paused = true)]
    async fn grants_the_capacity_then_waits_for_the_window() {
        let limiter = RateLimiter::new(capacity(3), MINUTE);
        let start = Instant::now();
        for _ in 0..3 {
            limiter.acquire().await;
        }
        assert_eq!(Instant::now(), start);
        limiter.acquire().await;
        assert_eq!(Instant::now() - start, MINUTE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_window_tells_when_it_is_ready() {
        let limiter = RateLimiter::per_hour(capacity(2));
        assert_eq!(limiter.ready_in(), Duration::ZERO);
        limiter.acquire().await;
        tokio::time::advance(MINUTE).await;
        limiter.acquire().await;
        assert_eq!(limiter.ready_in(), HOUR - MINUTE);
        assert_eq!(limiter.paused_for(), Duration::ZERO);
        limiter.block_for(HOUR * 2);
        assert_eq!(limiter.ready_in(), HOUR * 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_block_delays_the_next_grant() {
        let limiter = RateLimiter::per_minute(capacity(300));
        let start = Instant::now();
        limiter.block_for(Duration::from_secs(7));
        limiter.acquire().await;
        assert_eq!(Instant::now() - start, Duration::from_secs(7));
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_block_is_obeyed() {
        let limiter = RateLimiter::per_hour(capacity(60));
        let start = Instant::now();
        limiter.block_for(Duration::from_secs(86_400));
        limiter.block_for(Duration::MAX);
        limiter.acquire().await;
        assert_eq!(Instant::now() - start, Duration::from_secs(86_400));
    }

    #[tokio::test(start_paused = true)]
    async fn limiters_grant_together() {
        let general = RateLimiter::per_minute(capacity(2));
        let creates = RateLimiter::per_hour(capacity(1));
        let start = Instant::now();
        creates.block_for(Duration::from_secs(50));
        let (create_granted, first, second) = tokio::join!(
            async {
                acquire_all(&[&general, &creates]).await;
                Instant::now() - start
            },
            async {
                tokio::task::yield_now().await;
                general.acquire().await;
                Instant::now() - start
            },
            async {
                tokio::task::yield_now().await;
                general.acquire().await;
                Instant::now() - start
            },
        );
        assert_eq!(first, Duration::ZERO);
        assert_eq!(second, Duration::ZERO);
        assert_eq!(create_granted, MINUTE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_try_grants_none_of_the_limiters() {
        let wide = RateLimiter::per_minute(capacity(2));
        let narrow = RateLimiter::per_minute(capacity(1));
        assert!(try_acquire_all(&[&wide, &narrow]));
        assert!(!try_acquire_all(&[&wide, &narrow]));
        assert!(try_acquire_all(&[&wide]));
        assert!(!try_acquire_all(&[&wide]));
        tokio::time::advance(MINUTE).await;
        assert!(try_acquire_all(&[&wide, &narrow]));
    }

    #[tokio::test(start_paused = true)]
    async fn the_same_limiter_twice_is_one_grant() {
        let limiter = RateLimiter::per_minute(capacity(1));
        let start = Instant::now();
        acquire_all(&[&limiter, &limiter]).await;
        assert_eq!(Instant::now(), start);
    }

    #[test]
    fn retry_after_accepts_seconds_and_dates() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_445_412_480);
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(retry_after(&headers, now), Some(Duration::from_secs(120)));
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:29:00 GMT"),
        );
        assert_eq!(retry_after(&headers, now), Some(Duration::from_secs(60)));
        headers.insert(RETRY_AFTER, HeaderValue::from_static("soon"));
        assert_eq!(retry_after(&headers, now), None);
    }
}
