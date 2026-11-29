use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::OnceCell;

use crate::Error;

type Shared<V> = Arc<OnceCell<Result<V, Error>>>;
type Running<K, V> = HashMap<K, Shared<V>>;

pub struct Flights<K, V> {
    running: Mutex<Running<K, V>>,
}

impl<K, V> Default for Flights<K, V> {
    fn default() -> Self {
        Self {
            running: Mutex::new(HashMap::new()),
        }
    }
}

struct Passenger<'a, K: Eq + Hash, V> {
    flights: &'a Flights<K, V>,
    key: K,
    shared: Shared<V>,
}

const HELD_BY_MAP_AND_PASSENGER: usize = 2;

impl<K: Eq + Hash, V> Drop for Passenger<'_, K, V> {
    fn drop(&mut self) {
        let mut running = self.flights.lock();
        let ours = running
            .get(&self.key)
            .is_some_and(|current| Arc::ptr_eq(current, &self.shared));
        let finished = self.shared.initialized()
            || Arc::strong_count(&self.shared) <= HELD_BY_MAP_AND_PASSENGER;
        if ours && finished {
            running.remove(&self.key);
        }
    }
}

impl<K, V> Flights<K, V> {
    fn lock(&self) -> MutexGuard<'_, Running<K, V>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<K: Clone + Eq + Hash, V: Clone> Flights<K, V> {
    pub async fn run<F, Fetch>(&self, key: K, fetch: F) -> Result<V, Error>
    where
        F: FnOnce() -> Fetch,
        Fetch: Future<Output = Result<V, Error>>,
    {
        let shared = Arc::clone(self.lock().entry(key.clone()).or_default());
        let passenger = Passenger {
            flights: self,
            key,
            shared,
        };
        passenger.shared.get_or_init(fetch).await.clone()
    }

    #[cfg(test)]
    pub fn running(&self) -> usize {
        self.lock().len()
    }
}
