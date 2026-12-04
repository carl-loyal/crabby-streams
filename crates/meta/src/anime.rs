use std::collections::HashMap;

use crabby_config::anime::{GENRE, KEYWORDS, ORIGINAL_LANGUAGES};
use serde::de::{Deserializer as _, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Anime,
    NotAnime,
    NeedKeywords,
}

pub fn verdict(genres: &[u32], original_language: &str, keywords: Option<&[u32]>) -> Verdict {
    if !genres.contains(&GENRE) {
        return Verdict::NotAnime;
    }
    if ORIGINAL_LANGUAGES.contains(&original_language) {
        return Verdict::Anime;
    }
    match keywords {
        _ if KEYWORDS.is_empty() => Verdict::NotAnime,
        Some(keywords) if keywords.iter().any(|keyword| KEYWORDS.contains(keyword)) => {
            Verdict::Anime
        }
        Some(_) => Verdict::NotAnime,
        None => Verdict::NeedKeywords,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnimeIds {
    pub anidb: Option<u32>,
    pub anilist: Option<u32>,
    pub mal: Option<u32>,
    pub kitsu: Option<u32>,
    pub tvdb: Option<u32>,
    pub imdb: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Numbering {
    Relative(u16),
    Absolute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnimeEpisode<'a> {
    pub ids: &'a AnimeIds,
    pub numbering: Numbering,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SeasonKey {
    Absent,
    Tmdb(u16),
}

#[derive(Debug)]
struct SeasonEntry {
    season: SeasonKey,
    offset: Option<u16>,
    series: bool,
    ids: AnimeIds,
}

#[derive(Debug, Default)]
pub struct Mapping {
    shows: HashMap<u32, Vec<SeasonEntry>>,
    movies: HashMap<u32, AnimeIds>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Field<T> {
    Known(T),
    Unknown(IgnoredAny),
}

impl<T> Field<T> {
    fn known(field: Option<Self>) -> Option<T> {
        match field {
            Some(Self::Known(value)) => Some(value),
            Some(Self::Unknown(_)) | None => None,
        }
    }
}

#[derive(Deserialize)]
struct TmdbIds {
    tv: Option<Field<u32>>,
    movie: Option<Field<Vec<u32>>>,
}

#[derive(Deserialize)]
struct SeasonNumbers {
    tmdb: Option<Field<u16>>,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: Option<Field<String>>,
    anidb_id: Option<Field<u32>>,
    anilist_id: Option<Field<u32>>,
    mal_id: Option<Field<u32>>,
    kitsu_id: Option<Field<u32>>,
    tvdb_id: Option<Field<u32>>,
    imdb_id: Option<Field<Vec<String>>>,
    themoviedb_id: Option<Field<TmdbIds>>,
    season: Option<Field<SeasonNumbers>>,
    episode_offset: Option<Field<SeasonNumbers>>,
}

struct EntriesVisitor;

impl<'de> Visitor<'de> for EntriesVisitor {
    type Value = Mapping;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a list of anime entries")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut entries: A) -> Result<Mapping, A::Error> {
        let mut mapping = Mapping::default();
        while let Some(entry) = entries.next_element::<Field<Entry>>()? {
            if let Field::Known(entry) = entry {
                mapping.add(entry);
            }
        }
        Ok(mapping)
    }
}

const SERIES_TYPES: [&str; 2] = ["TV", "ONA"];
const SPECIALS: u16 = 0;

fn season_key(field: Option<Field<SeasonNumbers>>) -> Option<SeasonKey> {
    match field {
        None => Some(SeasonKey::Absent),
        Some(Field::Known(numbers)) => Field::known(numbers.tmdb).map(SeasonKey::Tmdb),
        Some(Field::Unknown(_)) => None,
    }
}

fn episode_offset(field: Option<Field<SeasonNumbers>>) -> Option<u16> {
    match field {
        None => Some(0),
        Some(Field::Known(numbers)) => Field::known(numbers.tmdb),
        Some(Field::Unknown(_)) => None,
    }
}

impl Mapping {
    pub fn parse(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let mut entries = serde_json::Deserializer::from_slice(bytes);
        let mut mapping = entries.deserialize_seq(EntriesVisitor)?;
        entries.end()?;
        for entries in mapping.shows.values_mut() {
            entries.sort_by_key(|entry| (entry.season, entry.offset, !entry.series));
        }
        Ok(mapping)
    }

    fn add(&mut self, entry: Entry) {
        let Some(tmdb) = Field::known(entry.themoviedb_id) else {
            return;
        };
        let series =
            Field::known(entry.kind).is_some_and(|kind| SERIES_TYPES.contains(&kind.as_str()));
        let ids = AnimeIds {
            anidb: Field::known(entry.anidb_id),
            anilist: Field::known(entry.anilist_id),
            mal: Field::known(entry.mal_id),
            kitsu: Field::known(entry.kitsu_id),
            tvdb: Field::known(entry.tvdb_id),
            imdb: Field::known(entry.imdb_id).and_then(|ids| ids.into_iter().next()),
        };
        if let Some(show) = Field::known(tmdb.tv) {
            let Some(season) = season_key(entry.season) else {
                return;
            };
            self.shows.entry(show).or_default().push(SeasonEntry {
                season,
                offset: episode_offset(entry.episode_offset),
                series,
                ids,
            });
        } else if let Some(movies) = Field::known(tmdb.movie) {
            for movie in movies {
                self.movies.entry(movie).or_insert_with(|| ids.clone());
            }
        }
    }

    pub fn len(&self) -> usize {
        self.shows.len() + self.movies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.shows.is_empty() && self.movies.is_empty()
    }

    pub fn movie(&self, id: u32) -> Option<&AnimeIds> {
        self.movies.get(&id)
    }

    pub fn show(&self, id: u32) -> Option<&AnimeIds> {
        let entries = self.shows.get(&id)?;
        let first_season = SeasonKey::Tmdb(1);
        entries
            .iter()
            .find(|entry| entry.series && entry.season == first_season && entry.offset == Some(0))
            .or_else(|| {
                entries
                    .iter()
                    .find(|entry| entry.series && entry.season == SeasonKey::Absent)
            })
            .or_else(|| {
                entries
                    .iter()
                    .find(|entry| entry.season != SeasonKey::Tmdb(SPECIALS))
            })
            .map(|entry| &entry.ids)
    }

    pub fn episode(&self, show: u32, season: u16, episode: u16) -> Option<AnimeEpisode<'_>> {
        let entries = self.shows.get(&show)?;
        let offset = |entry: &SeasonEntry| match entry.offset {
            Some(offset) => Some(offset),
            None if season == SPECIALS => None,
            None => Some(0),
        };
        let mut matches: Vec<(u16, &SeasonEntry)> = entries
            .iter()
            .filter(|entry| entry.season == SeasonKey::Tmdb(season))
            .filter_map(|entry| Some((offset(entry)?, entry)))
            .filter(|(offset, _)| *offset < episode)
            .collect();
        matches.sort_by_key(|(offset, entry)| (*offset, entry.series));
        if let Some(&(best, entry)) = matches.last() {
            let tied = matches.len() > 1
                && matches[matches.len() - 2].0 == best
                && matches[matches.len() - 2].1.series == entry.series;
            if tied {
                return None;
            }
            return Some(AnimeEpisode {
                ids: &entry.ids,
                numbering: Numbering::Relative(episode - best),
            });
        }
        if season == SPECIALS {
            return None;
        }
        entries
            .iter()
            .find(|entry| entry.series && entry.season == SeasonKey::Absent)
            .map(|entry| AnimeEpisode {
                ids: &entry.ids,
                numbering: Numbering::Absolute,
            })
    }
}
