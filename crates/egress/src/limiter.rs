use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use tokio::time::{Instant, sleep_until};
use wreq::header::{HeaderMap, RETRY_AFTER};
use wreq::{RequestBuilder, Response, StatusCode};

use crate::client::{Error, send};

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
const LONGEST_BLOCK: Duration = Duration::from_secs(900);
const BACKOFF_WITHOUT_RETRY_AFTER: Duration = Duration::from_secs(5);
const ATTEMPTS_WHEN_LIMITED: usize = 3;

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
    pub fn new(capacity: u32, period: Duration) -> Self {
        let capacity = usize::try_from(capacity.max(1)).unwrap_or(usize::MAX);
        Self {
            capacity,
            period,
            state: Mutex::new(State {
                granted: VecDeque::with_capacity(capacity),
                blocked_until: None,
            }),
        }
    }

    pub fn per_minute(capacity: u32) -> Self {
        Self::new(capacity, MINUTE)
    }

    pub fn per_hour(capacity: u32) -> Self {
        Self::new(capacity, HOUR)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn try_acquire(&self, now: Instant) -> Option<Instant> {
        let mut state = self.state();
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
        if state.granted.len() < self.capacity {
            state.granted.push_back(now);
            return None;
        }
        state.granted.front().map(|oldest| *oldest + self.period)
    }

    pub async fn acquire(&self) {
        while let Some(ready) = self.try_acquire(Instant::now()) {
            sleep_until(ready).await;
        }
    }

    pub fn block_for(&self, duration: Duration) {
        let until = Instant::now() + duration.min(LONGEST_BLOCK);
        let mut state = self.state();
        state.blocked_until = Some(state.blocked_until.map_or(until, |known| known.max(until)));
    }
}

pub fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(now).unwrap_or(Duration::ZERO))
}

pub async fn send_limited(
    limiters: &[&RateLimiter],
    request: impl Fn() -> Result<RequestBuilder, Error>,
) -> Result<Response, Error> {
    for _ in 0..ATTEMPTS_WHEN_LIMITED {
        for limiter in limiters {
            limiter.acquire().await;
        }
        let response = send(request()?).await?;
        if response.status() != StatusCode::TOO_MANY_REQUESTS {
            return Ok(response);
        }
        let wait = retry_after(response.headers(), SystemTime::now())
            .unwrap_or(BACKOFF_WITHOUT_RETRY_AFTER);
        for limiter in limiters {
            limiter.block_for(wait);
        }
    }
    Err(Error::Status(StatusCode::TOO_MANY_REQUESTS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wreq::header::HeaderValue;

    #[tokio::test(start_paused = true)]
    async fn grants_the_capacity_then_waits_for_the_window() {
        let limiter = RateLimiter::new(3, MINUTE);
        let start = Instant::now();
        for _ in 0..3 {
            limiter.acquire().await;
        }
        assert_eq!(Instant::now(), start);
        limiter.acquire().await;
        assert_eq!(Instant::now() - start, MINUTE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_block_delays_the_next_grant() {
        let limiter = RateLimiter::per_minute(300);
        let start = Instant::now();
        limiter.block_for(Duration::from_secs(7));
        limiter.acquire().await;
        assert_eq!(Instant::now() - start, Duration::from_secs(7));
    }

    #[tokio::test(start_paused = true)]
    async fn a_block_is_limited() {
        let limiter = RateLimiter::per_hour(60);
        let start = Instant::now();
        limiter.block_for(Duration::from_secs(86_400));
        limiter.acquire().await;
        assert_eq!(Instant::now() - start, LONGEST_BLOCK);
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
