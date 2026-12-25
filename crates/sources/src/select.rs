use std::sync::Arc;

use crabby_config::{AnimeAudio as Audio, Language as Spoken, Quality, trash};
use crabby_parse::{
    Date, Flavor, Language, ParsedEpisode, ParsedMovie, parse_episode_title, parse_movie_title,
};
use crabby_trash::{AnimeAudio, Candidate, Pick, Profile, Protocol, Release, aggregate_languages};
use crabby_usenet::Connect;

use crate::http::Http;
use crate::model::{AniList, Found, Identity, Query, Wanted};
use crate::resolve::Resolver;
use crate::seadex::{self, Chosen, Torrent};
use crate::search::{Report, configured, dedupe, search};

const MAX_CANDIDATES: usize = 400;
const YEAR_TOLERANCE: u32 = 1;
const SPECIALS_SEASON: u16 = 0;
const LEADING_ARTICLE: &str = "the";
const SEASON_WORD: &str = "season";
const SEASON_PREFIX: char = 's';
const ORDINAL_SUFFIXES: [&str; 4] = ["st", "nd", "rd", "th"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Taste {
    pub language: Spoken,
    pub quality: Quality,
    pub anime_audio: Audio,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Title {
    pub wanted: Wanted,
    pub names: Vec<String>,
    pub year: Option<u16>,
    pub air_date: Option<Date>,
    pub original_language: Option<Language>,
    pub runtime_minutes: u32,
    pub anime: bool,
    pub anilist: Option<AniList>,
}

impl Title {
    const fn flavor(&self) -> Flavor {
        match self.wanted {
            Wanted::Movie => Flavor::Movie,
            Wanted::Episode { .. } => Flavor::Series,
        }
    }

    fn named(&self, candidates: &[String]) -> bool {
        if self.anime || self.names.is_empty() {
            return true;
        }
        let wanted: Vec<String> = self.names.iter().map(|name| clean(name)).collect();
        candidates
            .iter()
            .map(|name| clean(name))
            .any(|name| !name.is_empty() && wanted.contains(&name))
    }

    fn matches_year(&self, year: u32) -> bool {
        match (self.year, year) {
            (Some(wanted), found) if found > 0 => {
                u32::from(wanted).abs_diff(found) <= YEAR_TOLERANCE
            }
            _ => true,
        }
    }
}

fn clean(name: &str) -> String {
    let words: Vec<String> = name
        .split(|letter: char| !letter.is_alphanumeric() && letter != '&')
        .filter(|word| !word.is_empty())
        .map(|word| {
            if word == "&" {
                "and".to_owned()
            } else {
                word.to_lowercase()
            }
        })
        .collect();
    let start = usize::from(words.len() > 1 && words[0] == LEADING_ARTICLE);
    words[start..].concat()
}

fn ordinal(word: &str) -> Option<u16> {
    ORDINAL_SUFFIXES
        .iter()
        .find_map(|suffix| word.strip_suffix(suffix))
        .and_then(|number| number.parse().ok())
}

fn title_season(title: &str) -> Option<u16> {
    let words: Vec<String> = title
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let last = words.last()?;
    if let Some(number) = last.strip_prefix(SEASON_PREFIX)
        && let Ok(season) = number.parse()
    {
        return Some(season);
    }
    let before = words
        .len()
        .checked_sub(2)
        .map(|index| words[index].as_str());
    match before {
        Some(SEASON_WORD) => last.parse().ok(),
        Some(word) if last == SEASON_WORD => ordinal(word),
        _ => None,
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

pub(crate) fn covers(parsed: &ParsedEpisode, title: &Title) -> bool {
    let Wanted::Episode {
        season,
        episode,
        absolute,
    } = title.wanted
    else {
        return false;
    };
    if parsed.season_extra || (parsed.special && season != SPECIALS_SEASON) {
        return false;
    }
    if let Some(date) = parsed.air_date {
        return title.air_date == Some(date);
    }
    let episode = i32::from(episode);
    let by_absolute = !parsed.absolute_episodes.is_empty()
        && match title_season(&parsed.title_info.title_without_year) {
            Some(relative) => relative == season && parsed.absolute_episodes.contains(&episode),
            None => {
                absolute.is_some_and(|number| parsed.absolute_episodes.contains(&i32::from(number)))
            }
        };
    by_absolute
        || (parsed.seasons.contains(&i32::from(season))
            && (parsed.full_season || parsed.episodes.contains(&episode)))
}

fn accepts(parsed: &Parsed, title: &Title) -> bool {
    match parsed {
        Parsed::Movie(movie) => title.named(&movie.titles) && title.matches_year(movie.year),
        Parsed::Episode(episode) => {
            let info = &episode.title_info;
            let mut names = info.all_titles.clone();
            names.push(info.title_without_year.clone());
            covers(episode, title) && title.named(&names)
        }
    }
}

fn parse(found: &Found, title: &Title, known_file: bool) -> Option<Parsed> {
    let names = std::iter::once(found.title.as_str()).chain(found.filename.as_deref());
    for name in names {
        let parsed = match title.wanted {
            Wanted::Movie => {
                parse_movie_title(name, false).map(|movie| Parsed::Movie(Box::new(movie)))
            }
            Wanted::Episode { .. } => {
                parse_episode_title(name).map(|parsed| Parsed::Episode(Box::new(parsed)))
            }
        };
        if let Some(parsed) = parsed.filter(|parsed| known_file || accepts(parsed, title)) {
            return Some(parsed);
        }
    }
    None
}

fn group(parsed: &Parsed) -> Option<&str> {
    match parsed {
        Parsed::Movie(movie) => movie.release_group.as_deref(),
        Parsed::Episode(episode) => episode.release_group.as_deref(),
    }
}

fn first(numbers: &[i32]) -> i32 {
    numbers.first().copied().unwrap_or_default()
}

fn streamed(item: &Found, direct: bool) -> bool {
    direct && matches!(item.identity, Identity::Nzb(_))
}

fn immediate(item: &Found, direct: bool) -> bool {
    item.cached || (streamed(item, direct) && !item.preparing)
}

fn availability_score(item: &Found, direct: bool) -> i32 {
    let cached = if item.cached { trash::CACHED_SCORE } else { 0 };
    let streamed = if streamed(item, direct) {
        trash::DIRECT_SCORE
    } else {
        0
    };
    cached.max(streamed)
}

pub fn order(
    found: Vec<Found>,
    title: &Title,
    profile: &Profile,
    direct: bool,
    picks: &[Torrent],
) -> Vec<Found> {
    let chosen = Chosen::new(picks, title.wanted, title.anilist);
    order_chosen(found, title, profile, direct, picks, &chosen)
}

fn order_chosen(
    found: Vec<Found>,
    title: &Title,
    profile: &Profile,
    direct: bool,
    picks: &[Torrent],
    chosen: &Chosen,
) -> Vec<Found> {
    let flavor = title.flavor();
    let original = title.original_language.unwrap_or(Language::Unknown);
    let lookup = seadex::Lookup::new(picks, chosen);
    let parsed: Vec<(usize, Parsed, Vec<Language>, Option<Pick>)> = found
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let (hashed, known_file) = lookup
                .by_hash(item)
                .map_or((None, false), |(torrent, holds)| (Some(torrent), holds));
            let parsed = parse(item, title, known_file)?;
            let pick = hashed
                .or_else(|| lookup.by_release(group(&parsed), item.size))
                .map(seadex::pick_of);
            let languages = match &parsed {
                Parsed::Movie(movie) => &movie.languages,
                Parsed::Episode(episode) => &episode.languages,
            };
            let languages = aggregate_languages(flavor, languages, original);
            Some((index, parsed, languages, pick))
        })
        .collect();
    let candidates = parsed.iter().map(|(index, parsed, languages, pick)| {
        let item = &found[*index];
        let mut candidate = Candidate {
            release: match parsed {
                Parsed::Movie(movie) => Release::movie(movie, languages, title.original_language),
                Parsed::Episode(episode) => {
                    Release::episode(episode, languages, title.original_language)
                }
            },
            availability_score: availability_score(item, direct),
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
            pick: *pick,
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
            candidate.episode_count = if numbers.is_empty() && episode.full_season {
                episode.seasons.len()
            } else {
                numbers.len()
            };
            candidate.first_episode = first(numbers);
        }
        candidate
    });
    let order: Vec<(usize, i32)> = crabby_trash::ranked(
        profile,
        preferred_protocol(),
        candidates.collect::<Vec<_>>(),
    )
    .into_iter()
    .map(|(position, decision)| (parsed[position].0, decision.score))
    .collect();
    let mut slots: Vec<Option<Found>> = found.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|(index, score)| {
            let mut item = slots.get_mut(index).and_then(Option::take)?;
            item.immediate = immediate(&item, direct);
            item.format_score = score;
            Some(item)
        })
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
    picks: Arc<[Torrent]>,
    now: i64,
) -> Selection {
    let choosing = (!picks.is_empty()).then(|| {
        let picks = Arc::clone(&picks);
        let (wanted, cour) = (title.wanted, title.anilist);
        tokio::task::spawn_blocking(move || Chosen::new(&picks, wanted, cour))
    });
    let mut report = search(http, configured(), query, now).await;
    let mut found = std::mem::take(&mut report.found);
    let chosen = match choosing {
        Some(task) => task.await.unwrap_or_default(),
        None => Chosen::default(),
    };
    let injected = seadex::absorb(seadex::candidates(&picks, &chosen), &found);
    if !injected.is_empty() {
        found = dedupe(injected.into_iter().chain(found).collect());
    }
    if let Err(error) = resolver.mark_cached(&mut found).await {
        report.failed.push(("cache", error));
    }
    let direct = resolver.streams_usenet();
    found.sort_by_key(|item| {
        std::cmp::Reverse((
            item.origins.contains(&seadex::ORIGIN),
            availability_score(item, direct),
        ))
    });
    found.truncate(MAX_CANDIDATES);
    let title = title.clone();
    let profile = profile.clone();
    let ranked = tokio::task::spawn_blocking(move || {
        order_chosen(found, &title, &profile, direct, &picks, &chosen)
    })
    .await
    .unwrap_or_default();
    Selection { ranked, report }
}
