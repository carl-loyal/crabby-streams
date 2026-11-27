use rusqlite::Connection;

use crate::Error;

pub(crate) const MIGRATIONS: &[&str] = &["
    CREATE TABLE users (
        id INTEGER PRIMARY KEY,
        subject TEXT NOT NULL UNIQUE,
        name TEXT NOT NULL,
        preferences TEXT NOT NULL,
        refresh_token BLOB,
        refreshed_at INTEGER,
        created_at INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE devices (
        user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        device_id TEXT NOT NULL,
        name TEXT NOT NULL,
        client TEXT NOT NULL,
        version TEXT NOT NULL,
        token_hash BLOB NOT NULL UNIQUE,
        created_at INTEGER NOT NULL,
        last_seen INTEGER NOT NULL,
        PRIMARY KEY (user_id, device_id)
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE watch_state (
        user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        item TEXT NOT NULL,
        position_ticks INTEGER NOT NULL,
        played INTEGER NOT NULL,
        play_count INTEGER NOT NULL,
        last_played INTEGER,
        PRIMARY KEY (user_id, item)
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE favourites (
        user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        item TEXT NOT NULL,
        added_at INTEGER NOT NULL,
        PRIMARY KEY (user_id, item)
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE failure_marks (
        release TEXT PRIMARY KEY,
        reason TEXT NOT NULL,
        until INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE probe_results (
        key TEXT PRIMARY KEY,
        data BLOB NOT NULL,
        stored_at INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE segment_results (
        key TEXT PRIMARY KEY,
        data BLOB NOT NULL,
        stored_at INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
"];

pub(crate) fn version(connection: &Connection) -> Result<usize, Error> {
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    usize::try_from(version).map_err(|_| Error::NewerSchema {
        found: version,
        known: MIGRATIONS.len(),
    })
}

pub(crate) fn migrate(connection: &mut Connection) -> Result<(), Error> {
    let current = version(connection)?;
    if current > MIGRATIONS.len() {
        return Err(Error::NewerSchema {
            found: i64::try_from(current).unwrap_or(i64::MAX),
            known: MIGRATIONS.len(),
        });
    }
    for (index, migration) in MIGRATIONS.iter().enumerate().skip(current) {
        let transaction = connection.transaction()?;
        transaction.execute_batch(migration)?;
        let version = i64::try_from(index + 1).map_err(|_| Error::Mismatch)?;
        transaction.pragma_update(None, "user_version", version)?;
        transaction.commit()?;
    }
    Ok(())
}
