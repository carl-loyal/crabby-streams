use std::num::NonZeroU32;
use std::time::Duration;

use crabby_config::IndexerLimits;
use crabby_egress::{RateLimiter, try_acquire_all};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::Error;
use crate::http::Route;

const DAY: Duration = Duration::from_secs(86_400);

pub fn for_route(limits: &[Limits], route: Route) -> Option<&Limits> {
    match route {
        Route::Indexer(position) => limits.get(position),
        _ => None,
    }
}

pub struct Limits {
    concurrent: Option<Semaphore>,
    requests: Option<RateLimiter>,
    grabs: Option<RateLimiter>,
}

fn per_day(limit: Option<u32>) -> Option<RateLimiter> {
    limit
        .and_then(NonZeroU32::new)
        .map(|limit| RateLimiter::new(limit, DAY))
}

impl Limits {
    pub fn new(limits: IndexerLimits) -> Self {
        Self {
            concurrent: limits
                .concurrent_requests
                .and_then(|count| usize::try_from(count).ok())
                .map(|count| Semaphore::new(count.clamp(1, Semaphore::MAX_PERMITS))),
            requests: per_day(limits.requests_per_day),
            grabs: per_day(limits.grabs_per_day),
        }
    }

    pub async fn admit(&self, grab: bool) -> Result<Option<SemaphorePermit<'_>>, Error> {
        let permit = match &self.concurrent {
            Some(concurrent) => Some(concurrent.acquire().await.map_err(|_| Error::Quota)?),
            None => None,
        };
        let grabs = self.grabs.as_ref().filter(|_| grab);
        let granted = match (self.requests.as_ref(), grabs) {
            (Some(requests), Some(grabs)) => try_acquire_all(&[requests, grabs]),
            (Some(only), None) | (None, Some(only)) => try_acquire_all(&[only]),
            (None, None) => true,
        };
        if granted {
            Ok(permit)
        } else {
            Err(Error::Quota)
        }
    }
}
