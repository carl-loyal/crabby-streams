use std::collections::HashMap;

use crabby_config::anime::{GENRE, KEYWORDS, ORIGINAL_LANGUAGES};
use serde::Deserialize;
use serde::de::IgnoredAny;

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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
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

#[derive(Debug)]
struct SeasonEntry {
    season: Option<u16>,
    offset: u16,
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

const SERIES_TYPES: [&str; 2] = ["TV", "ONA"];

fn tmdb_season(field: Option<Field<SeasonNumbers>>) -> Option<u16> {
    Field::known(Field::known(field)?.tmdb)
}

impl Mapping {
    pub fn parse(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let entries: Vec<Field<Entry>> = serde_json::from_slice(bytes)?;
        let mut mapping = Self::default();
        for entry in entries {
            let Field::Known(entry) = entry else {
                continue;
            };
            let Some(tmdb) = Field::known(entry.themoviedb_id) else {
                continue;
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
                mapping.shows.entry(show).or_default().push(SeasonEntry {
                    season: tmdb_season(entry.season),
                    offset: tmdb_season(entry.episode_offset).unwrap_or(0),
                    series,
                    ids,
                });
            } else if let Some(movies) = Field::known(tmdb.movie) {
                for movie in movies {
                    mapping.movies.entry(movie).or_insert_with(|| ids.clone());
                }
            }
        }
        for entries in mapping.shows.values_mut() {
            entries.sort_by_key(|entry| (entry.season, entry.offset, !entry.series));
        }
        Ok(mapping)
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
        entries
            .iter()
            .find(|entry| entry.series && entry.season == Some(1) && entry.offset == 0)
            .or_else(|| entries.iter().find(|entry| entry.season.is_none()))
            .or_else(|| entries.iter().find(|entry| entry.season != Some(0)))
            .or_else(|| entries.first())
            .map(|entry| &entry.ids)
    }

    pub fn episode(&self, show: u32, season: u16, episode: u16) -> Option<AnimeEpisode<'_>> {
        let entries = self.shows.get(&show)?;
        let exact = entries
            .iter()
            .filter(|entry| entry.season == Some(season) && entry.offset < episode)
            .max_by_key(|entry| (entry.offset, entry.series));
        if let Some(entry) = exact {
            return Some(AnimeEpisode {
                ids: &entry.ids,
                numbering: Numbering::Relative(episode - entry.offset),
            });
        }
        entries
            .iter()
            .find(|entry| entry.season.is_none())
            .filter(|_| season > 0)
            .map(|entry| AnimeEpisode {
                ids: &entry.ids,
                numbering: Numbering::Absolute,
            })
    }
}
