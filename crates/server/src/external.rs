use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use crabby_config::Language;
use crabby_config::credentials::SubtitleKeys;
use crabby_media::{
    DeviceProfile, Kind, MediaInfo, Script, StreamInfo, TextFormat, is_forced, same_language,
    signs_only,
};
use crabby_meta::{ItemKey, Meta, Numbering, Source};
use crabby_pipeline::{Flight, Flights};
use crabby_sources::{Found, Identity};
use crabby_store::Store;
use crabby_subtitles::{
    Gestdown, Ids, Kind as VideoKind, OpenSubtitles, Prepared, Provider, Query, Release, Scored,
    Service, SourceName, SubSource, Subdl, TsukiHime, Video, prepare,
};

use crate::play::{Opened, SEARCH_LANGUAGE, absolute_number, year};
use crate::saved::{self, Saved};

const SEARCHES_KEPT: usize = 256;
const SCRIPTS_KEPT: usize = 32;
const SEARCH_LIFETIME_SECONDS: i64 = 6 * 3600;
const FAILED_LIFETIME_SECONDS: i64 = 5 * 60;
const SEARCH_GRACE: Duration = Duration::from_secs(2);
const PLAYBACK_WAIT: Duration = Duration::from_secs(2);
const NO_SUBTITLE: &str = "no subtitle could be downloaded";
const MICROSECONDS_PER_MILLISECOND: i64 = 1000;
const CODEC: &str = "subrip";
const UNPROFILED_FORMAT: &str = "srt";
const WANTED_HEARING_IMPAIRED: bool = false;
const STYLED_SOURCES: [SourceName; 1] = [SourceName::TsukiHime];

#[derive(Clone, Debug)]
pub struct Searched {
    video: Video,
    candidates: Vec<Prepared>,
    at: i64,
    lifetime: i64,
    complete: bool,
}

#[derive(Clone, Debug)]
pub struct Fetched {
    downloaded: Option<(Arc<Script>, Track)>,
    at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub index: usize,
    pub language: Language,
    pub source: SourceName,
    pub hearing_impaired: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Playback,
    Search,
}

