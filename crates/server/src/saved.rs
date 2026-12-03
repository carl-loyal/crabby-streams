use std::sync::Arc;

use axum::body::Bytes;
use crabby_config::Language;
use crabby_meta::ItemKey;
use crabby_sources::Identity;
use crabby_store::Store;
use crabby_subtitles::SourceName;
use serde_json::{Value, json};

const FORMAT: u32 = 2;
const TEXT: &str = "text";
const SOURCE: &str = "source";
const HEARING_IMPAIRED: &str = "hearing_impaired";
const WEAK: &str = "weak";
const SAVED: &str = "saved";
const MISSING: &str = "missing";

pub enum Saved {
    Subtitle(Subtitle),
    Missing,
}

pub struct Subtitle {
    pub text: Bytes,
    pub source: SourceName,
    pub hearing_impaired: bool,
    pub weak: bool,
}

type Key<'a> = (ItemKey, Language, &'a Identity);

fn key((item, language, identity): Key<'_>) -> String {
    let identity = match identity {
        Identity::Torrent(hash) => hash.hex(),
        Identity::Nzb(identity) => identity.clone(),
    };
    crate::ids::media(&[
        "subtitle",
        &FORMAT.to_string(),
        &crate::items::id(item),
        language.code(),
        &identity,
    ])
}

fn put(store: &Store, saved: Key<'_>, data: Arc<[u8]>, now: i64) {
    if let Err(error) = store.put_probe(&key(saved), data, now) {
        eprintln!("{}: a subtitle cannot be saved: {error}", crate::NAME);
    }
}

pub fn save(store: &Store, saved: Key<'_>, subtitle: &Subtitle, now: i64) {
    let Ok(text) = std::str::from_utf8(&subtitle.text) else {
        return;
    };
    let data = json!({
        TEXT: text,
        SOURCE: subtitle.source.name(),
        HEARING_IMPAIRED: subtitle.hearing_impaired,
        WEAK: subtitle.weak,
        SAVED: now,
    });
    if let Ok(data) = serde_json::to_vec(&data) {
        put(store, saved, data.into(), now);
    }
}

pub fn forget(store: &Store, saved: Key<'_>) {
    put(store, saved, Arc::from([]), crate::web::now());
}

pub fn save_missing(store: &Store, saved: Key<'_>, now: i64) {
    if let Ok(data) = serde_json::to_vec(&json!({ MISSING: true, SAVED: now })) {
        put(store, saved, data.into(), now);
    }
}

pub fn load(store: &Store, saved: Key<'_>, weak_lifetime: i64, now: i64) -> Option<Saved> {
    let data = match store.probe(&key(saved)) {
        Ok(data) => data?,
        Err(error) => {
            eprintln!("{}: a saved subtitle cannot be read: {error}", crate::NAME);
            return None;
        }
    };
    let value: Value = serde_json::from_slice(&data).ok()?;
    let at = value.get(SAVED)?.as_i64()?;
    let expired = now.saturating_sub(at) >= weak_lifetime;
    if value.get(MISSING).and_then(Value::as_bool) == Some(true) {
        return (!expired).then_some(Saved::Missing);
    }
    let weak = value.get(WEAK)?.as_bool()?;
    if weak && expired {
        return None;
    }
    let source = value.get(SOURCE)?.as_str()?;
    Some(Saved::Subtitle(Subtitle {
        text: Bytes::from(value.get(TEXT)?.as_str()?.to_owned()),
        source: SourceName::ALL
            .into_iter()
            .find(|known| known.name() == source)?,
        hearing_impaired: value.get(HEARING_IMPAIRED)?.as_bool()?,
        weak,
    }))
}
