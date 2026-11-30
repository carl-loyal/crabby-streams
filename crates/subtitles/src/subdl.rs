use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crabby_config::credentials::Secret;
use crabby_config::{Language, SubtitleSource};
use crabby_egress::{
    Credentialed, Method, Placement, Request, Response, StatusCode, SubtitleHeaders, retry_after,
};
use crabby_regex::Regex;
use serde_json::{Map, Value};

use crate::Error;
use crate::decode::{LONGEST_TEXT_BYTES, Subtitle};
use crate::guess::Release;
use crate::limits::Limits;
use crate::matches::{Match, Matches};
use crate::service::{BoxFuture, Candidate, Provider, Query, SourceName, read_download};
use crate::video::{Kind, Video};

const KEY_PARAMETER: &str = "api_key";
const DOWNLOAD_BASE: &str = "https://dl.subdl.com/";
const DOWNLOAD_ORIGIN: &str = "https://dl.subdl.com";
const ABSOLUTE_SCHEMES: [&str; 2] = ["https://", "http://"];
const SWITCHED_ON: &str = "1";
const UNPACK: &str = "unpack";
const IMDB_ID: &str = "imdb_id";
const FILM_NAME: &str = "film_name";
const KIND: &str = "type";
const TV: &str = "tv";
const MOVIE: &str = "movie";
const SUBTITLES_PER_PAGE: usize = 30;
const FIRST_PAGE: u64 = 1;
const MOST_PAGES: u64 = 2;
const LONGEST_ANSWER_BYTES: u64 = 4 * 1024 * 1024;
const MOST_ATTEMPTS: usize = 6;
const MOST_BUSY_RETRIES: usize = 5;
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(15);
const BUSY_WAIT: Duration = Duration::from_secs(5);
const LONGEST_RETRY_WAIT: Duration = Duration::from_secs(60);
const PROVIDER_ERROR_PAUSE: Duration = Duration::from_secs(3600);
const THROTTLED_PAUSE: Duration = Duration::from_secs(15 * 60);
const UNAVAILABLE_PAUSE: Duration = Duration::from_secs(20 * 60);
const AUTHENTICATION_PAUSE: Duration = Duration::from_secs(12 * 3600);
const QUOTA_RESET_MARGIN: Duration = Duration::from_secs(15 * 60);
const DAY_SECONDS: u64 = 86_400;
const DAILY_LIMIT_ERRORS: [&str; 2] = ["daily_limit", "api_download_limit_exceeded"];
const RATE_LIMIT_ERROR: &str = "rate_limit";
const BUSY_ERROR: &str = "service_busy";
const NAMED_AND_CLAIMED: u8 = 0;
const NAMED_ONLY: u8 = 1;
const CLAIMED_ONLY: u8 = 2;
const AUTHENTICATION_WORDS: [&str; 3] = ["key", "auth", "forbidden"];
const UNSAFE_TITLE_LETTERS: [char; 14] = [
    '<', '>', '{', '}', '[', ']', '\'', '"', '`', '\u{b4}', '\u{2019}', ';', '\\', '/',
];
const FANCY_SDH: &str = "\u{1d4e2}\u{1d4d3}\u{1d4d7}";
const WORD_START: &str = "(?<![a-z0-9])";
const WORD_END: &str = "(?![a-z0-9])";
const GAP: &str = r"[\s._-]?";

static HEARING_IMPAIRED: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(&format!(
        "(?i){WORD_START}(hi|sdh|cc){WORD_END}|_hi_|{FANCY_SDH}\
         |hearing{GAP}impaired|closed{GAP}caption"
    ))
    .ok()
});
static NOT_HEARING_IMPAIRED: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(&format!(
        "(?i){WORD_START}(non{GAP}(hi|sdh)|(hi|sdh){GAP}remove[d]?|remove[d]?{GAP}(hi|sdh)){WORD_END}"
    ))
    .ok()
});
static FORCED: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(&format!(
        "(?i){WORD_START}(forced|foreign{GAP}parts?){WORD_END}"
    ))
    .ok()
});

type Parameters = Vec<(&'static str, String)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Policy {
    enabled: bool,
    season_fallback: bool,
    title_fallback: bool,
    unpack: bool,
    most_pages: u64,
}

const DEFAULT_POLICY: Policy = Policy {
    enabled: true,
    season_fallback: true,
    title_fallback: true,
    unpack: true,
    most_pages: MOST_PAGES,
};

