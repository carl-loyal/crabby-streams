use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Bytes;
use crabby_pipeline::{Error, Feed};
use crabby_sources::{Found, Identity, InfoHash, Wanted};
use crabby_usenet::NewsServer;
use tokio::sync::watch;

use crate::media_cache::{MediaCache, Usage};
use crate::upstream::{Later, Media};

const FILE_SIZE: u64 = 1_000_000;
const PART: usize = 1000;
const BUDGET: u64 = 2500;
const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER_HASH: &str = "89abcdef0123456789abcdef0123456789abcdef";
const THIRD_HASH: &str = "fedcba9876543210fedcba9876543210fedcba98";
const SECOND_START: u64 = 5000;
const GONE: &str = "the download is gone";

static FOLDERS: AtomicUsize = AtomicUsize::new(0);

fn root() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "crabby-media-cache-{}-{}",
        std::process::id(),
        FOLDERS.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn release(hash: &str) -> Found {
    Found {
        title: "Release".to_owned(),
        identity: Identity::Torrent(InfoHash::parse(hash).expect("a hash")),
        size: FILE_SIZE,
        seeders: None,
        peers: None,
        age_hours: None,
        file_index: None,
        filename: Some("Release.S01E01.mkv".to_owned()),
        nzb: None,
        origins: Vec::new(),
        cached: true,
        preparing: false,
        immediate: true,
        format_score: 0,
    }
}

fn episode() -> Wanted {
    Wanted::Episode {
        season: 1,
        episode: 1,
        absolute: None,
    }
}

fn bytes(value: u8) -> Vec<Bytes> {
    vec![Bytes::from(vec![value; PART])]
}

