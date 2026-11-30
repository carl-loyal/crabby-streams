use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crabby_config::credentials::Secret;
use crabby_config::subtitles::SEARCH_DEADLINE;
use crabby_config::{Language, SubtitleSource};
use crabby_egress::header::HeaderMap;
use crabby_egress::{
    Credentialed, Method, Placement, Request, Response, StatusCode, SubtitleHeaders,
};
use serde_json::Value;
use tokio::time::Instant;

use crate::Error;
use crate::decode::{LONGEST_TEXT_BYTES, Subtitle};
use crate::guess::Release;
use crate::limits::Limits;
use crate::matches::{Match, Matches};
use crate::service::{BoxFuture, Candidate, Provider, Query, SourceName, read_download};
use crate::subdl::FANCY_SDH;
use crate::values::{is_falsy, is_set, number};
use crate::video::{Kind, Video};

const KEY_PARAMETER: &str = "api_key";
const SEARCH_TYPE: &str = "searchType";
const BY_IMDB: &str = "imdb";
const BY_TEXT: &str = "text";
const SUBTITLE_LIMIT: u32 = 100;
const LONGEST_ANSWER_BYTES: u64 = 4 * 1024 * 1024;
const TRANSPORT_ATTEMPTS: usize = 3;
const TRANSPORT_WAIT: Duration = Duration::from_secs(2);
const LONGEST_INLINE_WAIT: Duration = Duration::from_secs(60);
const RETRY_PARTS_OF_LEFT: u32 = 2;
const SHORTEST_WAIT_SECONDS: f64 = 1.0;
const REFUSED_PAUSE: Duration = Duration::from_secs(10 * 60);
const AUTHENTICATION_PAUSE: Duration = Duration::from_secs(3600);
const FORBIDDEN_PAUSE: Duration = Duration::from_secs(15 * 60);
const RATE_LIMITED_PAUSE: Duration = Duration::from_secs(3600);
const FAILED_PAUSE: Duration = Duration::from_secs(10 * 60);
const TITLE_LIFETIME: Duration = Duration::from_secs(6 * 3600);
const MOST_REMEMBERED_TITLES: usize = 256;
const RESET_HEADER: &str = "x-ratelimit-reset";
const REMAINING_HEADER: &str = "x-ratelimit-remaining";
const RETRY_AFTER_FIELD: &str = "retryAfter";
const RELEASE_SEPARATOR: &str = ", ";
const INVALID_ANSWER: &str = "the answer of SubSource is not valid";
const NOT_HEARING_IMPAIRED: [&str; 8] = [
    "hi remove",
    "non hi",
    "nonhi",
    "non-hi",
    "non-sdh",
    "non sdh",
    "nonsdh",
    "sdh remove",
];
const HEARING_IMPAIRED: [&str; 11] = [
    "_hi_",
    " hi ",
    ".hi.",
    "hi ",
    " hi",
    "sdh",
    FANCY_SDH,
    "_cc_",
    " cc ",
    ".cc.",
    "closed caption",
];
const FORCED: [&str; 2] = ["forced", "foreign"];
const DATE_LENGTH: usize = 10;
const DATE_SEPARATOR: char = '-';
const TIME_SEPARATORS: [char; 3] = ['T', 't', ' '];
const CLOCK_SEPARATOR: char = ':';
const FRACTION_SEPARATOR: char = '.';
const UTC_MARKERS: [char; 2] = ['Z', 'z'];
const OFFSET_SIGNS: [char; 2] = ['+', '-'];
const NEGATIVE_SIGN: char = '-';
const NANOSECOND_DIGITS: usize = 9;
const LAST_MONTH: u32 = 12;
const LAST_DAY: u32 = 31;
const LAST_HOUR: i64 = 23;
const LAST_MINUTE: i64 = 59;
const LAST_SECOND: i64 = 59;
const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_HOUR: i64 = 3600;
const SECONDS_PER_DAY: i64 = 86_400;
const MONTHS_PER_YEAR: i64 = 12;
const MARCH_FIRST_SHIFT: i64 = 9;
const LAST_WINTER_MONTH: u32 = 2;
const MONTH_LENGTH_NUMERATOR: i64 = 153;
const MONTH_LENGTH_ROUNDING: i64 = 2;
const MONTH_LENGTH_DENOMINATOR: i64 = 5;
const YEARS_PER_ERA: i64 = 400;
const DAYS_PER_ERA: i64 = 146_097;
const DAYS_PER_YEAR: i64 = 365;
const YEARS_PER_LEAP_YEAR: i64 = 4;
const YEARS_PER_CENTURY: i64 = 100;
const DAYS_BEFORE_EPOCH: i64 = 719_468;

