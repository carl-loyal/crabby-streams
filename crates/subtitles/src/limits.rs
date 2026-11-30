use std::num::NonZeroU32;
use std::time::Duration;

use crabby_config::SubtitleLimits;
use crabby_config::subtitles::SEARCH_DEADLINE;
use crabby_egress::{RateLimiter, Request, Response, acquire_all, send_limited, try_acquire_all};
use tokio::sync::Semaphore;

use crate::Error;

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);
const LEAST_CONCURRENT_REQUESTS: usize = 1;

#[derive(Debug)]
pub struct Limits {
    windows: Vec<RateLimiter>,
    downloads: Option<RateLimiter>,
    concurrent: Semaphore,
}

fn window(capacity: Option<u32>, period: Duration) -> Option<RateLimiter> {
    capacity
        .and_then(NonZeroU32::new)
        .map(|capacity| RateLimiter::new(capacity, period))
}

impl Limits {
    pub fn new(limits: SubtitleLimits) -> Self {
        let windows = [
            (limits.requests_per_second, SECOND),
            (limits.requests_per_minute, MINUTE),
            (limits.requests_per_hour, HOUR),
            (limits.requests_per_day, DAY),
        ]
        .into_iter()
        .filter_map(|(capacity, period)| window(capacity, period))
        .collect();
        let concurrent = usize::try_from(limits.concurrent_requests)
            .unwrap_or(usize::MAX)
            .max(LEAST_CONCURRENT_REQUESTS);
        Self {
            windows,
            downloads: window(limits.downloads_per_day, DAY),
            concurrent: Semaphore::new(concurrent),
        }
    }

    fn windows(&self) -> Vec<&RateLimiter> {
        self.windows.iter().collect()
    }

    fn blocked(&self) -> Result<(), Error> {
        let waiting = self
            .windows
            .iter()
            .map(RateLimiter::ready_in)
            .max()
            .unwrap_or(Duration::ZERO);
        if waiting >= SEARCH_DEADLINE {
            return Err(Error::Paused(waiting));
        }
        Ok(())
    }

