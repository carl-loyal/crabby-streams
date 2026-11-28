use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crabby_config::Language;
use crabby_config::media;
use crabby_media::{Decision, DeviceProfile, MediaInfo};
use crabby_meta::{Details, ItemKey, Meta, SeasonSummary, Source};
use crabby_parse::Date;
use crabby_pipeline::{Cdn, Flights, Nntp, Reader, Sink, Spans, Stop, Timeline, Upstream};
use crabby_sources::{Found, Http, Query, Resolved, Resolver, Taste, Title, Wanted};
use crabby_store::UserId;
use crabby_usenet::Connect;
use tokio::runtime::Handle;

const MAX_ATTEMPTS: usize = 3;
const INDEX_ALLOWANCE: u64 = 8 * 1024 * 1024;
const MAX_SESSIONS: usize = 64;
const MAX_OPENED: usize = 16;
const DEFAULT_EPISODE_MINUTES: u32 = 45;
const YEAR_DIGITS: usize = 4;
const SEARCH_LANGUAGE: Language = Language::En;
const PROBE_LIMIT: Duration = Duration::from_secs(20);
const OPEN_LIFETIME_SECONDS: i64 = 30 * 60;
const SPECIALS_SEASON: u16 = 0;

pub trait Releases: Send + Sync + 'static {
    type Media: Upstream;

    fn find(
        &self,
        query: Query,
        title: Title,
        taste: Taste,
        now: i64,
    ) -> impl Future<Output = Vec<Found>> + Send;

    fn open(
        &self,
        found: &Found,
        wanted: Wanted,
        now: i64,
    ) -> impl Future<Output = Result<Self::Media, String>> + Send;
}

pub enum Media<C: Connect> {
    Cdn(Cdn),
    Nntp(Nntp<C>),
}

impl<C: Connect> Upstream for Media<C> {
    fn size(&self) -> u64 {
        match self {
            Self::Cdn(cdn) => cdn.size(),
            Self::Nntp(nntp) => nntp.size(),
        }
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), crabby_pipeline::Error> {
        match self {
            Self::Cdn(cdn) => cdn.fetch(sink, end).await,
            Self::Nntp(nntp) => nntp.fetch(sink, end).await,
        }
    }
}

pub struct Live<H: Http, C: Connect> {
    http: Arc<H>,
    resolver: Arc<Resolver<H, C>>,
    client: crabby_egress::Anonymous,
}

impl<H: Http, C: Connect> Live<H, C> {
    pub fn new(
        http: Arc<H>,
        resolver: Arc<Resolver<H, C>>,
        client: crabby_egress::Anonymous,
    ) -> Self {
        Self {
            http,
            resolver,
            client,
        }
    }
}

impl<H: Http, C: Connect> Releases for Live<H, C> {
    type Media = Media<C>;

    async fn find(&self, query: Query, title: Title, taste: Taste, now: i64) -> Vec<Found> {
        let Some(profile) = crabby_sources::profile(&title, taste) else {
            eprintln!("{}: no TRaSH profile fits the user", crate::NAME);
            return Vec::new();
        };
        let selection =
            crabby_sources::select(&self.http, &self.resolver, &query, &title, &profile, now).await;
        for (source, error) in &selection.report.failed {
            eprintln!("{}: the source {source} failed: {error}", crate::NAME);
        }
        selection.ranked
    }

    async fn open(&self, found: &Found, wanted: Wanted, now: i64) -> Result<Media<C>, String> {
        match self
            .resolver
            .resolve(found, wanted, now)
            .await
            .map_err(|error| error.to_string())?
        {
            Resolved::Link(link) => Ok(Media::Cdn(Cdn::new(
                self.client.clone(),
                link.url,
                link.size,
            ))),
            Resolved::Direct(direct) => {
                let (pool, media) = direct.into_parts();
                Ok(Media::Nntp(Nntp::new(pool, media)))
            }
        }
    }
}

pub struct Opened<M> {
    pub key: ItemKey,
    pub release: Found,
    pub upstream: Arc<M>,
    pub spans: Arc<Spans>,
    pub info: MediaInfo,
    pub keyframes: Vec<Duration>,
    pub original_language: Option<String>,
    pub anime: bool,
    pub opened_at: i64,
}