impl Policy {
    fn applied(mut self, answer: &Value) -> Self {
        let Some(policy) = answer.get("bazarr_policy").and_then(Value::as_object) else {
            return self;
        };
        let flag = |name: &str, current: bool| {
            policy.get(name).and_then(Value::as_bool).unwrap_or(current)
        };
        self.enabled = flag("enabled", self.enabled);
        self.season_fallback = flag("season_fallback_enabled", self.season_fallback);
        self.title_fallback = flag("title_fallback_enabled", self.title_fallback);
        self.unpack = flag("unpack_enabled", self.unpack);
        if let Some(pages) = policy.get("max_pages").and_then(Value::as_i64) {
            self.most_pages = u64::try_from(pages)
                .unwrap_or(FIRST_PAGE)
                .clamp(FIRST_PAGE, MOST_PAGES);
        }
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Identity {
    by_id: bool,
    by_title: bool,
}

#[derive(Debug)]
enum Failure {
    Rejected(StatusCode),
    Source(Error),
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Rejected(status) => Self::Status(status),
            Failure::Source(error) => error,
        }
    }
}

#[derive(Debug)]
enum Next {
    Retry,
    RetryBusy,
    Fail(Failure),
}

#[derive(Default)]
struct Gathered {
    items: Vec<Value>,
    seen: HashSet<String>,
    succeeded: bool,
    failure: Option<Error>,
}

pub struct Subdl {
    client: Credentialed,
    base: &'static str,
    limits: Limits,
    policy: Mutex<Policy>,
}

fn is_falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(flag) => !flag,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(list) => list.is_empty(),
        Value::Object(map) => map.is_empty(),
    }
}

fn is_set(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !is_falsy(value))
}

fn number(value: Option<&Value>) -> Option<u32> {
    let value = value?;
    value
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

fn positive(value: Option<&Value>) -> Option<u32> {
    number(value).filter(|number| *number > 0)
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(value) if !is_falsy(value) => value.to_string(),
        _ => String::new(),
    }
}

fn first_text(first: Option<&Value>, second: Option<&Value>) -> String {
    let found = text(first);
    if found.is_empty() {
        text(second)
    } else {
        found
    }
}

fn found(pattern: &LazyLock<Option<Regex>>, text: &str) -> bool {
    pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text).unwrap_or(false))
}

fn item_texts(item: &Value) -> Vec<&str> {
    let mut texts = vec![
        item.get("comment")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        item.get("name").and_then(Value::as_str).unwrap_or_default(),
    ];
    texts.extend(releases_of(item));
    texts
}

fn releases_of(item: &Value) -> impl Iterator<Item = &str> {
    item.get("releases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn is_hearing_impaired(item: &Value) -> bool {
    let texts = item_texts(item);
    if texts.iter().any(|text| found(&NOT_HEARING_IMPAIRED, text)) {
        return false;
    }
    is_set(item.get("hi")) || texts.iter().any(|text| found(&HEARING_IMPAIRED, text))
}

fn is_forced(item: &Value) -> bool {
    item_texts(item).iter().any(|text| found(&FORCED, text))
}

fn sanitize_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|letter| {
            if UNSAFE_TITLE_LETTERS.contains(&letter) {
                ' '
            } else {
                letter
            }
        })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn language_of(code: &str) -> Option<Language> {
    Language::ALL
        .iter()
        .find(|known| known.code().eq_ignore_ascii_case(code))
        .copied()
}

fn base_parameters(video: &Video, language: Language) -> (Parameters, Identity) {
    let (imdb, title) = match video.kind {
        Kind::Episode => (video.ids.series_imdb.as_deref(), video.series.as_str()),
        Kind::Movie => (video.ids.imdb.as_deref(), video.title.as_str()),
    };
    let imdb = imdb.filter(|imdb| !imdb.is_empty());
    let mut parameters = vec![
        ("bazarr", SWITCHED_ON.to_owned()),
        ("comment", SWITCHED_ON.to_owned()),
        ("languages", language.code().to_ascii_uppercase()),
        ("releases", SWITCHED_ON.to_owned()),
        (UNPACK, SWITCHED_ON.to_owned()),
    ];
    let mut identity = Identity {
        by_id: false,
        by_title: false,
    };
    if let Some(imdb) = imdb {
        parameters.push((IMDB_ID, imdb.to_owned()));
        identity.by_id = true;
    } else {
        let title = sanitize_title(title);
        if !title.is_empty() {
            parameters.push((FILM_NAME, title));
            identity.by_title = true;
        }
    }
    (parameters, identity)
}

