use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rusqlite::{Connection, Transaction, params};
use tokio::sync::oneshot;

use crate::{Error, TokenHash, UserId, WatchState};

pub(crate) const FLUSH_INTERVAL: Duration = Duration::from_secs(15);
pub(crate) const MAX_PENDING: usize = 1024;
const MAX_BATCH: usize = 256;

pub(crate) enum Durable {
    UpsertUser {
        subject: String,
        name: String,
        preferences: String,
        now: i64,
    },
    SetRefreshToken {
        user: UserId,
        sealed: Option<Vec<u8>>,
        now: i64,
    },
    PutDevice {
        user: UserId,
        device_id: String,
        name: String,
        client: String,
        version: String,
        token_hash: TokenHash,
        now: i64,
    },
    RevokeDevice {
        user: UserId,
        device_id: String,
    },
    RevokeDevices {
        user: UserId,
    },
    Favourite {
        user: UserId,
        item: String,
        favourite: bool,
        now: i64,
    },
    MarkFailure {
        release: String,
        reason: String,
        until: i64,
    },
    PruneFailures {
        now: i64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PendingKey {
    Watch(UserId, String),
    Probe(String),
    Segments(String),
    Seen(TokenHash),
}

#[derive(Clone)]
pub(crate) enum Deferred {
    Watch(WatchState),
    Probe(Arc<[u8]>, i64),
    Segments(Arc<[u8]>, i64),
    Seen(i64),
}

#[derive(Default)]
pub(crate) struct Pending {
    entries: Mutex<HashMap<PendingKey, (u64, Deferred)>>,
    generation: AtomicU64,
}

impl Pending {
    fn lock(&self) -> MutexGuard<'_, HashMap<PendingKey, (u64, Deferred)>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn insert(&self, key: PendingKey, value: Deferred) -> usize {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed);
        let mut entries = self.lock();
        entries.insert(key, (generation, value));
        entries.len()
    }

    pub(crate) fn get(&self, key: &PendingKey) -> Option<Deferred> {
        self.lock().get(key).map(|(_, value)| value.clone())
    }

    pub(crate) fn watch_states(&self, user: UserId) -> Vec<(String, WatchState)> {
        self.lock()
            .iter()
            .filter_map(|(key, (_, value))| match (key, value) {
                (PendingKey::Watch(owner, item), Deferred::Watch(state)) if *owner == user => {
                    Some((item.clone(), *state))
                }
                _ => None,
            })
            .collect()
    }

    fn snapshot(&self) -> Vec<(PendingKey, u64, Deferred)> {
        self.lock()
            .iter()
            .map(|(key, (generation, value))| (key.clone(), *generation, value.clone()))
            .collect()
    }

    fn settle(&self, written: &[(PendingKey, u64)]) {
        let mut entries = self.lock();
        for (key, generation) in written {
            if entries
                .get(key)
                .is_some_and(|(current, _)| current == generation)
            {
                entries.remove(key);
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.lock().len()
    }
}

pub(crate) type Reply = oneshot::Sender<Result<(), Error>>;

pub(crate) enum Message {
    Durable(Durable, Reply),
    Nudge,
    Flush(Reply),
}

#[derive(Default)]
pub(crate) struct Statistics {
    pub(crate) commits: AtomicU64,
    pub(crate) dropped: AtomicU64,
}

pub(crate) struct Writer {
    pub(crate) connection: Connection,
    pub(crate) receiver: Receiver<Message>,
    pub(crate) pending: Arc<Pending>,
    pub(crate) statistics: Arc<Statistics>,
    pub(crate) flush_interval: Duration,
}

impl Writer {
    pub(crate) fn run(mut self) {
        let mut deadline: Option<Instant> = None;
        loop {
            let received = match deadline {
                Some(deadline) => self
                    .receiver
                    .recv_timeout(deadline.saturating_duration_since(Instant::now())),
                None => self
                    .receiver
                    .recv()
                    .map_err(|_| RecvTimeoutError::Disconnected),
            };
            match received {
                Ok(Message::Nudge) => {
                    if self.pending.len() >= MAX_PENDING {
                        self.commit(Vec::new());
                        deadline = None;
                    } else if deadline.is_none() {
                        deadline = Some(Instant::now() + self.flush_interval);
                    }
                }
                Ok(Message::Durable(write, reply)) => {
                    let mut batch = vec![(write, reply)];
                    let mut flushes = Vec::new();
                    while batch.len() < MAX_BATCH {
                        match self.receiver.try_recv() {
                            Ok(Message::Durable(write, reply)) => batch.push((write, reply)),
                            Ok(Message::Flush(reply)) => flushes.push(reply),
                            Ok(Message::Nudge) => {}
                            Err(_) => break,
                        }
                    }
                    self.commit(batch);
                    for reply in flushes {
                        let _ = reply.send(Ok(()));
                    }
                    deadline = None;
                }
                Ok(Message::Flush(reply)) => {
                    self.commit(Vec::new());
                    let _ = reply.send(Ok(()));
                    deadline = None;
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.commit(Vec::new());
                    deadline = None;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.commit(Vec::new());
                    return;
                }
            }
        }
    }

    fn commit(&mut self, batch: Vec<(Durable, Reply)>) {
        let deferred = self.pending.snapshot();
        if batch.is_empty() && deferred.is_empty() {
            return;
        }
        let together = self.apply_all(&batch, &deferred);
        match together {
            Ok(()) => {
                self.statistics.commits.fetch_add(1, Ordering::Relaxed);
                self.settle(&deferred);
                for (_, reply) in batch {
                    let _ = reply.send(Ok(()));
                }
            }
            Err(_) => self.commit_one_by_one(batch, deferred),
        }
    }

    fn settle(&self, deferred: &[(PendingKey, u64, Deferred)]) {
        let written: Vec<(PendingKey, u64)> = deferred
            .iter()
            .map(|(key, generation, _)| (key.clone(), *generation))
            .collect();
        self.pending.settle(&written);
    }

    fn apply_all(
        &mut self,
        batch: &[(Durable, Reply)],
        deferred: &[(PendingKey, u64, Deferred)],
    ) -> Result<(), Error> {
        let transaction = self.connection.transaction()?;
        for (write, _) in batch {
            apply_durable(&transaction, write)?;
        }
        for (key, _, value) in deferred {
            apply_deferred(&transaction, key, value)?;
        }
        transaction.commit()?;
        Ok(())
    }

    fn commit_one_by_one(
        &mut self,
        batch: Vec<(Durable, Reply)>,
        deferred: Vec<(PendingKey, u64, Deferred)>,
    ) {
        let mut replies = Vec::with_capacity(batch.len());
        for (write, reply) in batch {
            let result = self.single(|transaction| apply_durable(transaction, &write));
            replies.push((reply, result));
        }
        for entry in deferred {
            let (key, _, value) = &entry;
            if self
                .single(|transaction| apply_deferred(transaction, key, value))
                .is_err()
            {
                self.statistics.dropped.fetch_add(1, Ordering::Relaxed);
            }
            self.settle(std::slice::from_ref(&entry));
        }
        for (reply, result) in replies {
            let _ = reply.send(result);
        }
    }

    fn single(
        &mut self,
        apply: impl FnOnce(&Transaction<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let transaction = self.connection.transaction()?;
        apply(&transaction)?;
        transaction.commit()?;
        self.statistics.commits.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

fn apply_durable(transaction: &Transaction<'_>, write: &Durable) -> Result<(), Error> {
    match write {
        Durable::UpsertUser {
            subject,
            name,
            preferences,
            now,
        } => {
            transaction
                .prepare_cached(
                    "INSERT INTO users (subject, name, preferences, created_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (subject) DO UPDATE SET name = excluded.name, preferences = excluded.preferences",
                )?
                .execute(params![subject, name, preferences, now])?;
        }
        Durable::SetRefreshToken { user, sealed, now } => {
            transaction
                .prepare_cached(
                    "UPDATE users SET refresh_token = ?2, refreshed_at = ?3 WHERE id = ?1",
                )?
                .execute(params![user.0, sealed, now])?;
        }
        Durable::PutDevice {
            user,
            device_id,
            name,
            client,
            version,
            token_hash,
            now,
        } => {
            transaction
                .prepare_cached(
                    "INSERT INTO devices (user_id, device_id, name, client, version, token_hash, created_at, last_seen)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
                     ON CONFLICT (user_id, device_id) DO UPDATE SET name = excluded.name,
                         client = excluded.client, version = excluded.version,
                         token_hash = excluded.token_hash, created_at = excluded.created_at,
                         last_seen = excluded.last_seen",
                )?
                .execute(params![user.0, device_id, name, client, version, &token_hash[..], now])?;
        }
        Durable::RevokeDevice { user, device_id } => {
            transaction
                .prepare_cached("DELETE FROM devices WHERE user_id = ?1 AND device_id = ?2")?
                .execute(params![user.0, device_id])?;
        }
        Durable::RevokeDevices { user } => {
            transaction
                .prepare_cached("DELETE FROM devices WHERE user_id = ?1")?
                .execute(params![user.0])?;
        }
        Durable::Favourite {
            user,
            item,
            favourite: true,
            now,
        } => {
            transaction
                .prepare_cached(
                    "INSERT INTO favourites (user_id, item, added_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT (user_id, item) DO NOTHING",
                )?
                .execute(params![user.0, item, now])?;
        }
        Durable::Favourite {
            user,
            item,
            favourite: false,
            ..
        } => {
            transaction
                .prepare_cached("DELETE FROM favourites WHERE user_id = ?1 AND item = ?2")?
                .execute(params![user.0, item])?;
        }
        Durable::MarkFailure {
            release,
            reason,
            until,
        } => {
            transaction
                .prepare_cached(
                    "INSERT INTO failure_marks (release, reason, until) VALUES (?1, ?2, ?3)
                     ON CONFLICT (release) DO UPDATE SET reason = excluded.reason, until = excluded.until",
                )?
                .execute(params![release, reason, until])?;
        }
        Durable::PruneFailures { now } => {
            transaction
                .prepare_cached("DELETE FROM failure_marks WHERE until <= ?1")?
                .execute(params![now])?;
        }
    }
    Ok(())
}

fn apply_deferred(
    transaction: &Transaction<'_>,
    key: &PendingKey,
    value: &Deferred,
) -> Result<(), Error> {
    match (key, value) {
        (PendingKey::Watch(user, item), Deferred::Watch(state)) => {
            transaction
                .prepare_cached(
                    "INSERT INTO watch_state (user_id, item, position_ticks, played, play_count, last_played)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (user_id, item) DO UPDATE SET position_ticks = excluded.position_ticks,
                         played = excluded.played, play_count = excluded.play_count,
                         last_played = excluded.last_played",
                )?
                .execute(params![
                    user.0,
                    item,
                    state.position_ticks,
                    state.played,
                    state.play_count,
                    state.last_played
                ])?;
        }
        (PendingKey::Probe(key), Deferred::Probe(data, now)) => {
            transaction
                .prepare_cached(
                    "INSERT INTO probe_results (key, data, stored_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT (key) DO UPDATE SET data = excluded.data, stored_at = excluded.stored_at",
                )?
                .execute(params![key, &data[..], now])?;
        }
        (PendingKey::Segments(key), Deferred::Segments(data, now)) => {
            transaction
                .prepare_cached(
                    "INSERT INTO segment_results (key, data, stored_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT (key) DO UPDATE SET data = excluded.data, stored_at = excluded.stored_at",
                )?
                .execute(params![key, &data[..], now])?;
        }
        (PendingKey::Seen(token_hash), Deferred::Seen(now)) => {
            transaction
                .prepare_cached(
                    "UPDATE devices SET last_seen = ?2 WHERE token_hash = ?1 AND last_seen < ?2",
                )?
                .execute(params![&token_hash[..], now])?;
        }
        _ => return Err(Error::Mismatch),
    }
    Ok(())
}
