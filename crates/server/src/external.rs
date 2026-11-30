use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use crabby_config::Language;
use crabby_media::{DeviceProfile, Kind, MediaInfo, Script, StreamInfo, TextFormat, same_language};
use crabby_meta::{ItemKey, Meta, Source};
use crabby_pipeline::{Flight, Flights};
use crabby_sources::{Found, Identity};
use crabby_subtitles::{
    Candidate, Ids, Kind as VideoKind, Query, Release, Scored, Service, SourceName, Video,
};

use crate::play::{Opened, SEARCH_LANGUAGE, absolute_number, year};

pub const FIRST_INDEX: usize = 10_000;
const SEARCHES_KEPT: usize = 256;
const SCRIPTS_KEPT: usize = 32;
const SEARCH_LIFETIME_SECONDS: i64 = 6 * 3600;
const SEARCH_GRACE: Duration = Duration::from_secs(2);
const CODEC: &str = "subrip";
const UNPROFILED_FORMAT: &str = "srt";
const WANTED_HEARING_IMPAIRED: bool = false;

#[derive(Clone, Debug)]
pub struct Searched {
    video: Video,
    candidates: Vec<Candidate>,
    at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub index: usize,
    pub language: Language,
    pub source: SourceName,
    pub hearing_impaired: bool,
}

type SearchFlight = Flight<Arc<Searched>, String>;

pub struct External {
    service: Arc<Service>,
    searches: Flights<(ItemKey, Language), Arc<Searched>, String>,
    scripts: Flights<(ItemKey, Language, Identity), Arc<Script>, String>,
}

pub fn index(language: Language) -> usize {
    FIRST_INDEX
        + Language::ALL
            .iter()
            .position(|known| *known == language)
            .unwrap_or_default()
}

pub fn language(index: usize) -> Option<Language> {
    Language::ALL.get(index.checked_sub(FIRST_INDEX)?).copied()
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
    video.size = Some(release.size);
    if let Identity::Torrent(hash) = &release.identity {
        video.info_hash = Some(hash.hex());
    }
    video
}

fn query(video: &Video, language: Language) -> Query<'_> {
    Query {
        video,
        language,
        hearing_impaired: WANTED_HEARING_IMPAIRED,
    }
}

pub fn format(profile: &DeviceProfile, profiled: bool) -> Option<String> {
    if !profiled {
        return Some(UNPROFILED_FORMAT.to_owned());
    }
    profile
        .subtitle_profiles
        .iter()
        .filter(|subtitle| subtitle.method == crabby_media::DeliveryMethod::External)
        .filter_map(|subtitle| subtitle.format.as_deref())
        .map(|format| format.trim().to_ascii_lowercase())
        .find(|format| TextFormat::from_name(format).is_some_and(|text| text != TextFormat::Json))
}

pub fn stream(track: &Track) -> StreamInfo {
    StreamInfo {
        index: track.index,
        codec: CODEC.to_owned(),
        profile: None,
        language: Some(stream_language(track.language).to_owned()),
        title: Some(track.source.name().to_owned()),
        default: false,
        forced: false,
        hearing_impaired: track.hearing_impaired,
        bit_rate: None,
        kind: Kind::Subtitle(crabby_media::Subtitle { text: true }),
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
        }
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
            |searched| now.saturating_sub(searched.at) < SEARCH_LIFETIME_SECONDS,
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
                if collected.candidates.is_empty() && !collected.failures.is_empty() {
                    return Err("each subtitle source failed".to_owned());
                }
                Ok(Arc::new(Searched {
                    video,
                    candidates: collected.candidates,
                    at: now,
                }))
            },
        ))
    }

    async fn searched(flight: Option<SearchFlight>) -> Option<Arc<Searched>> {
        let mut flight = flight?;
        let waited = crabby_config::subtitles::SEARCH_DEADLINE + SEARCH_GRACE;
        tokio::time::timeout(waited, flight.wait())
            .await
            .ok()??
            .ok()
    }

    fn ranked(
        &self,
        searched: &Searched,
        release: &Found,
        language: Language,
    ) -> (Video, Vec<Scored>) {
        let video = with_release(searched, release);
        let ranked = self
            .service
            .rank(&query(&video, language), &searched.candidates);
        (video, ranked)
    }

    pub async fn track<M>(
        &self,
        flight: Option<SearchFlight>,
        opened: &Opened<M>,
        language: Language,
    ) -> Option<Track> {
        let searched = Self::searched(flight).await?;
        let (_, ranked) = self.ranked(&searched, &opened.release, language);
        let best = ranked.first()?;
        Some(Track {
            index: index(language),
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
        if let Some(mut flight) = self.scripts.get(&flight_key)
            && let Some(Ok(script)) = flight.wait().await
        {
            return Ok(script);
        }
        let searched = Self::searched(self.begin(meta, key, language, now))
            .await
            .ok_or_else(|| "no subtitle search answered".to_owned())?;
        let (video, ranked) = self.ranked(&searched, &opened.release, language);
        let service = Arc::clone(&self.service);
        let mut flight = self.scripts.start(flight_key, async move {
            let downloaded = service.download(ranked, &video).await.map_err(|failed| {
                for (source, error) in &failed.failures {
                    eprintln!(
                        "{}: a subtitle from {} failed: {error}",
                        crate::NAME,
                        source.name()
                    );
                }
                "no subtitle could be downloaded".to_owned()
            })?;
            let text = Bytes::from(downloaded.subtitle.text);
            tokio::task::spawn_blocking(move || crabby_media::read_subtitle_text(text))
                .await
                .map_err(|error| error.to_string())?
                .map(Arc::new)
                .map_err(|error| error.to_string())
        });
        flight
            .wait()
            .await
            .unwrap_or_else(|| Err("the subtitle download stopped".to_owned()))
    }
}