fn with(base: &Parameters, extra: &[(&'static str, Option<String>)]) -> Parameters {
    base.iter()
        .cloned()
        .chain(
            extra
                .iter()
                .filter_map(|(name, value)| Some((*name, value.clone()?))),
        )
        .collect()
}

fn request_pairs(parameters: &Parameters, policy: Policy, page: u64) -> Parameters {
    let mut pairs: Parameters = parameters
        .iter()
        .filter(|(name, _)| policy.unpack || *name != UNPACK)
        .cloned()
        .collect();
    pairs.push((KEY_PARAMETER, String::new()));
    pairs.push(("subs_per_page", SUBTITLES_PER_PAGE.to_string()));
    if page > FIRST_PAGE {
        pairs.push(("page", page.to_string()));
    }
    pairs
}

fn is_error_answer(answer: &Value) -> bool {
    let Some(map) = answer.as_object() else {
        return true;
    };
    ["success", "status"]
        .iter()
        .any(|name| map.get(*name).is_some_and(is_falsy))
}

fn until_reset(now: SystemTime) -> Duration {
    let into_day = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() % DAY_SECONDS);
    Duration::from_secs(DAY_SECONDS - into_day) + QUOTA_RESET_MARGIN
}

fn retry_wait(header: Option<Duration>, default: Duration) -> Duration {
    header.unwrap_or(default).min(LONGEST_RETRY_WAIT)
}

fn verdict(
    status: StatusCode,
    answer: &Value,
    header: Option<Duration>,
    attempts: usize,
    busy: usize,
    now: SystemTime,
) -> (Option<Duration>, Next) {
    let fail = |status| Next::Fail(Failure::Source(Error::Status(status)));
    match status {
        StatusCode::PAYMENT_REQUIRED => (Some(PROVIDER_ERROR_PAUSE), fail(status)),
        StatusCode::FORBIDDEN => {
            let reason = first_text(answer.get("error"), answer.get("message")).to_lowercase();
            let refused_key = answer.as_object().is_some_and(|map| !map.is_empty())
                && AUTHENTICATION_WORDS
                    .iter()
                    .any(|word| reason.contains(word));
            let pause = if refused_key {
                AUTHENTICATION_PAUSE
            } else {
                THROTTLED_PAUSE
            };
            (Some(pause), fail(status))
        }
        StatusCode::NOT_FOUND => (None, Next::Fail(Failure::Rejected(status))),
        StatusCode::TOO_MANY_REQUESTS => match answer.get("error").and_then(Value::as_str) {
            Some(error) if DAILY_LIMIT_ERRORS.contains(&error) => {
                let reset = until_reset(now);
                (
                    Some(reset),
                    Next::Fail(Failure::Source(Error::Paused(reset))),
                )
            }
            Some(RATE_LIMIT_ERROR) if attempts < MOST_ATTEMPTS => {
                (Some(retry_wait(header, RATE_LIMIT_WAIT)), Next::Retry)
            }
            Some(BUSY_ERROR) if busy < MOST_BUSY_RETRIES && attempts < MOST_ATTEMPTS => {
                (Some(retry_wait(header, BUSY_WAIT)), Next::RetryBusy)
            }
            Some(BUSY_ERROR) => (Some(PROVIDER_ERROR_PAUSE), fail(status)),
            _ => (Some(THROTTLED_PAUSE), fail(status)),
        },
        status if status.is_client_error() || status.is_redirection() => {
            (None, Next::Fail(Failure::Rejected(status)))
        }
        status => (Some(UNAVAILABLE_PAUSE), fail(status)),
    }
}

async fn read_answer(response: Response) -> Value {
    let Ok(bytes) = response.bytes_limited(LONGEST_ANSWER_BYTES).await else {
        return Value::Object(Map::new());
    };
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(map)) => Value::Object(map),
        _ => Value::Object(Map::new()),
    }
}

fn subtitles_of(answer: Value) -> Vec<Value> {
    match answer {
        Value::Object(mut map) => match map.remove("subtitles") {
            Some(Value::Array(list)) => list,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn download_url(link: &str) -> String {
    if ABSOLUTE_SCHEMES
        .iter()
        .any(|scheme| link.to_ascii_lowercase().starts_with(scheme))
    {
        link.to_owned()
    } else if link.starts_with('/') {
        format!("{DOWNLOAD_ORIGIN}{link}")
    } else {
        format!("{DOWNLOAD_BASE}{link}")
    }
}

fn single_episode(name: &str) -> Option<u32> {
    match Release::guess(name, Kind::Episode).episodes.as_slice() {
        [only] => Some(*only),
        _ => None,
    }
}

fn release_range(item: &Value) -> Option<(u32, u32)> {
    releases_of(item).find_map(|name| {
        match Release::guess(name, Kind::Episode).episodes.as_slice() {
            [first, .., last] => Some((*first, *last)),
            _ => None,
        }
    })
}

fn wanted_episodes(video: &Video) -> Vec<u32> {
    video
        .episode
        .into_iter()
        .chain(video.absolute_episode.filter(|absolute| *absolute > 0))
        .collect()
}

fn unpack_entry<'a>(
    item: &'a Value,
    video: &Video,
    prefer_hearing_impaired: bool,
) -> Option<&'a Value> {
    let wanted = wanted_episodes(video);
    let is_wanted = |episode: Option<u32>| episode.is_some_and(|episode| wanted.contains(&episode));
    item.get("unpack_files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, entry)| {
            let claimed = is_wanted(number(entry.get("episode")));
            let named = entry
                .get("name")
                .and_then(Value::as_str)
                .and_then(single_episode);
            let rank = if is_wanted(named) {
                if claimed {
                    NAMED_AND_CLAIMED
                } else {
                    NAMED_ONLY
                }
            } else if claimed && named.is_none() {
                CLAIMED_ONLY
            } else {
                return None;
            };
            let mismatch = usize::from(is_set(entry.get("hi")) != prefer_hearing_impaired);
            Some(((rank, mismatch, index), entry))
        })
        .min_by_key(|(order, _)| *order)
        .map(|(_, entry)| entry)
}

