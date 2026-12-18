use std::collections::HashSet;
use std::future::Future;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use crabby_config::credentials::Secret;
use crabby_config::{Language, anime, segments, tmdb};
use crabby_egress::{
    Anonymous, Bytes, Credentialed, Persona, RateLimiter, StatusCode, acquire_all, header,
    retry_after, send_limited,
};
use serde_json::Value;

use crate::Error;
use crate::anime::{Verdict, verdict};
use crate::key::{ItemKey, Kind};
use crate::model::{
    Credit, Details, Episode, ExternalIds, Genre, Images, Person, Release, Role, Season,
    SeasonSummary, Summary,
};

const SECOND: Duration = Duration::from_secs(1);
const SEGMENT_WINDOW: Duration = Duration::from_secs(10);
const SEGMENT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SEGMENT_BYTES: u64 = 1024 * 1024;
const USAGE_RESET_HEADER: &str = "x-usagelimit-reset";
const RATE_RESET_HEADER: &str = "x-ratelimit-reset";
const EMPTY_STATUSES: [StatusCode; 2] = [StatusCode::NOT_FOUND, StatusCode::BAD_REQUEST];
pub(crate) const MAX_MAPPING_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;
const IMAGE_TYPE_PREFIX: &str = "image/";
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CAST: usize = 30;
const MAX_KNOWN_FOR: usize = 40;
const PLACEHOLDER_PREFIXES: [&str; 2] = ["Episode ", "Folge "];
const YOUTUBE: &str = "YouTube";
const TRAILER: &str = "Trailer";
const ENDED_STATES: [&str; 2] = ["Ended", "Canceled"];
const CINEMA_RELEASE_TYPES: [u64; 2] = [2, 3];
const HOME_RELEASE_TYPES: [u64; 2] = [4, 5];
const DATE_LENGTH: usize = "YYYY-MM-DD".len();

pub trait Source: Send + Sync {
    fn tmdb<'a>(
        &'a self,
        path: &'a str,
        query: &'a [(&'a str, &'a str)],
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send;

    fn mapping(&self) -> impl Future<Output = Result<Bytes, Error>> + Send;

    fn image(
        &self,
        size: &str,
        file: &str,
    ) -> impl Future<Output = Result<Option<Bytes>, Error>> + Send;

