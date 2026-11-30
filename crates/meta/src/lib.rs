mod anime;
mod cache;
mod flight;
mod image;
pub mod join;
mod key;
mod library;
mod model;
mod skips;
mod snapshot;
mod stored;
mod time;
mod tmdb;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use crabby_config::Language;
use crabby_config::cache::{IMAGE_ENTRIES, METADATA_ENTRIES};
use crabby_config::library::{ANIME, ITEM_CAP, MOVIES, REFRESH, SHOWS};
use crabby_egress::Bytes;
use crabby_store::WatchState;
use serde_json::Value;

pub use anime::{AnimeEpisode, AnimeIds, Mapping, Numbering, Verdict, verdict};
pub use image::{ImageKind, content_type, served_type};
pub use key::{Guid, ItemKey, Kind, LibraryKind};
pub use library::{
    Libraries, Library, Localized, Page, Query, Sort, library_for, name_key, sort_name,
};
pub use model::{
    Credit, Details, Episode, ExternalIds, Genre, Images, Person, Release, Role, SearchHit, Season,
    SeasonSummary, Summary,
};
pub use skips::{
    MOVIES_PATH, MediaResponse, MovieLookup, SHOWS_PATH, SeriesResponse, ShowLookup, Skip,
    Timestamp, episode_marks, movie_marks,
};
pub use snapshot::{Restored, SavedMapping, SnapshotError, save_mapping};
pub use stored::{ImageStore, StoredUsage};
pub use time::{date, iso8601};
pub use tmdb::{Live, Source};

use cache::Cache;
use flight::Flights;
use tmdb::{image_languages, language_code};

const GENRES_CAPACITY: usize = 16;
const ERRORS_CAPACITY: usize = 4096;
const MAX_CACHED_IMAGE: usize = 64 * 1024;
const MAX_IMAGE_FETCHES: usize = 16;
const MAX_STORED_IMAGE_READS: usize = 16;
const PENDING_IMAGE_KIBIBYTES: u32 = 64 * 1024;
const KIBIBYTE: usize = 1024;
const MAX_IMAGE_WRITES: usize = 4;
const ERROR_LIFETIME_SECONDS: i64 = 300;
const SKIP_ERROR_LIFETIME_SECONDS: i64 = 10 * 60;
const LOOKUP_SLACK: usize = 8;
const MAX_EXTRA_TITLES: usize = 200;
const MAX_RELEASE_CHECKS: usize = 200;
const RELEASE_WARM_BATCH: usize = 8;
const RELEASE_LIFETIME_REFRESHES: i64 = 2;
const RECENT_RELEASE_SHARE: i64 = 2;
const RELEASE_LIBRARIES: [LibraryKind; 2] = [LibraryKind::Movies, LibraryKind::Anime];
const TMDB_PAGE_LIMIT: u32 = 500;
const PAGE_ATTEMPTS: usize = 2;
const MAX_IDLE_PAGES: usize = 3;
const LIST_REQUESTS_IN_FLIGHT: usize = 8;
const MAX_NEXT_UP_SEASONS: usize = 4;
const SERIES_CAPACITY: usize = 64;
const SERIES_LIFETIME_SECONDS: i64 = 60 * 60;
const MOVIE_APPENDS: &str =
    "credits,keywords,external_ids,recommendations,similar,release_dates,videos,images";
const SHOW_APPENDS: &str =
    "credits,keywords,external_ids,recommendations,similar,content_ratings,videos,images";
const PERSON_APPENDS: &str = "combined_credits,external_ids";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Transport(String),
    Unreachable(String),
    Malformed(&'static str),
    NotFound,
    RecentlyFailed,
    Limited(Option<Duration>),
    Pending,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(reason) => write!(formatter, "the metadata request failed: {reason}"),
            Self::Unreachable(reason) => {
                write!(
                    formatter,
                    "the metadata service cannot be reached: {reason}"
                )
            }
            Self::Malformed(reason) => write!(formatter, "the metadata is not valid: {reason}"),
            Self::NotFound => formatter.write_str("the item is not on TMDB"),
            Self::RecentlyFailed => formatter.write_str("the metadata request failed recently"),
            Self::Limited(_) => formatter.write_str("the service limits the requests"),
            Self::Pending => formatter.write_str("the same lookup is still running"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    pub fn remembered(&self) -> bool {
        !matches!(self, Self::Limited(_) | Self::Unreachable(_))
    }
}

fn lifetime() -> i64 {
    i64::try_from(REFRESH.as_secs()).unwrap_or(i64::MAX)
}

struct NextUpContext<'a> {
    played: &'a HashSet<ItemKey>,
    language: Language,
    today: &'a str,
    now: i64,
}

struct ListedPage {
    items: Vec<Localized>,
    total_pages: u32,
    partial: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedMapping {
    pub entries: usize,
    pub bytes: Bytes,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WarmedReleases {
    pub known: usize,
    pub checked: usize,
    pub unreachable: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LibraryCounts {
    pub movies: usize,
    pub shows: usize,
    pub anime: usize,
    pub failed_pages: usize,
    pub partial_pages: usize,
}

pub struct Meta<S> {
    source: S,
    mapping: RwLock<Arc<Mapping>>,
    libraries: RwLock<Arc<Libraries>>,
    index: RwLock<Arc<Index>>,
    details: Cache<(ItemKey, Language), Arc<Details>>,
    seasons: Cache<(u32, u16, Language), Arc<Season>>,
    people: Cache<(u32, Language), Arc<Person>>,
    genres: Cache<(Kind, Language), Arc<[Genre]>>,
    anime_flags: Cache<ItemKey, bool>,
    releases: Cache<ItemKey, Release>,
    anime_errors: Cache<ItemKey, ()>,
    detail_errors: Cache<(ItemKey, Language), ()>,
    genre_errors: Cache<(Kind, Language), ()>,
    images: Cache<(&'static str, String), Bytes>,
    stored_images: OnceLock<Arc<ImageStore>>,
    image_fetches: tokio::sync::Semaphore,
    pending_image_writes: Arc<tokio::sync::Semaphore>,
    image_writers: Arc<tokio::sync::Semaphore>,
    stored_image_reads: tokio::sync::Semaphore,
    skips: skips::Skips,
    series: Cache<u32, Option<Arc<SeriesResponse>>>,
    skip_errors: Cache<ItemKey, ()>,
    series_errors: Cache<u32, ()>,
    skips_running: Claims,
    series_running: Claims,
    details_flights: Flights<(ItemKey, Language), Arc<Details>>,
    season_flights: Flights<(u32, u16, Language), Arc<Season>>,
    person_flights: Flights<(u32, Language), Arc<Person>>,
    saving: Mutex<()>,
}

#[derive(Default)]
struct Claims {
    keys: Mutex<HashSet<ItemKey>>,
    done: tokio::sync::Notify,
}

impl Claims {
    fn held(&self, key: ItemKey) -> bool {
        self.keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&key)
    }

    async fn released(&self, key: ItemKey) {
        loop {
            let done = self.done.notified();
            tokio::pin!(done);
            done.as_mut().enable();
            if !self.held(key) {
                return;
            }
            done.await;
        }
    }
}

struct Running<'a> {
    claims: &'a Claims,
    key: ItemKey,
}

impl<'a> Running<'a> {
    fn claim(claims: &'a Claims, key: ItemKey) -> Option<Self> {
        claims
            .keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key)
            .then(|| Self { claims, key })
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.claims
            .keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.key);
        self.claims.done.notify_waiters();
    }
}