struct Placed {
    link: String,
    season: Option<u32>,
    episode: Option<u32>,
    pack: bool,
}

fn place(item: &Value, video: &Video, hearing_impaired: bool) -> Option<Placed> {
    let mut placed = Placed {
        link: item.get("url").and_then(Value::as_str)?.to_owned(),
        season: number(item.get("season")),
        episode: number(item.get("episode")),
        pack: false,
    };
    if video.kind != Kind::Episode {
        return Some(placed);
    }
    let mut from = positive(item.get("episode_from"));
    let mut end = positive(item.get("episode_end"));
    let full_season = is_set(item.get("full_season"));
    if from.is_none()
        && end.is_none()
        && !full_season
        && let Some((first, last)) = release_range(item).filter(|(first, last)| first != last)
    {
        from = Some(first);
        end = Some(last);
    }
    let range = from.zip(end).filter(|(first, last)| first != last);
    if let Some((first, last)) = range {
        let inside =
            |episode: Option<u32>| episode.is_some_and(|episode| (first..=last).contains(&episode));
        let absolute = video.absolute_episode.filter(|absolute| *absolute > 0);
        if !inside(video.episode) && !inside(absolute) {
            return None;
        }
    }
    if range.is_none() && !full_season {
        return Some(placed);
    }
    placed.pack = true;
    let Some(entry) = unpack_entry(item, video, hearing_impaired) else {
        return Some(placed);
    };
    let Some(link) = entry.get("url").and_then(Value::as_str) else {
        return Some(placed);
    };
    let wanted = wanted_episodes(video);
    let named = entry
        .get("name")
        .and_then(Value::as_str)
        .and_then(single_episode);
    let claimed = positive(entry.get("episode"));
    link.clone_into(&mut placed.link);
    placed.season = positive(entry.get("season")).or(placed.season);
    if let Some(episode) = [named, claimed]
        .into_iter()
        .flatten()
        .find(|episode| wanted.contains(episode))
    {
        placed.episode = Some(episode);
    }
    placed.pack = false;
    Some(placed)
}

fn matches(video: &Video, identity: Identity, placed: &Placed) -> Matches {
    let mut matches = Matches::EMPTY;
    match video.kind {
        Kind::Episode => {
            if identity.by_id && video.ids.series_imdb.is_some() {
                matches.insert(Match::Series);
                matches.insert(Match::SeriesImdbId);
                if video.year.is_some() {
                    matches.insert(Match::Year);
                }
            } else if identity.by_title {
                matches.insert(Match::Series);
            }
            let absolute = video.absolute_episode.filter(|absolute| *absolute > 0);
            let mut by_absolute = false;
            if video.episode == placed.episode {
                matches.insert(Match::Episode);
            } else if absolute.is_some() && absolute == placed.episode {
                matches.insert(Match::Episode);
                by_absolute = true;
            } else if placed.pack {
                matches.insert(Match::Episode);
            }
            if video.season == placed.season || (placed.pack && absolute.is_some()) || by_absolute {
                matches.insert(Match::Season);
            }
        }
        Kind::Movie => {
            if identity.by_id {
                if video.ids.imdb.is_some() {
                    matches.insert(Match::ImdbId);
                }
                matches.insert(Match::Title);
                if video.year.is_some() {
                    matches.insert(Match::Year);
                }
            } else if identity.by_title {
                matches.insert(Match::Title);
            }
        }
    }
    matches
}

fn candidates(
    video: &Video,
    language: Language,
    items: &[Value],
    identity: Identity,
) -> Vec<Candidate> {
    items
        .iter()
        .filter_map(|item| {
            if is_set(item.get("ai_translated")) {
                return None;
            }
            let found = language_of(item.get("language").and_then(Value::as_str)?)?;
            if found != language {
                return None;
            }
            let hearing_impaired = is_hearing_impaired(item);
            let placed = place(item, video, hearing_impaired)?;
            Some(Candidate {
                source: SourceName::Subdl,
                matches: matches(video, identity, &placed),
                id: placed.link,
                language: found,
                hearing_impaired,
                forced: is_forced(item),
                releases: releases_of(item).map(str::to_owned).collect(),
                hash_verifiable: false,
            })
        })
        .collect()
}