    pub async fn request<'a>(
        &self,
        request: impl Fn() -> Result<Request<'a>, crabby_egress::Error>,
    ) -> Result<Response, Error> {
        self.send(false, request).await
    }

    async fn send<'a>(
        &self,
        counted: bool,
        request: impl Fn() -> Result<Request<'a>, crabby_egress::Error>,
    ) -> Result<Response, Error> {
        let _permit = self.concurrent.acquire().await.map_err(|_| Error::Closed)?;
        self.blocked()?;
        if counted {
            self.take_download()?;
        }
        Ok(send_limited(&self.windows(), request).await?)
    }

    pub async fn request_once<'a>(
        &self,
        request: impl FnOnce() -> Result<Request<'a>, crabby_egress::Error>,
    ) -> Result<Response, Error> {
        self.send_once(false, request).await
    }

    pub async fn download_once<'a>(
        &self,
        request: impl FnOnce() -> Result<Request<'a>, crabby_egress::Error>,
    ) -> Result<Response, Error> {
        self.send_once(true, request).await
    }

    async fn send_once<'a>(
        &self,
        counted: bool,
        request: impl FnOnce() -> Result<Request<'a>, crabby_egress::Error>,
    ) -> Result<Response, Error> {
        let _permit = self.concurrent.acquire().await.map_err(|_| Error::Closed)?;
        self.blocked()?;
        if counted {
            self.take_download()?;
        }
        acquire_all(&self.windows()).await;
        Ok(request()?.send().await?)
    }

    pub fn take_download(&self) -> Result<(), Error> {
        match &self.downloads {
            Some(downloads) if !try_acquire_all(&[downloads]) => Err(Error::QuotaReached),
            _ => Ok(()),
        }
    }

    pub async fn download<'a>(
        &self,
        request: impl Fn() -> Result<Request<'a>, crabby_egress::Error>,
    ) -> Result<Response, Error> {
        self.send(true, request).await
    }

    pub fn pause(&self, duration: Duration) {
        for limiter in &self.windows {
            limiter.block_for(duration);
        }
    }

    pub fn end_downloads_for(&self, duration: Duration) {
        match &self.downloads {
            Some(downloads) => downloads.block_for(duration),
            None => self.pause(duration),
        }
    }

    pub fn paused_for(&self) -> Duration {
        self.windows
            .iter()
            .chain(&self.downloads)
            .map(RateLimiter::ready_in)
            .max()
            .unwrap_or(Duration::ZERO)
    }

    pub fn downloads_paused_for(&self) -> Duration {
        self.downloads
            .as_ref()
            .map_or(Duration::ZERO, RateLimiter::paused_for)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::Instant;

    fn limits(per_second: Option<u32>, per_minute: Option<u32>, downloads: Option<u32>) -> Limits {
        Limits::new(SubtitleLimits {
            concurrent_requests: 1,
            requests_per_second: per_second,
            requests_per_minute: per_minute,
            requests_per_hour: None,
            requests_per_day: None,
            downloads_per_day: downloads,
        })
    }

    #[tokio::test(start_paused = true)]
    async fn the_windows_pace_the_requests() {
        let paced = limits(Some(2), Some(3), None);
        let start = Instant::now();
        for _ in 0..3 {
            crabby_egress::acquire_all(&paced.windows()).await;
        }
        assert_eq!(Instant::now() - start, SECOND);
        crabby_egress::acquire_all(&paced.windows()).await;
        assert_eq!(Instant::now() - start, MINUTE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_request_window_counts_as_a_pause() {
        let paced = limits(None, Some(2), None);
        assert_eq!(paced.paused_for(), Duration::ZERO);
        crabby_egress::acquire_all(&paced.windows()).await;
        crabby_egress::acquire_all(&paced.windows()).await;
        assert_eq!(paced.paused_for(), MINUTE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_pause_fails_at_once() {
        let paced = limits(Some(4), None, None);
        assert!(paced.blocked().is_ok());
        paced.pause(SEARCH_DEADLINE - SECOND);
        assert!(paced.blocked().is_ok());
        paced.pause(SEARCH_DEADLINE);
        assert!(matches!(paced.blocked(), Err(Error::Paused(wait)) if wait == SEARCH_DEADLINE));
    }

    #[tokio::test(start_paused = true)]
    async fn the_download_quota_fails_at_once() {
        let quota = limits(Some(1), None, Some(2));
        assert!(quota.take_download().is_ok());
        assert!(quota.take_download().is_ok());
        assert!(matches!(quota.take_download(), Err(Error::QuotaReached)));
        assert_eq!(quota.paused_for(), DAY);
        assert!(limits(Some(1), None, None).take_download().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_covers_each_window() {
        let paced = limits(Some(4), Some(40), Some(5));
        paced.pause(Duration::from_secs(12));
        assert_eq!(paced.paused_for(), Duration::from_secs(12));
        assert_eq!(paced.downloads_paused_for(), Duration::ZERO);
        paced.end_downloads_for(HOUR);
        assert!(matches!(paced.take_download(), Err(Error::QuotaReached)));
        assert_eq!(paced.downloads_paused_for(), HOUR);
        assert_eq!(paced.paused_for(), HOUR);
        let start = Instant::now();
        crabby_egress::acquire_all(&paced.windows()).await;
        assert_eq!(Instant::now() - start, Duration::from_secs(12));
    }

    #[tokio::test(start_paused = true)]
    async fn an_ended_quota_without_a_download_window_pauses_the_source() {
        let paced = limits(Some(4), None, None);
        paced.end_downloads_for(HOUR);
        assert_eq!(paced.paused_for(), HOUR);
    }

    #[test]
    fn a_zero_window_is_no_window() {
        assert!(limits(Some(0), Some(10), Some(0)).downloads.is_none());
        assert_eq!(limits(Some(0), Some(10), None).windows.len(), 1);
    }
}
