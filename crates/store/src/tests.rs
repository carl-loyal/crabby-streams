use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crabby_config::credentials::Secret;
use rusqlite::Connection;

use super::*;

const TEST_SECRET: &str = "0123456789abcdef0123456789abcdef-test";
const OTHER_SECRET: &str = "fedcba9876543210fedcba9876543210-test";
const NOW: i64 = 1_800_000_000;

static DIRECTORY_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let number = DIRECTORY_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("crabby-store-{}-{number}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("a test directory");
        Self(path)
    }

    fn database(&self) -> PathBuf {
        self.0.join("state.sqlite")
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open(directory: &TestDirectory) -> Store {
    Store::open(&directory.database(), &Secret::from(TEST_SECRET.to_owned()))
        .expect("the store opens")
}

fn hash(byte: u8) -> TokenHash {
    [byte; 32]
}

async fn user(store: &Store, subject: &str) -> User {
    store
        .upsert_user(subject, subject, "{}", NOW)
        .await
        .expect("the user is stored")
}

fn decode_hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).expect("hex"))
        .collect()
}

#[test]
fn hkdf_matches_rfc_5869_test_case_one() {
    let secret = [0x0b; 22];
    let salt = decode_hex("000102030405060708090a0b0c");
    let info = decode_hex("f0f1f2f3f4f5f6f7f8f9");
    let expected = decode_hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf");
    assert_eq!(
        key::hkdf_sha256(&salt, &secret, &info)
            .expect("a key")
            .to_vec(),
        expected
    );
}

#[test]
fn sealed_values_open_only_with_the_same_key_and_purpose() {
    let key = StorageKey::derive(TEST_SECRET).expect("a key");
    let sealed = key.seal(b"purpose", b"plain value").expect("sealed");
    assert_eq!(
        key.open(b"purpose", &sealed).expect("opened"),
        b"plain value"
    );
    assert!(!sealed.windows(5).any(|window| window == b"plain"));
    assert!(matches!(key.open(b"other", &sealed), Err(Error::Crypto)));
    let other = StorageKey::derive(OTHER_SECRET).expect("a key");
    assert!(matches!(
        other.open(b"purpose", &sealed),
        Err(Error::Crypto)
    ));
    for index in 0..sealed.len() {
        let mut changed = sealed.clone();
        changed[index] ^= 1;
        assert!(key.open(b"purpose", &changed).is_err(), "byte {index}");
    }
    assert!(key.open(b"purpose", &sealed[..sealed.len() - 1]).is_err());
    assert!(key.open(b"purpose", &[]).is_err());
    let again = key.seal(b"purpose", b"plain value").expect("sealed");
    assert_ne!(sealed, again);
}

#[test]
fn short_storage_keys_are_refused() {
    assert!(matches!(
        StorageKey::derive("too short"),
        Err(Error::WeakKey { minimum: 32 })
    ));
}

#[test]
fn migrations_run_once_and_refuse_a_newer_schema() {
    let directory = TestDirectory::new();
    open(&directory).close();
    open(&directory).close();
    let connection = Connection::open(directory.database()).expect("a connection");
    assert_eq!(
        schema::version(&connection).expect("a version"),
        schema::MIGRATIONS.len()
    );
    connection
        .pragma_update(
            None,
            "user_version",
            i64::try_from(schema::MIGRATIONS.len() + 1).expect("a version"),
        )
        .expect("the version changes");
    drop(connection);
    let result = Store::open(&directory.database(), &Secret::from(TEST_SECRET.to_owned()));
    assert!(matches!(result, Err(Error::NewerSchema { .. })));
}

#[tokio::test]
async fn users_are_made_once_and_updated() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let first = store
        .upsert_user("subject-1", "Alice", "{}", NOW)
        .await
        .expect("stored");
    let second = store
        .upsert_user("subject-1", "Alice B", "{\"language\":\"de\"}", NOW + 10)
        .await
        .expect("stored");
    assert_eq!(first.id, second.id);
    assert_eq!(second.name, "Alice B");
    assert_eq!(second.created_at, NOW);
    assert_eq!(second.preferences, "{\"language\":\"de\"}");
    assert_eq!(store.users().expect("users").len(), 1);
}