type Parameters = Vec<(&'static str, String)>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TitleKey {
    title: String,
    imdb: String,
    season: Option<u32>,
}

#[derive(Clone, Copy, Debug)]
struct Remembered {
    at: Instant,
    id: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Guessed {
    Missing,
    One(u32),
    Many,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Retry(Duration),
    Pause(Duration),
}

pub struct SubSource {
    client: Credentialed,
    base: &'static str,
    limits: Limits,
    titles: Mutex<HashMap<TitleKey, Remembered>>,
}

const fn language_name(language: Language) -> &'static str {
    match language {
        Language::En => "english",
        Language::De => "german",
    }
}

fn language_of(name: &str) -> Option<Language> {
    Language::ALL
        .iter()
        .copied()
        .find(|language| language_name(*language).eq_ignore_ascii_case(name))
}

fn identifier(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        .filter(|id| *id > 0)
}

fn title_parameters(by_imdb: bool, title: &str, imdb: &str, season: Option<u32>) -> Parameters {
    let mut pairs: Parameters = vec![(KEY_PARAMETER, String::new())];
    if by_imdb {
        pairs.push((SEARCH_TYPE, BY_IMDB.to_owned()));
        pairs.push((BY_IMDB, imdb.to_owned()));
    } else {
        pairs.push((SEARCH_TYPE, BY_TEXT.to_owned()));
        pairs.push(("q", title.to_lowercase()));
    }
    if let Some(season) = season.filter(|season| *season > 0) {
        pairs.push(("season", season.to_string()));
    }
    pairs
}

fn subtitle_parameters(video: &Video, language: Language, title_id: u64) -> Parameters {
    let mut pairs: Parameters = vec![
        (KEY_PARAMETER, String::new()),
        ("language", language_name(language).to_owned()),
        ("limit", SUBTITLE_LIMIT.to_string()),
        ("movieId", title_id.to_string()),
    ];
    if video.kind == Kind::Episode {
        pairs.extend(
            video
                .season
                .map(|season| ("seasonNumber", season.to_string())),
        );
        pairs.extend(
            video
                .episode
                .map(|episode| ("episodeNumber", episode.to_string())),
        );
    }
    pairs
}

fn wanted_titles(video: &Video) -> Vec<String> {
    let titles: Vec<&String> = match video.kind {
        Kind::Episode => std::iter::once(&video.series)
            .chain(&video.alternative_titles)
            .collect(),
        Kind::Movie => vec![&video.title],
    };
    titles
        .into_iter()
        .filter(|title| !title.is_empty())
        .map(|title| title.to_lowercase())
        .collect()
}

fn chosen_title(results: &[Value], wanted: &[String], year: Option<u32>) -> Option<u64> {
    let year = year.filter(|year| *year > 0);
    let chosen = results.iter().find(|result| {
        let (Some(title), Some(released)) = (result.get("title"), result.get("releaseYear")) else {
            return false;
        };
        let Some(title) = title.as_str() else {
            return false;
        };
        let mut names = vec![title.to_lowercase()];
        if let Some(alternate) = result
            .get("alternateTitle")
            .filter(|alternate| !is_falsy(alternate))
            .and_then(Value::as_str)
        {
            names.push(alternate.to_lowercase());
        }
        let matched = wanted
            .iter()
            .any(|wanted| names.iter().any(|name| name.contains(wanted.as_str())));
        matched && (year.is_none() || year == number(Some(released)))
    })?;
    identifier(chosen.get("movieId"))
}

fn guessed(values: &[u32]) -> Guessed {
    match values {
        [] | [0] => Guessed::Missing,
        [one] => Guessed::One(*one),
        _ => Guessed::Many,
    }
}

fn season_and_episode(releases: &[String]) -> (Guessed, Guessed) {
    let mut season = Guessed::Missing;
    let mut episode = Guessed::Missing;
    for release in releases {
        if season != Guessed::Missing && episode != Guessed::Missing {
            break;
        }
        let guess = Release::guess(release, Kind::Episode);
        if season == Guessed::Missing {
            season = guessed(&guess.seasons);
        }
        if episode == Guessed::Missing {
            episode = guessed(&guess.episodes);
        }
    }
    (season, episode)
}

fn pack_of(video: &Video, releases: &[String]) -> Option<bool> {
    let (season, episode) = season_and_episode(releases);
    let Guessed::One(season) = season else {
        return None;
    };
    if Some(season) != video.season {
        return None;
    }
    match episode {
        Guessed::Missing => Some(true),
        Guessed::One(episode) if Some(episode) == video.episode => Some(false),
        _ => None,
    }
}