impl Subdl {
    pub fn new(settings: &SubtitleSource, api_key: Secret) -> Result<Self, Error> {
        let client = Credentialed::subtitles(
            &[settings.url, DOWNLOAD_BASE],
            api_key,
            Placement::Query(KEY_PARAMETER),
            SubtitleHeaders::Replaced,
        )?;
        Ok(Self {
            client,
            base: settings.url,
            limits: Limits::new(settings.limits),
            policy: Mutex::new(DEFAULT_POLICY),
        })
    }

    fn policy(&self) -> Policy {
        *self.policy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn apply_policy(&self, answer: &Value) {
        let mut policy = self.policy.lock().unwrap_or_else(PoisonError::into_inner);
        *policy = policy.applied(answer);
    }

    async fn send<'a>(
        &self,
        counted: bool,
        request: impl Fn() -> Result<Request<'a>, crabby_egress::Error>,
    ) -> Result<Response, Failure> {
        let mut attempts = 0;
        let mut busy = 0;
        loop {
            let sent = if counted && attempts == 0 {
                self.limits.download_once(&request).await
            } else {
                self.limits.request_once(&request).await
            };
            let response = sent.map_err(Failure::Source)?;
            let status = response.status();
            if status == StatusCode::OK {
                return Ok(response);
            }
            let header = retry_after(response.headers(), SystemTime::now());
            let answer = read_answer(response).await;
            let (pause, next) = verdict(status, &answer, header, attempts, busy, SystemTime::now());
            if let Some(pause) = pause {
                self.limits.pause(pause);
                if matches!(next, Next::Retry | Next::RetryBusy)
                    && pause >= crabby_config::subtitles::SEARCH_DEADLINE
                {
                    return Err(Failure::Rejected(status));
                }
            }
            match next {
                Next::Retry => attempts += 1,
                Next::RetryBusy => {
                    attempts += 1;
                    busy += 1;
                }
                Next::Fail(failure) => return Err(failure),
            }
        }
    }

    async fn pages(
        &self,
        parameters: &Parameters,
        paginate: bool,
    ) -> Result<Result<Vec<Value>, Error>, Error> {
        let url = format!("{}/subtitles", self.base);
        let mut items = Vec::new();
        let mut page = FIRST_PAGE;
        loop {
            let pairs = request_pairs(parameters, self.policy(), page);
            let sent = self
                .send(false, || {
                    Ok(pairs.iter().fold(
                        self.client.request(Method::GET, &url)?,
                        |request, (name, value)| request.query(name, value),
                    ))
                })
                .await;
            let answer = match sent {
                Ok(response) => read_answer(response).await,
                Err(Failure::Rejected(StatusCode::NOT_FOUND)) => {
                    self.limits.pause(UNAVAILABLE_PAUSE);
                    return Err(Error::Status(StatusCode::NOT_FOUND));
                }
                Err(Failure::Rejected(status)) if page == FIRST_PAGE => {
                    return Ok(Err(Error::Status(status)));
                }
                Err(Failure::Source(Error::Egress(error))) if page == FIRST_PAGE => {
                    return Ok(Err(Error::Egress(error)));
                }
                Err(Failure::Rejected(_) | Failure::Source(Error::Egress(_))) => break,
                Err(Failure::Source(error)) => return Err(error),
            };
            if page == FIRST_PAGE {
                self.apply_policy(&answer);
            }
            if is_error_answer(&answer) {
                break;
            }
            let total = positive(answer.get("totalPages")).map_or(FIRST_PAGE, u64::from);
            let batch = subtitles_of(answer);
            let full = batch.len() >= SUBTITLES_PER_PAGE;
            items.extend(batch);
            let most = if paginate {
                self.policy().most_pages
            } else {
                FIRST_PAGE
            };
            if page >= total || !full || page >= most {
                break;
            }
            page += 1;
        }
        Ok(Ok(items))
    }

    async fn gather(
        &self,
        gathered: &mut Gathered,
        parameters: &Parameters,
        paginate: bool,
    ) -> Result<usize, Error> {
        let items = match self.pages(parameters, paginate).await? {
            Ok(items) => items,
            Err(error) => {
                gathered.failure.get_or_insert(error);
                return Ok(0);
            }
        };
        gathered.succeeded = true;
        let before = gathered.items.len();
        for item in items {
            let key = first_text(item.get("subtitlePage"), item.get("name"));
            if gathered.seen.insert(key) {
                gathered.items.push(item);
            }
        }
        Ok(gathered.items.len() - before)
    }