#[tokio::test]
async fn refresh_tokens_are_encrypted_at_rest_and_bound_to_the_user() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    let bob = user(&store, "bob").await;
    let token = "refresh-token-value-that-must-not-leak";
    store
        .set_refresh_token(alice.id, Some(&Secret::from(token.to_owned())), NOW)
        .await
        .expect("stored");
    assert_eq!(
        store
            .refresh_token(alice.id)
            .expect("read")
            .map(|secret| secret.expose().to_owned()),
        Some(token.to_owned())
    );
    assert!(store.refresh_token(bob.id).expect("read").is_none());
    store.close();

    let raw = std::fs::read(directory.database()).expect("the database file");
    assert!(
        !raw.windows(token.len())
            .any(|window| window == token.as_bytes())
    );

    let connection = Connection::open(directory.database()).expect("a connection");
    connection
        .execute(
            "UPDATE users SET refresh_token = (SELECT refresh_token FROM users WHERE id = ?1) WHERE id = ?2",
            params![alice.id.0, bob.id.0],
        )
        .expect("the token is copied");
    drop(connection);
    let store = open(&directory);
    assert!(matches!(store.refresh_token(bob.id), Err(Error::Crypto)));
    store
        .set_refresh_token(alice.id, None, NOW)
        .await
        .expect("cleared");
    assert!(store.refresh_token(alice.id).expect("read").is_none());
    store.close();

    let wrong_key = Store::open(
        &directory.database(),
        &Secret::from(OTHER_SECRET.to_owned()),
    )
    .expect("opens");
    assert!(matches!(
        wrong_key.refresh_token(bob.id),
        Err(Error::Crypto)
    ));
}

#[tokio::test]
async fn devices_are_replaced_listed_and_revoked() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    let device = |device_id, token| NewDevice {
        user: alice.id,
        device_id,
        name: "TV",
        client: "Jellyfin Android TV",
        version: "0.18.0",
        token_hash: hash(token),
    };
    store
        .put_device(device("tv", 1), NOW)
        .await
        .expect("stored");
    store
        .put_device(device("phone", 2), NOW + 1)
        .await
        .expect("stored");
    assert_eq!(
        store
            .device_by_token(&hash(1))
            .expect("read")
            .expect("a device")
            .device_id,
        "tv"
    );

    store
        .put_device(device("tv", 3), NOW + 2)
        .await
        .expect("replaced");
    assert!(store.device_by_token(&hash(1)).expect("read").is_none());
    assert_eq!(store.devices(alice.id).expect("devices").len(), 2);

    store.touch_device(&hash(3), NOW + 100).expect("touched");
    store.flush().await.expect("flushed");
    assert_eq!(
        store
            .device_by_token(&hash(3))
            .expect("read")
            .expect("a device")
            .last_seen,
        NOW + 100
    );
    store.touch_device(&hash(3), NOW + 50).expect("touched");
    store.flush().await.expect("flushed");
    assert_eq!(
        store
            .device_by_token(&hash(3))
            .expect("read")
            .expect("a device")
            .last_seen,
        NOW + 100
    );

    store.revoke_device(alice.id, "tv").await.expect("revoked");
    assert!(store.device_by_token(&hash(3)).expect("read").is_none());
    store.revoke_devices(alice.id).await.expect("revoked");
    assert!(store.devices(alice.id).expect("devices").is_empty());
}

#[tokio::test]
async fn watch_state_is_visible_before_and_after_the_batch() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    let commits_before = store.statistics().commits;
    for position in 1..=500 {
        store
            .set_watch_state(
                alice.id,
                "movie-1",
                WatchState {
                    position_ticks: position,
                    played: false,
                    play_count: 0,
                    last_played: Some(NOW),
                    runtime_ticks: None,
                },
            )
            .expect("deferred");
    }
    assert_eq!(
        store
            .watch_state(alice.id, "movie-1")
            .expect("read")
            .expect("a state")
            .position_ticks,
        500
    );
    assert_eq!(store.statistics().pending, 1);
    assert_eq!(store.statistics().commits, commits_before);

    store.flush().await.expect("flushed");
    assert_eq!(store.statistics().commits, commits_before + 1);
    assert_eq!(store.statistics().pending, 0);
    assert_eq!(store.watch_states(alice.id).expect("states").len(), 1);
    store.close();

    let store = open(&directory);
    let state = store
        .watch_state(alice.id, "movie-1")
        .expect("read")
        .expect("a state");
    assert_eq!(state.position_ticks, 500);
}