type Index = HashMap<ItemKey, Arc<Localized>>;

struct Progress {
    last_played: i64,
    latest: (u16, u16),
}

fn readable_title(summary: &mut Summary, english: &str, language: Language) {
    if summary.title == summary.original_title
        && summary.original_language != language.code()
        && !english.is_empty()
        && english != summary.title
    {
        summary.set_title(english);
    }
}

fn read<T>(lock: &RwLock<Arc<T>>) -> Arc<T> {
    Arc::clone(&lock.read().unwrap_or_else(|poisoned| poisoned.into_inner()))
}

fn write<T>(lock: &RwLock<Arc<T>>, value: T) {
    *lock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(value);
}

fn pages_ahead(paths: usize) -> u32 {
    let per_page = paths.max(1).saturating_mul(Language::ALL.len());
    u32::try_from(LIST_REQUESTS_IN_FLIGHT / per_page)
        .unwrap_or(1)
        .max(1)
}

fn index_of(libraries: &Libraries) -> Index {
    LibraryKind::ALL
        .into_iter()
        .flat_map(|kind| libraries.get(kind).items.iter())
        .map(|item| (item.english().key, Arc::clone(item)))
        .collect()
}

fn release_candidates(query: &Query, now: i64) -> Query {
    Query {
        sort: Sort::Date,
        descending: true,
        start: 0,
        limit: Some(MAX_RELEASE_CHECKS),
        dated_until: Some(date(now)),
        ..query.clone()
    }
}

fn title_parts(key: ItemKey) -> Result<(Kind, u32), Error> {
    match key {
        ItemKey::Movie(id) => Ok((Kind::Movie, id)),
        ItemKey::Show(id) => Ok((Kind::Show, id)),
        _ => Err(Error::NotFound),
    }
}

impl<S: Source> Meta<S> {
    pub fn new(source: S) -> Self {
        let lifetime = lifetime();
        Self {
            source,
            mapping: RwLock::new(Arc::new(Mapping::default())),
            libraries: RwLock::new(Arc::new(Libraries::default())),
            index: RwLock::new(Arc::new(HashMap::new())),
            details: Cache::new(METADATA_ENTRIES, lifetime),
            seasons: Cache::new(METADATA_ENTRIES, lifetime),
            people: Cache::new(METADATA_ENTRIES, lifetime),
            genres: Cache::new(GENRES_CAPACITY, lifetime),
            anime_flags: Cache::new(METADATA_ENTRIES, lifetime),
            releases: Cache::new(
                METADATA_ENTRIES,
                lifetime.saturating_mul(RELEASE_LIFETIME_REFRESHES),
            ),
            anime_errors: Cache::new(ERRORS_CAPACITY, ERROR_LIFETIME_SECONDS),
            detail_errors: Cache::new(ERRORS_CAPACITY, ERROR_LIFETIME_SECONDS),
            genre_errors: Cache::new(ERRORS_CAPACITY, ERROR_LIFETIME_SECONDS),
            images: Cache::new(IMAGE_ENTRIES, lifetime),
            stored_images: OnceLock::new(),
            image_fetches: tokio::sync::Semaphore::new(MAX_IMAGE_FETCHES),
            pending_image_writes: Arc::new(tokio::sync::Semaphore::new(
                PENDING_IMAGE_KIBIBYTES as usize,
            )),
            image_writers: Arc::new(tokio::sync::Semaphore::new(MAX_IMAGE_WRITES)),
            stored_image_reads: tokio::sync::Semaphore::new(MAX_STORED_IMAGE_READS),
            skips: skips::Skips::default(),
            series: Cache::new(SERIES_CAPACITY, SERIES_LIFETIME_SECONDS),
            skip_errors: Cache::new(ERRORS_CAPACITY, SKIP_ERROR_LIFETIME_SECONDS),
            series_errors: Cache::new(ERRORS_CAPACITY, SKIP_ERROR_LIFETIME_SECONDS),
            skips_running: Claims::default(),
            series_running: Claims::default(),
            details_flights: Flights::default(),
            season_flights: Flights::default(),
            person_flights: Flights::default(),
            saving: Mutex::new(()),
        }
    }