    async fn find(&self, query: &Query<'_>) -> Result<Vec<Candidate>, Error> {
        let video = query.video;
        let (base, mut identity) = base_parameters(video, query.language);
        let named = identity.by_id || identity.by_title;
        if !named && (video.kind == Kind::Episode || video.ids.tmdb.is_none()) {
            return Ok(Vec::new());
        }
        let mut gathered = Gathered::default();
        let season = video.season.map(|season| season.to_string());
        let tv = Some(TV.to_owned());
        match video.kind {
            Kind::Episode => {
                let episode = with(
                    &base,
                    &[
                        (KIND, tv.clone()),
                        (
                            "episode_number",
                            video.episode.map(|episode| episode.to_string()),
                        ),
                        ("season_number", season.clone()),
                    ],
                );
                self.gather(&mut gathered, &episode, true).await?;
                if !self.policy().enabled {
                    return Ok(Vec::new());
                }
                if let Some(absolute) = video
                    .absolute_episode
                    .filter(|absolute| *absolute > 0 && Some(*absolute) != video.episode)
                {
                    let parameters = with(
                        &base,
                        &[
                            (KIND, tv.clone()),
                            ("episode_number", Some(absolute.to_string())),
                        ],
                    );
                    self.gather(&mut gathered, &parameters, false).await?;
                }
                if self.policy().season_fallback {
                    let parameters = with(&base, &[(KIND, tv.clone()), ("season_number", season)]);
                    self.gather(&mut gathered, &parameters, false).await?;
                }
                if gathered.items.is_empty() && self.policy().title_fallback {
                    self.gather(&mut gathered, &with(&base, &[(KIND, tv)]), false)
                        .await?;
                }
            }
            Kind::Movie => {
                if named {
                    let movie = with(&base, &[(KIND, Some(MOVIE.to_owned()))]);
                    self.gather(&mut gathered, &movie, true).await?;
                    if !self.policy().enabled {
                        return Ok(Vec::new());
                    }
                }
                if gathered.items.is_empty()
                    && let Some(tmdb) = video.ids.tmdb
                {
                    let unnamed: Parameters = base
                        .iter()
                        .filter(|(name, _)| *name != FILM_NAME && *name != IMDB_ID)
                        .cloned()
                        .collect();
                    let parameters = with(
                        &unnamed,
                        &[
                            (KIND, Some(MOVIE.to_owned())),
                            ("tmdb_id", Some(tmdb.to_string())),
                        ],
                    );
                    if self.gather(&mut gathered, &parameters, true).await? > 0 {
                        identity = Identity {
                            by_id: true,
                            by_title: false,
                        };
                    }
                }
            }
        }
        if !gathered.succeeded
            && let Some(error) = gathered.failure
        {
            return Err(error);
        }
        Ok(candidates(video, query.language, &gathered.items, identity))
    }

    async fn fetch(&self, candidate: &Candidate, video: &Video) -> Result<Subtitle, Error> {
        let url = download_url(&candidate.id);
        let response = self
            .send(true, || self.client.public(Method::GET, &url))
            .await?;
        let bytes = response
            .bytes_limited(u64::try_from(LONGEST_TEXT_BYTES).unwrap_or(u64::MAX))
            .await?;
        if bytes.is_empty() {
            return Err(Error::Response("the download is empty"));
        }
        read_download(&bytes, video)
    }
}

impl Provider for Subdl {
    fn name(&self) -> SourceName {
        SourceName::Subdl
    }

    fn paused_for(&self) -> Duration {
        self.limits.paused_for()
    }

