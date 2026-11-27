mod anime;
mod cache;
mod key;
mod library;
mod model;
mod time;
mod tmdb;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, RwLock};

use crabby_config::Language;
use crabby_config::library::{ANIME, ITEM_CAP, MOVIES, REFRESH, SHOWS};
use crabby_store::WatchState;
use serde_json::Value;

pub use anime::{AnimeEpisode, AnimeIds, Mapping, Numbering, Verdict, verdict};
pub use key::{Guid, ItemKey, Kind, LibraryKind};
pub use library::{Libraries, Library, Localized, Page, Query, Sort, sort_name};
pub use model::{
    Credit, Details, Episode, ExternalIds, Genre, Images, Person, Role, SearchHit, Season,
    SeasonSummary, Summary,
};
pub use time::{date, iso8601};
pub use tmdb::{Live, Source};

use cache::Cache;
use tmdb::{image_languages, language_code};

const DETAILS_CAPACITY: usize = 4096;
const SEASONS_CAPACITY: usize = 2048;
const PEOPLE_CAPACITY: usize = 1024;
const GENRES_CAPACITY: usize = 16;
const FLAGS_CAPACITY: usize = 65_536;
const TMDB_PAGE_LIMIT: u32 = 500;
const MAX_NEXT_UP_STEPS: usize = 64;
const MOVIE_APPENDS: &str =
    "credits,keywords,external_ids,recommendations,similar,release_dates,videos,images";
const SHOW_APPENDS: &str =
    "credits,keywords,external_ids,recommendations,similar,content_ratings,videos,images";
const PERSON_APPENDS: &str = "combined_credits,external_ids";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Transport(String),
    Malformed(&'static str),
    NotFound,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(reason) => write!(formatter, "the metadata request failed: {reason}"),
            Self::Malformed(reason) => write!(formatter, "the metadata is not valid: {reason}"),
            Self::NotFound => formatter.write_str("the item is not on TMDB"),
        }
    }
}

impl std::error::Error for Error {}

fn lifetime() -> i64 {
    i64::try_from(REFRESH.as_secs()).unwrap_or(i64::MAX)
}

struct NextUpContext<'a> {
    played: &'a HashSet<ItemKey>,
    language: Language,
    today: &'a str,
    now: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LibraryCounts {
    pub movies: usize,
    pub shows: usize,
    pub anime: usize,
    pub failed_pages: usize,
}

pub struct Meta<S> {
    source: S,
    mapping: RwLock<Arc<Mapping>>,
    libraries: RwLock<Arc<Libraries>>,
    index: RwLock<Arc<HashMap<ItemKey, Arc<Localized>>>>,
    details: Cache<(ItemKey, Language), Arc<Details>>,
    seasons: Cache<(u32, u16, Language), Arc<Season>>,
    people: Cache<(u32, Language), Arc<Person>>,
    genres: Cache<(Kind, Language), Arc<[Genre]>>,
    anime_flags: Cache<ItemKey, bool>,
}

fn read<T>(lock: &RwLock<Arc<T>>) -> Arc<T> {
    Arc::clone(&lock.read().unwrap_or_else(|poisoned| poisoned.into_inner()))
}