pub struct Session<M> {
    pub user: UserId,
    pub opened: Arc<Opened<M>>,
    pub decision: Decision,
    pub profile: DeviceProfile,
    pub audio: Option<usize>,
    pub subtitle: Option<usize>,
    pub max_bitrate: Option<u64>,
}

#[derive(Default)]
struct Sessions<M> {
    entries: HashMap<String, Arc<Session<M>>>,
    order: VecDeque<String>,
}

type OpenKey = (ItemKey, Taste);

pub struct Playback<R: Releases> {
    releases: Arc<R>,
    opened: Flights<OpenKey, Arc<Opened<R::Media>>, String>,
    sessions: Mutex<Sessions<R::Media>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn year(date: Option<&str>) -> Option<u16> {
    date?.get(..YEAR_DIGITS)?.parse().ok()
}

fn air_date(date: Option<&str>) -> Option<Date> {
    let mut parts = date?.splitn(3, '-');
    Some(Date {
        year: parts.next()?.parse().ok()?,
        month: parts.next()?.parse().ok()?,
        day: parts.next()?.parse().ok()?,
    })
}

fn absolute_number(seasons: &[SeasonSummary], season: u16, episode: u16) -> Option<u16> {
    if season == SPECIALS_SEASON {
        return None;
    }
    let before: u32 = seasons
        .iter()
        .filter(|candidate| candidate.number > SPECIALS_SEASON && candidate.number < season)
        .map(|candidate| u32::from(candidate.episode_count))
        .sum();
    u16::try_from(before + u32::from(episode)).ok()
}

fn names(details: &Details) -> Vec<String> {
    let summary = &details.summary;
    let mut names = vec![summary.title.clone()];
    if !summary.original_title.is_empty() && summary.original_title != summary.title {
        names.push(summary.original_title.clone());
    }
    names
}

pub struct Target {
    pub query: Query,
    pub title: Title,
    pub original_language: String,
}

pub async fn target<S: Source>(meta: &Meta<S>, key: ItemKey, now: i64) -> Option<Target> {
    let (details, episode) = match key {
        ItemKey::Movie(_) => (meta.details(key, SEARCH_LANGUAGE, now).await.ok()?, None),
        ItemKey::Episode {
            show,
            season,
            episode,
        } => (
            meta.details(ItemKey::Show(show), SEARCH_LANGUAGE, now)
                .await
                .ok()?,
            Some(
                meta.episode(show, season, episode, SEARCH_LANGUAGE, now)
                    .await
                    .ok()?,
            ),
        ),
        _ => return None,
    };
    let summary = &details.summary;
    let original_language = crabby_parse::Language::from_iso(&summary.original_language);
    let released = year(summary.date.as_deref());
    let (wanted, tvdb, air, runtime) = match &episode {
        None => (
            Wanted::Movie,
            None,
            None,
            details.runtime_minutes.unwrap_or_default(),
        ),
        Some(found) => {
            let absolute = summary
                .anime
                .then(|| absolute_number(&details.seasons, found.season, found.number))
                .flatten();
            let tvdb = details
                .external
                .tvdb
                .or_else(|| details.anime_ids.as_ref().and_then(|ids| ids.tvdb));
            (
                Wanted::Episode {
                    season: found.season,
                    episode: found.number,
                    absolute,
                },
                tvdb,
                air_date(found.date.as_deref()),
                found
                    .runtime_minutes
                    .or(details.runtime_minutes)
                    .unwrap_or(DEFAULT_EPISODE_MINUTES),
            )
        }
    };
    Some(Target {
        query: Query {
            wanted,
            imdb: details.external.imdb.clone(),
            tvdb,
            title: summary.title.clone(),
            year: matches!(wanted, Wanted::Movie)
                .then_some(released)
                .flatten(),
        },
        title: Title {
            wanted,
            names: names(&details),
            year: released,
            air_date: air,
            original_language,
            runtime_minutes: runtime,
            anime: summary.anime,
        },
        original_language: summary.original_language.clone(),
    })
}

fn probe<M: Upstream>(
    upstream: Arc<M>,
    spans: Arc<Spans>,
    stop: Arc<Stop>,
    runtime: Handle,
) -> Result<(MediaInfo, Vec<Duration>), String> {
    let flag = stop.flag();
    let reader = Reader::new(upstream, spans, stop, runtime).recording();
    let demuxer = crabby_media::open(reader, flag).map_err(|error| error.to_string())?;
    Ok((demuxer.info(), demuxer.keyframes()))
}

async fn probed<M: Upstream>(
    upstream: Arc<M>,
    spans: Arc<Spans>,
) -> Result<(MediaInfo, Vec<Duration>), String> {
    let stop = Stop::new();
    let shared = Arc::clone(&stop);
    let runtime = Handle::current();
    let work = tokio::task::spawn_blocking(move || probe(upstream, spans, shared, runtime));
    match tokio::time::timeout(PROBE_LIMIT, work).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("the probe stopped".to_owned()),
        Err(_) => {
            stop.stop();
            Err("the probe took too long".to_owned())
        }
    }
}

