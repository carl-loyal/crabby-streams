use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use tokio::sync::watch;

use crate::stop::Task;

type Outcome<V, E> = Option<Result<V, E>>;

struct Entry<V, E> {
    receiver: watch::Receiver<Outcome<V, E>>,
    id: u64,
    _task: Option<Task<()>>,
}

impl<V, E> Entry<V, E> {
    fn abandoned(&self) -> bool {
        self.receiver.borrow().is_none() && self.receiver.has_changed().is_err()
    }

    fn finished(&self) -> bool {
        self.receiver.borrow().is_some() || self.abandoned()
    }

    fn kept<S: FnOnce(&V) -> bool>(&self, keep: S) -> bool {
        match &*self.receiver.borrow() {
            Some(Ok(value)) => keep(value),
            Some(Err(_)) => false,
            None => !self.abandoned(),
        }
    }
}

struct Inner<K, V, E> {
    entries: HashMap<K, Entry<V, E>>,
    order: VecDeque<(K, u64)>,
    sequence: u64,
}

pub struct Flights<K, V, E> {
    inner: Arc<Mutex<Inner<K, V, E>>>,
    capacity: usize,
}

#[derive(Clone, Debug)]
pub struct Flight<V, E>(watch::Receiver<Outcome<V, E>>);

impl<V: Clone, E: Clone> Flight<V, E> {
    pub async fn wait(&mut self) -> Option<Result<V, E>> {
        self.0
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|outcome| outcome.clone())
    }

    pub fn peek(&self) -> Option<Result<V, E>> {
        self.0.borrow().clone()
    }

    pub fn is_running(&self) -> bool {
        self.0.borrow().is_none() && self.0.has_changed().is_ok()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<K, V, E> Flights<K, V, E>
where
    K: Clone + Eq + Hash + Send + 'static,
    V: Clone + Send + Sync + 'static,
    E: Clone + Send + Sync + 'static,
{
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                entries: HashMap::new(),
                order: VecDeque::new(),
                sequence: 0,
            })),
            capacity: capacity.max(1),
        }
    }

    pub fn len(&self) -> usize {
        lock(&self.inner).entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, key: &K) -> Option<Flight<V, E>> {
        let mut inner = lock(&self.inner);
        let Inner { entries, order, .. } = &mut *inner;
        let entry = entries.get(key)?;
        let id = entry.id;
        let flight = Flight(entry.receiver.clone());
        if let Some(position) = order
            .iter()
            .position(|(known, known_id)| known == key && *known_id == id)
            && let Some(used) = order.remove(position)
        {
            order.push_back(used);
        }
        Some(flight)
    }

    pub fn cancel(&self, key: &K) {
        let removed = lock(&self.inner).entries.remove(key);
        drop(removed);
    }

    pub fn cancel_running(&self, key: &K) {
        let mut inner = lock(&self.inner);
        if inner
            .entries
            .get(key)
            .is_some_and(|entry| !entry.finished())
        {
            let removed = inner.entries.remove(key);
            drop(inner);
            drop(removed);
        }
    }

    pub fn start<F>(&self, key: K, work: F) -> Flight<V, E>
    where
        F: Future<Output = Result<V, E>> + Send + 'static,
    {
        self.renew(key, |_| true, work)
    }

    pub fn renew<F, S>(&self, key: K, keep: S, work: F) -> Flight<V, E>
    where
        F: Future<Output = Result<V, E>> + Send + 'static,
        S: FnOnce(&V) -> bool,
    {
        let mut inner = lock(&self.inner);
        if let Some(entry) = inner.entries.get(&key)
            && entry.kept(keep)
        {
            return Flight(entry.receiver.clone());
        }
        inner.sequence += 1;
        let id = inner.sequence;
        let (sender, receiver) = watch::channel(None);
        let shared: Weak<Mutex<Inner<K, V, E>>> = Arc::downgrade(&self.inner);
        let owned = key.clone();
        let task = Task::spawn(async move {
            let outcome = work.await;
            let failed = outcome.is_err();
            sender.send_replace(Some(outcome));
            if failed && let Some(shared) = shared.upgrade() {
                let mut inner = lock(&shared);
                if inner
                    .entries
                    .get(&owned)
                    .is_some_and(|entry| entry.id == id)
                {
                    let removed = inner.entries.remove(&owned);
                    drop(inner);
                    drop(removed);
                }
            }
        });
        self.admit(inner, key, id, (receiver, Some(task)))
    }

    pub fn put<S>(&self, key: K, keep: S, value: V) -> Flight<V, E>
    where
        S: FnOnce(&V) -> bool,
    {
        let mut inner = lock(&self.inner);
        if let Some(entry) = inner.entries.get(&key)
            && entry.kept(keep)
        {
            return Flight(entry.receiver.clone());
        }
        inner.sequence += 1;
        let id = inner.sequence;
        let (_, receiver) = watch::channel(Some(Ok(value)));
        self.admit(inner, key, id, (receiver, None))
    }

    fn admit(
        &self,
        mut inner: MutexGuard<'_, Inner<K, V, E>>,
        key: K,
        id: u64,
        (receiver, task): (watch::Receiver<Outcome<V, E>>, Option<Task<()>>),
    ) -> Flight<V, E> {
        let flight = Flight(receiver.clone());
        let replaced = inner.entries.insert(
            key.clone(),
            Entry {
                receiver,
                id,
                _task: task,
            },
        );
        inner.order.push_back((key, id));
        let evicted = evict(&mut inner, self.capacity);
        drop(inner);
        drop(replaced);
        drop(evicted);
        flight
    }
}

fn evict<K: Eq + Hash, V, E>(inner: &mut Inner<K, V, E>, capacity: usize) -> Vec<Entry<V, E>> {
    let Inner { entries, order, .. } = inner;
    order.retain(|(key, id)| entries.get(key).is_some_and(|entry| entry.id == *id));
    let mut evicted = Vec::new();
    while entries.len() > capacity {
        let Some(position) = order
            .iter()
            .position(|(key, _)| entries.get(key).is_some_and(Entry::finished))
        else {
            break;
        };
        if let Some((key, _)) = order.remove(position)
            && let Some(entry) = entries.remove(&key)
        {
            evicted.push(entry);
        }
    }
    evicted
}
