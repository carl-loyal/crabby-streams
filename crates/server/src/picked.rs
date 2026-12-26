use std::sync::Arc;

use crabby_meta::ItemKey;
use crabby_sources::{Found, Identity, InfoHash, Taste};
use crabby_store::Store;
use serde_json::{Value, json};

const FORMAT: u32 = 1;
const TITLE: &str = "title";
const HASH: &str = "hash";
const SIZE: &str = "size";
const FILE_INDEX: &str = "file";
const FILENAME: &str = "filename";
const CACHED: &str = "cached";
const IMMEDIATE: &str = "immediate";
const SCORE: &str = "score";
const SAVED: &str = "saved";
const WAITING: &str = "waiting";
const AWAITED: &str = "awaited";
const LIFETIME_SECONDS: i64 = 14 * 24 * 60 * 60;
const PATIENCE_SECONDS: i64 = 24 * 60 * 60;

#[derive(Clone, Copy)]
pub enum Standing<'a> {
    Chosen,
    Fallback(Option<&'a Identity>),
}

pub struct Pick {
    pub found: Found,
    saved: i64,
    waiting: Option<i64>,
    awaited: Option<Identity>,
}

impl Pick {
    fn valid(&self, now: i64) -> bool {
        now.saturating_sub(self.saved) < LIFETIME_SECONDS
    }
}

fn key(item: ItemKey, taste: Taste) -> String {
    crate::ids::media(&[
        "pick",
        &FORMAT.to_string(),
        &crate::items::id(item),
        &format!("{taste:?}"),
    ])
}

fn identity(text: &str) -> Identity {
    InfoHash::parse(text).map_or_else(|| Identity::Nzb(text.to_owned()), Identity::Torrent)
}

fn encoded(
    found: &Found,
    saved: i64,
    waiting: Option<i64>,
    awaited: Option<&Identity>,
) -> Option<Vec<u8>> {
    let Identity::Torrent(hash) = &found.identity else {
        return None;
    };
    serde_json::to_vec(&json!({
        TITLE: found.title,
        HASH: hash.hex(),
        SIZE: found.size,
        FILE_INDEX: found.file_index,
        FILENAME: found.filename,
        CACHED: found.cached,
        IMMEDIATE: found.immediate,
        SCORE: found.format_score,
        SAVED: saved,
        WAITING: waiting,
        AWAITED: awaited.map(Identity::text),
    }))
    .ok()
}

fn decoded(data: &[u8]) -> Option<Pick> {
    let value: Value = serde_json::from_slice(data).ok()?;
    let found = Found {
        title: value.get(TITLE)?.as_str()?.to_owned(),
        identity: Identity::Torrent(InfoHash::parse(value.get(HASH)?.as_str()?)?),
        size: value.get(SIZE)?.as_u64()?,
        seeders: None,
        peers: None,
        age_hours: None,
        file_index: match value.get(FILE_INDEX)? {
            Value::Null => None,
            index => Some(u32::try_from(index.as_u64()?).ok()?),
        },
        filename: match value.get(FILENAME)? {
            Value::Null => None,
            name => Some(name.as_str()?.to_owned()),
        },
        nzb: None,
        origins: Vec::new(),
        cached: value.get(CACHED)?.as_bool()?,
        preparing: false,
        immediate: value.get(IMMEDIATE)?.as_bool()?,
        format_score: i32::try_from(value.get(SCORE)?.as_i64()?).ok()?,
    };
    Some(Pick {
        found,
        saved: value.get(SAVED)?.as_i64()?,
        waiting: value.get(WAITING).and_then(Value::as_i64),
        awaited: value.get(AWAITED).and_then(Value::as_str).map(identity),
    })
}

pub fn fresh(store: &Store, item: ItemKey, taste: Taste, now: i64) -> Option<Found> {
    usable(store, item, taste, now)
        .filter(|pick| pick.waiting.is_none())
        .map(|pick| pick.found)
}

pub fn kept(store: &Store, item: ItemKey, taste: Taste, now: i64) -> Option<Found> {
    usable(store, item, taste, now)
        .filter(|pick| pick.waiting.is_none_or(|since| patient(since, now)))
        .map(|pick| pick.found)
}

fn usable(store: &Store, item: ItemKey, taste: Taste, now: i64) -> Option<Pick> {
    load(store, item, taste).filter(|pick| pick.found.cached && pick.valid(now))
}

pub fn save(
    store: &Store,
    item: ItemKey,
    taste: Taste,
    found: &Found,
    now: i64,
    standing: Standing,
) -> bool {
    let known = load(store, item, taste);
    let waited = known.as_ref().is_some_and(|pick| pick.waiting.is_some());
    let kept = known.filter(|pick| pick.found.identity == found.identity && pick.valid(now));
    let saved = kept.as_ref().map_or(now, |pick| pick.saved);
    let since = kept.and_then(|pick| pick.waiting).unwrap_or(now);
    let (waiting, awaited) = match standing {
        Standing::Fallback(awaited) if patient(since, now) => (Some(since), awaited),
        _ => (None, None),
    };
    match encoded(found, saved, waiting, awaited) {
        Some(data) => {
            if let Err(error) = store.put_probe(&key(item, taste), data.into(), now) {
                eprintln!("{}: a chosen release cannot be saved: {error}", crate::NAME);
            }
        }
        None if waited => forget(store, item, taste),
        None => {}
    }
    waiting.is_some()
}

pub fn waits(store: &Store, item: ItemKey, taste: Taste, now: i64) -> bool {
    waiting(store, item, taste, now).is_some()
}

pub fn awaited(store: &Store, item: ItemKey, taste: Taste, now: i64) -> Option<Identity> {
    waiting(store, item, taste, now)?.awaited
}

fn waiting(store: &Store, item: ItemKey, taste: Taste, now: i64) -> Option<Pick> {
    load(store, item, taste).filter(|pick| pick.waiting.is_some_and(|since| patient(since, now)))
}

pub fn waited_out(store: &Store, item: ItemKey, taste: Taste, now: i64) -> Option<Identity> {
    load(store, item, taste)
        .filter(|pick| pick.valid(now) && pick.waiting.is_some_and(|since| !patient(since, now)))
        .map(|pick| pick.found.identity)
}

fn patient(since: i64, now: i64) -> bool {
    now.saturating_sub(since) < PATIENCE_SECONDS
}

pub fn forget(store: &Store, item: ItemKey, taste: Taste) {
    if let Err(error) = store.put_probe(&key(item, taste), Arc::from([]), crate::web::now()) {
        eprintln!(
            "{}: a chosen release cannot be forgotten: {error}",
            crate::NAME
        );
    }
}

pub fn load(store: &Store, item: ItemKey, taste: Taste) -> Option<Pick> {
    match store.probe(&key(item, taste)) {
        Ok(data) => decoded(&data?),
        Err(error) => {
            eprintln!("{}: a chosen release cannot be read: {error}", crate::NAME);
            None
        }
    }
}
