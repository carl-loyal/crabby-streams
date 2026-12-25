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
const LIFETIME_SECONDS: i64 = 14 * 24 * 60 * 60;

fn key(item: ItemKey, taste: Taste) -> String {
    crate::ids::media(&[
        "pick",
        &FORMAT.to_string(),
        &crate::items::id(item),
        &format!("{taste:?}"),
    ])
}

fn encoded(found: &Found, now: i64) -> Option<Vec<u8>> {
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
        SAVED: now,
    }))
    .ok()
}

fn decoded(data: &[u8]) -> Option<(Found, i64)> {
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
    Some((found, value.get(SAVED)?.as_i64()?))
}

pub fn fresh(store: &Store, item: ItemKey, taste: Taste, now: i64) -> Option<Found> {
    load(store, item, taste)
        .filter(|(found, saved)| found.cached && now.saturating_sub(*saved) < LIFETIME_SECONDS)
        .map(|(found, _)| found)
}

pub fn save(store: &Store, item: ItemKey, taste: Taste, found: &Found, now: i64) {
    let saved = load(store, item, taste)
        .filter(|(kept, saved)| {
            kept.identity == found.identity && now.saturating_sub(*saved) < LIFETIME_SECONDS
        })
        .map_or(now, |(_, saved)| saved);
    let Some(data) = encoded(found, saved) else {
        return;
    };
    if let Err(error) = store.put_probe(&key(item, taste), data.into(), now) {
        eprintln!("{}: a chosen release cannot be saved: {error}", crate::NAME);
    }
}

pub fn forget(store: &Store, item: ItemKey, taste: Taste) {
    if let Err(error) = store.put_probe(&key(item, taste), Arc::from([]), crate::web::now()) {
        eprintln!(
            "{}: a chosen release cannot be forgotten: {error}",
            crate::NAME
        );
    }
}

pub fn load(store: &Store, item: ItemKey, taste: Taste) -> Option<(Found, i64)> {
    match store.probe(&key(item, taste)) {
        Ok(data) => decoded(&data?),
        Err(error) => {
            eprintln!("{}: a chosen release cannot be read: {error}", crate::NAME);
            None
        }
    }
}
