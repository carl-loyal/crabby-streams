use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::OnceCell;

use crate::Error;

type Shared<V> = Arc<OnceCell<Result<V, Error>>>;

struct Flight<V> {
    shared: Shared<V>,
    passengers: usize,
}

type Running<K, V> = HashMap<K, Flight<V>>;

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

impl<K: Eq + Hash, V> Drop for Passenger<'_, K, V> {
    fn drop(&mut self) {
        let mut running = self.flights.lock();
        let Some(flight) = running.get_mut(&self.key) else {
            return;
        };
        if !Arc::ptr_eq(&flight.shared, &self.shared) {
            return;
        }
        flight.passengers = flight.passengers.saturating_sub(1);
        if flight.passengers == 0 || self.shared.initialized() {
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
        let shared = {
            let mut running = self.lock();
            let flight = running.entry(key.clone()).or_insert_with(|| Flight {
                shared: Arc::default(),
                passengers: 0,
            });
            flight.passengers += 1;
            Arc::clone(&flight.shared)
        };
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