fn releases_of(item: &Value) -> Vec<String> {
    item.get("releaseInfo")
        .and_then(Value::as_array)
        .map(|releases| {
            releases
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn commentary(item: &Value) -> Option<String> {
    item.get("commentary")
        .and_then(Value::as_str)
        .map(str::to_lowercase)
}

fn is_hearing_impaired(item: &Value) -> bool {
    if is_set(item.get("hearingImpaired")) {
        return true;
    }
    let Some(commentary) = commentary(item) else {
        return false;
    };
    if NOT_HEARING_IMPAIRED
        .iter()
        .any(|marker| commentary.contains(marker))
    {
        return false;
    }
    HEARING_IMPAIRED
        .iter()
        .any(|marker| commentary.contains(marker))
}

fn is_forced(item: &Value) -> bool {
    is_set(item.get("foreignParts"))
        || commentary(item)
            .is_some_and(|commentary| FORCED.iter().any(|marker| commentary.contains(marker)))
}

fn candidates(video: &Video, language: Language, items: &[Value]) -> Vec<Candidate> {
    items
        .iter()
        .filter_map(|item| {
            let found = language_of(item.get("language")?.as_str()?)?;
            if found != language {
                return None;
            }
            let releases = releases_of(item);
            let mut matches = Matches::EMPTY;
            match video.kind {
                Kind::Episode => {
                    let pack = pack_of(video, &releases)?;
                    matches.insert(Match::Series);
                    matches.insert(Match::SeriesImdbId);
                    if pack {
                        matches.insert(Match::Episode);
                    }
                }
                Kind::Movie => {
                    matches.insert(Match::Title);
                    matches.insert(Match::ImdbId);
                }
            }
            let id = identifier(item.get("subtitleId"))?;
            let joined = releases.join(RELEASE_SEPARATOR);
            Some(Candidate {
                source: SourceName::SubSource,
                id: id.to_string(),
                language: found,
                hearing_impaired: is_hearing_impaired(item),
                forced: is_forced(item),
                releases: Some(joined)
                    .filter(|joined| !joined.is_empty())
                    .into_iter()
                    .collect(),
                matches,
                resolutions: Vec::new(),
                hash_verifiable: false,
            })
        })
        .collect()
}

fn digits<T: std::str::FromStr>(text: &str) -> Option<T> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= LAST_WINTER_MONTH {
        year - 1
    } else {
        year
    };
    let era = year.div_euclid(YEARS_PER_ERA);
    let year_of_era = year.rem_euclid(YEARS_PER_ERA);
    let month_from_march = (i64::from(month) + MARCH_FIRST_SHIFT) % MONTHS_PER_YEAR;
    let day_of_year = (MONTH_LENGTH_NUMERATOR * month_from_march + MONTH_LENGTH_ROUNDING)
        / MONTH_LENGTH_DENOMINATOR
        + i64::from(day)
        - 1;
    let day_of_era = year_of_era * DAYS_PER_YEAR + year_of_era / YEARS_PER_LEAP_YEAR
        - year_of_era / YEARS_PER_CENTURY
        + day_of_year;
    era * DAYS_PER_ERA + day_of_era - DAYS_BEFORE_EPOCH
}

fn offset_seconds(offset: &str) -> Option<i64> {
    let sign = offset.chars().next()?;
    let (hours, minutes) = offset[sign.len_utf8()..].split_once(CLOCK_SEPARATOR)?;
    let hours: i64 = digits(hours)?;
    let minutes: i64 = digits(minutes)?;
    if hours > LAST_HOUR || minutes > LAST_MINUTE {
        return None;
    }
    let seconds = hours * SECONDS_PER_HOUR + minutes * SECONDS_PER_MINUTE;
    Some(if sign == NEGATIVE_SIGN {
        -seconds
    } else {
        seconds
    })
}

fn nanoseconds(fraction: &str) -> Option<u32> {
    if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let kept: String = fraction
        .chars()
        .chain(std::iter::repeat('0'))
        .take(NANOSECOND_DIGITS)
        .collect();
    kept.parse().ok()
}

fn parse_instant(text: &str) -> Option<SystemTime> {
    let text = text.trim();
    let (date, rest) = text.split_at_checked(DATE_LENGTH)?;
    let mut parts = date.split(DATE_SEPARATOR);
    let year: i64 = digits(parts.next()?)?;
    let month: u32 = digits(parts.next()?)?;
    let day: u32 = digits(parts.next()?)?;
    if parts.next().is_some()
        || !(1..=LAST_MONTH).contains(&month)
        || !(1..=LAST_DAY).contains(&day)
    {
        return None;
    }
    let rest = rest.strip_prefix(TIME_SEPARATORS)?;
    let (clock, offset) = if let Some(clock) = rest.strip_suffix(UTC_MARKERS) {
        (clock, 0)
    } else if let Some(at) = rest.rfind(OFFSET_SIGNS) {
        (&rest[..at], offset_seconds(&rest[at..])?)
    } else {
        (rest, 0)
    };
    let (whole, fraction) = match clock.split_once(FRACTION_SEPARATOR) {
        Some((whole, fraction)) => (whole, nanoseconds(fraction)?),
        None => (clock, 0),
    };
    let mut fields = whole.split(CLOCK_SEPARATOR);
    let hour: i64 = digits(fields.next()?)?;
    let minute: i64 = digits(fields.next()?)?;
    let second: i64 = match fields.next() {
        Some(second) => digits(second)?,
        None => 0,
    };
    if fields.next().is_some() || hour > LAST_HOUR || minute > LAST_MINUTE || second > LAST_SECOND {
        return None;
    }
    let seconds = days_from_civil(year, month, day) * SECONDS_PER_DAY
        + hour * SECONDS_PER_HOUR
        + minute * SECONDS_PER_MINUTE
        + second
        - offset;
    let seconds = u64::try_from(seconds).ok()?;
    UNIX_EPOCH.checked_add(Duration::new(seconds, fraction))
}

fn seconds_until(instant: SystemTime, now: SystemTime) -> f64 {
    match instant.duration_since(now) {
        Ok(ahead) => ahead.as_secs_f64(),
        Err(behind) => -behind.duration().as_secs_f64(),
    }
}

fn reset_of(headers: &HeaderMap) -> Option<SystemTime> {
    headers
        .get(RESET_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_instant)
}

fn rate_limit_wait(reset: Option<SystemTime>, answer: &Value, now: SystemTime) -> Option<Duration> {
    let seconds = match reset {
        Some(reset) => seconds_until(reset, now),
        None => answer.get(RETRY_AFTER_FIELD)?.as_f64()?,
    };
    Duration::try_from_secs_f64(seconds.ceil().max(SHORTEST_WAIT_SECONDS)).ok()
}

fn exhausted_for(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let remaining: u64 = headers
        .get(REMAINING_HEADER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    if remaining > 0 {
        return None;
    }
    reset_of(headers)?.duration_since(now).ok()
}

fn rate_limit_step(wait: Option<Duration>, retried: bool, left: Duration) -> Step {
    match wait {
        Some(wait)
            if !retried
                && wait <= LONGEST_INLINE_WAIT
                && wait.saturating_mul(RETRY_PARTS_OF_LEFT) <= left =>
        {
            Step::Retry(wait)
        }
        Some(wait) if !retried && wait <= LONGEST_INLINE_WAIT => Step::Pause(wait),
        Some(wait) => Step::Pause(wait.max(RATE_LIMITED_PAUSE)),
        None => Step::Pause(RATE_LIMITED_PAUSE),
    }
}

fn refusal_pause(status: StatusCode) -> Option<Duration> {
    match status {
        StatusCode::BAD_REQUEST => Some(REFUSED_PAUSE),
        StatusCode::UNAUTHORIZED => Some(AUTHENTICATION_PAUSE),
        StatusCode::FORBIDDEN => Some(FORBIDDEN_PAUSE),
        status if status.is_client_error() || status.is_server_error() => Some(FAILED_PAUSE),
        _ => None,
    }
}

fn is_source_failure(error: &Error) -> bool {
    error.is_source_failure() || matches!(error, Error::Response(_))
}

async fn read_json(response: Response) -> Result<Value, Error> {
    let bytes = response.bytes_limited(LONGEST_ANSWER_BYTES).await?;
    serde_json::from_slice(&bytes).map_err(|_| Error::Response(INVALID_ANSWER))
}

fn data_of(answer: Value) -> Result<Vec<Value>, Error> {
    match answer {
        Value::Object(mut map) => match map.remove("data") {
            Some(Value::Array(items)) => Ok(items),
            _ => Err(Error::Response(INVALID_ANSWER)),
        },
        _ => Err(Error::Response(INVALID_ANSWER)),
    }
}

impl SubSource {
    pub fn new(settings: &SubtitleSource, api_key: Secret) -> Result<Self, Error> {
        let client = Credentialed::subtitles(
            &[settings.url],
            api_key,
            Placement::Query(KEY_PARAMETER),
            SubtitleHeaders::Replaced,
        )?;
        Ok(Self {
            client,
            base: settings.url,
            limits: Limits::new(settings.limits),
            titles: Mutex::new(HashMap::new()),
        })
    }

    fn titles(&self) -> MutexGuard<'_, HashMap<TitleKey, Remembered>> {
        self.titles.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn remembered(&self, key: &TitleKey) -> Option<Option<u64>> {
        self.titles()
            .get(key)
            .filter(|remembered| remembered.at.elapsed() < TITLE_LIFETIME)
            .map(|remembered| remembered.id)
    }

    fn remember(&self, key: TitleKey, id: Option<u64>) {
        let now = Instant::now();
        let mut titles = self.titles();
        titles.retain(|_, remembered| now.duration_since(remembered.at) < TITLE_LIFETIME);
        if titles.len() >= MOST_REMEMBERED_TITLES
            && let Some(oldest) = titles
                .iter()
                .min_by_key(|(_, remembered)| remembered.at)
                .map(|(key, _)| key.clone())
        {
            titles.remove(&oldest);
        }
        titles.insert(key, Remembered { at: now, id });
    }

    fn noticed<T>(&self, result: Result<T, Error>) -> Result<T, Error> {
        if let Err(error) = &result
            && is_source_failure(error)
        {
            self.limits.pause(FAILED_PAUSE);
        }
        result
    }

    fn get<'a>(
        &'a self,
        url: &'a str,
        parameters: &'a Parameters,
    ) -> Result<Request<'a>, crabby_egress::Error> {
        Ok(parameters.iter().fold(
            self.client.request(Method::GET, url)?,
            |request, (name, value)| request.query(name, value),
        ))
    }

    async fn transported<'a>(
        &self,
        counted: bool,
        request: &impl Fn() -> Result<Request<'a>, crabby_egress::Error>,
    ) -> Result<Response, Error> {
        let mut attempt = 1;
        loop {
            let sent = if counted && attempt == 1 {
                self.limits.download_once(request).await
            } else {
                self.limits.request_once(request).await
            };
            match sent {
                Err(Error::Egress(ref error @ crabby_egress::Error::Transport(_)))
                    if attempt < TRANSPORT_ATTEMPTS && !error.is_timeout() =>
                {
                    attempt += 1;
                    tokio::time::sleep(TRANSPORT_WAIT).await;
                }
                sent => return self.noticed(sent),
            }
        }
    }

    async fn send<'a>(
        &self,
        counted: bool,
        ends: Instant,
        request: impl Fn() -> Result<Request<'a>, crabby_egress::Error>,
    ) -> Result<Response, Error> {
        let mut retried = false;
        loop {
            let response = self.transported(counted && !retried, &request).await?;
            let now = SystemTime::now();
            if let Some(exhausted) = exhausted_for(response.headers(), now) {
                self.limits.pause(exhausted);
            }
            let status = response.status();
            if status == StatusCode::TOO_MANY_REQUESTS {
                let reset = reset_of(response.headers());
                let answer = read_json(response).await.unwrap_or(Value::Null);
                let wait = rate_limit_wait(reset, &answer, now);
                let left = ends.saturating_duration_since(Instant::now());
                match rate_limit_step(wait, retried, left) {
                    Step::Retry(wait) => {
                        self.limits.pause(wait);
                        retried = true;
                        continue;
                    }
                    Step::Pause(pause) => {
                        self.limits.pause(pause);
                        return Err(Error::Status(status));
                    }
                }
            }
            if let Some(pause) = refusal_pause(status) {
                self.limits.pause(pause);
                return Err(Error::Status(status));
            }
            return Ok(response);
        }
    }

    async fn answer(
        &self,
        url: &str,
        parameters: &Parameters,
        ends: Instant,
    ) -> Result<Value, Error> {
        let response = self.send(false, ends, || self.get(url, parameters)).await?;
        self.noticed(read_json(response).await)
    }

    async fn title_results(
        &self,
        parameters: &Parameters,
        ends: Instant,
    ) -> Result<Vec<Value>, Error> {
        let url = format!("{}/movies/search", self.base);
        let answer = self.answer(&url, parameters, ends).await?;
        self.noticed(data_of(answer))
    }

    async fn title_id(
        &self,
        video: &Video,
        title: &str,
        imdb: &str,
        season: Option<u32>,
        ends: Instant,
    ) -> Result<Option<u64>, Error> {
        let key = TitleKey {
            title: title.to_owned(),
            imdb: imdb.to_owned(),
            season,
        };
        if let Some(id) = self.remembered(&key) {
            return Ok(id);
        }
        let mut results = self
            .title_results(&title_parameters(true, title, imdb, season), ends)
            .await?;
        if results.is_empty() {
            results = self
                .title_results(&title_parameters(false, title, imdb, season), ends)
                .await?;
        }
        let id = chosen_title(&results, &wanted_titles(video), video.year);
        self.remember(key, id);
        Ok(id)
    }

    async fn find(&self, query: &Query<'_>) -> Result<Vec<Candidate>, Error> {
        let ends = Instant::now() + SEARCH_DEADLINE;
        let video = query.video;
        let (title, imdb, season) = match video.kind {
            Kind::Episode => (
                video.series.as_str(),
                video.ids.series_imdb.as_deref(),
                video.season,
            ),
            Kind::Movie => (video.title.as_str(), video.ids.imdb.as_deref(), None),
        };
        let Some(imdb) = imdb.filter(|imdb| !imdb.is_empty()) else {
            return Ok(Vec::new());
        };
        let Some(title_id) = self.title_id(video, title, imdb, season, ends).await? else {
            return Ok(Vec::new());
        };
        let url = format!("{}/subtitles", self.base);
        let parameters = subtitle_parameters(video, query.language, title_id);
        let answer = self.answer(&url, &parameters, ends).await?;
        if answer.get("success").is_some_and(is_falsy) {
            return Ok(Vec::new());
        }
        let items = self.noticed(data_of(answer))?;
        Ok(candidates(video, query.language, &items))
    }

    async fn fetch(&self, candidate: &Candidate, video: &Video) -> Result<Subtitle, Error> {
        let id: u64 = candidate
            .id
            .parse()
            .map_err(|_| Error::Response("the subtitle id is not a number"))?;
        let url = format!("{}/subtitles/{id}/download", self.base);
        let parameters: Parameters = vec![(KEY_PARAMETER, String::new())];
        let ends = Instant::now() + SEARCH_DEADLINE;
        let response = self
            .send(true, ends, || self.get(&url, &parameters))
            .await?;
        let bytes = self.noticed(
            response
                .bytes_limited(u64::try_from(LONGEST_TEXT_BYTES).unwrap_or(u64::MAX))
                .await
                .map_err(Error::from),
        )?;
        read_download(&bytes, video)
    }
}

