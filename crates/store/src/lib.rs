mod key;
mod schema;
mod writer;

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crabby_config::credentials::Secret;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use tokio::sync::oneshot;

pub use key::StorageKey;
use writer::{Deferred, Durable, FLUSH_INTERVAL, Message, Pending, PendingKey, Statistics, Writer};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const WRITER_THREAD: &str = "crabby-store-writer";
const REFRESH_TOKEN_PURPOSE: &str = "refresh-token";
const EXTERNAL_PURPOSE: &str = "external";

pub type TokenHash = [u8; 32];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UserId(pub i64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub id: UserId,
    pub subject: String,
    pub name: String,
    pub preferences: String,
    pub created_at: i64,
    pub refreshed_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub user: UserId,
    pub device_id: String,
    pub name: String,
    pub client: String,
    pub version: String,
    pub created_at: i64,
    pub last_seen: i64,
}

pub struct NewDevice<'a> {
    pub user: UserId,
    pub device_id: &'a str,
    pub name: &'a str,
    pub client: &'a str,
    pub version: &'a str,
    pub token_hash: TokenHash,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WatchState {
    pub position_ticks: i64,
    pub played: bool,
    pub play_count: u32,
    pub last_played: Option<i64>,
    pub runtime_ticks: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DownloadKind {
    Torrent,
    Usenet,
}

impl DownloadKind {
    const TORRENT_CODE: i64 = 0;
    const USENET_CODE: i64 = 1;

    pub(crate) fn code(self) -> i64 {
        match self {
            Self::Torrent => Self::TORRENT_CODE,
            Self::Usenet => Self::USENET_CODE,
        }
    }

    fn from_code(code: i64) -> Option<Self> {
        match code {
            Self::TORRENT_CODE => Some(Self::Torrent),
            Self::USENET_CODE => Some(Self::Usenet),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddedDownload {
    pub kind: DownloadKind,
    pub remote_id: i64,
    pub hash: String,
    pub added_at: i64,
    pub used_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureMark {
    pub reason: String,
    pub until: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteStatistics {
    pub commits: u64,
    pub dropped: u64,
    pub pending: usize,
}

#[derive(Debug)]
pub enum Error {
    Database(rusqlite::Error),
    NewerSchema { found: i64, known: usize },
    InvalidSchema { found: i64 },
    WeakKey { minimum: usize },
    Crypto,
    Closed,
    Mismatch,
    NotFound,
    Backlog,
    Dropped { count: u64 },
    Unavailable { reason: String },
    Thread(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => write!(formatter, "database error: {error}"),
            Self::NewerSchema { found, known } => write!(
                formatter,
                "the database has schema version {found}, this program knows only {known}"
            ),
            Self::InvalidSchema { found } => {
                write!(
                    formatter,
                    "the database has the invalid schema version {found}"
                )
            }
            Self::WeakKey { minimum } => {
                write!(
                    formatter,
                    "the storage key must have at least {minimum} bytes"
                )
            }
            Self::Crypto => formatter.write_str("the stored data cannot be encrypted or decrypted"),
            Self::Closed => formatter.write_str("the store is closed"),
            Self::Mismatch => formatter.write_str("a pending write has the wrong kind"),
            Self::NotFound => formatter.write_str("the record does not exist"),
            Self::Backlog => formatter.write_str("too many writes wait for the database"),
            Self::Dropped { count } => {
                write!(formatter, "the database refused {count} deferred writes")
            }
            Self::Unavailable { reason } => {
                write!(formatter, "the database is not available: {reason}")
            }
            Self::Thread(error) => write!(formatter, "cannot start the writer thread: {error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

pub struct Store {
    reader: Mutex<Connection>,
    sender: Option<Sender<Message>>,
    writer: Option<JoinHandle<()>>,
    pending: Arc<Pending>,
    statistics: Arc<Statistics>,
    key: StorageKey,
}

fn configure(connection: &Connection) -> Result<(), Error> {
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    Ok(())
}

fn external_purpose(purpose: &str) -> Vec<u8> {
    format!("{EXTERNAL_PURPOSE}:{purpose}").into_bytes()
}

fn refresh_token_purpose(user: UserId) -> Vec<u8> {
    format!("{REFRESH_TOKEN_PURPOSE}:{}", user.0).into_bytes()
}

fn read_user(row: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: UserId(row.get(0)?),
        subject: row.get(1)?,
        name: row.get(2)?,
        preferences: row.get(3)?,
        created_at: row.get(4)?,
        refreshed_at: row.get(5)?,
    })
}

fn read_device(
    row: &rusqlite::Row<'_>,
    seen: &HashMap<TokenHash, i64>,
) -> rusqlite::Result<Device> {
    let token_hash: TokenHash = row.get(7)?;
    let stored: i64 = row.get(6)?;
    Ok(Device {
        user: UserId(row.get(0)?),
        device_id: row.get(1)?,
        name: row.get(2)?,
        client: row.get(3)?,
        version: row.get(4)?,
        created_at: row.get(5)?,
        last_seen: seen
            .get(&token_hash)
            .map_or(stored, |pending| stored.max(*pending)),
    })
}

fn read_watch_state(row: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<WatchState> {
    Ok(WatchState {
        position_ticks: row.get(first)?,
        played: row.get(first + 1)?,
        play_count: row.get(first + 2)?,
        last_played: row.get(first + 3)?,
        runtime_ticks: row.get(first + 4)?,
    })
}

const USER_COLUMNS: &str = "id, subject, name, preferences, created_at, refreshed_at";
const DEVICE_COLUMNS: &str =
    "user_id, device_id, name, client, version, created_at, last_seen, token_hash";

impl Store {
    pub fn open(path: &Path, secret: &Secret) -> Result<Self, Error> {
        Self::open_with(path, secret, FLUSH_INTERVAL)
    }

    pub(crate) fn open_with(
        path: &Path,
        secret: &Secret,
        flush_interval: Duration,
    ) -> Result<Self, Error> {
        let key = StorageKey::derive(secret.expose())?;
        let mut connection = Connection::open(path)?;
        configure(&connection)?;
        schema::version(&connection)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        schema::migrate(&mut connection)?;

        let reader = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        configure(&reader)?;

        let (sender, receiver) = mpsc::channel();
        let pending = Arc::new(Pending::default());
        let statistics = Arc::new(Statistics::default());
        let writer = Writer {
            connection,
            receiver,
            pending: Arc::clone(&pending),
            statistics: Arc::clone(&statistics),
            flush_interval,
        };
        let writer = thread::Builder::new()
            .name(WRITER_THREAD.to_owned())
            .spawn(move || writer.run())
            .map_err(Error::Thread)?;

        Ok(Self {
            reader: Mutex::new(reader),
            sender: Some(sender),
            writer: Some(writer),
            pending,
            statistics,
            key,
        })
    }

    fn reader(&self) -> MutexGuard<'_, Connection> {
        self.reader
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn send(&self, message: Message) -> Result<(), Error> {
        self.sender
            .as_ref()
            .ok_or(Error::Closed)?
            .send(message)
            .map_err(|_| Error::Closed)
    }

    async fn durable(&self, write: Durable) -> Result<(), Error> {
        let (reply, done) = oneshot::channel();
        self.send(Message::Durable(write, reply))?;
        done.await.map_err(|_| Error::Closed)?
    }

    fn defer(&self, key: PendingKey, value: Deferred) -> Result<(), Error> {
        let sender = self.sender.as_ref().ok_or(Error::Closed)?;
        let inserted = self.pending.insert(key.clone(), value)?;
        if inserted.nudge && sender.send(Message::Nudge).is_err() {
            self.pending.settle(&[(key, inserted.generation)]);
            return Err(Error::Closed);
        }
        Ok(())
    }

    pub async fn flush(&self) -> Result<(), Error> {
        let (reply, done) = oneshot::channel();
        self.send(Message::Flush(reply))?;
        done.await.map_err(|_| Error::Closed)?
    }

    pub fn statistics(&self) -> WriteStatistics {
        WriteStatistics {
            commits: self.statistics.commits.load(Ordering::Acquire),
            dropped: self.statistics.dropped.load(Ordering::Relaxed),
            pending: self.pending.len(),
        }
    }

    pub async fn upsert_user(
        &self,
        subject: &str,
        name: &str,
        preferences: &str,
        now: i64,
    ) -> Result<User, Error> {
        self.durable(Durable::UpsertUser {
            subject: subject.to_owned(),
            name: name.to_owned(),
            preferences: preferences.to_owned(),
            now,
        })
        .await?;
        self.user_by_subject(subject)?.ok_or(Error::NotFound)
    }

    pub async fn delete_user(&self, user: UserId) -> Result<(), Error> {
        self.durable(Durable::DeleteUser { user }).await
    }

    pub fn user_by_subject(&self, subject: &str) -> Result<Option<User>, Error> {
        Ok(self
            .reader()
            .prepare_cached(&format!(
                "SELECT {USER_COLUMNS} FROM users WHERE subject = ?1"
            ))?
            .query_row(params![subject], read_user)
            .optional()?)
    }

    pub fn user(&self, user: UserId) -> Result<Option<User>, Error> {
        Ok(self
            .reader()
            .prepare_cached(&format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"))?
            .query_row(params![user.0], read_user)
            .optional()?)
    }

    pub fn users(&self) -> Result<Vec<User>, Error> {
        let reader = self.reader();
        let mut statement =
            reader.prepare_cached(&format!("SELECT {USER_COLUMNS} FROM users ORDER BY id"))?;
        let users = statement
            .query_map([], read_user)?
            .collect::<Result<_, _>>()?;
        Ok(users)
    }

    pub async fn set_refresh_token(
        &self,
        user: UserId,
        token: Option<&Secret>,
        now: i64,
    ) -> Result<(), Error> {
        let sealed = token
            .map(|token| {
                self.key
                    .seal(&refresh_token_purpose(user), token.expose().as_bytes())
            })
            .transpose()?;
        self.durable(Durable::SetRefreshToken { user, sealed, now })
            .await
    }

    pub fn refresh_token(&self, user: UserId) -> Result<Option<Secret>, Error> {
        let sealed: Option<Vec<u8>> = self
            .reader()
            .prepare_cached("SELECT refresh_token FROM users WHERE id = ?1")?
            .query_row(params![user.0], |row| row.get(0))
            .optional()?
            .flatten();
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let plaintext = self.key.open(&refresh_token_purpose(user), &sealed)?;
        let token = String::from_utf8(plaintext).map_err(|error| {
            let mut bytes = error.into_bytes();
            bytes.fill(0);
            Error::Crypto
        })?;
        Ok(Some(Secret::from(token)))
    }

    pub async fn put_device(&self, device: NewDevice<'_>, now: i64) -> Result<(), Error> {
        self.durable(Durable::PutDevice {
            user: device.user,
            device_id: device.device_id.to_owned(),
            name: device.name.to_owned(),
            client: device.client.to_owned(),
            version: device.version.to_owned(),
            token_hash: device.token_hash,
            now,
        })
        .await
    }

    pub fn device_by_token(&self, token_hash: &TokenHash) -> Result<Option<Device>, Error> {
        let seen = self.pending.seen();
        Ok(self
            .reader()
            .prepare_cached(&format!(
                "SELECT {DEVICE_COLUMNS} FROM devices WHERE token_hash = ?1"
            ))?
            .query_row(params![&token_hash[..]], |row| read_device(row, &seen))
            .optional()?)
    }

    pub fn devices(&self, user: UserId) -> Result<Vec<Device>, Error> {
        let seen = self.pending.seen();
        let mut devices: Vec<Device> = {
            let reader = self.reader();
            let mut statement = reader.prepare_cached(&format!(
                "SELECT {DEVICE_COLUMNS} FROM devices WHERE user_id = ?1"
            ))?;
            statement
                .query_map(params![user.0], |row| read_device(row, &seen))?
                .collect::<Result<_, _>>()?
        };
        devices.sort_by(|left, right| {
            right
                .last_seen
                .cmp(&left.last_seen)
                .then_with(|| left.device_id.cmp(&right.device_id))
        });
        Ok(devices)
    }

    pub fn touch_device(&self, token_hash: &TokenHash, now: i64) -> Result<(), Error> {
        self.defer(PendingKey::Seen(*token_hash), Deferred::Seen(now))
    }

    pub async fn revoke_device(&self, user: UserId, device_id: &str) -> Result<(), Error> {
        self.durable(Durable::RevokeDevice {
            user,
            device_id: device_id.to_owned(),
        })
        .await
    }

    pub async fn revoke_devices(&self, user: UserId) -> Result<(), Error> {
        self.durable(Durable::RevokeDevices { user }).await
    }

    pub fn set_watch_state(
        &self,
        user: UserId,
        item: &str,
        state: WatchState,
    ) -> Result<(), Error> {
        self.defer(
            PendingKey::Watch(user, item.to_owned()),
            Deferred::Watch(state),
        )
    }

    pub fn watch_state(&self, user: UserId, item: &str) -> Result<Option<WatchState>, Error> {
        if let Some(Deferred::Watch(state)) =
            self.pending.get(&PendingKey::Watch(user, item.to_owned()))
        {
            return Ok(Some(state));
        }
        Ok(self
            .reader()
            .prepare_cached(
                "SELECT position_ticks, played, play_count, last_played, runtime_ticks
                 FROM watch_state WHERE user_id = ?1 AND item = ?2",
            )?
            .query_row(params![user.0, item], |row| read_watch_state(row, 0))
            .optional()?)
    }

    pub fn watch_states(&self, user: UserId) -> Result<Vec<(String, WatchState)>, Error> {
        let pending = self.pending.watch_states(user);
        let mut states: HashMap<String, WatchState> = {
            let reader = self.reader();
            let mut statement = reader.prepare_cached(
                "SELECT item, position_ticks, played, play_count, last_played, runtime_ticks
                 FROM watch_state WHERE user_id = ?1",
            )?;
            statement
                .query_map(params![user.0], |row| {
                    Ok((row.get(0)?, read_watch_state(row, 1)?))
                })?
                .collect::<Result<_, _>>()?
        };
        states.extend(pending);
        let mut states: Vec<(String, WatchState)> = states.into_iter().collect();
        states.sort_by(|(left_item, left), (right_item, right)| {
            right
                .last_played
                .cmp(&left.last_played)
                .then_with(|| left_item.cmp(right_item))
        });
        Ok(states)
    }

    pub async fn set_favourite(
        &self,
        user: UserId,
        item: &str,
        favourite: bool,
        now: i64,
    ) -> Result<(), Error> {
        self.durable(Durable::Favourite {
            user,
            item: item.to_owned(),
            favourite,
            now,
        })
        .await
    }

    pub async fn set_display_preferences(
        &self,
        user: UserId,
        key: &str,
        client: &str,
        data: &str,
    ) -> Result<(), Error> {
        self.durable(Durable::DisplayPreferences {
            user,
            key: key.to_owned(),
            client: client.to_owned(),
            data: data.to_owned(),
        })
        .await
    }

    pub fn display_preferences(
        &self,
        user: UserId,
        key: &str,
        client: &str,
    ) -> Result<Option<String>, Error> {
        Ok(self
            .reader()
            .prepare_cached(
                "SELECT data FROM display_preferences WHERE user_id = ?1 AND key = ?2 AND client = ?3",
            )?
            .query_row(params![user.0, key, client], |row| row.get(0))
            .optional()?)
    }

    pub fn favourites(&self, user: UserId) -> Result<Vec<String>, Error> {
        let reader = self.reader();
        let mut statement = reader.prepare_cached(
            "SELECT item FROM favourites WHERE user_id = ?1 ORDER BY added_at DESC, item",
        )?;
        let items = statement
            .query_map(params![user.0], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(items)
    }

    pub fn is_favourite(&self, user: UserId, item: &str) -> Result<bool, Error> {
        Ok(self
            .reader()
            .prepare_cached("SELECT 1 FROM favourites WHERE user_id = ?1 AND item = ?2")?
            .query_row(params![user.0, item], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub async fn mark_failure(&self, release: &str, reason: &str, until: i64) -> Result<(), Error> {
        self.durable(Durable::MarkFailure {
            release: release.to_owned(),
            reason: reason.to_owned(),
            until,
        })
        .await
    }

    pub fn failure(&self, release: &str, now: i64) -> Result<Option<FailureMark>, Error> {
        Ok(self
            .reader()
            .prepare_cached(
                "SELECT reason, until FROM failure_marks WHERE release = ?1 AND until > ?2",
            )?
            .query_row(params![release, now], |row| {
                Ok(FailureMark {
                    reason: row.get(0)?,
                    until: row.get(1)?,
                })
            })
            .optional()?)
    }

    pub fn seal(&self, purpose: &str, plaintext: &[u8]) -> Result<Vec<u8>, Error> {
        self.key.seal(&external_purpose(purpose), plaintext)
    }

    pub fn unseal(&self, purpose: &str, sealed: &[u8]) -> Result<Vec<u8>, Error> {
        self.key.open(&external_purpose(purpose), sealed)
    }

    pub async fn prune_failures(&self, now: i64) -> Result<(), Error> {
        self.durable(Durable::PruneFailures { now }).await
    }

    pub async fn add_download(
        &self,
        kind: DownloadKind,
        remote_id: i64,
        hash: &str,
        now: i64,
    ) -> Result<(), Error> {
        self.durable(Durable::AddDownload {
            kind,
            remote_id,
            hash: hash.to_owned(),
            now,
        })
        .await
    }

    pub async fn use_download(
        &self,
        kind: DownloadKind,
        remote_id: i64,
        now: i64,
    ) -> Result<(), Error> {
        self.durable(Durable::UseDownload {
            kind,
            remote_id,
            now,
        })
        .await
    }

    pub async fn remove_download(&self, kind: DownloadKind, remote_id: i64) -> Result<(), Error> {
        self.durable(Durable::RemoveDownload { kind, remote_id })
            .await
    }

    pub fn added_download(
        &self,
        kind: DownloadKind,
        remote_id: i64,
    ) -> Result<Option<AddedDownload>, Error> {
        Ok(self
            .reader()
            .prepare_cached(
                "SELECT hash, added_at, used_at FROM added_downloads
                 WHERE kind = ?1 AND remote_id = ?2",
            )?
            .query_row(params![kind.code(), remote_id], |row| {
                Ok(AddedDownload {
                    kind,
                    remote_id,
                    hash: row.get(0)?,
                    added_at: row.get(1)?,
                    used_at: row.get(2)?,
                })
            })
            .optional()?)
    }

    pub fn download_by_hash(
        &self,
        kind: DownloadKind,
        hash: &str,
    ) -> Result<Option<AddedDownload>, Error> {
        Ok(self
            .reader()
            .prepare_cached(
                "SELECT remote_id, added_at, used_at FROM added_downloads
                 WHERE kind = ?1 AND hash = ?2 ORDER BY used_at DESC LIMIT 1",
            )?
            .query_row(params![kind.code(), hash], |row| {
                Ok(AddedDownload {
                    kind,
                    remote_id: row.get(0)?,
                    hash: hash.to_owned(),
                    added_at: row.get(1)?,
                    used_at: row.get(2)?,
                })
            })
            .optional()?)
    }

    pub fn idle_downloads(&self, used_before: i64) -> Result<Vec<AddedDownload>, Error> {
        let reader = self.reader();
        let mut statement = reader.prepare_cached(
            "SELECT kind, remote_id, hash, added_at, used_at FROM added_downloads
             WHERE used_at < ?1 ORDER BY used_at",
        )?;
        let rows = statement.query_map(params![used_before], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                AddedDownload {
                    kind: DownloadKind::Torrent,
                    remote_id: row.get(1)?,
                    hash: row.get(2)?,
                    added_at: row.get(3)?,
                    used_at: row.get(4)?,
                },
            ))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (code, mut download) = row?;
            if let Some(kind) = DownloadKind::from_code(code) {
                download.kind = kind;
                found.push(download);
            }
        }
        Ok(found)
    }

    pub async fn prune_cache(&self, before: i64) -> Result<(), Error> {
        self.durable(Durable::PruneCache { before }).await
    }

    pub fn put_probe(&self, key: &str, data: Arc<[u8]>, now: i64) -> Result<(), Error> {
        self.defer(
            PendingKey::Probe(key.to_owned()),
            Deferred::Probe(data, now),
        )
    }

    pub fn probe(&self, key: &str) -> Result<Option<Arc<[u8]>>, Error> {
        if let Some(Deferred::Probe(data, _)) = self.pending.get(&PendingKey::Probe(key.to_owned()))
        {
            return Ok(Some(data));
        }
        Ok(self
            .reader()
            .prepare_cached("SELECT data FROM probe_results WHERE key = ?1")?
            .query_row(params![key], |row| row.get::<_, Vec<u8>>(0))
            .optional()?
            .map(Arc::from))
    }

    pub fn put_segments(&self, key: &str, data: Arc<[u8]>, now: i64) -> Result<(), Error> {
        self.defer(
            PendingKey::Segments(key.to_owned()),
            Deferred::Segments(data, now),
        )
    }

    pub fn segments(&self, key: &str) -> Result<Option<Arc<[u8]>>, Error> {
        if let Some(Deferred::Segments(data, _)) =
            self.pending.get(&PendingKey::Segments(key.to_owned()))
        {
            return Ok(Some(data));
        }
        Ok(self
            .reader()
            .prepare_cached("SELECT data FROM segment_results WHERE key = ?1")?
            .query_row(params![key], |row| row.get::<_, Vec<u8>>(0))
            .optional()?
            .map(Arc::from))
    }

    pub fn healthy(&self) -> bool {
        self.writer
            .as_ref()
            .is_some_and(|writer| !writer.is_finished())
            && !self.statistics.failing.load(Ordering::Relaxed)
            && self
                .reader()
                .query_row("SELECT COUNT(*) FROM sqlite_schema", [], |_| Ok(()))
                .is_ok()
    }

    pub fn close(mut self) {
        self.shut_down();
    }

    fn shut_down(&mut self) {
        self.sender = None;
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.shut_down();
    }
}

#[cfg(test)]
mod tests;