#[tokio::test]
async fn closing_the_store_writes_pending_state() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    let state = WatchState {
        position_ticks: 42,
        played: true,
        play_count: 1,
        last_played: Some(NOW),
        runtime_ticks: Some(600),
    };
    store
        .set_watch_state(alice.id, "episode-1", state)
        .expect("deferred");
    store
        .put_probe("probe-1", Arc::from(&b"probe data"[..]), NOW)
        .expect("deferred");
    drop(store);
    let store = open(&directory);
    assert_eq!(
        store.watch_state(alice.id, "episode-1").expect("read"),
        Some(state)
    );
    assert_eq!(
        store.probe("probe-1").expect("read").as_deref(),
        Some(&b"probe data"[..])
    );
}

#[tokio::test]
async fn a_bad_deferred_write_does_not_block_the_others() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    store
        .set_watch_state(UserId(9_999), "ghost", WatchState::default())
        .expect("deferred");
    store
        .set_watch_state(alice.id, "movie-2", WatchState::default())
        .expect("deferred");
    store
        .set_favourite(alice.id, "movie-2", true, NOW)
        .await
        .expect("stored");
    assert_eq!(store.statistics().dropped, 1);
    assert_eq!(store.statistics().pending, 0);
    store.close();
    let store = open(&directory);
    assert!(
        store
            .watch_state(alice.id, "movie-2")
            .expect("read")
            .is_some()
    );
    assert!(
        store
            .watch_state(UserId(9_999), "ghost")
            .expect("read")
            .is_none()
    );
    assert!(store.is_favourite(alice.id, "movie-2").expect("read"));
}