impl Wait {
    fn duration(self) -> Duration {
        match self {
            Self::Playback => PLAYBACK_WAIT,
            Self::Search => crabby_config::subtitles::SEARCH_DEADLINE + SEARCH_GRACE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BelowMinimum {
    Skipped,
    Offered,
}

type SearchFlight = Flight<Arc<Searched>, String>;

pub struct External {
    service: Arc<Service>,
    searches: Flights<(ItemKey, Language), Arc<Searched>, String>,
    scripts: Flights<(ItemKey, Language, Identity), Arc<Fetched>, String>,
    store: Option<Arc<Store>>,
    browsing: Mutex<Option<SearchFlight>>,
}

pub fn providers(keys: SubtitleKeys) -> Result<Vec<Box<dyn Provider>>, crabby_subtitles::Error> {
    let mut providers: Vec<Box<dyn Provider>> = Vec::new();
    let opensubtitles = &crabby_config::subtitles::OPENSUBTITLES;
    if let Some(login) = keys.opensubtitles.filter(|_| opensubtitles.enabled) {
        providers.push(Box::new(OpenSubtitles::new(opensubtitles, login)?));
    }
    let subdl = &crabby_config::subtitles::SUBDL;
    if let Some(key) = keys.subdl.filter(|_| subdl.enabled) {
        providers.push(Box::new(Subdl::new(subdl, key)?));
    }
    let subsource = &crabby_config::subtitles::SUBSOURCE;
    if let Some(key) = keys.subsource.filter(|_| subsource.enabled) {
        providers.push(Box::new(SubSource::new(subsource, key)?));
    }
    let gestdown = &crabby_config::subtitles::GESTDOWN;
    if gestdown.enabled {
        providers.push(Box::new(Gestdown::new(gestdown)?));
    }
    let tsukihime = &crabby_config::subtitles::TSUKIHIME;
    if tsukihime.enabled {
        providers.push(Box::new(TsukiHime::new(tsukihime)?));
    }
    Ok(providers)
}

pub fn index(info: &MediaInfo) -> usize {
    info.streams.len()
}

const fn stream_language(language: Language) -> &'static str {
    match language {
        Language::En => "eng",
        Language::De => "ger",
    }
}

async fn video<S: Source>(meta: &Meta<S>, key: ItemKey, now: i64) -> Option<Video> {
    let details = match key {
        ItemKey::Movie(_) => meta.details(key, SEARCH_LANGUAGE, now).await.ok()?,
        ItemKey::Episode { show, .. } => meta
            .details(ItemKey::Show(show), SEARCH_LANGUAGE, now)
            .await
            .ok()?,
        _ => return None,
    };
    let summary = &details.summary;
    let alternative_titles = [&summary.original_title]
        .into_iter()
        .filter(|title| !title.is_empty() && **title != summary.title)
        .cloned()
        .collect();
    let anime = details.anime_ids.as_ref();
    let imdb = details
        .external
        .imdb
        .clone()
        .or_else(|| anime.and_then(|ids| ids.imdb.clone()));
    let tvdb = details
        .external
        .tvdb
        .or_else(|| anime.and_then(|ids| ids.tvdb))
        .map(u64::from);
    let mut video = Video {
        year: year(summary.date.as_deref()).map(u32::from),
        alternative_titles,
        ids: Ids {
            anidb: anime.and_then(|ids| ids.anidb).map(u64::from),
            anilist: anime.and_then(|ids| ids.anilist).map(u64::from),
            ..Ids::default()
        },
        ..Video::default()
    };
    match key {
        ItemKey::Episode {
            show,
            season,
            episode,
        } => {
            let found = meta
                .episode(show, season, episode, SEARCH_LANGUAGE, now)
                .await
                .ok()?;
            video.kind = VideoKind::Episode;
            video.series = summary.title.clone();
            video.title = found.name.clone();
            video.season = Some(u32::from(season));
            video.episode = Some(u32::from(episode));
            video.original_series = true;
            video.ids.tmdb = Some(u64::from(show));
            video.ids.series_imdb = imdb;
            video.ids.series_tvdb = tvdb;
            video.absolute_episode = summary
                .anime
                .then(|| absolute_number(&details.seasons, season, episode))
                .flatten()
                .map(u32::from);
            let mapping = meta.mapping();
            let anidb = mapping.episode(show, season, episode);
            video.anidb_episode = anidb
                .and_then(|found| match found.numbering {
                    Numbering::Relative(number) => Some(number),
                    Numbering::Absolute => absolute_number(&details.seasons, season, episode),
                })
                .map(u32::from);
            video.ids.anidb = anidb
                .and_then(|found| found.ids.anidb)
                .filter(|_| video.anidb_episode.is_some())
                .map(u64::from);
        }
        ItemKey::Movie(id) => {
            video.kind = VideoKind::Movie;
            video.title = summary.title.clone();
            video.ids.tmdb = Some(u64::from(id));
            video.ids.imdb = imdb;
            video.ids.tvdb = tvdb;
        }
        _ => return None,
    }
    Some(video)
}

fn with_release(searched: &Searched, release: &Found) -> Video {
    let mut video = searched.video.clone();
    video.release_name.clone_from(&release.title);
    video.release = Release::guess(&release.title, video.kind);
    video.original_series = video.release.year.is_none();
    video.size = Some(release.size);
    if let Identity::Torrent(hash) = &release.identity {
        video.info_hash = Some(hash.hex());
    }
    video
}

fn ranked(
    service: &Service,
    searched: &Searched,
    release: &Found,
    language: Language,
    below: BelowMinimum,
) -> (Video, Vec<Scored>, bool) {
    let video = with_release(searched, release);
    let mut paused: HashMap<SourceName, bool> = HashMap::new();
    let usable: Vec<&Prepared> = searched
        .candidates
        .iter()
        .filter(|prepared| {
            let source = prepared.candidate.source;
            !*paused
                .entry(source)
                .or_insert_with(|| service.is_paused(source))
        })
        .collect();
    let (ranked, weak) = {
        let query = query(&video, language);
        let ranked = service.rank(&query, usable.iter().copied());
        if ranked.is_empty() && below == BelowMinimum::Offered {
            (service.rank_below(&query, usable.iter().copied()), true)
        } else {
            (ranked, false)
        }
    };
    (video, ranked, weak)
}

async fn searched(flight: Option<SearchFlight>, waited: Duration) -> Option<Arc<Searched>> {
    let mut flight = flight?;
    tokio::time::timeout(waited, flight.wait())
        .await
        .ok()??
        .ok()
}

async fn fetch(
    service: Arc<Service>,
    search: Option<SearchFlight>,
    release: Found,
    language: Language,
    index: usize,
    below: BelowMinimum,
    cues: Arc<[Duration]>,
) -> Fetch {
    let Some(searched) = searched(search, Wait::Search.duration()).await else {
        eprintln!("{}: no subtitle search answered", crate::NAME);
        return Fetch::Failed;
    };
    let (video, ranked, weak) = ranked(&service, &searched, &release, language, below);
    if nothing_found(&service, &searched, &ranked) {
        return Fetch::Missing(searched.at);
    }
    let downloaded = match service.download(ranked, &video).await {
        Ok(downloaded) => downloaded,
        Err(failed) => {
            for (source, error) in &failed.failures {
                eprintln!(
                    "{}: a subtitle from {} failed: {error}",
                    crate::NAME,
                    source.name()
                );
            }
            return Fetch::Failed;
        }
    };
    let track = Track {
        index,
        language,
        source: downloaded.scored.candidate.source,
        hearing_impaired: downloaded.scored.candidate.hearing_impaired,
    };
    let text = Bytes::from(downloaded.subtitle.text);
    match read_script(text.clone(), track.source, cues).await {
        Some(script) => Fetch::Found(script, track, text, weak),
        None => Fetch::Failed,
    }
}

fn nothing_found(service: &Service, searched: &Searched, ranked: &[Scored]) -> bool {
    ranked.is_empty()
        && searched.complete
        && !searched
            .candidates
            .iter()
            .any(|prepared| service.is_paused(prepared.candidate.source))
}

enum Fetch {
    Found(Arc<Script>, Track, Bytes, bool),
    Missing(i64),
    Failed,
}

async fn read_script(
    text: Bytes,
    source: SourceName,
    cues: Arc<[Duration]>,
) -> Option<Arc<Script>> {
    let read = tokio::task::spawn_blocking(move || {
        crabby_media::read_subtitle_text(text).map(|script| aligned(script, &cues))
    })
    .await;
    match read {
        Ok(Ok(script)) => Some(Arc::new(script)),
        Ok(Err(error)) => {
            eprintln!(
                "{}: a subtitle from {} cannot be read: {error}",
                crate::NAME,
                source.name()
            );
            None
        }
        Err(error) => {
            eprintln!("{}: a subtitle read stopped: {error}", crate::NAME);
            None
        }
    }
}

fn aligned(script: Script, cues: &[Duration]) -> Script {
    let Some(alignment) = crabby_media::alignment(&script, cues) else {
        return script;
    };
    eprintln!(
        "{}: an external subtitle moves by {} ms at a speed of {}/{} to the embedded subtitles",
        crate::NAME,
        alignment.offset / MICROSECONDS_PER_MILLISECOND,
        alignment.numerator,
        alignment.denominator
    );
    crabby_media::shifted(&script, alignment)
}

fn kept_for(error: &crabby_subtitles::Error) -> i64 {
    match error {
        crabby_subtitles::Error::Paused(wait) => i64::try_from(wait.as_secs())
            .unwrap_or(i64::MAX)
            .clamp(FAILED_LIFETIME_SECONDS, SEARCH_LIFETIME_SECONDS),
        crabby_subtitles::Error::QuotaReached | crabby_subtitles::Error::UnknownSource => {
            SEARCH_LIFETIME_SECONDS
        }
        _ => FAILED_LIFETIME_SECONDS,
    }
}

fn kept(fetched: &Fetched, now: i64) -> bool {
    fetched.downloaded.is_some() || now.saturating_sub(fetched.at) < FAILED_LIFETIME_SECONDS
}

fn query(video: &Video, language: Language) -> Query<'_> {
    Query {
        video,
        language,
        hearing_impaired: WANTED_HEARING_IMPAIRED,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Formats {
    plain: String,
    styled: Option<String>,
}

impl Formats {
    pub fn for_track(&self, track: &Track) -> String {
        self.styled
            .as_ref()
            .filter(|_| STYLED_SOURCES.contains(&track.source))
            .unwrap_or(&self.plain)
            .clone()
    }
}

pub fn formats(profile: &DeviceProfile, profiled: bool) -> Option<Formats> {
    if !profiled {
        return Some(Formats {
            plain: UNPROFILED_FORMAT.to_owned(),
            styled: None,
        });
    }
    let formats: Vec<String> = profile
        .subtitle_profiles
        .iter()
        .filter(|subtitle| subtitle.method == crabby_media::DeliveryMethod::External)
        .filter_map(|subtitle| subtitle.format.as_deref())
        .map(|format| format.trim().to_ascii_lowercase())
        .filter(|format| TextFormat::from_name(format).is_some_and(|text| text != TextFormat::Json))
        .collect();
    let plain = formats.first()?.clone();
    let styled = formats.iter().find(|format| is_ass(format)).cloned();
    Some(Formats { plain, styled })
}

fn is_ass(format: &str) -> bool {
    TextFormat::from_name(format) == Some(TextFormat::Ass)
}

fn text_stream(
    index: usize,
    language: Language,
    title: Option<String>,
    hearing_impaired: bool,
    codec: &str,
) -> StreamInfo {
    StreamInfo {
        index,
        codec: codec.to_owned(),
        profile: None,
        language: Some(stream_language(language).to_owned()),
        title,
        default: false,
        forced: false,
        hearing_impaired,
        bit_rate: None,
        kind: Kind::Subtitle(crabby_media::Subtitle {
            text: true,
            reads: None,
        }),
    }
}

pub fn stream(track: &Track, format: Option<&str>) -> StreamInfo {
    let codec = format.filter(|format| is_ass(format)).unwrap_or(CODEC);
    text_stream(
        track.index,
        track.language,
        Some(track.source.name().to_owned()),
        track.hearing_impaired,
        codec,
    )
}

pub fn placeholder(info: &MediaInfo, language: Language) -> StreamInfo {
    text_stream(index(info), language, None, WANTED_HEARING_IMPAIRED, CODEC)
}

pub fn below_minimum(info: &MediaInfo, language: Language) -> BelowMinimum {
    let readable = [language.code(), Language::En.code()];
    let found = info.streams.iter().any(|stream| {
        matches!(stream.kind, Kind::Subtitle(_))
            && !is_forced(stream)
            && !signs_only(stream)
            && readable
                .iter()
                .any(|code| same_language(stream.language.as_deref(), code))
    });
    if found {
        BelowMinimum::Skipped
    } else {
        BelowMinimum::Offered
    }
}

pub fn wanted(
    info: &MediaInfo,
    audio: Option<usize>,
    subtitle: Option<usize>,
    language: Language,
    original_language: Option<&str>,
) -> bool {
    let user = language.code();
    let find = |index: Option<usize>| {
        index.and_then(|index| info.streams.iter().find(|stream| stream.index == index))
    };
    let Some(audio) = find(audio) else {
        return false;
    };
    let spoken = audio.language.as_deref().or(original_language);
    if spoken.is_none() || same_language(spoken, user) {
        return false;
    }
    !find(subtitle).is_some_and(|stream| same_language(stream.language.as_deref(), user))
}

impl External {
    pub fn new(service: Service) -> Self {
        Self {
            service: Arc::new(service),
            searches: Flights::new(SEARCHES_KEPT),
            scripts: Flights::new(SCRIPTS_KEPT),
            store: None,
            browsing: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn stored(mut self, store: Arc<Store>) -> Self {
        self.store = Some(store);
        self
    }

    pub fn has_sources(&self) -> bool {
        !self.service.is_empty()
    }

    pub async fn survey<S: Source + 'static, M>(
        &self,
        meta: &Arc<Meta<S>>,
        opened: &Opened<M>,
        language: Language,
        now: i64,
    ) {
        let Some(store) = self.store.as_deref() else {
            return;
        };
        let identity = &opened.release.identity;
        let flight_key = (opened.key, language, identity.clone());
        if self.saved_track(&flight_key, 0).is_some() {
            return;
        }
        let search = self.begin(meta, opened.key, language, now);
        let Some(searched) = searched(search, Wait::Search.duration()).await else {
            return;
        };
        let below = below_minimum(&opened.info, language);
        let (_, ranked, _) = ranked(&self.service, &searched, &opened.release, language, below);
        if nothing_found(&self.service, &searched, &ranked) {
            saved::save_missing(store, (opened.key, language, identity), searched.at);
        }
    }

    pub fn has_saved(&self, key: ItemKey, language: Language, identity: &Identity) -> bool {
        !self.service.is_empty()
            && self
                .saved_track(&(key, language, identity.clone()), 0)
                .is_some()
    }

    fn saved_track(
        &self,
        flight_key: &(ItemKey, Language, Identity),
        index: usize,
    ) -> Option<Option<Track>> {
        let (key, language, identity) = flight_key;
        let saved = saved::load(
            self.store.as_deref()?,
            (*key, *language, identity),
            SEARCH_LIFETIME_SECONDS,
            crate::web::now(),
        )?;
        Some(match saved {
            Saved::Subtitle(subtitle) => Some(Track {
                index,
                language: *language,
                source: subtitle.source,
                hearing_impaired: subtitle.hearing_impaired,
            }),
            Saved::Missing => None,
        })
    }

    pub fn begin_while_browsing<S: Source + 'static>(
        &self,
        meta: &Arc<Meta<S>>,
        key: ItemKey,
        language: Language,
        now: i64,
    ) {
        let mut browsing = self.browsing.lock().unwrap_or_else(PoisonError::into_inner);
        if browsing.as_ref().is_some_and(Flight::is_running) {
            return;
        }
        *browsing = self.begin(meta, key, language, now);
    }

    pub fn begin<S: Source + 'static>(
        &self,
        meta: &Arc<Meta<S>>,
        key: ItemKey,
        language: Language,
        now: i64,
    ) -> Option<SearchFlight> {
        if self.service.is_empty() || !matches!(key, ItemKey::Movie(_) | ItemKey::Episode { .. }) {
            return None;
        }
        let service = Arc::clone(&self.service);
        let meta = Arc::clone(meta);
        Some(self.searches.renew(
            (key, language),
            |searched| now.saturating_sub(searched.at) < searched.lifetime,
            async move {
                let video = video(&meta, key, now)
                    .await
                    .ok_or_else(|| "the item is not known".to_owned())?;
                let collected = service.collect(&query(&video, language)).await;
                for (source, error) in &collected.failures {
                    eprintln!(
                        "{}: the subtitle source {} failed: {error}",
                        crate::NAME,
                        source.name()
                    );
                }
                let complete = collected.failures.is_empty();
                let lifetime = collected
                    .failures
                    .iter()
                    .map(|(_, error)| kept_for(error))
                    .fold(SEARCH_LIFETIME_SECONDS, i64::min);
                let kind = video.kind;
                let found = collected.candidates;
                let candidates = tokio::task::spawn_blocking(move || prepare(found, kind))
                    .await
                    .map_err(|error| format!("the subtitle releases were not guessed: {error}"))?;
                Ok(Arc::new(Searched {
                    video,
                    candidates,
                    at: now,
                    lifetime,
                    complete,
                }))
            },
        ))
    }

    pub async fn track<M>(
        &self,
        (external, flight): (bool, Option<SearchFlight>),
        opened: &Opened<M>,
        language: Language,
        wait: Wait,
        now: i64,
    ) -> Option<Track> {
        if !external {
            return None;
        }
        let flight_key = (opened.key, language, opened.release.identity.clone());
        if let Some(known) = self.scripts.get(&flight_key)
            && let Some(Ok(fetched)) = known.peek()
            && kept(&fetched, now)
        {
            return fetched.downloaded.as_ref().map(|(_, track)| Track {
                index: index(&opened.info),
                ..track.clone()
            });
        }
        if let Some(track) = self.saved_track(&flight_key, index(&opened.info)) {
            return track;
        }
        let searched = searched(flight, wait.duration()).await?;
        let below = below_minimum(&opened.info, language);
        let (_, ranked, _) = ranked(&self.service, &searched, &opened.release, language, below);
        let best = ranked.first()?;
        Some(Track {
            index: index(&opened.info),
            language,
            source: best.candidate.source,
            hearing_impaired: best.candidate.hearing_impaired,
        })
    }

    pub async fn script<S: Source + 'static, M>(
        &self,
        meta: &Arc<Meta<S>>,
        opened: &Opened<M>,
        language: Language,
        now: i64,
    ) -> Result<Arc<Script>, String> {
        let key = opened.key;
        let flight_key = (key, language, opened.release.identity.clone());
        if let Some(flight) = self.scripts.get(&flight_key)
            && let Some(Ok(fetched)) = flight.peek()
            && kept(&fetched, now)
        {
            return script_of(&fetched);
        }
        let store = self.store.clone();
        let track_index = index(&opened.info);
        let cues = Arc::clone(&opened.cues);
        let saved_key = flight_key.clone();
        let subtitle = store.as_deref().and_then(|store| {
            saved::load(
                store,
                (key, language, &opened.release.identity),
                SEARCH_LIFETIME_SECONDS,
                now,
            )
        });
        let search = subtitle
            .is_none()
            .then(|| self.begin(meta, key, language, now))
            .flatten();
        let service = Arc::clone(&self.service);
        let release = opened.release.clone();
        let below = below_minimum(&opened.info, language);
        let mut flight = self
            .scripts
            .renew(flight_key, |fetched| kept(fetched, now), async move {
                let subtitle = match subtitle {
                    Some(Saved::Missing) => {
                        return Ok(Arc::new(Fetched {
                            downloaded: None,
                            at: crate::web::now(),
                        }));
                    }
                    Some(Saved::Subtitle(subtitle)) => Some(subtitle),
                    None => None,
                };
                if let Some(subtitle) = subtitle {
                    let downloaded = read_script(subtitle.text.clone(), subtitle.source, cues)
                        .await
                        .map(|script| {
                            (
                                script,
                                Track {
                                    index: track_index,
                                    language,
                                    source: subtitle.source,
                                    hearing_impaired: subtitle.hearing_impaired,
                                },
                            )
                        });
                    if downloaded.is_none()
                        && let Some(store) = &store
                    {
                        let (key, language, identity) = &saved_key;
                        saved::forget(store, (*key, *language, identity));
                    }
                    return Ok(Arc::new(Fetched {
                        downloaded,
                        at: crate::web::now(),
                    }));
                }
                let fetched =
                    fetch(service, search, release, language, track_index, below, cues).await;
                let (key, language, identity) = &saved_key;
                let saved_at = (*key, *language, identity);
                let downloaded = match fetched {
                    Fetch::Found(script, track, text, weak) => {
                        if let Some(store) = &store {
                            let subtitle = saved::Subtitle {
                                text,
                                source: track.source,
                                hearing_impaired: track.hearing_impaired,
                                weak,
                            };
                            saved::save(store, saved_at, &subtitle, crate::web::now());
                        }
                        Some((script, track))
                    }
                    Fetch::Missing(searched_at) => {
                        if let Some(store) = &store {
                            saved::save_missing(store, saved_at, searched_at);
                        }
                        None
                    }
                    Fetch::Failed => None,
                };
                Ok(Arc::new(Fetched {
                    downloaded,
                    at: crate::web::now(),
                }))
            });
        let fetched = flight
            .wait()
            .await
            .unwrap_or_else(|| Err("the subtitle download stopped".to_owned()))?;
        script_of(&fetched)
    }
}

fn script_of(fetched: &Fetched) -> Result<Arc<Script>, String> {
    fetched
        .downloaded
        .as_ref()
        .map(|(script, _)| Arc::clone(script))
        .ok_or_else(|| NO_SUBTITLE.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crabby_subtitles::Error;

    fn found(title: &str) -> Found {
        Found {
            title: title.to_owned(),
            identity: Identity::Nzb("release".to_owned()),
            size: 1,
            seeders: None,
            peers: None,
            age_hours: None,
            file_index: None,
            filename: None,
            nzb: None,
            origins: Vec::new(),
            cached: false,
            preparing: false,
            immediate: false,
            format_score: 0,
        }
    }

    #[test]
    fn a_year_in_the_release_name_marks_a_later_series() {
        let searched = Searched {
            video: Video {
                kind: VideoKind::Episode,
                series: "Sintel Stories".to_owned(),
                year: Some(2024),
                season: Some(1),
                episode: Some(2),
                original_series: true,
                ..Video::default()
            },
            candidates: Vec::new(),
            at: 0,
            lifetime: 0,
            complete: false,
        };
        let plain = with_release(&searched, &found("Sintel.Stories.S01E02.1080p.WEB-DL-GRP"));
        assert!(plain.original_series);
        let dated = with_release(
            &searched,
            &found("Sintel.Stories.2024.S01E02.1080p.WEB-DL-GRP"),
        );
        assert!(!dated.original_series);
    }

    fn profile(formats: &[(&str, crabby_media::DeliveryMethod)]) -> DeviceProfile {
        DeviceProfile {
            subtitle_profiles: formats
                .iter()
                .map(|(format, method)| crabby_media::SubtitleProfile {
                    format: Some((*format).to_owned()),
                    method: *method,
                    ..crabby_media::SubtitleProfile::default()
                })
                .collect(),
            ..DeviceProfile::default()
        }
    }

    #[test]
    fn a_fansub_source_gets_an_ass_format_and_other_sources_the_first_format() {
        use crabby_media::DeliveryMethod::{Embed, External, Hls};
        let track = Track {
            index: 4,
            language: Language::En,
            source: SourceName::TsukiHime,
            hearing_impaired: false,
        };
        let other = Track {
            source: SourceName::Gestdown,
            ..track.clone()
        };
        let chosen = |formats: &[(&str, crabby_media::DeliveryMethod)], profiled, track| {
            super::formats(&profile(formats), profiled).map(|formats| formats.for_track(track))
        };
        let web = [("vtt", External), ("ass", External), ("ssa", External)];
        assert_eq!(chosen(&web, true, &track).as_deref(), Some("ass"));
        assert_eq!(chosen(&web, true, &other).as_deref(), Some("vtt"));
        let ssa = [("srt", External), (" SSA ", External)];
        assert_eq!(chosen(&ssa, true, &track).as_deref(), Some("ssa"));
        let embedded = [("ass", Embed), ("ass", Hls), ("srt", External)];
        assert_eq!(chosen(&embedded, true, &track).as_deref(), Some("srt"));
        let json = [("json", External), ("vtt", External)];
        assert_eq!(chosen(&json, true, &track).as_deref(), Some("vtt"));
        assert_eq!(chosen(&[("ass", Embed)], true, &track), None);
        assert_eq!(
            chosen(&web, false, &track).as_deref(),
            Some(UNPROFILED_FORMAT)
        );
        assert_eq!(stream(&track, Some("ssa")).codec, "ssa");
        assert_eq!(stream(&track, Some("vtt")).codec, CODEC);
        assert_eq!(stream(&track, None).codec, CODEC);
    }

    #[test]
    fn a_failure_keeps_the_search_for_as_long_as_its_pause() {
        let minute = Error::Paused(Duration::from_secs(60));
        let hour = Error::Paused(Duration::from_secs(3600));
        let day = Error::Paused(Duration::from_secs(86_400));
        assert_eq!(kept_for(&minute), FAILED_LIFETIME_SECONDS);
        assert_eq!(kept_for(&hour), 3600);
        assert_eq!(kept_for(&day), SEARCH_LIFETIME_SECONDS);
        assert_eq!(kept_for(&Error::TimedOut), FAILED_LIFETIME_SECONDS);
        assert_eq!(kept_for(&Error::QuotaReached), SEARCH_LIFETIME_SECONDS);
    }
}
