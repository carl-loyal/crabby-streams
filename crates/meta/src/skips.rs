use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use crabby_config::segments::DURATION_TOLERANCE;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::Error;

pub const MEDIA_PATH: &str = "media";
pub const TMDB_ID: &str = "tmdb_id";
pub const SEASON: &str = "season";
pub const EPISODE: &str = "episode";
pub const DURATION_MS: &str = "duration_ms";
pub const DETAILS: &str = "details";
pub const MERGE_UNKNOWN: &str = "merge_unknown";
const USAGE_LIMIT_CODE: &str = "usage_limit_exceeded";
const MEDIA_LIMIT_CODE: &str = "specific_media_usage_limit_exceeded";
const LIMIT_PAUSE: Duration = Duration::from_secs(60 * 60);
const RATE_PAUSE: Duration = Duration::from_secs(60);
const MAX_RATE_PAUSE: Duration = Duration::from_secs(5 * 60);
const MAX_USAGE_PAUSE: Duration = Duration::from_secs(24 * 60 * 60);
const OUTAGE_PAUSE: Duration = Duration::from_secs(5 * 60);
const MIN_PAUSE_SECONDS: i64 = 1;
const MILLISECONDS_PER_SECOND: f64 = 1000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Intro,
    Recap,
    Credits,
    Preview,
}

impl Skip {
    const fn opening(self) -> bool {
        matches!(self, Self::Intro | Self::Recap)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timestamp {
    pub kind: Skip,
    pub start: Duration,
    pub end: Duration,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default)]
struct Entry {
    start_ms: Option<f64>,
    end_ms: Option<f64>,
}

fn nullable<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Entry>, D::Error> {
    Option::<Vec<Entry>>::deserialize(deserializer).map(Option::unwrap_or_default)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct MediaResponse {
    group_duration_ms: Option<f64>,
    #[serde(deserialize_with = "nullable")]
    intro: Vec<Entry>,
    #[serde(deserialize_with = "nullable")]
    recap: Vec<Entry>,
    #[serde(deserialize_with = "nullable")]
    credits: Vec<Entry>,
    #[serde(deserialize_with = "nullable")]
    preview: Vec<Entry>,
}

fn seconds(milliseconds: f64) -> Option<Duration> {
    (milliseconds.is_finite() && milliseconds >= 0.0)
        .then(|| Duration::try_from_secs_f64(milliseconds / MILLISECONDS_PER_SECOND).ok())
        .flatten()
}

fn accepted(entry: &Entry, kind: Skip, local: Duration) -> Option<Timestamp> {
    let start = match entry.start_ms {
        Some(milliseconds) => seconds(milliseconds)?,
        None if kind.opening() => Duration::ZERO,
        None => return None,
    };
    let end = match entry.end_ms {
        Some(milliseconds) => seconds(milliseconds)?,
        None if !kind.opening() => local,
        None => return None,
    }
    .min(local);
    let empty = if kind.opening() {
        end.is_zero()
    } else {
        start.is_zero()
    };
    (!empty && start < end).then_some(Timestamp { kind, start, end })
}

pub fn marks(response: &MediaResponse, local: Duration) -> Vec<Timestamp> {
    let matching = response
        .group_duration_ms
        .and_then(seconds)
        .is_some_and(|source| source.abs_diff(local) <= DURATION_TOLERANCE);
    if !matching {
        return Vec::new();
    }
    [
        (Skip::Intro, &response.intro),
        (Skip::Recap, &response.recap),
        (Skip::Credits, &response.credits),
        (Skip::Preview, &response.preview),
    ]
    .into_iter()
    .flat_map(|(kind, entries)| {
        entries
            .iter()
            .filter_map(move |entry| accepted(entry, kind, local))
    })
    .collect()
}

pub struct LimitHeaders {
    pub usage_reset: Option<Duration>,
    pub rate_reset: Option<Duration>,
    pub retry_after: Option<Duration>,
}

pub fn limited(body: &[u8], headers: &LimitHeaders) -> Error {
    let code = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| value["code"].as_str().map(str::to_owned));
    match code.as_deref() {
        Some(MEDIA_LIMIT_CODE) => {
            Error::Transport("TheIntroDB limits the lookups of this item".to_owned())
        }
        Some(USAGE_LIMIT_CODE) => Error::Limited(Some(
            headers
                .usage_reset
                .or(headers.retry_after)
                .unwrap_or(LIMIT_PAUSE)
                .min(MAX_USAGE_PAUSE),
        )),
        _ => Error::Limited(Some(
            headers
                .rate_reset
                .or(headers.retry_after)
                .unwrap_or(RATE_PAUSE)
                .min(MAX_RATE_PAUSE),
        )),
    }
}

pub fn pause_after(error: &Error) -> Option<Duration> {
    match error {
        Error::Limited(wait) => Some(wait.unwrap_or(LIMIT_PAUSE)),
        Error::Unavailable(_) | Error::Unreachable(_) => Some(OUTAGE_PAUSE),
        _ => None,
    }
}

#[derive(Default)]
pub struct Pause {
    until: AtomicI64,
}

impl Pause {
    pub fn active(&self, now: i64) -> bool {
        now < self.until.load(Ordering::Relaxed)
    }

    pub fn start(&self, now: i64, wait: Duration) {
        let longest = i64::try_from(MAX_USAGE_PAUSE.as_secs()).unwrap_or(i64::MAX);
        let wait = i64::try_from(wait.as_secs())
            .unwrap_or(i64::MAX)
            .clamp(MIN_PAUSE_SECONDS, longest);
        self.until
            .fetch_max(now.saturating_add(wait), Ordering::Relaxed);
    }
}