#[tokio::test]
async fn a_failing_durable_write_reports_its_error_alone() {
    let directory = TestDirectory::new();
    let store = Arc::new(open(&directory));
    let alice = user(&store, "alice").await;
    let bad = {
        let store = Arc::clone(&store);
        tokio::spawn(async move { store.set_favourite(UserId(9_999), "ghost", true, NOW).await })
    };
    let good = {
        let store = Arc::clone(&store);
        tokio::spawn(async move { store.set_favourite(alice.id, "movie-3", true, NOW).await })
    };
    assert!(matches!(
        bad.await.expect("a task"),
        Err(Error::Database(_))
    ));
    good.await.expect("a task").expect("stored");
    assert!(store.is_favourite(alice.id, "movie-3").expect("read"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_durable_writes_all_commit() {
    let directory = TestDirectory::new();
    let store = Arc::new(open(&directory));
    let alice = user(&store, "alice").await;
    let tasks: Vec<_> = (0..200)
        .map(|index| {
            let store = Arc::clone(&store);
            tokio::spawn(async move {
                store
                    .set_favourite(alice.id, &format!("item-{index}"), true, NOW)
                    .await
            })
        })
        .collect();
    for task in tasks {
        task.await.expect("a task").expect("stored");
    }
    assert_eq!(store.favourites(alice.id).expect("favourites").len(), 200);
    store
        .set_favourite(alice.id, "item-0", false, NOW)
        .await
        .expect("removed");
    assert!(!store.is_favourite(alice.id, "item-0").expect("read"));
}

#[tokio::test]
async fn a_store_whose_commits_fail_is_not_healthy() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    assert!(store.healthy());
    store
        .statistics
        .failing
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(!store.healthy());
    store
        .mark_failure("release-1", "a dead link", NOW + 600)
        .await
        .expect("marked");
    assert!(store.healthy());
}

#[tokio::test]
async fn a_locked_database_is_not_healthy_until_a_write_works_again() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let other = rusqlite::Connection::open(directory.database()).expect("a second connection");
    other
        .execute_batch("BEGIN EXCLUSIVE")
        .expect("an exclusive lock");
    assert!(
        store
            .mark_failure("release-1", "a dead link", NOW + 600)
            .await
            .is_err()
    );
    assert!(!store.healthy());
    other.execute_batch("ROLLBACK").expect("the lock ends");
    store.flush().await.expect("the flush");
    assert!(store.healthy());
    let writes: i64 = other
        .query_row("SELECT writes FROM write_checks WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("the probe row");
    let one_probe = 1;
    assert_eq!(writes, one_probe);
}

#[tokio::test]
async fn a_shorter_failure_mark_keeps_the_longer_one() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    store
        .mark_failure("release-1", "a dead link", NOW + 600)
        .await
        .expect("marked");
    store
        .mark_failure("release-1", "a slow probe", NOW + 60)
        .await
        .expect("marked");
    store.close();
    let store = open(&directory);
    assert_eq!(
        store.failure("release-1", NOW).expect("read"),
        Some(FailureMark {
            reason: "a dead link".to_owned(),
            until: NOW + 600
        })
    );
    store
        .mark_failure("release-1", "gone again", NOW + 900)
        .await
        .expect("marked");
    assert_eq!(
        store
            .failure("release-1", NOW)
            .expect("read")
            .map(|mark| mark.until),
        Some(NOW + 900)
    );
}

#[tokio::test]
async fn failure_marks_expire_and_are_pruned() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    store
        .mark_failure("release-1", "no video stream", NOW + 60)
        .await
        .expect("marked");
    assert_eq!(
        store.failure("release-1", NOW).expect("read"),
        Some(FailureMark {
            reason: "no video stream".to_owned(),
            until: NOW + 60
        })
    );
    assert!(
        store
            .failure("release-1", NOW + 60)
            .expect("read")
            .is_none()
    );
    store.prune_failures(NOW + 60).await.expect("pruned");
    store.close();
    let connection = Connection::open(directory.database()).expect("a connection");
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM failure_marks", [], |row| row.get(0))
        .expect("a count");
    assert_eq!(count, 0);
}

#[tokio::test]
async fn segment_results_are_cached_with_read_your_writes() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    assert!(store.segments("item-1").expect("read").is_none());
    store
        .put_segments("item-1", Arc::from(&b"[1,2]"[..]), NOW)
        .expect("deferred");
    assert_eq!(
        store.segments("item-1").expect("read").as_deref(),
        Some(&b"[1,2]"[..])
    );
    store.flush().await.expect("flushed");
    assert_eq!(
        store.segments("item-1").expect("read").as_deref(),
        Some(&b"[1,2]"[..])
    );
    store
        .put_segments("item-1", Arc::from(&b"[3]"[..]), NOW + 1)
        .expect("deferred");
    store.close();
    let store = open(&directory);
    assert_eq!(
        store.segments("item-1").expect("read").as_deref(),
        Some(&b"[3]"[..])
    );
}

#[tokio::test]
async fn a_closed_store_refuses_writes() {
    let directory = TestDirectory::new();
    let mut store = open(&directory);
    store.shut_down();
    assert!(matches!(store.flush().await, Err(Error::Closed)));
    assert!(matches!(
        store.touch_device(&hash(1), NOW),
        Err(Error::Closed)
    ));
}