    pub async fn skips(
        &self,
        key: ItemKey,
        duration: Duration,
        language: Language,
        now: i64,
    ) -> Result<Vec<Timestamp>, Error> {
        if self.skip_errors.get(&key, now).is_some() {
            return Err(Error::RecentlyFailed);
        }
        let Some(_running) = Running::claim(&self.skips_running, key) else {
            self.skips_running.released(key).await;
            return Err(Error::Pending);
        };
        let started = std::time::Instant::now();
        let result = self.look_up_skips(key, duration, language, now).await;
        if result.as_ref().is_err_and(Error::remembered) {
            let elapsed = i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX);
            self.skip_errors
                .insert(key, (), now.saturating_add(elapsed));
        }
        result
    }

    async fn look_up_skips(
        &self,
        key: ItemKey,
        duration: Duration,
        language: Language,
        now: i64,
    ) -> Result<Vec<Timestamp>, Error> {
        if self.skips.paused(now) {
            return Err(Error::Limited(None));
        }
        match key {
            ItemKey::Movie(id) => {
                let details = self.details(key, language, now).await.ok();
                let mapping = self.mapping();
                let anime = mapping.movie(id);
                let lookup = MovieLookup {
                    tmdb_id: Some(id),
                    imdb_id: details
                        .as_ref()
                        .and_then(|details| details.external.imdb.clone())
                        .or_else(|| anime.and_then(|ids| ids.imdb.clone())),
                    tvdb_id: details
                        .as_ref()
                        .and_then(|details| details.external.tvdb)
                        .or_else(|| anime.and_then(|ids| ids.tvdb)),
                    anilist_id: anime.and_then(|ids| ids.anilist),
                    season: None,
                    episode: None,
                    duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                };
                let response = self
                    .skips
                    .lookup(&self.skips.movies, lookup, now, |body| {
                        self.source.skipme(MOVIES_PATH, body)
                    })
                    .await?;
                Ok(response.map_or_else(Vec::new, |response| movie_marks(&response, duration)))
            }
            ItemKey::Episode {
                show,
                season,
                episode,
            } => {
                let series = match self.series.get(&show, now) {
                    Some(series) => series,
                    None => self.shared_series(show, language, now).await?,
                };
                Ok(series.map_or_else(Vec::new, |series| {
                    episode_marks(&series, season, episode, duration)
                }))
            }
            _ => Ok(Vec::new()),
        }
    }

    async fn shared_series(
        &self,
        show: u32,
        language: Language,
        now: i64,
    ) -> Result<Option<Arc<SeriesResponse>>, Error> {
        let shared = ItemKey::Show(show);
        if self.series_errors.get(&show, now).is_some() && self.series.get(&show, now).is_none() {
            return Err(Error::RecentlyFailed);
        }
        let claim = Running::claim(&self.series_running, shared);
        if claim.is_none() {
            self.series_running.released(shared).await;
            if let Some(series) = self.series.get(&show, now) {
                return Ok(series);
            }
            if self.series_errors.get(&show, now).is_some() {
                return Err(Error::RecentlyFailed);
            }
        }
        let series = match self.series_skips(show, language, now).await {
            Ok(series) => series,
            Err(error) => {
                if error.remembered() {
                    self.series_errors.insert(show, (), now);
                }
                return Err(error);
            }
        };
        self.series.insert(show, series.clone(), now);
        drop(claim);
        Ok(series)
    }

    async fn series_skips(
        &self,
        show: u32,
        language: Language,
        now: i64,
    ) -> Result<Option<Arc<SeriesResponse>>, Error> {
        let details = self.details(ItemKey::Show(show), language, now).await.ok();
        let mapping = self.mapping();
        let anime = mapping.show(show);
        let lookup = ShowLookup {
            tvdb_series_id: details
                .as_ref()
                .and_then(|details| details.external.tvdb)
                .or_else(|| anime.and_then(|ids| ids.tvdb)),
            tmdb_id: Some(show),
            imdb_series_id: details
                .as_ref()
                .and_then(|details| details.external.imdb.clone())
                .or_else(|| anime.and_then(|ids| ids.imdb.clone())),
            anilist_id: anime.and_then(|ids| ids.anilist),
        };
        let response = self
            .skips
            .lookup(&self.skips.shows, lookup, now, |body| {
                self.source.skipme(SHOWS_PATH, body)
            })
            .await?;
        Ok(response.map(Arc::new))
    }

    pub async fn image(
        &self,
        kind: ImageKind,
        file: &str,
        width: Option<u32>,
        original: bool,
        now: i64,
    ) -> Result<Option<Bytes>, Error> {
        let Some(declared) = content_type(file) else {
            return Ok(None);
        };
        let size = kind.size(width, original);
        let cache_key = (size, file.to_owned());
        if let Some(bytes) = self.images.get(&cache_key, now) {
            return Ok(Some(bytes));
        }
        let store = self.stored_images.get().cloned();
        if let Some(store) = store.clone()
            && let Some(bytes) = self.stored_image(store, size, file, declared).await
        {
            if bytes.len() <= MAX_CACHED_IMAGE {
                self.images.insert(cache_key, bytes.clone(), now);
            }
            return Ok(Some(bytes));
        }
        let _permit = self
            .image_fetches
            .acquire()
            .await
            .map_err(|_| Error::RecentlyFailed)?;
        if let Some(bytes) = self.images.get(&cache_key, now) {
            return Ok(Some(bytes));
        }
        let found = self.source.image(size, file).await?;
        if let (Some(store), Some(bytes)) = (store, found.clone())
            && served_type(&bytes, declared).is_some()
            && let Ok(kibibytes) = u32::try_from(bytes.len().div_ceil(KIBIBYTE))
            && let Ok(pending) =
                Arc::clone(&self.pending_image_writes).try_acquire_many_owned(kibibytes)
        {
            let writers = Arc::clone(&self.image_writers);
            let name = file.to_owned();
            drop(tokio::spawn(async move {
                if let Ok(writing) = writers.acquire_owned().await {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = store.write(size, &name, &bytes);
                        drop(writing);
                    })
                    .await;
                }
                drop(pending);
            }));
        }
        match found {
            Some(bytes) if bytes.len() <= MAX_CACHED_IMAGE => {
                let exact = Bytes::copy_from_slice(&bytes);
                self.images.insert(cache_key, exact.clone(), now);
                Ok(Some(exact))
            }
            other => Ok(other),
        }
    }

    async fn stored_image(
        &self,
        store: Arc<ImageStore>,
        size: &'static str,
        file: &str,
        declared: &'static str,
    ) -> Option<Bytes> {
        let _permit = self.stored_image_reads.acquire().await.ok()?;
        let name = file.to_owned();
        tokio::task::spawn_blocking(move || {
            let bytes = store.read(size, &name)?;
            if served_type(&bytes, declared).is_some() {
                Some(bytes)
            } else {
                store.remove(size, &name);
                None
            }
        })
        .await
        .ok()
        .flatten()
    }

    pub fn mapping(&self) -> Arc<Mapping> {
        read(&self.mapping)
    }

    pub async fn settle_image_writes(&self) {
        drop(
            self.pending_image_writes
                .acquire_many(PENDING_IMAGE_KIBIBYTES)
                .await,
        );
    }

    pub fn store_images(&self, store: ImageStore) -> bool {
        self.stored_images.set(Arc::new(store)).is_ok()
    }

    pub fn libraries(&self) -> Arc<Libraries> {
        read(&self.libraries)
    }

    pub fn libraries_due(&self, now: i64) -> i64 {
        let libraries = self.libraries();
        let interval = lifetime();
        LibraryKind::ALL
            .into_iter()
            .map(|kind| {
                let library = libraries.get(kind);
                match library.refreshed {
                    Some(refreshed) if library.complete => refreshed
                        .saturating_add(interval)
                        .min(now.saturating_add(interval)),
                    _ => now,
                }
            })
            .min()
            .unwrap_or(now)
    }

    fn restore_libraries(&self, restored: Libraries) -> usize {
        let current = self.libraries();
        if LibraryKind::ALL
            .into_iter()
            .any(|kind| current.get(kind).refreshed.is_some())
        {
            return 0;
        }
        let titles = snapshot::titles(&restored);
        let index = index_of(&restored);
        write(&self.libraries, restored);
        write(&self.index, index);
        titles
    }

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value, Error> {
        self.source.tmdb(path, query).await?.ok_or(Error::NotFound)
    }

    async fn localized(
        &self,
        path: &str,
        appends: &str,
        language: Language,
    ) -> Result<(Value, Option<Value>), Error> {
        let images = image_languages(language);
        let mut query = vec![
            ("language", language_code(language)),
            ("include_image_language", images),
            ("include_video_language", images),
        ];
        if !appends.is_empty() {
            query.push(("append_to_response", appends));
        }
        if language == Language::En {
            return Ok((self.get(path, &query).await?, None));
        }
        let english = [("language", language_code(Language::En))];
        let (primary, fallback) =
            tokio::join!(self.get(path, &query), self.source.tmdb(path, &english));
        Ok((primary?, fallback.ok().flatten()))
    }

    async fn is_anime(&self, item: &Summary, now: i64) -> Result<bool, Error> {
        match verdict(&item.genres, &item.original_language, None) {
            Verdict::Anime => Ok(true),
            Verdict::NotAnime => Ok(false),
            Verdict::NeedKeywords => {
                if let Some(flag) = self.anime_flags.get(&item.key, now) {
                    return Ok(flag);
                }
                if self.anime_errors.get(&item.key, now).is_some() {
                    return Err(Error::Transport("the keywords failed recently".to_owned()));
                }
                let path = format!("{}/{}/keywords", item.kind().path(), item.id());
                let keywords = match self.source.tmdb(&path, &[]).await {
                    Ok(Some(value)) => tmdb::keywords(&value),
                    Ok(None) => Vec::new(),
                    Err(error) => {
                        if error.remembered() {
                            self.anime_errors.insert(item.key, (), now);
                        }
                        return Err(error);
                    }
                };
                let flag = verdict(&item.genres, &item.original_language, Some(&keywords))
                    == Verdict::Anime;
                self.anime_flags.insert(item.key, flag, now);
                Ok(flag)
            }
        }
    }

    async fn classify(
        &self,
        items: &mut [Summary],
        now: i64,
        when_unknown: impl Fn(&Summary) -> bool,
    ) {
        let flags = join::all(items.iter().map(|item| self.is_anime(item, now)).collect()).await;
        for (item, flag) in items.iter_mut().zip(flags) {
            item.anime = flag.unwrap_or_else(|_| when_unknown(item));
        }
    }

    pub async fn visible(
        &self,
        mut items: Vec<Summary>,
        anime_visible: bool,
        now: i64,
    ) -> Vec<Summary> {
        if anime_visible {
            return items;
        }
        self.classify(&mut items, now, |_| true).await;
        items.retain(|item| !item.anime);
        items
    }

    pub async fn details(
        &self,
        key: ItemKey,
        language: Language,
        now: i64,
    ) -> Result<Arc<Details>, Error> {
        let (kind, id) = title_parts(key)?;
        if let Some(details) = self.details.get(&(key, language), now) {
            return Ok(details);
        }
        if self.detail_errors.get(&(key, language), now).is_some() {
            return Err(Error::RecentlyFailed);
        }
        self.details_flights
            .run((key, language), || {
                self.fetch_details(key, kind, id, language, now)
            })
            .await
    }

    async fn fetch_details(
        &self,
        key: ItemKey,
        kind: Kind,
        id: u32,
        language: Language,
        now: i64,
    ) -> Result<Arc<Details>, Error> {
        if let Some(details) = self.details.get(&(key, language), now) {
            return Ok(details);
        }
        if self.detail_errors.get(&(key, language), now).is_some() {
            return Err(Error::RecentlyFailed);
        }
        let appends = match kind {
            Kind::Movie => MOVIE_APPENDS,
            Kind::Show => SHOW_APPENDS,
        };
        let path = format!("{}/{id}", kind.path());
        let (value, fallback) = match self.localized(&path, appends, language).await {
            Ok(found) => found,
            Err(error) => {
                if error.remembered() {
                    self.detail_errors.insert((key, language), (), now);
                }
                return Err(error);
            }
        };
        let mut details = tmdb::details(&value, kind, fallback.as_ref(), language)
            .ok_or(Error::Malformed("the details have no ID"))?;
        if let Some(fallback) = &fallback {
            readable_title(&mut details.summary, &tmdb::title(fallback, kind), language);
        }
        let mapping = self.mapping();
        details.anime_ids = match kind {
            Kind::Movie => mapping.movie(id).cloned(),
            Kind::Show => mapping.show(id).cloned(),
        };
        self.anime_flags.insert(key, details.summary.anime, now);
        if kind == Kind::Movie {
            self.releases.insert(key, details.release.clone(), now);
        }
        let details = Arc::new(details);
        self.details
            .insert((key, language), Arc::clone(&details), now);
        Ok(details)
    }

    pub async fn season(
        &self,
        show: u32,
        number: u16,
        language: Language,
        now: i64,
    ) -> Result<Arc<Season>, Error> {
        let cache_key = (show, number, language);
        if let Some(season) = self.seasons.get(&cache_key, now) {
            return Ok(season);
        }
        self.season_flights
            .run(cache_key, || self.fetch_season(cache_key, now))
            .await
    }

    async fn fetch_season(
        &self,
        cache_key: (u32, u16, Language),
        now: i64,
    ) -> Result<Arc<Season>, Error> {
        if let Some(season) = self.seasons.get(&cache_key, now) {
            return Ok(season);
        }
        let (show, number, language) = cache_key;
        let path = format!("tv/{show}/season/{number}");
        let (value, fallback) = self.localized(&path, "", language).await?;
        let season = Arc::new(
            tmdb::season(&value, show, fallback.as_ref())
                .ok_or(Error::Malformed("the season has no number"))?,
        );
        self.seasons.insert(cache_key, Arc::clone(&season), now);
        Ok(season)
    }

    pub async fn episode(
        &self,
        show: u32,
        season: u16,
        episode: u16,
        language: Language,
        now: i64,
    ) -> Result<Episode, Error> {
        self.season(show, season, language, now)
            .await?
            .episodes
            .iter()
            .find(|candidate| candidate.number == episode)
            .cloned()
            .ok_or(Error::NotFound)
    }

    pub async fn person(
        &self,
        id: u32,
        language: Language,
        now: i64,
    ) -> Result<Arc<Person>, Error> {
        if let Some(person) = self.people.get(&(id, language), now) {
            return Ok(person);
        }
        self.person_flights
            .run((id, language), || self.fetch_person(id, language, now))
            .await
    }

    async fn fetch_person(
        &self,
        id: u32,
        language: Language,
        now: i64,
    ) -> Result<Arc<Person>, Error> {
        if let Some(person) = self.people.get(&(id, language), now) {
            return Ok(person);
        }
        let path = format!("person/{id}");
        let (value, fallback) = self.localized(&path, PERSON_APPENDS, language).await?;
        let person = tmdb::person(&value, fallback.as_ref())
            .ok_or(Error::Malformed("the person has no ID"))?;
        let person = Arc::new(person);
        self.people.insert((id, language), Arc::clone(&person), now);
        Ok(person)
    }

    pub async fn genres(
        &self,
        kind: Kind,
        language: Language,
        now: i64,
    ) -> Result<Arc<[Genre]>, Error> {
        if let Some(genres) = self.genres.get(&(kind, language), now) {
            return Ok(genres);
        }
        if self.genre_errors.get(&(kind, language), now).is_some() {
            return Err(Error::RecentlyFailed);
        }
        let path = format!("genre/{}/list", kind.path());
        let (value, fallback) = match self.localized(&path, "", language).await {
            Ok(found) => found,
            Err(error) => {
                if error.remembered() {
                    self.genre_errors.insert((kind, language), (), now);
                }
                return Err(error);
            }
        };
        let english_name = |id: u32| {
            fallback
                .as_ref()?
                .get("genres")?
                .as_array()?
                .iter()
                .find(|genre| genre.get("id").and_then(Value::as_u64) == Some(u64::from(id)))?
                .get("name")?
                .as_str()
                .map(str::to_owned)
        };
        let genres: Arc<[Genre]> = value
            .get("genres")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|genre| {
                let id = u32::try_from(genre.get("id")?.as_u64()?).ok()?;
                let name = genre
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .or_else(|| english_name(id))?;
                Some(Genre { id, name })
            })
            .collect();
        self.genres
            .insert((kind, language), Arc::clone(&genres), now);
        Ok(genres)
    }

    pub async fn search(
        &self,
        term: &str,
        language: Language,
        anime_visible: bool,
        now: i64,
    ) -> Result<Vec<SearchHit>, Error> {
        let term = term.trim();
        if term.is_empty() {
            return Ok(Vec::new());
        }
        let value = self
            .get(
                "search/multi",
                &[
                    ("query", term),
                    ("language", language_code(language)),
                    ("include_adult", "false"),
                    ("page", "1"),
                ],
            )
            .await?;
        let mut hits = Vec::new();
        for item in value
            .get("results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if item.get("media_type").and_then(Value::as_str) == Some("person") {
                let id = item
                    .get("id")
                    .and_then(Value::as_u64)
                    .and_then(|id| u32::try_from(id).ok());
                if let Some(id) = id {
                    hits.push(SearchHit::Person {
                        id,
                        name: item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        profile: item
                            .get("profile_path")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    });
                }
                continue;
            }
            if let Some(summary) = tmdb::summary(item, None, None) {
                hits.push(SearchHit::Title(Box::new(summary)));
            }
        }
        if !anime_visible {
            let titles: Vec<Summary> = hits
                .iter()
                .filter_map(|hit| match hit {
                    SearchHit::Title(summary) => Some(Summary::clone(summary)),
                    SearchHit::Person { .. } => None,
                })
                .collect();
            let shown: HashSet<ItemKey> = self
                .visible(titles, false, now)
                .await
                .iter()
                .map(|summary| summary.key)
                .collect();
            hits.retain(|hit| match hit {
                SearchHit::Title(summary) => shown.contains(&summary.key),
                SearchHit::Person { .. } => true,
            });
        }
        Ok(hits)
    }

    pub async fn similar(
        &self,
        key: ItemKey,
        language: Language,
        anime_visible: bool,
        now: i64,
    ) -> Result<Vec<Summary>, Error> {
        let details = self.details(key, language, now).await?;
        let mut seen = HashSet::new();
        let items: Vec<Summary> = details
            .recommendations
            .iter()
            .chain(&details.similar)
            .filter(|item| seen.insert(item.key))
            .cloned()
            .collect();
        Ok(self.visible(items, anime_visible, now).await)
    }

    pub fn indexed(&self, key: ItemKey) -> Option<Arc<Localized>> {
        read(&self.index).get(&key).cloned()
    }

    pub async fn summary(
        &self,
        key: ItemKey,
        language: Language,
        now: i64,
    ) -> Result<Summary, Error> {
        if let Some(localized) = self.indexed(key) {
            return Ok(localized.get(language).clone());
        }
        Ok(self.details(key, language, now).await?.summary.clone())
    }

    pub fn library(&self, kind: LibraryKind, language: Language, query: &Query) -> Page {
        let libraries = self.libraries();
        let items = libraries
            .get(kind)
            .items
            .iter()
            .map(|item| item.get(language))
            .collect();
        library::run(items, query)
    }

    pub async fn user_library(
        &self,
        kind: LibraryKind,
        language: Language,
        extra: &[ItemKey],
        query: &Query,
        now: i64,
    ) -> Page {
        self.user_libraries(&[kind], language, extra, query, now)
            .await
    }

    pub async fn user_libraries(
        &self,
        kinds: &[LibraryKind],
        language: Language,
        extra: &[ItemKey],
        query: &Query,
        now: i64,
    ) -> Page {
        let libraries = self.libraries();
        let listed: Vec<&Localized> = kinds
            .iter()
            .flat_map(|kind| libraries.get(*kind).items.iter().map(AsRef::as_ref))
            .collect();
        let mut present: HashSet<ItemKey> = HashSet::new();
        let mut items: Vec<&Summary> = Vec::new();
        for item in listed {
            if present.insert(item.english().key) {
                items.push(item.get(language));
            }
        }
        let wanted = |key: &ItemKey| {
            !present.contains(key)
                && title_parts(*key)
                    .is_ok_and(|(kind, _)| query.kind.is_none_or(|wanted| wanted == kind))
                && query.only.as_ref().is_none_or(|only| only.contains(key))
                && !query.except.contains(key)
        };
        let mut seen = HashSet::new();
        let missing: Vec<ItemKey> = extra
            .iter()
            .copied()
            .filter(|key| wanted(key) && seen.insert(*key))
            .take(MAX_EXTRA_TITLES)
            .collect();
        let found = join::all(
            missing
                .iter()
                .map(|key| self.summary(*key, language, now))
                .collect(),
        )
        .await;
        let mut added = Vec::new();
        for summary in found.into_iter().flatten() {
            if kinds.contains(&library::library_for(&summary)) && present.insert(summary.key) {
                added.push(summary);
            }
        }
        items.extend(&added);
        library::run(items, query)
    }

    pub async fn latest(
        &self,
        kinds: &[LibraryKind],
        language: Language,
        query: &Query,
        now: i64,
    ) -> Vec<Summary> {
        let wanted = query
            .limit
            .unwrap_or(MAX_RELEASE_CHECKS)
            .min(MAX_RELEASE_CHECKS);
        if wanted == 0 {
            return Vec::new();
        }
        let candidates = self
            .user_libraries(kinds, language, &[], &release_candidates(query, now), now)
            .await
            .items;
        let mut found = Vec::with_capacity(wanted);
        for batch in candidates.chunks(wanted) {
            let released = join::all(
                batch
                    .iter()
                    .map(|summary| self.released(summary, language, now))
                    .collect(),
            )
            .await;
            found.extend(
                batch
                    .iter()
                    .zip(released)
                    .filter(|(_, released)| *released)
                    .map(|(summary, _)| summary.clone())
                    .take(wanted - found.len()),
            );
            if found.len() == wanted {
                break;
            }
        }
        found
    }

    pub async fn warm_releases(&self, now: i64) -> WarmedReleases {
        let movies = Query {
            kind: Some(Kind::Movie),
            ..Query::default()
        };
        let candidates = self
            .user_libraries(
                &RELEASE_LIBRARIES,
                Language::En,
                &[],
                &release_candidates(&movies, now),
                now,
            )
            .await
            .items;
        let recent = lifetime() / RECENT_RELEASE_SHARE;
        let (known, stale): (Vec<Summary>, Vec<Summary>) =
            candidates.into_iter().partition(|summary| {
                self.releases
                    .age(&summary.key, now)
                    .is_some_and(|age| age < recent)
            });
        let mut warmed = WarmedReleases {
            known: known.len(),
            checked: 0,
            unreachable: 0,
        };
        for batch in stale.chunks(RELEASE_WARM_BATCH) {
            let found = join::all(
                batch
                    .iter()
                    .map(|summary| self.details(summary.key, Language::En, now))
                    .collect(),
            )
            .await;
            for details in found {
                match details {
                    Ok(details) => {
                        self.releases
                            .insert(details.summary.key, details.release.clone(), now);
                        warmed.known += 1;
                        warmed.checked += 1;
                    }
                    Err(Error::Unreachable(_)) => warmed.unreachable += 1,
                    Err(_) => {}
                }
            }
        }
        warmed
    }

    async fn released(&self, summary: &Summary, language: Language, now: i64) -> bool {
        if summary.kind() == Kind::Show {
            return true;
        }
        if let Some(release) = self.releases.get(&summary.key, now) {
            return release.movie_released(summary.date.as_ref(), now);
        }
        match self.details(summary.key, language, now).await {
            Ok(details) => details.released(now),
            Err(_) => model::long_after_cinema(summary.date.as_ref(), now),
        }
    }

    pub async fn refresh_mapping(&self) -> Result<FetchedMapping, Error> {
        let bytes = self.source.mapping().await?;
        let parsed = bytes.clone();
        let mapping = tokio::task::spawn_blocking(move || Mapping::parse(&parsed))
            .await
            .map_err(|_| Error::Malformed("the mapping parser stopped"))?
            .map_err(|_| Error::Malformed("the mapping is not valid JSON"))?;
        if mapping.is_empty() {
            return Err(Error::Malformed("the mapping is empty"));
        }
        let entries = mapping.len();
        write(&self.mapping, mapping);
        Ok(FetchedMapping { entries, bytes })
    }

    async fn list_page(
        &self,
        path: &str,
        page: u32,
        previous: &Index,
        now: i64,
    ) -> Result<ListedPage, Error> {
        let kind = library::list_kind(path);
        let page_text = page.to_string();
        let queries: Vec<[(&str, &str); 2]> = Language::ALL
            .iter()
            .map(|language| {
                [
                    ("language", language_code(*language)),
                    ("page", page_text.as_str()),
                ]
            })
            .collect();
        let answers = join::all(queries.iter().map(|query| self.get(path, query)).collect()).await;
        let mut english = None;
        let mut others: Vec<(Language, Vec<Summary>)> = Vec::new();
        let mut partial = false;
        for (language, answer) in Language::ALL.iter().copied().zip(answers) {
            match (language, answer) {
                (Language::En, answer) => english = Some(tmdb::list_page(&answer?, Some(kind))),
                (_, Ok(value)) => {
                    others.push((language, tmdb::list_page(&value, Some(kind)).items))
                }
                (_, Err(_)) => partial = true,
            }
        }
        let english = english.ok_or(Error::Malformed("no English list page"))?;
        let mut summaries = english.items;
        self.classify(&mut summaries, now, |item| {
            previous
                .get(&item.key)
                .is_none_or(|known| known.english().anime)
        })
        .await;
        let mut items = Vec::with_capacity(summaries.len());
        for summary in summaries {
            let localized: Vec<(Language, Summary)> = others
                .iter()
                .filter_map(|(language, page)| {
                    let mut other = page.iter().find(|other| other.key == summary.key)?.clone();
                    other.anime = summary.anime;
                    if other.overview.is_empty() {
                        other.overview.clone_from(&summary.overview);
                    }
                    if other.title.is_empty() {
                        other.set_title(&summary.title);
                    }
                    readable_title(&mut other, &summary.title, *language);
                    Some((*language, other))
                })
                .collect();
            items.push(Localized::new(summary, localized));
        }
        Ok(ListedPage {
            items,
            total_pages: english.total_pages,
            partial,
        })
    }

    async fn list_page_retried(
        &self,
        path: &str,
        page: u32,
        previous: &Index,
        now: i64,
    ) -> Result<ListedPage, Error> {
        let mut result = self.list_page(path, page, previous, now).await;
        for _ in 1..PAGE_ATTEMPTS {
            if result.is_ok() {
                break;
            }
            result = self.list_page(path, page, previous, now).await;
        }
        result
    }

    pub async fn refresh_libraries(&self, now: i64) -> Result<LibraryCounts, Error> {
        let groups: [(LibraryKind, &[&str]); 3] = [
            (LibraryKind::Movies, MOVIES),
            (LibraryKind::Shows, SHOWS),
            (LibraryKind::Anime, ANIME),
        ];
        let previous = self.libraries();
        let previous_index = read(&self.index);
        let mut libraries = Libraries::default();
        let mut seen: HashSet<ItemKey> = HashSet::new();
        let mut failed: HashSet<LibraryKind> = HashSet::new();
        let mut incomplete: HashSet<LibraryKind> = HashSet::new();
        let mut counts = LibraryCounts::default();
        let mut last_error = None;
        for (target, paths) in groups {
            let mut exhausted = vec![false; paths.len()];
            let mut idle = vec![0usize; paths.len()];
            let mut totals: Vec<Option<u32>> = vec![None; paths.len()];
            let mut first = 1u32;
            let ahead = pages_ahead(paths.len());
            let full = |libraries: &Libraries, kind: LibraryKind| {
                libraries.get(kind).items.len() >= ITEM_CAP
            };
            while !full(&libraries, target)
                && exhausted.contains(&false)
                && first <= TMDB_PAGE_LIMIT
            {
                let window = if totals.contains(&None) { 1 } else { ahead };
                let last = first.saturating_add(window - 1).min(TMDB_PAGE_LIMIT);
                let exhausted_now = &exhausted;
                let totals_now = &totals;
                let wanted: Vec<(u32, usize)> = (first..=last)
                    .flat_map(|page| {
                        (0..paths.len())
                            .filter(move |position| {
                                !exhausted_now[*position]
                                    && totals_now[*position].is_none_or(|total| page <= total)
                            })
                            .map(move |position| (page, position))
                    })
                    .collect();
                let fetched = join::all(
                    wanted
                        .iter()
                        .map(|(page, position)| {
                            self.list_page_retried(paths[*position], *page, &previous_index, now)
                        })
                        .collect(),
                )
                .await;
                for ((page, position), result) in wanted.into_iter().zip(fetched) {
                    if exhausted[position] || full(&libraries, target) {
                        continue;
                    }
                    match result {
                        Ok(ListedPage {
                            items,
                            total_pages,
                            partial,
                        }) => {
                            totals[position] = Some(total_pages);
                            if partial {
                                counts.partial_pages += 1;
                                incomplete.insert(target);
                                incomplete.insert(LibraryKind::Anime);
                            }
                            if page >= total_pages || items.is_empty() {
                                exhausted[position] = true;
                            }
                            let mut added_to_target = 0usize;
                            for item in items {
                                let key = item.english().key;
                                let kind = library::library_for(item.english());
                                if seen.contains(&key) || full(&libraries, kind) {
                                    continue;
                                }
                                seen.insert(key);
                                libraries.get_mut(kind).items.push(Arc::new(item));
                                if kind == target {
                                    added_to_target += 1;
                                }
                            }
                            if added_to_target == 0 {
                                idle[position] += 1;
                                if idle[position] >= MAX_IDLE_PAGES {
                                    exhausted[position] = true;
                                }
                            } else {
                                idle[position] = 0;
                            }
                        }
                        Err(error) => {
                            exhausted[position] = true;
                            totals[position] = Some(0);
                            failed.insert(target);
                            failed.insert(LibraryKind::Anime);
                            counts.failed_pages += 1;
                            last_error = Some(error);
                        }
                    }
                }
                first = last.saturating_add(1);
            }
        }
        if seen.is_empty() {
            return Err(last_error.unwrap_or(Error::Malformed("the lists are empty")));
        }
        let mut restored = Vec::new();
        for kind in LibraryKind::ALL {
            let old = previous.get(kind);
            let library = libraries.get_mut(kind);
            if failed.contains(&kind) && old.items.len() > library.items.len() {
                library.items.clone_from(&old.items);
                library.refreshed = old.refreshed;
                library.complete = old.complete;
                restored.push(kind);
            } else {
                library.refreshed = Some(now);
                library.complete = !failed.contains(&kind) && !incomplete.contains(&kind);
            }
        }
        let fresh: HashSet<ItemKey> = LibraryKind::ALL
            .into_iter()
            .filter(|kind| !restored.contains(kind))
            .flat_map(|kind| {
                libraries
                    .get(kind)
                    .items
                    .iter()
                    .map(|item| item.english().key)
            })
            .collect();
        for kind in restored {
            libraries
                .get_mut(kind)
                .items
                .retain(|item| !fresh.contains(&item.english().key));
        }
        let index = index_of(&libraries);
        counts.movies = libraries.movies.items.len();
        counts.shows = libraries.shows.items.len();
        counts.anime = libraries.anime.items.len();
        write(&self.libraries, libraries);
        write(&self.index, index);
        Ok(counts)
    }

    pub async fn following(
        &self,
        show: u32,
        season: u16,
        episode: u16,
        language: Language,
        now: i64,
    ) -> Option<Episode> {
        let details = self
            .details(ItemKey::Show(show), language, now)
            .await
            .ok()?;
        let played = HashSet::new();
        let today = date(now);
        let context = NextUpContext {
            played: &played,
            language,
            today: &today,
            now,
        };
        self.next_episode(&details, season, episode, &context).await
    }

    async fn next_episode(
        &self,
        show: &Details,
        season: u16,
        episode: u16,
        context: &NextUpContext<'_>,
    ) -> Option<Episode> {
        let NextUpContext {
            played,
            language,
            today,
            now,
        } = *context;
        let id = show.summary.id();
        let mut seasons: Vec<u16> = show
            .seasons
            .iter()
            .map(|summary| summary.number)
            .filter(|number| *number > 0 && *number >= season)
            .collect();
        seasons.sort_unstable();
        seasons.dedup();
        let mut after = episode;
        for number in seasons.into_iter().take(MAX_NEXT_UP_SEASONS) {
            let Ok(data) = self.season(id, number, language, now).await else {
                return None;
            };
            let mut episodes: Vec<&Episode> = data
                .episodes
                .iter()
                .filter(|candidate| number > season || candidate.number > after)
                .collect();
            episodes.sort_by_key(|candidate| candidate.number);
            if let Some(candidate) = episodes
                .into_iter()
                .find(|candidate| !played.contains(&candidate.key()))
            {
                let aired = candidate.date.as_deref().is_some_and(|date| date <= today);
                return aired.then(|| candidate.clone());
            }
            after = 0;
        }
        None
    }

    pub async fn next_up(
        &self,
        watched: &[(ItemKey, WatchState)],
        language: Language,
        anime_visible: bool,
        limit: usize,
        now: i64,
    ) -> Vec<Episode> {
        let played: HashSet<ItemKey> = watched
            .iter()
            .filter(|(_, state)| state.played)
            .map(|(key, _)| *key)
            .collect();
        let mut shows: HashMap<u32, Progress> = HashMap::new();
        for (key, state) in watched {
            let ItemKey::Episode {
                show,
                season,
                episode,
            } = *key
            else {
                continue;
            };
            if !state.played || season == 0 {
                continue;
            }
            let time = state.last_played.unwrap_or(0);
            let progress = shows.entry(show).or_insert(Progress {
                last_played: time,
                latest: (season, episode),
            });
            progress.last_played = progress.last_played.max(time);
            progress.latest = progress.latest.max((season, episode));
        }
        let mut shows: Vec<(u32, Progress)> = shows.into_iter().collect();
        shows.sort_by_key(|(show, progress)| (std::cmp::Reverse(progress.last_played), *show));
        let today = date(now);
        let context = NextUpContext {
            played: &played,
            language,
            today: &today,
            now,
        };
        let mut found = Vec::new();
        let budget = limit.saturating_add(LOOKUP_SLACK);
        for (show, Progress { latest, .. }) in shows.into_iter().take(budget) {
            let (season, episode) = latest;
            if found.len() >= limit {
                break;
            }
            let Ok(details) = self.details(ItemKey::Show(show), language, now).await else {
                continue;
            };
            if details.summary.anime && !anime_visible {
                continue;
            }
            if let Some(next) = self.next_episode(&details, season, episode, &context).await {
                found.push(next);
            }
        }
        found
    }

    pub async fn because_you_watched(
        &self,
        recent: &[ItemKey],
        language: Language,
        anime_visible: bool,
        rows: usize,
        now: i64,
    ) -> Vec<(Summary, Vec<Summary>)> {
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        let mut lookups = 0;
        let budget = rows.saturating_add(LOOKUP_SLACK);
        for key in recent {
            if found.len() >= rows || lookups >= budget {
                break;
            }
            let title = match *key {
                ItemKey::Movie(_) | ItemKey::Show(_) => *key,
                ItemKey::Season { show, .. } | ItemKey::Episode { show, .. } => ItemKey::Show(show),
                _ => continue,
            };
            if !seen.insert(title) {
                continue;
            }
            lookups += 1;
            let Ok(details) = self.details(title, language, now).await else {
                continue;
            };
            if details.summary.anime && !anime_visible {
                continue;
            }
            let items = self
                .visible(details.recommendations.clone(), anime_visible, now)
                .await;
            if !items.is_empty() {
                found.push((details.summary.clone(), items));
            }
        }
        found
    }

    pub fn anime_episode(
        &self,
        show: u32,
        season: u16,
        episode: u16,
    ) -> Option<(AnimeIds, Numbering)> {
        let mapping = self.mapping();
        let found = mapping.episode(show, season, episode)?;
        Some((found.ids.clone(), found.numbering))
    }
}

#[cfg(test)]
mod tests;