impl Provider for SubSource {
    fn name(&self) -> SourceName {
        SourceName::SubSource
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
            alternative_titles: vec!["Sintel Tales".to_owned()],
            title: "Arrival".to_owned(),
            year: Some(2015),
            season: Some(1),
            episode: Some(2),
            ids: Ids {
                series_imdb: Some("tt1727587".to_owned()),
                ..Ids::default()
            },
            ..Video::default()
        }
    }

    fn names(pairs: &Parameters) -> Vec<&str> {
        pairs.iter().map(|(name, _)| *name).collect()
    }

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn the_parameters_keep_the_order_of_bazarr() {
        let video = episode();
        let by_imdb = title_parameters(true, "Sintel Stories", "tt1727587", Some(1));
        assert_eq!(names(&by_imdb), ["api_key", "searchType", "imdb", "season"]);
        assert_eq!(by_imdb[1].1, "imdb");
        assert_eq!(by_imdb[2].1, "tt1727587");
        let by_text = title_parameters(false, "Sintel Stories", "tt1727587", Some(0));
        assert_eq!(names(&by_text), ["api_key", "searchType", "q"]);
        assert_eq!(by_text[2].1, "sintel stories");
        let subtitles = subtitle_parameters(&video, Language::De, 42);
        assert_eq!(
            names(&subtitles),
            [
                "api_key",
                "language",
                "limit",
                "movieId",
                "seasonNumber",
                "episodeNumber"
            ]
        );
        assert_eq!(subtitles[1].1, "german");
        assert_eq!(subtitles[2].1, "100");
        let movie = Video {
            kind: Kind::Movie,
            ..episode()
        };
        assert_eq!(
            names(&subtitle_parameters(&movie, Language::En, 42)),
            ["api_key", "language", "limit", "movieId"]
        );
    }

    #[test]
    fn the_title_is_chosen_like_bazarr() {
        let video = episode();
        let results = vec![
            json!({"title": "Sintel Stories", "movieId": 1}),
            json!({"title": "Other", "releaseYear": 2015, "movieId": 2}),
            json!({"title": "The Sintel Stories Show", "releaseYear": "2014", "movieId": 3}),
            json!({"title": "Unrelated", "alternateTitle": "Sintel Tales", "releaseYear": 2015, "movieId": 4}),
            json!({"title": "Sintel Stories", "releaseYear": 2015, "movieId": 5}),
        ];
        assert_eq!(
            chosen_title(&results, &wanted_titles(&video), video.year),
            Some(4)
        );
        assert_eq!(
            chosen_title(&results, &wanted_titles(&video), None),
            Some(3)
        );
        let falsy = vec![
            json!({"title": "Sintel Stories", "releaseYear": 2015, "movieId": 0}),
            json!({"title": "Sintel Stories", "releaseYear": 2015, "movieId": 6}),
        ];
        assert_eq!(
            chosen_title(&falsy, &wanted_titles(&video), video.year),
            None
        );
        let movie = Video {
            kind: Kind::Movie,
            title: "Sintel".to_owned(),
            ..episode()
        };
        assert_eq!(wanted_titles(&movie), ["sintel"]);
    }

    #[test]
    fn hearing_impaired_and_forced_markers_follow_bazarr() {
        assert!(is_hearing_impaired(&json!({"hearingImpaired": 1})));
        assert!(is_hearing_impaired(&json!({"commentary": "Includes SDH"})));
        assert!(is_hearing_impaired(&json!({"commentary": "Sushi time"})));
        assert!(is_hearing_impaired(&json!({
            "commentary": "\u{1d4e2}\u{1d4d3}\u{1d4d7}"
        })));
        assert!(!is_hearing_impaired(
            &json!({"commentary": "Non-SDH, synced"})
        ));
        assert!(!is_hearing_impaired(
            &json!({"hearingImpaired": 0, "commentary": 3})
        ));
        assert!(is_forced(&json!({"foreignParts": true})));
        assert!(is_forced(&json!({"commentary": "Foreign parts only"})));
        assert!(!is_forced(
            &json!({"foreignParts": false, "commentary": "Retail"})
        ));
    }

    #[test]
    fn the_release_names_place_the_subtitle_like_bazarr() {
        let video = episode();
        let names =
            |list: &[&str]| -> Vec<String> { list.iter().map(|name| (*name).to_owned()).collect() };
        assert_eq!(
            pack_of(
                &video,
                &names(&["Sintel.Stories.S01E02.1080p.WEB-DL-GROUP"])
            ),
            Some(false)
        );
        assert_eq!(
            pack_of(&video, &names(&["Sintel.Stories.S01.1080p.WEB-DL-GROUP"])),
            Some(true)
        );
        assert_eq!(
            pack_of(
                &video,
                &names(&["Sintel.Stories.1080p.WEB-DL-GROUP", "Sintel.Stories.S01E02"])
            ),
            Some(false)
        );
        assert_eq!(
            pack_of(
                &video,
                &names(&["Sintel.Stories.S01E03.1080p.WEB-DL-GROUP"])
            ),
            None
        );
        assert_eq!(
            pack_of(
                &video,
                &names(&["Sintel.Stories.S02E02.1080p.WEB-DL-GROUP"])
            ),
            None
        );
        assert_eq!(
            pack_of(
                &video,
                &names(&["Sintel.Stories.S01E02E03.1080p.WEB-DL-GROUP"])
            ),
            None
        );
        assert_eq!(pack_of(&video, &names(&["Sintel.Stories.1080p"])), None);
    }

    #[test]
    fn the_answer_gives_candidates_with_their_matches() {
        let video = episode();
        let items = vec![
            json!({"subtitleId": 11, "language": "german",
                "releaseInfo": ["Sintel.Stories.S01E02.1080p.WEB-DL-GROUP", "Sintel.Stories.S01E02.720p.HDTV-OTHER"],
                "commentary": "SDH"}),
            json!({"subtitleId": 12, "language": "german",
                "releaseInfo": ["Sintel.Stories.S01.Complete.1080p.WEB-DL-GROUP"]}),
            json!({"subtitleId": 13, "language": "english",
                "releaseInfo": ["Sintel.Stories.S01E02.1080p.WEB-DL-GROUP"]}),
            json!({"subtitleId": 14, "language": "german",
                "releaseInfo": ["Sintel.Stories.S01E05.1080p.WEB-DL-GROUP"]}),
            json!({"subtitleId": "15", "language": "German", "foreignParts": 1,
                "releaseInfo": ["Sintel.Stories.S01E02"]}),
            json!({"language": "german", "releaseInfo": ["Sintel.Stories.S01E02"]}),
        ];
        let found = candidates(&video, Language::De, &items);
        let ids: Vec<&str> = found
            .iter()
            .map(|candidate| candidate.id.as_str())
            .collect();
        assert_eq!(ids, ["11", "12", "15"]);
        assert_eq!(
            found[0].releases,
            ["Sintel.Stories.S01E02.1080p.WEB-DL-GROUP, Sintel.Stories.S01E02.720p.HDTV-OTHER"]
        );
        assert!(found[0].hearing_impaired);
        assert_eq!(
            found[0].matches,
            Matches::of(&[Match::Series, Match::SeriesImdbId])
        );
        assert_eq!(
            found[1].matches,
            Matches::of(&[Match::Series, Match::SeriesImdbId, Match::Episode])
        );
        assert!(found[2].forced);
        let movie = Video {
            kind: Kind::Movie,
            ..episode()
        };
        let movies = candidates(
            &movie,
            Language::De,
            &[json!({"subtitleId": 21, "language": "german", "releaseInfo": []})],
        );
        assert_eq!(
            movies[0].matches,
            Matches::of(&[Match::Title, Match::ImdbId])
        );
        assert!(movies[0].releases.is_empty());
    }

    #[test]
    fn reset_timestamps_are_read_like_python() {
        assert_eq!(parse_instant("1970-01-01T00:00:00Z"), Some(at(0)));
        assert_eq!(
            parse_instant("2025-03-01T12:30:15Z"),
            Some(at(1_740_832_215))
        );
        assert_eq!(
            parse_instant("2024-02-29T23:59:59.250+01:00"),
            Some(at(1_709_247_599) + Duration::from_millis(250))
        );
        assert_eq!(
            parse_instant("2024-02-29 22:59:59.25"),
            Some(at(1_709_247_599) + Duration::from_millis(250))
        );
        assert_eq!(parse_instant("2024-02-29T22:59"), Some(at(1_709_247_540)));
        assert_eq!(parse_instant("2024-13-01T00:00:00Z"), None);
        assert_eq!(parse_instant("2024-01-01"), None);
        assert_eq!(parse_instant("soon"), None);
    }

    #[test]
    fn rate_limits_give_waits_and_pauses_like_bazarr() {
        let now = at(1_000);
        assert_eq!(
            rate_limit_wait(Some(at(1_030)), &Value::Null, now),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            rate_limit_wait(Some(at(900)), &json!({"retryAfter": 50}), now),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            rate_limit_wait(None, &json!({"retryAfter": 2.2}), now),
            Some(Duration::from_secs(3))
        );
        assert_eq!(
            rate_limit_wait(None, &json!({"retryAfter": "2"}), now),
            None
        );
        let deadline = Duration::from_secs(10);
        assert_eq!(
            rate_limit_step(Some(Duration::from_secs(5)), false, Duration::from_secs(9)),
            Step::Pause(Duration::from_secs(5))
        );
        let short = Duration::from_secs(5);
        let inline = Duration::from_secs(30);
        let long = Duration::from_secs(2 * 3600);
        assert_eq!(
            rate_limit_step(Some(short), false, deadline),
            Step::Retry(short)
        );
        assert_eq!(
            rate_limit_step(Some(inline), false, deadline),
            Step::Pause(inline)
        );
        assert_eq!(
            rate_limit_step(Some(short), true, deadline),
            Step::Pause(RATE_LIMITED_PAUSE)
        );
        assert_eq!(
            rate_limit_step(Some(long), false, deadline),
            Step::Pause(long)
        );
        assert_eq!(
            rate_limit_step(None, false, deadline),
            Step::Pause(RATE_LIMITED_PAUSE)
        );
        assert_eq!(refusal_pause(StatusCode::OK), None);
        assert_eq!(refusal_pause(StatusCode::BAD_REQUEST), Some(REFUSED_PAUSE));
        assert_eq!(
            refusal_pause(StatusCode::UNAUTHORIZED),
            Some(AUTHENTICATION_PAUSE)
        );
        assert_eq!(refusal_pause(StatusCode::FORBIDDEN), Some(FORBIDDEN_PAUSE));
        assert_eq!(refusal_pause(StatusCode::NOT_FOUND), Some(FAILED_PAUSE));
        assert_eq!(refusal_pause(StatusCode::BAD_GATEWAY), Some(FAILED_PAUSE));
    }

    #[test]
    fn an_empty_remaining_quota_pauses_until_the_reset() {
        let now = at(1_740_832_200);
        let mut headers = HeaderMap::new();
        headers.insert(REMAINING_HEADER, "0".parse().expect("a header"));
        headers.insert(
            RESET_HEADER,
            "2025-03-01T12:30:15Z".parse().expect("a header"),
        );
        assert_eq!(exhausted_for(&headers, now), Some(Duration::from_secs(15)));
        headers.insert(REMAINING_HEADER, "3".parse().expect("a header"));
        assert_eq!(exhausted_for(&headers, now), None);
    }

    #[test]
    fn answers_without_a_list_are_not_valid() {
        assert_eq!(
            data_of(json!({"data": [{"movieId": 1}]}))
                .ok()
                .map(|items| items.len()),
            Some(1)
        );
        assert!(data_of(json!({"data": null})).is_err());
        assert!(data_of(json!([])).is_err());
    }
}