async fn wait_for_commits(store: &Store, minimum: u64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while store.statistics().commits < minimum {
        assert!(std::time::Instant::now() < deadline, "no commit");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn deferred_writes_commit_after_the_interval() {
    let directory = TestDirectory::new();
    let interval = std::time::Duration::from_millis(200);
    let store = Store::open_with(
        &directory.database(),
        &Secret::from(TEST_SECRET.to_owned()),
        interval,
    )
    .expect("the store opens");
    let alice = user(&store, "alice").await;
    let before = store.statistics().commits;
    let started = std::time::Instant::now();
    store
        .set_watch_state(alice.id, "movie-1", WatchState::default())
        .expect("deferred");
    wait_for_commits(&store, before + 1).await;
    assert!(started.elapsed() >= interval);
    assert_eq!(store.statistics().pending, 0);
}

#[tokio::test]
async fn a_full_pending_map_commits_at_once() {
    const NO_TIMED_FLUSH: std::time::Duration = std::time::Duration::from_secs(3600);
    let directory = TestDirectory::new();
    let store = Store::open_with(
        &directory.database(),
        &Secret::from(TEST_SECRET.to_owned()),
        NO_TIMED_FLUSH,
    )
    .expect("the store opens");
    let before = store.statistics().commits;
    for index in 0..writer::MAX_PENDING {
        store
            .put_probe(&format!("probe-{index}"), Arc::from(&b"x"[..]), NOW)
            .expect("deferred");
    }
    wait_for_commits(&store, before + 1).await;
    assert_eq!(store.statistics().pending, 0);
}

fn position(state: Option<WatchState>) -> Option<i64> {
    state.map(|state| state.position_ticks)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watch_states_see_their_own_writes_during_flushes() {
    let directory = TestDirectory::new();
    let store = Arc::new(open(&directory));
    let alice = user(&store, "alice").await;
    for index in 0..200 {
        store
            .set_watch_state(alice.id, &format!("filler-{index}"), WatchState::default())
            .expect("deferred");
    }
    store.flush().await.expect("flushed");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flusher = {
        let store = Arc::clone(&store);
        let stop = Arc::clone(&stop);
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                store.flush().await.expect("flushed");
            }
        })
    };
    for round in 1..=500 {
        let state = WatchState {
            position_ticks: round,
            ..WatchState::default()
        };
        store
            .set_watch_state(alice.id, "movie-1", state)
            .expect("deferred");
        let states = store.watch_states(alice.id).expect("states");
        let found = states
            .iter()
            .find(|(item, _)| item == "movie-1")
            .map(|(_, state)| *state);
        assert_eq!(position(found), Some(round));
    }
    stop.store(true, Ordering::Relaxed);
    flusher.await.expect("the flusher");
}

#[tokio::test]
async fn watch_states_list_the_last_played_first() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    for (item, last_played) in [("b", Some(NOW)), ("a", None), ("c", Some(NOW + 5))] {
        let state = WatchState {
            last_played,
            ..WatchState::default()
        };
        store
            .set_watch_state(alice.id, item, state)
            .expect("deferred");
    }
    store.flush().await.expect("flushed");
    let items: Vec<String> = store
        .watch_states(alice.id)
        .expect("states")
        .into_iter()
        .map(|(item, _)| item)
        .collect();
    assert_eq!(items, ["c", "b", "a"]);
}

#[tokio::test]
async fn a_deferred_last_seen_is_visible_before_the_flush() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    for (device_id, token) in [("tv", 1), ("phone", 2)] {
        let device = NewDevice {
            user: alice.id,
            device_id,
            name: "Device",
            client: "Client",
            version: "1",
            token_hash: hash(token),
        };
        store.put_device(device, NOW).await.expect("stored");
    }
    store.touch_device(&hash(2), NOW + 100).expect("touched");
    assert_eq!(
        store
            .device_by_token(&hash(2))
            .expect("read")
            .expect("a device")
            .last_seen,
        NOW + 100
    );
    let devices = store.devices(alice.id).expect("devices");
    assert_eq!(devices[0].device_id, "phone");
    assert_eq!(devices[0].last_seen, NOW + 100);
}

#[tokio::test]
async fn a_closed_store_keeps_no_refused_value() {
    let directory = TestDirectory::new();
    let mut store = open(&directory);
    let alice = user(&store, "alice").await;
    store.shut_down();
    let state = WatchState {
        position_ticks: 7,
        ..WatchState::default()
    };
    assert!(matches!(
        store.set_watch_state(alice.id, "movie-1", state),
        Err(Error::Closed)
    ));
    assert_eq!(store.watch_state(alice.id, "movie-1").expect("read"), None);
}