    fn segments(
        &self,
        query: &[(&'static str, String)],
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send;
}

impl<T: Source> Source for Arc<T> {
    fn tmdb<'a>(
        &'a self,
        path: &'a str,
        query: &'a [(&'a str, &'a str)],
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send {
        self.as_ref().tmdb(path, query)
    }

    fn mapping(&self) -> impl Future<Output = Result<Bytes, Error>> + Send {
        self.as_ref().mapping()
    }

    fn image(
        &self,
        size: &str,
        file: &str,
    ) -> impl Future<Output = Result<Option<Bytes>, Error>> + Send {
        self.as_ref().image(size, file)
    }

    fn segments(
        &self,
        query: &[(&'static str, String)],
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send {
        self.as_ref().segments(query)
    }
}

pub struct Live {
    tmdb: Credentialed,
    anonymous: Anonymous,
    limiter: RateLimiter,
    segment_client: Option<Credentialed>,
    segment_limiter: RateLimiter,
    segment_spacing: RateLimiter,
    segment_pause: crate::skips::Pause,
}

fn transport(error: crabby_egress::Error) -> Error {
    if error.is_connect() {
        Error::Unreachable(error.to_string())
    } else {
        Error::Transport(error.to_string())
    }
}

impl Live {
    pub fn new(read_token: Secret, segment_key: Option<Secret>) -> Result<Self, Error> {
        let segment_client = segment_key
            .map(Credentialed::segments)
            .transpose()
            .map_err(transport)?;
        let segment_requests = if segment_client.is_some() {
            segments::AUTHENTICATED_REQUESTS_PER_TEN_SECONDS
        } else {
            segments::REQUESTS_PER_TEN_SECONDS
        };
        let capacity = NonZeroU32::new(tmdb::REQUESTS_PER_SECOND).unwrap_or(NonZeroU32::MIN);
        Ok(Self {
            tmdb: Credentialed::tmdb(read_token).map_err(transport)?,
            anonymous: Anonymous::new(Persona::MediaServer).map_err(transport)?,
            limiter: RateLimiter::new(capacity, SECOND),
            segment_client,
            segment_limiter: RateLimiter::new(
                NonZeroU32::new(segment_requests).unwrap_or(NonZeroU32::MIN),
                SEGMENT_WINDOW,
            ),
            segment_spacing: RateLimiter::new(
                NonZeroU32::MIN,
                SEGMENT_WINDOW / segment_requests.max(1),
            ),
            segment_pause: crate::skips::Pause::default(),
        })
    }
}

impl Source for Live {
    async fn tmdb(&self, path: &str, query: &[(&str, &str)]) -> Result<Option<Value>, Error> {
        let url = format!("{}/{}", tmdb::API_URL, path.trim_start_matches('/'));
        let response = send_limited(&[&self.limiter], || {
            let mut request = self.tmdb.get(&url)?;
            for (name, value) in query {
                request = request.query(name, value);
            }
            Ok(request)
        })
        .await
        .map_err(transport)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = response.success().map_err(transport)?;
        let body = response
            .bytes_limited(MAX_RESPONSE_BYTES)
            .await
            .map_err(transport)?;
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|_| Error::Malformed("the response is not JSON"))
    }

    async fn mapping(&self) -> Result<Bytes, Error> {
        let response = self
            .anonymous
            .get(anime::MAPPING_URL)
            .map_err(transport)?
            .send()
            .await
            .map_err(transport)?
            .success()
            .map_err(transport)?;
        response
            .bytes_limited(MAX_MAPPING_BYTES)
            .await
            .map_err(transport)
    }

    async fn image(&self, size: &str, file: &str) -> Result<Option<Bytes>, Error> {
        let url = format!("{}/{size}/{file}", tmdb::IMAGE_URL);
        let response = self
            .anonymous
            .get(&url)
            .map_err(transport)?
            .send()
            .await
            .map_err(transport)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = response.success().map_err(transport)?;
        let is_image = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .get(..IMAGE_TYPE_PREFIX.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(IMAGE_TYPE_PREFIX))
            });
        if !is_image {
            return Err(Error::Malformed("the image response is not an image"));
        }
        response
            .bytes_limited(MAX_IMAGE_BYTES)
            .await
            .map(Some)
            .map_err(transport)
    }

    async fn segments(&self, query: &[(&'static str, String)]) -> Result<Option<Value>, Error> {
        acquire_all(&[&self.segment_limiter, &self.segment_spacing]).await;
        if self.segment_pause.active(unix_now()) {
            return Err(Error::Paused);
        }
        let answer = self.ask_segments(query).await;
        if let Err(error) = &answer
            && let Some(wait) = crate::skips::pause_after(error)
        {
            self.segment_pause.start(unix_now(), wait);
        }
        answer
    }
}

impl Live {
    async fn ask_segments(&self, query: &[(&'static str, String)]) -> Result<Option<Value>, Error> {
        let url = format!("{}/{}", segments::THEINTRODB_URL, crate::skips::MEDIA_PATH);
        let mut request = match &self.segment_client {
            Some(client) => client.get(&url),
            None => self.anonymous.get(&url),
        }
        .map_err(segment_failure)?;
        for (name, value) in query {
            request = request.query(name, value);
        }
        let response = request
            .timeout(SEGMENT_TIMEOUT)
            .send()
            .await
            .map_err(segment_failure)?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = response
            .bytes_limited(MAX_SEGMENT_BYTES)
            .await
            .map_err(segment_failure)?;
        segment_answer(status, &headers, &body, std::time::SystemTime::now())
    }
}

fn segment_failure(error: crabby_egress::Error) -> Error {
    if error.is_timeout() {
        Error::Unavailable(error.to_string())
    } else {
        transport(error)
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

pub(crate) fn segment_answer(
    status: StatusCode,
    headers: &header::HeaderMap,
    body: &[u8],
    now: std::time::SystemTime,
) -> Result<Option<Value>, Error> {
    if EMPTY_STATUSES.contains(&status) {
        return Ok(None);
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        let limits = crate::skips::LimitHeaders {
            usage_reset: reset(headers, USAGE_RESET_HEADER),
            rate_reset: reset(headers, RATE_RESET_HEADER),
            retry_after: retry_after(headers, now),
        };
        return Err(crate::skips::limited(body, &limits));
    }
    if status.is_server_error() {
        return Err(Error::Unavailable(format!("TheIntroDB answered {status}")));
    }
    if !status.is_success() {
        return Err(Error::Transport(format!("TheIntroDB answered {status}")));
    }
    serde_json::from_slice(body)
        .map(Some)
        .map_err(|_| Error::Malformed("the answer is not JSON"))
}

fn reset(headers: &header::HeaderMap, name: &str) -> Option<Duration> {
    let seconds: f64 = headers.get(name)?.to_str().ok()?.trim().parse().ok()?;
    (seconds.is_finite() && seconds >= 0.0)
        .then(|| Duration::try_from_secs_f64(seconds.ceil()).ok())
        .flatten()
}

pub const fn language_code(language: Language) -> &'static str {
    match language {
        Language::En => "en-US",
        Language::De => "de-DE",
    }
}

pub const fn country(language: Language) -> &'static str {
    match language {
        Language::En => "US",
        Language::De => "DE",
    }
}

pub const fn image_languages(language: Language) -> &'static str {
    match language {
        Language::En => "en,null",
        Language::De => "de,en,null",
    }
}

const FALLBACK_COUNTRY: &str = "US";

fn text(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

fn optional(value: &Value, name: &str) -> Option<String> {
    Some(text(value, name)).filter(|text| !text.is_empty())
}

fn number<T: TryFrom<u64>>(value: &Value, name: &str) -> Option<T> {
    T::try_from(value.get(name)?.as_u64()?).ok()
}

fn float(value: &Value, name: &str) -> Option<f32> {
    value
        .get(name)?
        .as_f64()
        .map(|number| number as f32)
        .filter(|number| number.is_finite())
}

fn items<'a>(value: &'a Value, name: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(name)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn nested<'a>(value: &'a Value, outer: &str, inner: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(outer)
        .map(|value| items(value, inner))
        .into_iter()
        .flatten()
}

fn placeholder(text: &str) -> bool {
    text.is_empty()
        || PLACEHOLDER_PREFIXES.iter().any(|prefix| {
            text.strip_prefix(prefix).is_some_and(|rest| {
                !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
}

fn localized(primary: String, fallback: Option<String>) -> String {
    match fallback {
        Some(fallback) if placeholder(&primary) && !placeholder(&fallback) => fallback,
        _ => primary,
    }
}

fn pick(value: &Value, fallback: Option<&Value>, name: &str) -> String {
    localized(
        text(value, name),
        fallback.map(|fallback| text(fallback, name)),
    )
}

fn pick_optional(value: &Value, fallback: Option<&Value>, name: &str) -> Option<String> {
    optional(value, name).or_else(|| fallback.and_then(|fallback| optional(fallback, name)))
}

fn kind_of(value: &Value, hint: Option<Kind>) -> Option<Kind> {
    match value.get("media_type").and_then(Value::as_str) {
        Some("movie") => Some(Kind::Movie),
        Some("tv") => Some(Kind::Show),
        Some(_) => None,
        None => hint,
    }
}

fn genre_ids(value: &Value) -> Vec<u32> {
    let listed = items(value, "genre_ids").filter_map(|id| u32::try_from(id.as_u64()?).ok());
    let named = items(value, "genres").filter_map(|genre| number(genre, "id"));
    listed.chain(named).collect()
}

pub fn title(value: &Value, kind: Kind) -> String {
    match kind {
        Kind::Movie => text(value, "title"),
        Kind::Show => text(value, "name"),
    }
}

pub fn summary(value: &Value, hint: Option<Kind>, fallback: Option<&Value>) -> Option<Summary> {
    let kind = kind_of(value, hint)?;
    let id = number(value, "id")?;
    let (title, original, date) = match kind {
        Kind::Movie => ("title", "original_title", "release_date"),
        Kind::Show => ("name", "original_name", "first_air_date"),
    };
    let genres = genre_ids(value);
    let original_language = text(value, "original_language");
    let anime = verdict(&genres, &original_language, None) == Verdict::Anime;
    let title = pick(value, fallback, title);
    Some(Summary {
        key: ItemKey::title(kind, id),
        sort_name: crate::library::sort_name(&title),
        title,
        original_title: text(value, original),
        overview: pick(value, fallback, "overview"),
        date: optional(value, date),
        images: Images {
            poster: pick_optional(value, fallback, "poster_path"),
            backdrop: pick_optional(value, fallback, "backdrop_path"),
            logo: None,
        },
        genres,
        rating: float(value, "vote_average").filter(|rating| *rating > 0.0),
        votes: number(value, "vote_count").unwrap_or(0),
        popularity: float(value, "popularity").unwrap_or(0.0),
        original_language,
        anime,
    })
}

pub struct ListPage {
    pub items: Vec<Summary>,
    pub total_pages: u32,
}

pub fn list_page(value: &Value, hint: Option<Kind>) -> ListPage {
    ListPage {
        items: items(value, "results")
            .filter_map(|item| summary(item, hint, None))
            .collect(),
        total_pages: number(value, "total_pages").unwrap_or(0),
    }
}

pub fn keywords(value: &Value) -> Vec<u32> {
    items(value, "keywords")
        .chain(items(value, "results"))
        .filter_map(|keyword| number(keyword, "id"))
        .collect()
}

fn certification(value: &Value, kind: Kind, wanted: &str) -> Option<String> {
    let find = |country: &str| match kind {
        Kind::Movie => nested(value, "release_dates", "results")
            .filter(|entry| entry.get("iso_3166_1").and_then(Value::as_str) == Some(country))
            .flat_map(|entry| items(entry, "release_dates"))
            .find_map(|date| optional(date, "certification")),
        Kind::Show => nested(value, "content_ratings", "results")
            .filter(|entry| entry.get("iso_3166_1").and_then(Value::as_str) == Some(country))
            .find_map(|entry| optional(entry, "rating")),
    };
    find(wanted).or_else(|| find(FALLBACK_COUNTRY))
}

fn earliest_release(value: &Value, types: &[u64]) -> Option<String> {
    nested(value, "release_dates", "results")
        .flat_map(|entry| items(entry, "release_dates"))
        .filter(|date| {
            date.get("type")
                .and_then(Value::as_u64)
                .is_some_and(|kind| types.contains(&kind))
        })
        .filter_map(|date| Some(text(date, "release_date").get(..DATE_LENGTH)?.to_owned()))
        .min()
}

fn crew_role(job: &str) -> Option<Role> {
    match job {
        "Director" => Some(Role::Director),
        "Screenplay" | "Writer" | "Author" | "Novel" | "Story" => Some(Role::Writer),
        "Producer" => Some(Role::Producer),
        "Original Music Composer" | "Music" => Some(Role::Composer),
        _ => None,
    }
}

fn credits(value: &Value) -> Vec<Credit> {
    let mut found: Vec<Credit> = nested(value, "credits", "cast")
        .take(MAX_CAST)
        .filter_map(|person| {
            Some(Credit {
                person: number(person, "id")?,
                name: text(person, "name"),
                role: Role::Actor,
                character: text(person, "character"),
                profile: optional(person, "profile_path"),
            })
        })
        .collect();
    found.extend(items(value, "created_by").filter_map(|person| {
        Some(Credit {
            person: number(person, "id")?,
            name: text(person, "name"),
            role: Role::Creator,
            character: String::new(),
            profile: optional(person, "profile_path"),
        })
    }));
    for person in nested(value, "credits", "crew") {
        let (Some(id), Some(role)) = (number(person, "id"), crew_role(&text(person, "job"))) else {
            continue;
        };
        if found
            .iter()
            .any(|credit| credit.person == id && credit.role == role)
        {
            continue;
        }
        found.push(Credit {
            person: id,
            name: text(person, "name"),
            role,
            character: String::new(),
            profile: optional(person, "profile_path"),
        });
    }
    found.shrink_to_fit();
    found
}

fn logo(value: &Value, language: Language) -> Option<String> {
    let logos: Vec<&Value> = nested(value, "images", "logos").collect();
    let wanted = match language {
        Language::En => "en",
        Language::De => "de",
    };
    [Some(wanted), Some("en"), None]
        .iter()
        .find_map(|choice| {
            logos
                .iter()
                .find(|logo| logo.get("iso_639_1").and_then(Value::as_str) == *choice)
        })
        .and_then(|logo| optional(logo, "file_path"))
}

pub fn details(
    value: &Value,
    kind: Kind,
    fallback: Option<&Value>,
    language: Language,
) -> Option<Details> {
    let mut main = summary(value, Some(kind), fallback)?;
    main.images.logo = logo(value, language);
    let keywords = value.get("keywords").map(keywords).unwrap_or_default();
    main.anime = verdict(&main.genres, &main.original_language, Some(&keywords)) == Verdict::Anime;
    let status = text(value, "status");
    let end_date = (kind == Kind::Show && ENDED_STATES.contains(&status.as_str()))
        .then(|| optional(value, "last_air_date"))
        .flatten();
    let runtime_minutes = match kind {
        Kind::Movie => number(value, "runtime").filter(|minutes| *minutes > 0),
        Kind::Show => items(value, "episode_run_time")
            .find_map(|minutes| u32::try_from(minutes.as_u64()?).ok()),
    };
    let external = value.get("external_ids");
    let mut studios: Vec<String> = items(value, "networks")
        .chain(items(value, "production_companies"))
        .filter_map(|company| optional(company, "name"))
        .collect();
    let mut seen_studios = HashSet::new();
    studios.retain(|studio| seen_studios.insert(studio.clone()));
    let related = |name: &str| -> Vec<Summary> {
        let mut found: Vec<Summary> = nested(value, name, "results")
            .filter_map(|item| summary(item, Some(kind), None))
            .collect();
        found.shrink_to_fit();
        found
    };
    Some(Details {
        tagline: pick(value, fallback, "tagline"),
        runtime_minutes,
        genres: items(value, "genres")
            .filter_map(|genre| {
                Some(Genre {
                    id: number(genre, "id")?,
                    name: text(genre, "name"),
                })
            })
            .collect(),
        keywords,
        status,
        end_date,
        official_rating: certification(value, kind, country(language)),
        studios,
        credits: credits(value),
        external: ExternalIds {
            imdb: optional(value, "imdb_id")
                .or_else(|| external.and_then(|ids| optional(ids, "imdb_id"))),
            tvdb: external.and_then(|ids| number(ids, "tvdb_id")),
        },
        trailers: nested(value, "videos", "results")
            .filter(|video| text(video, "site") == YOUTUBE && text(video, "type") == TRAILER)
            .filter_map(|video| optional(video, "key"))
            .collect(),
        recommendations: related("recommendations"),
        similar: related("similar"),
        seasons: items(value, "seasons")
            .filter_map(|season| {
                let number_value: u16 = number(season, "season_number")?;
                let fallback_season = fallback.and_then(|fallback| {
                    items(fallback, "seasons")
                        .find(|other| number::<u16>(other, "season_number") == Some(number_value))
                });
                Some(SeasonSummary {
                    number: number_value,
                    name: pick(season, fallback_season, "name"),
                    overview: pick(season, fallback_season, "overview"),
                    poster: pick_optional(season, fallback_season, "poster_path"),
                    date: optional(season, "air_date"),
                    episode_count: number(season, "episode_count").unwrap_or(0),
                })
            })
            .collect(),
        anime_ids: None,
        release: Release {
            home: earliest_release(value, &HOME_RELEASE_TYPES),
            cinema: earliest_release(value, &CINEMA_RELEASE_TYPES),
        },
        summary: main,
    })
}

pub fn season(value: &Value, show: u32, fallback: Option<&Value>) -> Option<Season> {
    let number_value = number(value, "season_number")?;
    let episodes = items(value, "episodes")
        .filter_map(|episode| {
            let episode_number: u16 = number(episode, "episode_number")?;
            let fallback_episode = fallback.and_then(|fallback| {
                items(fallback, "episodes")
                    .find(|other| number::<u16>(other, "episode_number") == Some(episode_number))
            });
            Some(Episode {
                show,
                season: number_value,
                number: episode_number,
                name: pick(episode, fallback_episode, "name"),
                overview: pick(episode, fallback_episode, "overview"),
                still: optional(episode, "still_path"),
                date: optional(episode, "air_date"),
                runtime_minutes: number(episode, "runtime").filter(|minutes| *minutes > 0),
                rating: float(episode, "vote_average").filter(|rating| *rating > 0.0),
            })
        })
        .collect();
    Some(Season {
        show,
        number: number_value,
        name: pick(value, fallback, "name"),
        overview: pick(value, fallback, "overview"),
        poster: pick_optional(value, fallback, "poster_path"),
        date: optional(value, "air_date"),
        episodes,
    })
}

pub fn person(value: &Value, fallback: Option<&Value>) -> Option<Person> {
    let mut known_for: Vec<Summary> = nested(value, "combined_credits", "cast")
        .chain(nested(value, "combined_credits", "crew"))
        .filter_map(|credit| summary(credit, None, None))
        .collect();
    known_for.sort_by(|left, right| right.popularity.total_cmp(&left.popularity));
    let mut seen = HashSet::new();
    known_for.retain(|item| seen.insert(item.key));
    known_for.truncate(MAX_KNOWN_FOR);
    known_for.shrink_to_fit();
    Some(Person {
        id: number(value, "id")?,
        name: text(value, "name"),
        biography: pick(value, fallback, "biography"),
        birthday: optional(value, "birthday"),
        deathday: optional(value, "deathday"),
        birthplace: optional(value, "place_of_birth"),
        profile: optional(value, "profile_path"),
        imdb: optional(value, "imdb_id"),
        known_for,
    })
}
