use std::sync::Arc;

use crabby_config::{AnimeAudio as Audio, Language as Spoken, Quality, trash};
use crabby_parse::{
    Flavor, Language, ParsedEpisode, ParsedMovie, parse_episode_title, parse_movie_title,
};
use crabby_trash::{AnimeAudio, Candidate, Profile, Protocol, Release, aggregate_languages};
use crabby_usenet::Connect;

use crate::http::Http;
use crate::model::{Found, Query, Wanted};
use crate::resolve::Resolver;
use crate::search::{Report, configured, search};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Taste {
    pub language: Spoken,
    pub quality: Quality,
    pub anime_audio: Audio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Title {
    pub wanted: Wanted,
    pub original_language: Option<Language>,
    pub runtime_minutes: u32,
    pub anime: bool,
}

impl Title {
    const fn flavor(&self) -> Flavor {
        match self.wanted {
            Wanted::Movie => Flavor::Movie,
            Wanted::Episode { .. } => Flavor::Series,
        }
    }
}

pub fn profile(title: &Title, taste: Taste) -> Option<Profile> {
    let flavor = title.flavor();
    let set = match (title.anime, flavor) {
        (true, _) => trash::profiles::ANIME,
        (false, Flavor::Movie) => trash::profiles::MOVIE,
        (false, Flavor::Series) => trash::profiles::SERIES,
    };
    let slug = set.pick(taste.language, taste.quality);
    let audio = match taste.anime_audio {
        Audio::Sub => AnimeAudio::Sub,
        Audio::Dub => AnimeAudio::Dub,
    };
    crabby_trash::profile(flavor, slug).map(|profile| profile.for_anime_audio(audio))
}

pub fn preferred_protocol() -> Protocol {
    match trash::PREFERRED_PROTOCOL {
        crabby_config::Protocol::Torrent => Protocol::Torrent,
        crabby_config::Protocol::Usenet => Protocol::Usenet,
    }
}

enum Parsed {
    Movie(Box<ParsedMovie>),
    Episode(Box<ParsedEpisode>),
}

fn covers(parsed: &ParsedEpisode, season: u16, episode: u16, absolute: Option<u16>) -> bool {
    if let Some(absolute) = absolute
        && parsed.absolute_episodes.contains(&i32::from(absolute))
    {
        return true;
    }
    parsed.seasons.contains(&i32::from(season))
        && (parsed.full_season || parsed.episodes.contains(&i32::from(episode)))
}

fn parse(found: &Found, wanted: Wanted) -> Option<Parsed> {
    let names = std::iter::once(found.title.as_str()).chain(found.filename.as_deref());
    for name in names {
        let parsed = match wanted {
            Wanted::Movie => {
                parse_movie_title(name, false).map(|movie| Parsed::Movie(Box::new(movie)))
            }
            Wanted::Episode {
                season,
                episode,
                absolute,
            } => parse_episode_title(name)
                .filter(|parsed| covers(parsed, season, episode, absolute))
                .map(|parsed| Parsed::Episode(Box::new(parsed))),
        };
        if parsed.is_some() {
            return parsed;
        }
    }
    None
}

fn first(numbers: &[i32]) -> i32 {
    numbers.first().copied().unwrap_or_default()
}

pub fn order(found: Vec<Found>, title: &Title, profile: &Profile) -> Vec<Found> {
    let flavor = title.flavor();
    let original = title.original_language.unwrap_or(Language::Unknown);
    let parsed: Vec<(usize, Parsed, Vec<Language>)> = found
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let parsed = parse(item, title.wanted)?;
            let languages = match &parsed {
                Parsed::Movie(movie) => &movie.languages,
                Parsed::Episode(episode) => &episode.languages,
            };
            let languages = aggregate_languages(flavor, languages, original);
            Some((index, parsed, languages))
        })
        .collect();
    let candidates = parsed.iter().map(|(index, parsed, languages)| {
        let item = &found[*index];
        let mut candidate = Candidate {
            release: match parsed {
                Parsed::Movie(movie) => Release::movie(movie, languages, title.original_language),
                Parsed::Episode(episode) => {
                    Release::episode(episode, languages, title.original_language)
                }
            },
            available: item.cached,
            protocol: item.protocol(),
            size: item.size,
            seeders: item.seeders,
            peers: item.peers,
            age_hours: item.age_hours,
            runtime_minutes: title.runtime_minutes,
            special: false,
            full_season: false,
            anime: title.anime,
            episode_count: 0,
            first_episode: 0,
        };
        candidate.release.filename = item.filename.as_deref();
        if let Parsed::Episode(episode) = parsed {
            let numbers = if episode.episodes.is_empty() {
                &episode.absolute_episodes
            } else {
                &episode.episodes
            };
            candidate.special = episode.special;
            candidate.full_season = episode.full_season;
            candidate.episode_count = numbers.len();
            candidate.first_episode = first(numbers);
        }
        candidate
    });
    let order: Vec<usize> = crabby_trash::ranked(
        profile,
        preferred_protocol(),
        candidates.collect::<Vec<_>>(),
    )
    .into_iter()
    .map(|(position, _)| parsed[position].0)
    .collect();
    let mut slots: Vec<Option<Found>> = found.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|index| slots.get_mut(index).and_then(Option::take))
        .collect()
}

#[derive(Debug, Default)]
pub struct Selection {
    pub ranked: Vec<Found>,
    pub report: Report,
}

pub async fn select<H: Http, C: Connect>(
    http: &Arc<H>,
    resolver: &Resolver<H, C>,
    query: &Query,
    title: &Title,
    profile: &Profile,
    now: i64,
) -> Selection {
    let mut report = search(http, configured(), query, now).await;
    let mut found = std::mem::take(&mut report.found);
    if let Err(error) = resolver.mark_cached(&mut found).await {
        report.failed.push(("cache", error));
    }
    Selection {
        ranked: order(found, title, profile),
        report,
    }
}
