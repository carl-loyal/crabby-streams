use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior, params};
use tokio::sync::oneshot;

use crate::{DownloadKind, Error, TokenHash, UserId, WatchState};

pub(crate) const FLUSH_INTERVAL: Duration = Duration::from_secs(15);
pub(crate) const MAX_PENDING: usize = 1024;
pub(crate) const MAX_PENDING_ENTRIES: usize = 8 * MAX_PENDING;
pub(crate) const MAX_PENDING_BYTES: usize = 64 * 1024 * 1024;
const MAX_BATCH: usize = 256;
const MAX_DISPLAY_PREFERENCES: i64 = 256;

pub(crate) enum Durable {
    UpsertUser {
        subject: String,
        name: String,
        preferences: String,
        now: i64,
    },
    DeleteUser {
        user: UserId,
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
    DisplayPreferences {
        user: UserId,
        key: String,
        client: String,
        data: String,
    },
    MarkFailure {
        release: String,
        reason: String,
        until: i64,
    },
    PruneFailures {
        now: i64,
    },
    PruneCache {
        before: i64,
    },
    AddDownload {
        kind: DownloadKind,
        remote_id: i64,
        hash: String,
        now: i64,
    },
    UseDownload {
        kind: DownloadKind,
        remote_id: i64,
        now: i64,
    },
    RemoveDownload {
        kind: DownloadKind,
        remote_id: i64,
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

impl Deferred {
    fn bytes(&self) -> usize {
        match self {
            Self::Probe(data, _) | Self::Segments(data, _) => data.len(),
            Self::Watch(_) | Self::Seen(_) => 0,
        }
    }
}

#[derive(Default)]
struct Entries {
    map: HashMap<PendingKey, (u64, Deferred)>,
    bytes: usize,
    generation: u64,
}

impl Entries {
    fn remove(&mut self, key: &PendingKey) {
        if let Some((_, old)) = self.map.remove(key) {
            self.bytes -= old.bytes();
        }
    }
}

pub(crate) struct Inserted {
    pub(crate) generation: u64,
    pub(crate) nudge: bool,
}

#[derive(Default)]
pub(crate) struct Pending {
    entries: Mutex<Entries>,
    nudged: AtomicBool,
}

impl Pending {
    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn insert(&self, key: PendingKey, value: Deferred) -> Result<Inserted, Error> {
        let mut entries = self.lock();
        let replaced = entries.map.get(&key).map_or(0, |(_, old)| old.bytes());
        let bytes = entries.bytes - replaced + value.bytes();
        let grows = !entries.map.contains_key(&key);
        if (grows && entries.map.len() >= MAX_PENDING_ENTRIES) || bytes > MAX_PENDING_BYTES {
            return Err(Error::Backlog);
        }
        entries.generation += 1;
        let generation = entries.generation;
        entries.bytes = bytes;
        entries.map.insert(key, (generation, value));
        Ok(Inserted {
            generation,
            nudge: !self.nudged.swap(true, Ordering::AcqRel),
        })
    }

    pub(crate) fn get(&self, key: &PendingKey) -> Option<Deferred> {
        self.lock().map.get(key).map(|(_, value)| value.clone())
    }

    pub(crate) fn watch_states(&self, user: UserId) -> Vec<(String, WatchState)> {
        self.lock()
            .map
            .iter()
            .filter_map(|(key, (_, value))| match (key, value) {
                (PendingKey::Watch(owner, item), Deferred::Watch(state)) if *owner == user => {
                    Some((item.clone(), *state))
                }
                _ => None,
            })
            .collect()
    }

    pub(crate) fn seen(&self) -> HashMap<TokenHash, i64> {
        self.lock()
            .map
            .iter()
            .filter_map(|(key, (_, value))| match (key, value) {
                (PendingKey::Seen(token_hash), Deferred::Seen(now)) => Some((*token_hash, *now)),
                _ => None,
            })
            .collect()
    }

    fn snapshot(&self) -> Vec<(PendingKey, u64, Deferred)> {
        self.lock()
            .map
            .iter()
            .map(|(key, (generation, value))| (key.clone(), *generation, value.clone()))
            .collect()
    }

    pub(crate) fn settle(&self, written: &[(PendingKey, u64)]) {
        let mut entries = self.lock();
        for (key, generation) in written {
            if entries
                .map
                .get(key)
                .is_some_and(|(current, _)| current == generation)
            {
                entries.remove(key);
            }
        }
    }

    fn clear_nudge(&self) {
        self.nudged.store(false, Ordering::Release);
    }

    pub(crate) fn len(&self) -> usize {
        self.lock().map.len()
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
    pub(crate) failing: AtomicBool,
}

pub(crate) struct Writer {
    pub(crate) connection: Connection,
    pub(crate) receiver: Receiver<Message>,
    pub(crate) pending: Arc<Pending>,
    pub(crate) statistics: Arc<Statistics>,
    pub(crate) flush_interval: Duration,
}

fn transient(error: &Error) -> bool {
    matches!(
        error,
        Error::Database(rusqlite::Error::SqliteFailure(failure, _))
            if matches!(
                failure.code,
                ErrorCode::DatabaseBusy
                    | ErrorCode::DatabaseLocked
                    | ErrorCode::SystemIoFailure
                    | ErrorCode::DiskFull
                    | ErrorCode::OutOfMemory
                    | ErrorCode::CannotOpen
            )
    )
}

fn broken(error: &Error) -> bool {
    transient(error)
        || matches!(
            error,
            Error::Database(rusqlite::Error::SqliteFailure(failure, _))
                if matches!(
                    failure.code,
                    ErrorCode::ReadOnly
                        | ErrorCode::DatabaseCorrupt
                        | ErrorCode::NotADatabase
                        | ErrorCode::PermissionDenied
                )
        )
}

fn copy(outcome: &Result<(), Error>) -> Result<(), Error> {
    match outcome {
        Ok(()) => Ok(()),
        Err(Error::Dropped { count }) => Err(Error::Dropped { count: *count }),
        Err(error) => Err(unavailable(error)),
    }
}

fn unavailable(error: &Error) -> Error {
    Error::Unavailable {
        reason: error.to_string(),
    }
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
                    self.pending.clear_nudge();
                    if self.pending.len() >= MAX_PENDING {
                        let _ = self.commit(Vec::new());
                        deadline = self.next_deadline();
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
                            Ok(Message::Nudge) => self.pending.clear_nudge(),
                            Err(_) => break,
                        }
                    }
                    let outcome = self.commit(batch);
                    for reply in flushes {
                        let _ = reply.send(copy(&outcome));
                    }
                    deadline = self.next_deadline();
                }
                Ok(Message::Flush(reply)) => {
                    let _ = reply.send(self.commit(Vec::new()));
                    deadline = self.next_deadline();
                }
                Err(RecvTimeoutError::Timeout) => {
                    let _ = self.commit(Vec::new());
                    deadline = self.next_deadline();
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let _ = self.commit(Vec::new());
                    return;
                }
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        (self.pending.len() > 0 || self.statistics.failing.load(Ordering::Relaxed))
            .then(|| Instant::now() + self.flush_interval)
    }

    fn probe(&mut self) {
        let writable = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .and_then(|transaction| {
                transaction.execute(
                    "INSERT INTO write_checks (id, writes) VALUES (1, 1)
                     ON CONFLICT (id) DO UPDATE SET writes = writes + 1",
                    [],
                )?;
                transaction.commit()
            })
            .is_ok();
        if writable {
            self.statistics.failing.store(false, Ordering::Relaxed);
        }
    }

    fn commit(&mut self, batch: Vec<(Durable, Reply)>) -> Result<(), Error> {
        let deferred = self.pending.snapshot();
        if batch.is_empty() && deferred.is_empty() {
            if self.statistics.failing.load(Ordering::Relaxed) {
                self.probe();
            }
            return Ok(());
        }
        match self.apply_all(&batch, &deferred) {
            Ok(()) => {
                self.settle(&deferred);
                self.statistics.failing.store(false, Ordering::Relaxed);
                self.statistics.commits.fetch_add(1, Ordering::Release);
                for (_, reply) in batch {
                    let _ = reply.send(Ok(()));
                }
                Ok(())
            }
            Err(error) if transient(&error) => {
                self.statistics.failing.store(true, Ordering::Relaxed);
                for (_, reply) in batch {
                    let _ = reply.send(Err(unavailable(&error)));
                }
                Err(unavailable(&error))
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
    ) -> Result<(), Error> {
        let mut replies = Vec::with_capacity(batch.len());
        let mut database_broken = false;
        for (write, reply) in batch {
            let result = self.single(|transaction| apply_durable(transaction, &write));
            if result.is_ok() {
                self.statistics.commits.fetch_add(1, Ordering::Release);
            }
            database_broken |= result.as_ref().is_err_and(broken);
            replies.push((reply, result));
        }
        let mut dropped = 0;
        let mut failure = None;
        for entry in deferred {
            let (key, _, value) = &entry;
            let applied = match self.single(|transaction| apply_deferred(transaction, key, value)) {
                Ok(()) => true,
                Err(error) if transient(&error) => {
                    database_broken = true;
                    failure.get_or_insert_with(|| unavailable(&error));
                    continue;
                }
                Err(error) => {
                    database_broken |= broken(&error);
                    dropped += 1;
                    false
                }
            };
            self.settle(std::slice::from_ref(&entry));
            if applied {
                self.statistics.commits.fetch_add(1, Ordering::Release);
            }
        }
        self.statistics
            .dropped
            .fetch_add(dropped, Ordering::Relaxed);
        self.statistics
            .failing
            .store(database_broken, Ordering::Relaxed);
        for (reply, result) in replies {
            let _ = reply.send(result);
        }
        match (failure, dropped) {
            (Some(error), _) => Err(error),
            (None, 0) => Ok(()),
            (None, count) => Err(Error::Dropped { count }),
        }
    }

    fn single(
        &mut self,
        apply: impl FnOnce(&Transaction<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let transaction = self.connection.transaction()?;
        apply(&transaction)?;
        transaction.commit()?;
        Ok(())
    }
}

fn changed(rows: usize) -> Result<(), Error> {
    if rows == 0 {
        Err(Error::NotFound)
    } else {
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
        Durable::DeleteUser { user } => {
            changed(
                transaction
                    .prepare_cached("DELETE FROM users WHERE id = ?1")?
                    .execute(params![user.0])?,
            )?;
        }
        Durable::SetRefreshToken { user, sealed, now } => {
            changed(
                transaction
                    .prepare_cached(
                        "UPDATE users SET refresh_token = ?2, refreshed_at = ?3 WHERE id = ?1",
                    )?
                    .execute(params![user.0, sealed, now])?,
            )?;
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
                         token_hash = excluded.token_hash, last_seen = excluded.last_seen",
                )?
                .execute(params![user.0, device_id, name, client, version, &token_hash[..], now])?;
        }
        Durable::RevokeDevice { user, device_id } => {
            changed(
                transaction
                    .prepare_cached("DELETE FROM devices WHERE user_id = ?1 AND device_id = ?2")?
                    .execute(params![user.0, device_id])?,
            )?;
        }
        Durable::RevokeDevices { user } => {
            transaction
                .prepare_cached("DELETE FROM devices WHERE user_id = ?1")?
                .execute(params![user.0])?;
        }
        Durable::DisplayPreferences {
            user,
            key,
            client,
            data,
        } => {
            let updated = transaction
                .prepare_cached(
                    "UPDATE display_preferences SET data = ?4 WHERE user_id = ?1 AND key = ?2 AND client = ?3",
                )?
                .execute(params![user.0, key, client, data])?;
            if updated == 0 {
                transaction
                    .prepare_cached(
                        "INSERT INTO display_preferences (user_id, key, client, data)
                         SELECT ?1, ?2, ?3, ?4
                         WHERE (SELECT COUNT(*) FROM display_preferences WHERE user_id = ?1) < ?5",
                    )?
                    .execute(params![user.0, key, client, data, MAX_DISPLAY_PREFERENCES])?;
            }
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
                     ON CONFLICT (release) DO UPDATE SET
                     reason = CASE WHEN excluded.until > until THEN excluded.reason ELSE reason END,
                     until = MAX(until, excluded.until)",
                )?
                .execute(params![release, reason, until])?;
        }
        Durable::PruneFailures { now } => {
            transaction
                .prepare_cached("DELETE FROM failure_marks WHERE until <= ?1")?
                .execute(params![now])?;
        }
        Durable::PruneCache { before } => {
            transaction
                .prepare_cached("DELETE FROM probe_results WHERE stored_at < ?1")?
                .execute(params![before])?;
            transaction
                .prepare_cached("DELETE FROM segment_results WHERE stored_at < ?1")?
                .execute(params![before])?;
        }
        Durable::AddDownload {
            kind,
            remote_id,
            hash,
            now,
        } => {
            transaction
                .prepare_cached(
                    "INSERT INTO added_downloads (kind, remote_id, hash, added_at, used_at)
                     VALUES (?1, ?2, ?3, ?4, ?4)
                     ON CONFLICT (kind, remote_id) DO UPDATE SET used_at = excluded.used_at",
                )?
                .execute(params![kind.code(), remote_id, hash, now])?;
        }
        Durable::UseDownload {
            kind,
            remote_id,
            now,
        } => {
            transaction
                .prepare_cached(
                    "UPDATE added_downloads SET used_at = MAX(used_at, ?3)
                     WHERE kind = ?1 AND remote_id = ?2",
                )?
                .execute(params![kind.code(), remote_id, now])?;
        }
        Durable::RemoveDownload { kind, remote_id } => {
            transaction
                .prepare_cached("DELETE FROM added_downloads WHERE kind = ?1 AND remote_id = ?2")?
                .execute(params![kind.code(), remote_id])?;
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
                    "INSERT INTO watch_state
                         (user_id, item, position_ticks, played, play_count, last_played, runtime_ticks)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (user_id, item) DO UPDATE SET position_ticks = excluded.position_ticks,
                         played = excluded.played, play_count = excluded.play_count,
                         last_played = excluded.last_played, runtime_ticks = excluded.runtime_ticks",
                )?
                .execute(params![
                    user.0,
                    item,
                    state.position_ticks,
                    state.played,
                    state.play_count,
                    state.last_played,
                    state.runtime_ticks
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