#[test]
fn a_written_part_is_read_back_and_found_by_offset() {
    let root = root();
    let cache = MediaCache::open(root.clone(), BUDGET).expect("a cache");
    let name = MediaCache::name(&release(HASH), episode());
    assert!(
        cache
            .write(&name, FILE_SIZE, 0, &bytes(1))
            .expect("a write")
    );
    assert!(
        cache
            .write(&name, FILE_SIZE, SECOND_START, &bytes(2))
            .expect("a write")
    );
    assert_eq!(cache.size(&name), Some(FILE_SIZE));
    assert_eq!(cache.covering(&name, 10), Some((0, PART as u64)));
    assert_eq!(cache.covering(&name, PART as u64), None);
    assert!(cache.covered(&name, 0, PART as u64));
    assert!(!cache.covered(&name, 0, PART as u64 + 1));
    assert_eq!(cache.next_start(&name, 10), Some(SECOND_START));
    assert_eq!(
        cache
            .read(&name, SECOND_START, FILE_SIZE)
            .expect("the part"),
        bytes(2)[0]
    );
    assert!(
        !cache
            .write(&name, FILE_SIZE, 100, &[bytes(3)[0].slice(..10)])
            .expect("a write"),
        "a covered range was written again"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn held_chunks_are_read_until_they_are_written_or_forgotten() {
    let root = root();
    let cache = MediaCache::open(root.clone(), BUDGET).expect("a cache");
    let name = MediaCache::name(&release(HASH), episode());
    let part = PART as u64;
    let first = bytes(1).remove(0);
    let second = bytes(2).remove(0);
    cache.hold(&name, 0, first.clone());
    assert_eq!(cache.read(&name, 0, FILE_SIZE), None);
    cache.start_holding(&name);
    cache.hold(&name, SECOND_START, first.clone());
    cache.hold(&name, SECOND_START + part, second.clone());
    assert_eq!(cache.next_start(&name, 0), None);
    assert_eq!(cache.next_readable(&name, 0), Some(SECOND_START));
    assert_eq!(
        cache.read(&name, SECOND_START + 10, u64::MAX),
        Some(first.slice(10..))
    );
    assert_eq!(
        cache.read(&name, SECOND_START + part, SECOND_START + part + 5),
        Some(second.slice(..5))
    );
    assert_eq!(cache.read(&name, 0, FILE_SIZE), None);
    assert!(
        cache
            .write(&name, FILE_SIZE, SECOND_START, &[first])
            .expect("a write")
    );
    cache.release(&name, SECOND_START + part);
    assert_eq!(cache.next_readable(&name, 0), Some(SECOND_START));
    assert_eq!(
        cache.read(&name, SECOND_START + part, FILE_SIZE),
        Some(second)
    );
    cache.forget_held(&name);
    assert_eq!(cache.read(&name, SECOND_START + part, FILE_SIZE), None);
    assert_eq!(cache.next_readable(&name, SECOND_START), None);
    assert!(cache.read(&name, SECOND_START, FILE_SIZE).is_some());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_parts_are_found_again_after_a_restart() {
    let root = root();
    let name = MediaCache::name(&release(HASH), episode());
    {
        let cache = MediaCache::open(root.clone(), BUDGET).expect("a cache");
        cache
            .write(&name, FILE_SIZE, 0, &bytes(1))
            .expect("a write");
    }
    std::fs::write(root.join(&name).join("0000000000000010-5.partial"), b"half").expect("a file");
    std::fs::write(root.join(&name).join("0000000000001000-10"), b"short").expect("a file");
    let cache = MediaCache::open(root.clone(), BUDGET).expect("a cache");
    assert_eq!(
        cache.usage(),
        Usage {
            folders: 1,
            bytes: PART as u64
        }
    );
    assert_eq!(
        cache.read(&name, 0, FILE_SIZE).expect("the part"),
        bytes(1)[0]
    );
    assert_eq!(cache.covering(&name, 0x1000), None);
    assert!(!root.join(&name).join("0000000000001000-10").exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_least_recently_used_release_goes_first() {
    let root = root();
    let cache = MediaCache::open(root.clone(), BUDGET).expect("a cache");
    let first = MediaCache::name(&release(HASH), episode());
    let second = MediaCache::name(&release(OTHER_HASH), episode());
    let third = MediaCache::name(&release(THIRD_HASH), episode());
    cache
        .write(&first, FILE_SIZE, 0, &bytes(1))
        .expect("a write");
    cache
        .write(&second, FILE_SIZE, 0, &bytes(2))
        .expect("a write");
    assert!(cache.read(&first, 0, FILE_SIZE).is_some());
    cache
        .write(&third, FILE_SIZE, 0, &bytes(3))
        .expect("a write");
    assert!(cache.usage().bytes <= BUDGET);
    assert_eq!(cache.size(&second), None);
    assert!(!root.join(&second).exists());
    assert!(cache.read(&first, 0, FILE_SIZE).is_some());
    assert!(cache.read(&third, 0, FILE_SIZE).is_some());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_new_file_size_replaces_the_old_parts() {
    let root = root();
    let cache = MediaCache::open(root.clone(), BUDGET).expect("a cache");
    let name = MediaCache::name(&release(HASH), episode());
    cache
        .write(&name, FILE_SIZE, 0, &bytes(1))
        .expect("a write");
    cache
        .write(&name, FILE_SIZE + 1, SECOND_START, &bytes(2))
        .expect("a write");
    assert_eq!(cache.size(&name), Some(FILE_SIZE + 1));
    assert_eq!(cache.covering(&name, 0), None);
    assert_eq!(cache.usage().bytes, PART as u64);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_part_that_vanished_is_forgotten() {
    let root = root();
    let cache = MediaCache::open(root.clone(), BUDGET).expect("a cache");
    let name = MediaCache::name(&release(HASH), episode());
    cache
        .write(&name, FILE_SIZE, 0, &bytes(1))
        .expect("a write");
    std::fs::remove_dir_all(root.join(&name)).expect("removed");
    assert!(cache.read(&name, 0, FILE_SIZE).is_none());
    assert_eq!(cache.covering(&name, 0), None);
    assert_eq!(cache.usage().bytes, 0);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn one_writer_at_a_time_and_a_new_part_at_the_same_start_replaces_the_old_one() {
    let root = root();
    let cache = Arc::new(MediaCache::open(root.clone(), BUDGET).expect("a cache"));
    let name = MediaCache::name(&release(HASH), episode());
    let claim = cache.claim(&name).expect("a claim");
    assert!(cache.claim(&name).is_none());
    drop(claim);
    assert!(cache.claim(&name).is_some());
    cache
        .write(&name, FILE_SIZE, 0, &[bytes(1)[0].slice(..10)])
        .expect("a write");
    cache
        .write(&name, FILE_SIZE, 0, &bytes(2))
        .expect("a write");
    assert_eq!(
        cache.usage(),
        Usage {
            folders: 1,
            bytes: PART as u64
        }
    );
    let files = std::fs::read_dir(root.join(&name))
        .expect("the folder")
        .count();
    let size_and_part = 2;
    assert_eq!(files, size_and_part);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn of_two_parts_with_the_same_start_the_longer_one_is_kept_after_a_restart() {
    let root = root();
    let name = MediaCache::name(&release(HASH), episode());
    {
        let cache = MediaCache::open(root.clone(), BUDGET).expect("a cache");
        cache
            .write(&name, FILE_SIZE, 0, &bytes(1))
            .expect("a write");
    }
    let short_length = 10;
    let shorter = root
        .join(&name)
        .join(format!("{:016x}-{short_length:x}", 0));
    std::fs::write(&shorter, vec![1; short_length]).expect("a file");
    let cache = MediaCache::open(root.clone(), BUDGET).expect("a cache");
    assert_eq!(cache.usage().bytes, PART as u64);
    assert_eq!(cache.covering(&name, 10), Some((0, PART as u64)));
    assert!(!shorter.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn only_the_missing_bytes_of_a_range_are_fetched() {
    let root = root();
    let cache = Arc::new(MediaCache::open(root.clone(), BUDGET).expect("a cache"));
    let name = MediaCache::name(&release(HASH), episode());
    cache
        .write(&name, FILE_SIZE, 0, &bytes(1))
        .expect("a write");
    cache
        .write(&name, FILE_SIZE, SECOND_START, &bytes(2))
        .expect("a write");
    let stored = (Arc::clone(&cache), name);
    let part = PART as u64;
    let end = SECOND_START + 2 * part;
    assert_eq!(
        crate::play::gaps(&stored, &(10..end)),
        [part..SECOND_START, SECOND_START + part..end]
    );
    assert!(crate::play::gaps(&stored, &(10..part)).is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn stored_media_is_read_before_the_link_is_known() {
    let root = root();
    let cache = Arc::new(MediaCache::open(root.clone(), BUDGET).expect("a cache"));
    let name = MediaCache::name(&release(HASH), episode());
    cache
        .write(&name, FILE_SIZE, 0, &bytes(1))
        .expect("a write");
    let (link, waiting) = watch::channel(None);
    let media: Media<NewsServer> =
        Media::later(Later::new(FILE_SIZE, waiting, tokio::spawn(async {})))
            .stored(Arc::clone(&cache), name);
    let media = Arc::new(media);
    let mut feed = Feed::start(Arc::clone(&media), None, 0, PART as u64, BUDGET);
    let mut read = Vec::new();
    while let Some(chunk) = feed.recv().await {
        read.extend_from_slice(&chunk.expect("a chunk").data);
    }
    assert_eq!(read, bytes(1)[0]);
    let mut beyond = Feed::start(media, None, PART as u64, SECOND_START, BUDGET);
    link.send_replace(Some(Err(Error::Dead(GONE.to_owned()))));
    assert!(matches!(beyond.recv().await, Some(Err(Error::Dead(_)))));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn parts_beyond_the_file_or_the_budget_are_not_written() {
    let root = root();
    let cache = MediaCache::open(root.clone(), BUDGET).expect("a cache");
    let name = MediaCache::name(&release(HASH), episode());
    assert!(
        !cache
            .write(&name, FILE_SIZE, FILE_SIZE - 10, &bytes(1))
            .expect("a write")
    );
    let large = [Bytes::from(vec![
        0;
        usize::try_from(BUDGET).expect("a size")
            + 1
    ])];
    assert!(!cache.write(&name, FILE_SIZE, 0, &large).expect("a write"));
    assert_eq!(cache.usage().bytes, 0);
    let _ = std::fs::remove_dir_all(root);
}
