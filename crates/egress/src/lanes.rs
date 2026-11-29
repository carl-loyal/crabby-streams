use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::{Semaphore, SemaphorePermit};

use crate::client::{Anonymous, Body, Error, Persona, parse};

const CLOSED: &str = "the connection lanes are closed";

type Make = fn(Persona) -> Result<Anonymous, Error>;

struct Slot {
    origin: Option<String>,
    client: Anonymous,
}

pub struct Lanes {
    persona: Persona,
    make: Make,
    count: usize,
    free: Mutex<Vec<Slot>>,
    permits: Semaphore,
}

pub struct Lane<'a> {
    lanes: &'a Lanes,
    slot: Option<Slot>,
    _permit: SemaphorePermit<'a>,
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
        Self::with(persona, count, Anonymous::lane)
    }

    #[cfg(test)]
    pub(crate) fn for_plain_http_tests(persona: Persona, count: usize) -> Result<Self, Error> {
        Self::with(persona, count, Anonymous::lane_for_plain_http_tests)
    }

    fn with(persona: Persona, count: usize, make: Make) -> Result<Self, Error> {
        let free = (0..count)
            .map(|_| {
                Ok(Slot {
                    origin: None,
                    client: make(persona)?,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        Ok(Self {
            persona,
            make,
            count,
            free: Mutex::new(free),
            permits: Semaphore::new(count),
        })
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub async fn take(&self, url: &str) -> Result<Lane<'_>, Error> {
        let origin = origin(url)?;
        let permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| Error::Build(CLOSED.to_owned()))?;
        let slot = {
            let mut free = lock(&self.free);
            let position = free
                .iter()
                .position(|slot| slot.origin.as_deref() == Some(origin.as_str()))
                .or_else(|| free.len().checked_sub(1))
                .ok_or_else(|| Error::Build(CLOSED.to_owned()))?;
            free.swap_remove(position)
        };
        let mut lane = Lane {
            lanes: self,
            slot: Some(slot),
            _permit: permit,
        };
        if let Some(slot) = lane.slot.as_mut()
            && slot.origin.as_deref() != Some(origin.as_str())
        {
            slot.client = (self.make)(self.persona)?;
            slot.origin = Some(origin);
        }
        Ok(lane)
    }
}

impl Lane<'_> {
    pub async fn range(&self, url: &str, start: u64, end: u64, size: u64) -> Result<Body, Error> {
        let slot = self
            .slot
            .as_ref()
            .ok_or_else(|| Error::Build(CLOSED.to_owned()))?;
        let wanted = origin(url)?;
        if slot.origin.as_deref() != Some(wanted.as_str()) {
            return Err(Error::ForbiddenHost(wanted));
        }
        slot.client.range(url, start, end, size).await
    }
}

impl Drop for Lane<'_> {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take() {
            lock(&self.lanes.free).push(slot);
        }
    }
}