#[tokio::test]
async fn a_flush_reports_dropped_writes() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    store
        .set_watch_state(UserId(9_999), "ghost", WatchState::default())
        .expect("deferred");
    assert!(matches!(
        store.flush().await,
        Err(Error::Dropped { count: 1 })
    ));
    store.flush().await.expect("nothing is left");
}

#[tokio::test]
async fn updates_of_missing_records_report_not_found() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    let token = Secret::from("refresh-token".to_owned());
    assert!(matches!(
        store.set_refresh_token(UserId(77), Some(&token), NOW).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        store.revoke_device(alice.id, "missing").await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        store.delete_user(UserId(77)).await,
        Err(Error::NotFound)
    ));
}

#[tokio::test]
async fn replacing_a_device_keeps_its_creation_time() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    let device = |token| NewDevice {
        user: alice.id,
        device_id: "tv",
        name: "TV",
        client: "Client",
        version: "1",
        token_hash: hash(token),
    };
    store.put_device(device(1), NOW).await.expect("stored");
    store
        .put_device(device(2), NOW + 500)
        .await
        .expect("replaced");
    let found = store
        .device_by_token(&hash(2))
        .expect("read")
        .expect("a device");
    assert_eq!((found.created_at, found.last_seen), (NOW, NOW + 500));
}

#[test]
fn a_negative_schema_version_is_invalid_and_the_file_is_not_changed() {
    let directory = TestDirectory::new();
    let connection = Connection::open(directory.database()).expect("a connection");
    connection
        .pragma_update(None, "user_version", -1)
        .expect("the version changes");
    drop(connection);
    let result = Store::open(&directory.database(), &Secret::from(TEST_SECRET.to_owned()));
    assert!(matches!(result, Err(Error::InvalidSchema { found: -1 })));
    let connection = Connection::open(directory.database()).expect("a connection");
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("a journal mode");
    assert_eq!(mode, "delete");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_durable_writes_share_a_commit() {
    const WRITES: usize = 50;
    const MAX_COMMITS: u64 = 3;
    let directory = TestDirectory::new();
    let store = Arc::new(open(&directory));
    let alice = user(&store, "alice").await;
    let before = store.statistics().commits;
    let blocker = Connection::open(directory.database()).expect("a connection");
    blocker
        .execute_batch("BEGIN EXCLUSIVE")
        .expect("the write lock");
    let tasks: Vec<_> = (0..WRITES)
        .map(|index| {
            let store = Arc::clone(&store);
            tokio::spawn(async move {
                store
                    .set_favourite(alice.id, &format!("item-{index}"), true, NOW)
                    .await
            })
        })
        .collect();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    blocker
        .execute_batch("ROLLBACK")
        .expect("the lock is released");
    for task in tasks {
        task.await.expect("a task").expect("stored");
    }
    let commits = store.statistics().commits - before;
    assert!(commits <= MAX_COMMITS, "{commits} commits");
    assert_eq!(
        store.favourites(alice.id).expect("favourites").len(),
        WRITES
    );
}

#[tokio::test]
async fn a_large_backlog_is_refused() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let data: Arc<[u8]> = vec![0; writer::MAX_PENDING_BYTES + 1].into();
    assert!(matches!(
        store.put_probe("big", data, NOW),
        Err(Error::Backlog)
    ));
    assert!(store.probe("big").expect("read").is_none());
}

#[tokio::test]
async fn deleting_a_user_removes_the_user_data() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    let device = NewDevice {
        user: alice.id,
        device_id: "tv",
        name: "TV",
        client: "Client",
        version: "1",
        token_hash: hash(1),
    };
    store.put_device(device, NOW).await.expect("stored");
    store
        .set_favourite(alice.id, "movie-1", true, NOW)
        .await
        .expect("stored");
    store
        .set_watch_state(alice.id, "movie-1", WatchState::default())
        .expect("deferred");
    store.flush().await.expect("flushed");
    store.delete_user(alice.id).await.expect("deleted");
    assert!(store.user(alice.id).expect("read").is_none());
    assert!(store.device_by_token(&hash(1)).expect("read").is_none());
    assert!(store.favourites(alice.id).expect("read").is_empty());
    assert!(store.watch_states(alice.id).expect("read").is_empty());
}

