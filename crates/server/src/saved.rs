use crabby_config::Language;
use crabby_meta::ItemKey;
use crabby_sources::Identity;
use crabby_store::Store;
use crabby_subtitles::SourceName;
use serde_json::{Value, json};

const FORMAT: u32 = 1;
const TEXT: &str = "text";
const SOURCE: &str = "source";
const HEARING_IMPAIRED: &str = "hearing_impaired";
const SOURCES: [SourceName; 5] = [
    SourceName::OpenSubtitles,
    SourceName::Subdl,
    SourceName::SubSource,
    SourceName::Gestdown,
    SourceName::TsukiHime,
];

pub struct Subtitle {
    pub text: String,
    pub source: SourceName,
    pub hearing_impaired: bool,
}

fn key(item: ItemKey, language: Language, identity: &Identity) -> String {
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

pub fn save(
    store: &Store,
    (item, language, identity): (ItemKey, Language, &Identity),
    subtitle: &Subtitle,
    now: i64,
) {
    let data = json!({
        TEXT: subtitle.text,
        SOURCE: subtitle.source.name(),
        HEARING_IMPAIRED: subtitle.hearing_impaired,
    });
    let saved = serde_json::to_vec(&data)
        .map_err(|error| error.to_string())
        .and_then(|data| {
            store
                .put_probe(&key(item, language, identity), data.into(), now)
                .map_err(|error| error.to_string())
        });
    if let Err(error) = saved {
        eprintln!("{}: a subtitle cannot be saved: {error}", crate::NAME);
    }
}

pub fn load(
    store: &Store,
    (item, language, identity): (ItemKey, Language, &Identity),
) -> Option<Subtitle> {
    let data = match store.probe(&key(item, language, identity)) {
        Ok(data) => data?,
        Err(error) => {
            eprintln!("{}: a saved subtitle cannot be read: {error}", crate::NAME);
            return None;
        }
    };
    let value: Value = serde_json::from_slice(&data).ok()?;
    let source = value.get(SOURCE)?.as_str()?;
    Some(Subtitle {
        text: value.get(TEXT)?.as_str()?.to_owned(),
        source: SOURCES.into_iter().find(|known| known.name() == source)?,
        hearing_impaired: value.get(HEARING_IMPAIRED)?.as_bool()?,
    })
}