async fn open_release<R: Releases>(
    releases: Arc<R>,
    key: ItemKey,
    target: Target,
    taste: Taste,
    now: i64,
) -> Result<Arc<Opened<R::Media>>, String> {
    let timeline = Timeline::new();
    let wanted = target.title.wanted;
    let anime = target.title.anime;
    let ranked = releases.find(target.query, target.title, taste, now).await;
    timeline.mark("search");
    if ranked.is_empty() {
        return Err("no release was found".to_owned());
    }
    let mut last = String::new();
    for release in ranked.into_iter().take(MAX_ATTEMPTS) {
        let upstream = match releases.open(&release, wanted, now).await {
            Ok(upstream) => Arc::new(upstream),
            Err(error) => {
                eprintln!("{}: a release cannot be opened: {error}", crate::NAME);
                last = error;
                continue;
            }
        };
        timeline.mark("resolve");
        let spans = Arc::new(Spans::new(media::PROBE_BYTES + INDEX_ALLOWANCE));
        match probed(Arc::clone(&upstream), Arc::clone(&spans)).await {
            Ok((info, keyframes)) => {
                timeline.mark("probe");
                eprintln!("{}: opened a release in {timeline}", crate::NAME);
                return Ok(Arc::new(Opened {
                    key,
                    release,
                    upstream,
                    spans,
                    info,
                    keyframes,
                    original_language: Some(target.original_language)
                        .filter(|code| !code.is_empty()),
                    anime,
                    opened_at: now,
                }));
            }
            Err(error) => {
                eprintln!("{}: a release cannot be probed: {error}", crate::NAME);
                last = error;
            }
        }
    }
    Err(last)
}

impl<R: Releases> Playback<R> {
    pub fn new(releases: Arc<R>) -> Self {
        Self {
            releases,
            opened: Flights::new(MAX_OPENED),
            sessions: Mutex::new(Sessions {
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    pub async fn open<S: Source>(
        &self,
        meta: &Meta<S>,
        key: ItemKey,
        taste: Taste,
        now: i64,
    ) -> Result<Arc<Opened<R::Media>>, String> {
        let flight_key = (key, taste);
        if let Some(mut flight) = self.opened.get(&flight_key)
            && let Some(Ok(opened)) = flight.wait().await
        {
            if now.saturating_sub(opened.opened_at) < OPEN_LIFETIME_SECONDS {
                return Ok(opened);
            }
            self.opened.cancel(&flight_key);
        }
        let target = target(meta, key, now)
            .await
            .ok_or_else(|| "the item is not known".to_owned())?;
        let releases = Arc::clone(&self.releases);
        let mut flight = self
            .opened
            .start(flight_key, open_release(releases, key, target, taste, now));
        flight
            .wait()
            .await
            .unwrap_or_else(|| Err("the open stopped".to_owned()))
    }

    pub fn remember(&self, id: String, session: Session<R::Media>) {
        let mut sessions = lock(&self.sessions);
        while sessions.entries.len() >= MAX_SESSIONS {
            let Some(oldest) = sessions.order.pop_front() else {
                break;
            };
            sessions.entries.remove(&oldest);
        }
        sessions.order.push_back(id.clone());
        sessions.entries.insert(id, Arc::new(session));
    }

    pub fn session(&self, id: &str) -> Option<Arc<Session<R::Media>>> {
        lock(&self.sessions).entries.get(id).cloned()
    }
}