#[tokio::test]
async fn old_cache_entries_are_pruned() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    store
        .put_probe("old", Arc::from(&b"old"[..]), NOW)
        .expect("deferred");
    store
        .put_probe("new", Arc::from(&b"new"[..]), NOW + 10)
        .expect("deferred");
    store
        .put_segments("old", Arc::from(&b"old"[..]), NOW)
        .expect("deferred");
    store.flush().await.expect("flushed");
    store.prune_cache(NOW + 5).await.expect("pruned");
    assert!(store.probe("old").expect("read").is_none());
    assert!(store.probe("new").expect("read").is_some());
    assert!(store.segments("old").expect("read").is_none());
}

#[tokio::test]
async fn added_downloads_become_idle_and_are_removed() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    store
        .add_download(DownloadKind::Torrent, 7, "abc", NOW)
        .await
        .expect("added");
    store
        .add_download(DownloadKind::Usenet, 7, "def", NOW + 10)
        .await
        .expect("added");
    store
        .use_download(DownloadKind::Torrent, 7, NOW + 100)
        .await
        .expect("used");
    store
        .use_download(DownloadKind::Torrent, 7, NOW + 50)
        .await
        .expect("used");
    let idle = store.idle_downloads(NOW + 60).expect("idle downloads");
    assert_eq!(
        idle,
        vec![AddedDownload {
            kind: DownloadKind::Usenet,
            remote_id: 7,
            hash: "def".to_owned(),
            added_at: NOW + 10,
            used_at: NOW + 10,
        }]
    );
    assert_eq!(
        store
            .added_download(DownloadKind::Torrent, 7)
            .expect("read")
            .map(|download| download.used_at),
        Some(NOW + 100)
    );
    store
        .remove_download(DownloadKind::Usenet, 7)
        .await
        .expect("removed");
    assert!(
        store
            .idle_downloads(NOW + 1000)
            .expect("idle downloads")
            .iter()
            .all(|download| download.kind == DownloadKind::Torrent)
    );
    assert_eq!(
        store
            .download_by_hash(DownloadKind::Torrent, "abc")
            .expect("read")
            .map(|download| download.remote_id),
        Some(7)
    );
    assert!(
        store
            .download_by_hash(DownloadKind::Usenet, "abc")
            .expect("read")
            .is_none()
    );
    store.close();
    let reopened = open(&directory);
    assert_eq!(reopened.idle_downloads(NOW + 1000).expect("idle").len(), 1);
}

#[tokio::test]
async fn display_preferences_are_kept_for_each_client() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    store
        .set_display_preferences(alice.id, "usersettings", "emby", r#"{"a":1}"#)
        .await
        .expect("stored");
    store
        .set_display_preferences(alice.id, "usersettings", "emby", r#"{"a":2}"#)
        .await
        .expect("replaced");
    store.close();
    let store = open(&directory);
    assert_eq!(
        store
            .display_preferences(alice.id, "usersettings", "emby")
            .expect("read")
            .as_deref(),
        Some(r#"{"a":2}"#)
    );
    assert_eq!(
        store
            .display_preferences(alice.id, "usersettings", "other")
            .expect("read"),
        None
    );
}

#[tokio::test]
async fn display_preferences_have_a_limit_for_each_user() {
    let directory = TestDirectory::new();
    let store = open(&directory);
    let alice = user(&store, "alice").await;
    let limit = 256;
    for index in 0..=limit {
        store
            .set_display_preferences(alice.id, &format!("key{index}"), "emby", "{}")
            .await
            .expect("stored");
    }
    let read = |key: &str| {
        store
            .display_preferences(alice.id, key, "emby")
            .expect("read")
    };
    assert_eq!(read("key0").as_deref(), Some("{}"));
    assert_eq!(read(&format!("key{limit}")), None);
    store
        .set_display_preferences(alice.id, "key0", "emby", r#"{"a":1}"#)
        .await
        .expect("replaced");
    assert_eq!(read("key0").as_deref(), Some(r#"{"a":1}"#));
}
