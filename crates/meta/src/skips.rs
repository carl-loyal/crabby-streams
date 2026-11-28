use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crabby_config::segments::{BATCH_SIZE, DURATION_TOLERANCE};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;
use tokio::sync::oneshot::error::TryRecvError;

use crate::Error;

pub const MOVIES_PATH: &str = "movies";
pub const SHOWS_PATH: &str = "shows";
const USAGE_PAUSE_SECONDS: i64 = 60 * 60;
const MIN_PAUSE_SECONDS: i64 = 1;
const MAX_PAUSE_SECONDS: i64 = 6 * 60 * 60;
const MILLISECONDS_PER_SECOND: f64 = 1000.0;
const USAGE_LIMIT_MARKS: [&str; 3] = ["usage limit", "rate limit", "quota"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Intro,
    Recap,
    Credits,
    Preview,
}

impl Skip {
    fn named(name: &str) -> Option<Self> {
        [
            ("intro", Self::Intro),
            ("recap", Self::Recap),
            ("credits", Self::Credits),
            ("preview", Self::Preview),
        ]
        .into_iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name.trim()))
        .map(|(_, skip)| skip)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timestamp {
    pub kind: Skip,
    pub start: Duration,
    pub end: Duration,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MovieLookup {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tvdb_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anilist_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode: Option<u16>,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ShowLookup {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tvdb_series_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb_series_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anilist_id: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Entry {
    start_ms: Option<f64>,
    end_ms: Option<f64>,
    duration_ms: Option<f64>,
    season: Option<f64>,
    episode: Option<f64>,
    segment: Option<String>,
}

fn nullable<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Entry>, D::Error> {
    Option::<Vec<Entry>>::deserialize(deserializer).map(Option::unwrap_or_default)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct MediaResponse {
    #[serde(deserialize_with = "nullable")]
    intro: Vec<Entry>,
    #[serde(deserialize_with = "nullable")]
    recap: Vec<Entry>,
    #[serde(deserialize_with = "nullable")]
    credits: Vec<Entry>,
    #[serde(deserialize_with = "nullable")]
    preview: Vec<Entry>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SeriesResponse {
    #[serde(deserialize_with = "nullable")]
    segments: Vec<Entry>,
}

pub(crate) fn usage_limit(body: &[u8]) -> bool {
    let text = body.to_ascii_lowercase();
    USAGE_LIMIT_MARKS
        .iter()
        .any(|mark| text.windows(mark.len()).any(|part| part == mark.as_bytes()))
}

fn seconds(milliseconds: f64) -> Option<Duration> {
    (milliseconds.is_finite() && milliseconds >= 0.0)
        .then(|| Duration::try_from_secs_f64(milliseconds / MILLISECONDS_PER_SECOND).ok())
        .flatten()
}

fn accepted(entry: &Entry, kind: Skip, local: Duration) -> Option<Timestamp> {
    let start = seconds(entry.start_ms?)?;
    let end = seconds(entry.end_ms?)?.min(local);
    let source = seconds(entry.duration_ms?)?;
    (start < end && source.abs_diff(local) <= DURATION_TOLERANCE).then_some(Timestamp {
        kind,
        start,
        end,
    })
}

fn same(value: Option<f64>, wanted: u16) -> bool {
    value.is_some_and(|value| value == f64::from(wanted))
}

pub fn movie_marks(response: &MediaResponse, local: Duration) -> Vec<Timestamp> {
    [
        (Skip::Intro, &response.intro),
        (Skip::Recap, &response.recap),
        (Skip::Credits, &response.credits),
        (Skip::Preview, &response.preview),
    ]
    .into_iter()
    .filter_map(|(kind, entries)| {
        entries
            .iter()
            .find_map(|entry| accepted(entry, kind, local))
    })
    .collect()
}

pub fn episode_marks(
    response: &SeriesResponse,
    season: u16,
    episode: u16,
    local: Duration,
) -> Vec<Timestamp> {
    let mut marks: Vec<Timestamp> = Vec::new();
    for entry in &response.segments {
        if !same(entry.season, season) || !same(entry.episode, episode) {
            continue;
        }
        let Some(kind) = entry.segment.as_deref().and_then(Skip::named) else {
            continue;
        };
        if marks.iter().any(|mark| mark.kind == kind) {
            continue;
        }
        if let Some(mark) = accepted(entry, kind, local) {
            marks.push(mark);
        }
    }
    marks
}

type Answer<R> = Result<Option<R>, Error>;

struct Waiting<L, R> {
    lookup: L,
    reply: oneshot::Sender<Answer<R>>,
}

fn settled<R>(result: Option<Answer<R>>) -> Answer<R> {
    result.unwrap_or_else(|| Err(Error::Transport("the batched lookup stopped".to_owned())))
}

fn refuse<L, R>(batch: Vec<Waiting<L, R>>, error: &Error) {
    for waiting in batch {
        drop(waiting.reply.send(Err(error.clone())));
    }
}

fn answers<L, R: DeserializeOwned>(
    batch: Vec<Waiting<L, R>>,
    slots: &[usize],
    unique: usize,
    sent: Result<Value, Error>,
) {
    let items = sent.and_then(|value| {
        let Value::Array(items) = value else {
            return Err(Error::Malformed("the answer is not a list"));
        };
        if items.len() != unique {
            return Err(Error::Malformed("the answer does not fit the batch"));
        }
        Ok(items)
    });
    match items {
        Ok(items) => {
            for (waiting, slot) in batch.into_iter().zip(slots) {
                let item = items
                    .get(*slot)
                    .cloned()
                    .and_then(|item| serde_json::from_value::<Option<R>>(item).ok())
                    .ok_or(Error::Malformed("an answer item is not valid"));
                drop(waiting.reply.send(item));
            }
        }
        Err(error) => refuse(batch, &error),
    }
}

pub struct Lane<L, R> {
    queue: Mutex<VecDeque<Waiting<L, R>>>,
    turn: tokio::sync::Mutex<()>,
}

impl<L, R> Default for Lane<L, R> {
    fn default() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            turn: tokio::sync::Mutex::new(()),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub struct Skips {
    pub movies: Lane<MovieLookup, MediaResponse>,
    pub shows: Lane<ShowLookup, SeriesResponse>,
    paused_until: AtomicI64,
}

impl Skips {
    pub fn paused(&self, now: i64) -> bool {
        now < self.paused_until.load(Ordering::Relaxed)
    }

    fn pause(&self, now: i64, wait: Option<Duration>) {
        let wait = wait.map_or(USAGE_PAUSE_SECONDS, |wait| {
            i64::try_from(wait.as_secs())
                .unwrap_or(i64::MAX)
                .clamp(MIN_PAUSE_SECONDS, MAX_PAUSE_SECONDS)
        });
        self.paused_until
            .fetch_max(now.saturating_add(wait), Ordering::Relaxed);
    }

    pub async fn lookup<L, R, F, Fut>(
        &self,
        lane: &Lane<L, R>,
        lookup: L,
        now: i64,
        send: F,
    ) -> Result<Option<R>, Error>
    where
        L: Serialize + PartialEq,
        R: DeserializeOwned,
        F: Fn(Value) -> Fut,
        Fut: Future<Output = Result<Value, Error>>,
    {
        let started = Instant::now();
        let current =
            || now.saturating_add(i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX));
        if self.paused(now) {
            return Err(Error::Limited(None));
        }
        let (reply, mut answer) = oneshot::channel();
        lock(&lane.queue).push_back(Waiting { lookup, reply });
        loop {
            let turn = tokio::select! {
                result = &mut answer => return settled(result.ok()),
                turn = lane.turn.lock() => turn,
            };
            match answer.try_recv() {
                Ok(result) => return result,
                Err(TryRecvError::Closed) => return settled(None),
                Err(TryRecvError::Empty) => {}
            }
            if self.paused(current()) {
                let waiting: Vec<Waiting<L, R>> = lock(&lane.queue).drain(..).collect();
                refuse(waiting, &Error::Limited(None));
                return Err(Error::Limited(None));
            }
            let batch: Vec<Waiting<L, R>> = {
                let mut queue = lock(&lane.queue);
                queue.retain(|waiting| !waiting.reply.is_closed());
                let count = queue.len().min(BATCH_SIZE);
                queue.drain(..count).collect()
            };
            let mut unique: Vec<&L> = Vec::with_capacity(batch.len());
            let slots: Vec<usize> = batch
                .iter()
                .map(|waiting| {
                    unique
                        .iter()
                        .position(|known| **known == waiting.lookup)
                        .unwrap_or_else(|| {
                            unique.push(&waiting.lookup);
                            unique.len() - 1
                        })
                })
                .collect();
            let body = unique
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<Value>, _>>()
                .map_err(|_| Error::Malformed("the lookup cannot be written"));
            let count = unique.len();
            let sent = match body {
                Ok(body) => send(Value::Array(body)).await,
                Err(error) => Err(error),
            };
            if let Err(Error::Limited(wait)) = &sent {
                self.pause(current(), *wait);
                let waiting: Vec<Waiting<L, R>> = lock(&lane.queue).drain(..).collect();
                refuse(waiting, &Error::Limited(*wait));
            }
            answers(batch, &slots, count, sent);
            drop(turn);
        }
    }
}