fn write<T>(lock: &RwLock<Arc<T>>, value: T) {
    *lock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(value);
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
            details: Cache::new(DETAILS_CAPACITY, lifetime),
            seasons: Cache::new(SEASONS_CAPACITY, lifetime),
            people: Cache::new(PEOPLE_CAPACITY, lifetime),
            genres: Cache::new(GENRES_CAPACITY, lifetime),
            anime_flags: Cache::new(FLAGS_CAPACITY, lifetime),
        }
    }

    pub fn mapping(&self) -> Arc<Mapping> {
        read(&self.mapping)
    }

    pub fn libraries(&self) -> Arc<Libraries> {
        read(&self.libraries)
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

    async fn is_anime(&self, item: &Summary, now: i64) -> bool {
        match verdict(&item.genres, &item.original_language, None) {
            Verdict::Anime => true,
            Verdict::NotAnime => false,
            Verdict::NeedKeywords => {
                if let Some(flag) = self.anime_flags.get(&item.key, now) {
                    return flag;
                }
                let path = format!("{}/{}/keywords", item.kind().path(), item.id());
                match self.get(&path, &[]).await {
                    Ok(value) => {
                        let keywords = tmdb::keywords(&value);
                        let flag = verdict(&item.genres, &item.original_language, Some(&keywords))
                            == Verdict::Anime;
                        self.anime_flags.insert(item.key, flag, now);
                        flag
                    }
                    Err(_) => true,
                }
            }
        }
    }

    async fn classify(&self, items: &mut [Summary], now: i64) {
        for item in items {
            item.anime = self.is_anime(item, now).await;
        }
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
        let appends = match kind {
            Kind::Movie => MOVIE_APPENDS,
            Kind::Show => SHOW_APPENDS,
        };
        let path = format!("{}/{id}", kind.path());
        let (value, fallback) = self.localized(&path, appends, language).await?;
        let mut details = tmdb::details(&value, kind, fallback.as_ref(), language)
            .ok_or(Error::Malformed("the details have no ID"))?;
        let mapping = self.mapping();
        details.anime_ids = match kind {
            Kind::Movie => mapping.movie(id).cloned(),
            Kind::Show => mapping.show(id).cloned(),
        };
        self.anime_flags.insert(key, details.summary.anime, now);
        self.classify(&mut details.recommendations, now).await;
        self.classify(&mut details.similar, now).await;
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
        let path = format!("person/{id}");
        let (value, fallback) = self.localized(&path, PERSON_APPENDS, language).await?;
        let mut person = tmdb::person(&value, fallback.as_ref())
            .ok_or(Error::Malformed("the person has no ID"))?;
        self.classify(&mut person.known_for, now).await;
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
        let path = format!("genre/{}/list", kind.path());
        let (value, fallback) = self.localized(&path, "", language).await?;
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
            let Some(mut summary) = tmdb::summary(item, None, None) else {
                continue;
            };
            summary.anime = self.is_anime(&summary, now).await;
            if anime_visible || !summary.anime {
                hits.push(SearchHit::Title(summary));
            }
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
        Ok(details
            .recommendations
            .iter()
            .chain(&details.similar)
            .filter(|item| anime_visible || !item.anime)
            .filter(|item| seen.insert(item.key))
            .cloned()
            .collect())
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
            .map(|item| item.get(language).clone())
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
        let libraries = self.libraries();
        let mut items: Vec<Summary> = libraries
            .get(kind)
            .items
            .iter()
            .map(|item| item.get(language).clone())
            .collect();
        let mut present: HashSet<ItemKey> = items.iter().map(|item| item.key).collect();
        for key in extra {
            if present.contains(key) || title_parts(*key).is_err() {
                continue;
            }
            let Ok(summary) = self.summary(*key, language, now).await else {
                continue;
            };
            if library::library_for(&summary) == kind {
                present.insert(*key);
                items.push(summary);
            }
        }
        library::run(items, query)
    }

    pub async fn refresh_mapping(&self) -> Result<usize, Error> {
        let bytes = self.source.mapping().await?;
        let mapping = tokio::task::spawn_blocking(move || Mapping::parse(&bytes))
            .await
            .map_err(|_| Error::Malformed("the mapping parser stopped"))?
            .map_err(|_| Error::Malformed("the mapping is not valid JSON"))?;
        if mapping.is_empty() {
            return Err(Error::Malformed("the mapping is empty"));
        }
        let count = mapping.len();
        write(&self.mapping, mapping);
        Ok(count)
    }

    async fn list_page(
        &self,
        path: &str,
        page: u32,
        now: i64,
    ) -> Result<(Vec<Localized>, u32), Error> {
        let kind = library::list_kind(path);
        let page_text = page.to_string();
        let english_query = [
            ("language", language_code(Language::En)),
            ("page", page_text.as_str()),
        ];
        let english = tmdb::list_page(&self.get(path, &english_query).await?, Some(kind));
        let mut others: Vec<(Language, Vec<Summary>)> = Vec::new();
        for language in Language::ALL
            .iter()
            .copied()
            .filter(|language| *language != Language::En)
        {
            let query = [
                ("language", language_code(language)),
                ("page", page_text.as_str()),
            ];
            if let Ok(value) = self.get(path, &query).await {
                others.push((language, tmdb::list_page(&value, Some(kind)).items));
            }
        }
        let mut items = Vec::with_capacity(english.items.len());
        for mut summary in english.items {
            summary.anime = self.is_anime(&summary, now).await;
            let localized: Vec<(Language, Summary)> = others
                .iter()
                .filter_map(|(language, page)| {
                    let mut other = page.iter().find(|other| other.key == summary.key)?.clone();
                    other.anime = summary.anime;
                    if other.overview.is_empty() {
                        other.overview.clone_from(&summary.overview);
                    }
                    if other.title.is_empty() {
                        other.title.clone_from(&summary.title);
                    }
                    Some((*language, other))
                })
                .collect();
            items.push(Localized::new(summary, localized));
        }
        Ok((items, english.total_pages))
    }

    pub async fn refresh_libraries(&self, now: i64) -> Result<LibraryCounts, Error> {
        let groups: [&[&str]; 3] = [MOVIES, SHOWS, ANIME];
        let mut libraries = Libraries::default();
        let mut index: HashMap<ItemKey, Arc<Localized>> = HashMap::new();
        let mut counts = LibraryCounts::default();
        let mut last_error = None;
        for paths in groups {
            let mut found = 0usize;
            let mut exhausted = vec![false; paths.len()];
            let mut page = 1u32;
            while found < ITEM_CAP && exhausted.contains(&false) && page <= TMDB_PAGE_LIMIT {
                for (position, path) in paths.iter().enumerate() {
                    if exhausted[position] || found >= ITEM_CAP {
                        continue;
                    }
                    match self.list_page(path, page, now).await {
                        Ok((items, total_pages)) => {
                            if page >= total_pages || items.is_empty() {
                                exhausted[position] = true;
                            }
                            for item in items {
                                let key = item.english().key;
                                if index.contains_key(&key) {
                                    continue;
                                }
                                let target =
                                    libraries.get_mut(library::library_for(item.english()));
                                if target.items.len() >= ITEM_CAP {
                                    continue;
                                }
                                let item = Arc::new(item);
                                target.items.push(Arc::clone(&item));
                                index.insert(key, item);
                                found += 1;
                            }
                        }
                        Err(error) => {
                            exhausted[position] = true;
                            counts.failed_pages += 1;
                            last_error = Some(error);
                        }
                    }
                }
                page += 1;
            }
        }
        if index.is_empty()
            && let Some(error) = last_error
        {
            return Err(error);
        }
        for kind in LibraryKind::ALL {
            libraries.get_mut(kind).refreshed = Some(now);
        }
        counts.movies = libraries.movies.items.len();
        counts.shows = libraries.shows.items.len();
        counts.anime = libraries.anime.items.len();
        write(&self.libraries, libraries);
        write(&self.index, index);
        Ok(counts)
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
        let mut after = episode;
        let mut steps = 0;
        for number in seasons {
            let Ok(data) = self.season(id, number, language, now).await else {
                return None;
            };
            let mut episodes: Vec<&Episode> = data
                .episodes
                .iter()
                .filter(|candidate| number > season || candidate.number > after)
                .collect();
            episodes.sort_by_key(|candidate| candidate.number);
            for candidate in episodes {
                steps += 1;
                if steps > MAX_NEXT_UP_STEPS {
                    return None;
                }
                if played.contains(&candidate.key()) {
                    continue;
                }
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
        let mut latest: HashMap<u32, (i64, u16, u16)> = HashMap::new();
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
            let entry = latest.entry(show).or_insert((time, season, episode));
            if (time, season, episode) > *entry {
                *entry = (time, season, episode);
            }
        }
        let mut shows: Vec<(u32, (i64, u16, u16))> = latest.into_iter().collect();
        shows.sort_by_key(|(_, latest)| std::cmp::Reverse(*latest));
        let today = date(now);
        let context = NextUpContext {
            played: &played,
            language,
            today: &today,
            now,
        };
        let mut found = Vec::new();
        for (show, (_, season, episode)) in shows {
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
        for key in recent {
            if found.len() >= rows {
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
            let Ok(details) = self.details(title, language, now).await else {
                continue;
            };
            if details.summary.anime && !anime_visible {
                continue;
            }
            let items: Vec<Summary> = details
                .recommendations
                .iter()
                .filter(|item| anime_visible || !item.anime)
                .cloned()
                .collect();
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
