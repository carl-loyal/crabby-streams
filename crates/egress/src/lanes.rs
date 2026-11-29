use tokio::sync::{Semaphore, SemaphorePermit};

use crate::client::{Anonymous, Body, Error, Persona};

const BACKGROUND_SHARE_DIVISOR: usize = 2;
const MIN_BACKGROUND_LANES: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Playback,
    Background,
}

#[derive(Debug)]
pub struct Lanes {
    client: Anonymous,
    count: usize,
    permits: Semaphore,
    background: Semaphore,
}

pub struct Lane<'a> {
    client: &'a Anonymous,
    _permit: SemaphorePermit<'a>,
    _background: Option<SemaphorePermit<'a>>,
}

impl Lanes {
    pub fn new(persona: Persona, count: usize) -> Result<Self, Error> {
        Ok(Self::with(Anonymous::lane(persona)?, count))
    }

    #[cfg(test)]
    pub(crate) fn for_plain_http_tests(persona: Persona, count: usize) -> Result<Self, Error> {
        Ok(Self::with(
            Anonymous::lane_for_plain_http_tests(persona)?,
            count,
        ))
    }

    fn with(client: Anonymous, count: usize) -> Self {
        let background = (count / BACKGROUND_SHARE_DIVISOR).max(MIN_BACKGROUND_LANES);
        Self {
            client,
            count,
            permits: Semaphore::new(count),
            background: Semaphore::new(background),
        }
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub async fn take(&self, priority: Priority) -> Result<Lane<'_>, Error> {
        let background = match priority {
            Priority::Playback => None,
            Priority::Background => {
                Some(self.background.acquire().await.map_err(|_| Error::Closed)?)
            }
        };
        let permit = self.permits.acquire().await.map_err(|_| Error::Closed)?;
        Ok(Lane {
            client: &self.client,
            _permit: permit,
            _background: background,
        })
    }
}

impl Lane<'_> {
    pub async fn range(&self, url: &str, start: u64, end: u64, size: u64) -> Result<Body, Error> {
        self.client.range(url, start, end, size).await
    }
}