    fn search<'a>(&'a self, query: &'a Query<'a>) -> BoxFuture<'a, Result<Vec<Candidate>, Error>> {
        Box::pin(self.find(query))
    }

    fn download<'a>(
        &'a self,
        candidate: &'a Candidate,
        video: &'a Video,
    ) -> BoxFuture<'a, Result<Subtitle, Error>> {
        Box::pin(self.fetch(candidate, video))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::video::Ids;

    fn episode() -> Video {
        Video {
            kind: Kind::Episode,
            series: "Sintel Stories".to_owned(),
            year: Some(2010),
            season: Some(1),
            episode: Some(2),
            ids: Ids {
                series_imdb: Some("tt0000101".to_owned()),
                ..Ids::default()
            },
            ..Video::default()
        }
    }

    fn names(pairs: &Parameters) -> Vec<&str> {
        pairs.iter().map(|(name, _)| *name).collect()
    }

    #[test]
    fn episode_parameters_keep_the_order_of_bazarr() {
        let video = episode();
        let (base, identity) = base_parameters(&video, Language::En);
        assert_eq!(
            identity,
            Identity {
                by_id: true,
                by_title: false
            }
        );
        let parameters = with(
            &base,
            &[
                (KIND, Some(TV.to_owned())),
                ("episode_number", Some("2".to_owned())),
                ("season_number", Some("1".to_owned())),
            ],
        );
        let pairs = request_pairs(&parameters, DEFAULT_POLICY, FIRST_PAGE);
        assert_eq!(
            names(&pairs),
            [
                "bazarr",
                "comment",
                "languages",
                "releases",
                "unpack",
                "imdb_id",
                "type",
                "episode_number",
                "season_number",
                "api_key",
                "subs_per_page"
            ]
        );
        assert_eq!(pairs[2].1, "EN");
        assert_eq!(pairs[5].1, "tt0000101");
        assert_eq!(pairs[10].1, "30");
    }

    #[test]
    fn a_title_search_replaces_unsafe_letters_with_spaces() {
        let mut video = episode();
        video.ids.series_imdb = None;
        video.series = "Grey's \u{2019}Anatomy\u{2019}  [Sub]".to_owned();
        let (base, identity) = base_parameters(&video, Language::De);
        assert!(identity.by_title && !identity.by_id);
        assert_eq!(
            base.last(),
            Some(&(FILM_NAME, "Grey s Anatomy Sub".to_owned()))
        );
        assert_eq!(base[2].1, "DE");
        video.series = "'[]'".to_owned();
        let (base, identity) = base_parameters(&video, Language::En);
        assert!(!identity.by_title && !identity.by_id);
        assert!(base.iter().all(|(name, _)| *name != FILM_NAME));
    }

    #[test]
    fn the_server_policy_is_bounded() {
        let policy = DEFAULT_POLICY.applied(&json!({"bazarr_policy": {
            "unpack_enabled": false, "max_pages": 9, "enabled": "no"}}));
        assert!(!policy.unpack && policy.enabled);
        assert_eq!(policy.most_pages, MOST_PAGES);
        let fewer = policy.applied(&json!({"bazarr_policy": {"max_pages": -3}}));
        assert_eq!(fewer.most_pages, FIRST_PAGE);
        let parameters = vec![(UNPACK, SWITCHED_ON.to_owned()), (KIND, TV.to_owned())];
        let pairs = request_pairs(&parameters, policy, 2);
        assert_eq!(names(&pairs), ["type", "api_key", "subs_per_page", "page"]);
    }

    #[test]
    fn the_answers_of_subdl_give_pauses_like_bazarr() {
        let now = UNIX_EPOCH + Duration::from_secs(23 * 3600);
        let too_many = StatusCode::TOO_MANY_REQUESTS;
        let quota = verdict(too_many, &json!({"error": "daily_limit"}), None, 0, 0, now);
        assert_eq!(
            quota.0,
            Some(Duration::from_secs(3600) + QUOTA_RESET_MARGIN)
        );
        assert!(matches!(
            quota.1,
            Next::Fail(Failure::Source(Error::Paused(pause)))
                if pause == Duration::from_secs(3600) + QUOTA_RESET_MARGIN
        ));
        let moved = verdict(StatusCode::FOUND, &json!({}), None, 0, 0, now);
        assert_eq!(moved.0, None);
        assert!(matches!(
            moved.1,
            Next::Fail(Failure::Rejected(StatusCode::FOUND))
        ));
        let long_wait = Some(Duration::from_secs(600));
        let limited = verdict(
            too_many,
            &json!({"error": "rate_limit"}),
            long_wait,
            0,
            0,
            now,
        );
        assert_eq!(limited.0, Some(LONGEST_RETRY_WAIT));
        assert!(matches!(limited.1, Next::Retry));
        let spent = verdict(
            too_many,
            &json!({"error": "rate_limit"}),
            None,
            MOST_ATTEMPTS,
            0,
            now,
        );
        assert_eq!(spent.0, Some(THROTTLED_PAUSE));
        let busy = verdict(
            too_many,
            &json!({"error": "service_busy"}),
            None,
            1,
            MOST_BUSY_RETRIES,
            now,
        );
        assert_eq!(busy.0, Some(PROVIDER_ERROR_PAUSE));
        let first_busy = verdict(too_many, &json!({"error": "service_busy"}), None, 0, 0, now);
        assert_eq!(first_busy.0, Some(BUSY_WAIT));
        assert!(matches!(first_busy.1, Next::RetryBusy));
        let forbidden = StatusCode::FORBIDDEN;
        let refused = verdict(
            forbidden,
            &json!({"error": "Invalid API key"}),
            None,
            0,
            0,
            now,
        );
        assert_eq!(refused.0, Some(AUTHENTICATION_PAUSE));
        let edge = verdict(forbidden, &json!({}), None, 0, 0, now);
        assert_eq!(edge.0, Some(THROTTLED_PAUSE));
        let missing = verdict(StatusCode::NOT_FOUND, &json!({}), None, 0, 0, now);
        assert!(missing.0.is_none());
        assert!(matches!(
            missing.1,
            Next::Fail(Failure::Rejected(StatusCode::NOT_FOUND))
        ));
        let rejected = verdict(StatusCode::BAD_REQUEST, &json!({}), None, 0, 0, now);
        assert!(rejected.0.is_none());
        let down = verdict(StatusCode::BAD_GATEWAY, &json!({}), None, 0, 0, now);
        assert_eq!(down.0, Some(UNAVAILABLE_PAUSE));
    }

    #[test]
    fn an_error_answer_is_recognized() {
        assert!(is_error_answer(&json!({"status": false})));
        assert!(is_error_answer(&json!({"success": 0})));
        assert!(is_error_answer(&json!([])));
        assert!(!is_error_answer(&json!({"status": true, "subtitles": []})));
        assert!(!is_error_answer(&json!({})));
    }

    #[test]
    fn download_links_are_joined_like_urljoin() {
        assert_eq!(
            download_url("/subtitle/1-2.zip"),
            "https://dl.subdl.com/subtitle/1-2.zip"
        );
        assert_eq!(
            download_url("subtitle/1-2.zip"),
            "https://dl.subdl.com/subtitle/1-2.zip"
        );
        assert_eq!(
            download_url("https://dl.subdl.com/unpack/3.srt"),
            "https://dl.subdl.com/unpack/3.srt"
        );
    }

    #[test]
    fn hearing_impaired_and_forced_markers_are_whole_words() {
        assert!(is_hearing_impaired(&json!({"comment": "Includes SDH"})));
        assert!(is_hearing_impaired(
            &json!({"releases": ["Show.Hearing.Impaired"]})
        ));
        assert!(is_hearing_impaired(
            &json!({"name": format!("x {FANCY_SDH}")})
        ));
        assert!(!is_hearing_impaired(
            &json!({"name": "Show.Hi10P-Hive-CM8"})
        ));
        assert!(!is_hearing_impaired(
            &json!({"hi": true, "comment": "HI removed"})
        ));
        assert!(is_hearing_impaired(&json!({"hi": true})));
        assert!(is_forced(&json!({"releases": ["Show.S01E02.Forced"]})));
        assert!(is_forced(&json!({"comment": "foreign parts only"})));
        assert!(!is_forced(&json!({"comment": "Enforced cut"})));
    }

    const ANSWER: &str = r#"[
        {"name": "a.zip", "language": "EN", "url": "/subtitle/1-1.zip", "season": 1,
         "episode": 2, "episode_from": 2, "episode_end": 2, "hi": false,
         "releases": ["Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP"]},
        {"name": "ai.zip", "language": "EN", "url": "/subtitle/2.zip", "ai_translated": true},
        {"name": "br.zip", "language": "BR_PT", "url": "/subtitle/3.zip"},
        {"name": "de.zip", "language": "DE", "url": "/subtitle/4.zip"},
        {"name": "pack.zip", "language": "EN", "url": "/subtitle/5.zip", "season": 1,
         "episode": 0, "episode_from": 1, "episode_end": 10,
         "unpack_files": [
            {"name": "Sintel.Stories.S01E01.srt", "episode": 1, "url": "/unpack/e1.srt"},
            {"name": "Sintel.Stories.S01E02.srt", "episode": 0, "url": "/unpack/e2.srt",
             "season": 1}]},
        {"name": "late.zip", "language": "EN", "url": "/subtitle/6.zip", "season": 1,
         "episode_from": 5, "episode_end": 10},
        {"name": "season.zip", "language": "EN", "url": "/subtitle/7.zip", "season": 1,
         "episode": 0, "episode_from": null, "episode_end": 0, "full_season": true,
         "comment": "SDH"}
    ]"#;

    #[test]
    fn the_answer_gives_candidates_with_their_matches() {
        let video = episode();
        let items: Vec<Value> = serde_json::from_str(ANSWER).expect("valid answer");
        let by_id = Identity {
            by_id: true,
            by_title: false,
        };
        let found = candidates(&video, Language::En, &items, by_id);
        let links: Vec<&str> = found
            .iter()
            .map(|candidate| candidate.id.as_str())
            .collect();
        assert_eq!(
            links,
            ["/subtitle/1-1.zip", "/unpack/e2.srt", "/subtitle/7.zip"]
        );
        let exact = Matches::of(&[
            Match::Series,
            Match::SeriesImdbId,
            Match::Year,
            Match::Season,
            Match::Episode,
        ]);
        assert!(found.iter().all(|candidate| candidate.matches == exact));
        assert!(found[2].hearing_impaired && !found[0].hearing_impaired);
        assert!(found.iter().all(|candidate| !candidate.hash_verifiable));
        let by_title = Identity {
            by_id: false,
            by_title: true,
        };
        let titled = candidates(&video, Language::En, &items[..1], by_title);
        assert_eq!(
            titled[0].matches,
            Matches::of(&[Match::Series, Match::Season, Match::Episode])
        );
    }
}
