use serde_json::Value;

use crate::Error;
use crate::http::{Call, Http, Route};
use crate::model::{Found, Identity, InfoHash, Query, Wanted};

const MAX_STREAMS_BYTES: u64 = 4 * 1024 * 1024;
const HTTP_OK: u16 = 200;
const SEEDERS_MARK: char = '\u{1F464}';
const SIZE_MARK: char = '\u{1F4BE}';
const KILO: f64 = 1024.0;
const UNITS: [(&str, i32); 4] = [("TB", 4), ("GB", 3), ("MB", 2), ("KB", 1)];

pub fn url(base: &str, query: &Query) -> Option<String> {
    let imdb = query
        .imdb
        .as_deref()
        .filter(|imdb| imdb.starts_with("tt"))?;
    let base = base.trim_end_matches('/');
    Some(match query.wanted {
        Wanted::Movie => format!("{base}/stream/movie/{imdb}.json"),
        Wanted::Episode {
            season, episode, ..
        } => {
            format!("{base}/stream/series/{imdb}:{season}:{episode}.json")
        }
    })
}

fn after_mark(text: &str, mark: char) -> Option<&str> {
    let start = text.find(mark)? + mark.len_utf8();
    Some(text[start..].trim_start())
}

fn seeders(text: &str) -> Option<u32> {
    let rest = after_mark(text, SEEDERS_MARK)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn size(text: &str) -> Option<u64> {
    let rest = after_mark(text, SIZE_MARK)?;
    let number: String = rest
        .chars()
        .take_while(|letter| letter.is_ascii_digit() || *letter == '.' || *letter == ',')
        .collect();
    let value: f64 = number.replace(',', ".").parse().ok()?;
    let unit = rest[number.len()..].trim_start().to_ascii_uppercase();
    let (_, power) = UNITS.iter().find(|(name, _)| unit.starts_with(name))?;
    let bytes = value * KILO.powi(*power);
    (bytes.is_finite() && bytes >= 0.0).then_some(bytes as u64)
}

fn stream(value: &Value, origin: &'static str) -> Option<Found> {
    let hash = InfoHash::parse(value.get("infoHash")?.as_str()?)?;
    let text = value
        .get("title")
        .or_else(|| value.get("description"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let hints = value.get("behaviorHints");
    let filename = hints
        .and_then(|hints| hints.get("filename"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let title = text
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .or_else(|| filename.clone())?;
    let file_size = hints
        .and_then(|hints| hints.get("videoSize"))
        .and_then(Value::as_u64);
    Some(Found {
        title,
        identity: Identity::Torrent(hash),
        size: size(text).or(file_size).unwrap_or(0),
        seeders: seeders(text),
        peers: None,
        age_hours: None,
        file_index: value
            .get("fileIdx")
            .and_then(Value::as_u64)
            .and_then(|index| u32::try_from(index).ok()),
        filename,
        nzb: None,
        origins: vec![origin],
        cached: false,
        preparing: false,
        immediate: false,
        format_score: 0,
    })
}

pub fn parse(body: &[u8], origin: &'static str) -> Result<Vec<Found>, Error> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| Error::Malformed("the addon answer is not JSON"))?;
    let streams = value
        .get("streams")
        .and_then(Value::as_array)
        .ok_or(Error::Malformed("the addon answer has no streams"))?;
    Ok(streams
        .iter()
        .filter_map(|value| stream(value, origin))
        .collect())
}

pub async fn search<H: Http>(
    http: &H,
    base: &str,
    origin: &'static str,
    query: &Query,
) -> Result<Vec<Found>, Error> {
    let Some(url) = url(base, query) else {
        return Ok(Vec::new());
    };
    let reply = http
        .send(Call::get(Route::Public, url, MAX_STREAMS_BYTES))
        .await?;
    if reply.status != HTTP_OK {
        return Err(Error::Status(reply.status));
    }
    parse(&reply.body, origin)
}
