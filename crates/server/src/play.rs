use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::Bytes;
use crabby_config::Language;
use crabby_config::{media, torbox};
use crabby_media::{
    Burn, Decision, Demuxer, DeviceProfile, MediaInfo, Output, Plan, Script, VideoPlan, boundaries,
    copy_boundaries,
};
use crabby_meta::{Details, ItemKey, Meta, SeasonSummary, Source};
use crabby_parse::Date;
use crabby_pipeline::{
    Cdn, Flights, Lookup, Nntp, Reader, Sink, Spans, Stop, Timeline, Transcode, Transcoders,
    Upstream,
};
use crabby_sources::{Found, Http, Query, Resolved, Resolver, Taste, Title, Wanted};
use crabby_store::UserId;
use crabby_usenet::Connect;
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, watch};

const MAX_ATTEMPTS: usize = 3;
const INDEX_ALLOWANCE: u64 = 8 * 1024 * 1024;
const MAX_SESSIONS: usize = 64;
const MAX_OPENED: usize = 16;
const DEFAULT_EPISODE_MINUTES: u32 = 45;
const YEAR_DIGITS: usize = 4;
const SEARCH_LANGUAGE: Language = Language::En;
const PROBE_LIMIT: Duration = Duration::from_secs(20);
const OPEN_LIFETIME_SECONDS: i64 = 30 * 60;
const LINK_MARGIN_SECONDS: i64 = 5 * 60;
const SEARCH_ALLOWANCE: Duration = Duration::from_secs(120);
const MAX_USER_SESSIONS: usize = 16;
const SLOW_OPEN: &str = "the open took too long";
const SPECIALS_SEASON: u16 = 0;
const MAX_SCRIPTS: usize = 8;
const SCRIPT_LIMIT: Duration = Duration::from_secs(300);
const ATTACHMENT_LIMIT: Duration = Duration::from_secs(20);
const MAX_RESTARTS: usize = 2;
const FONT_DIRECTORY_PREFIX: &str = "crabby-fonts-";
const MAX_PICTURES: usize = 4;
const IDLE_TRANSCODE_SECONDS: i64 = 120;
const PERMIT_WAIT: Duration = Duration::from_secs(20);
const INIT_LIMIT: Duration = Duration::from_secs(20);
const MAX_PRELOADS: usize = 4;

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
    ) -> impl Future<Output = Result<Opening<Self::Media>, String>> + Send;
}

pub struct Opening<M> {
    pub media: M,
    pub expires: Option<i64>,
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

    async fn open(
        &self,
        found: &Found,
        wanted: Wanted,
        now: i64,
    ) -> Result<Opening<Media<C>>, String> {
        match self
            .resolver
            .resolve(found, wanted, now)
            .await
            .map_err(|error| error.to_string())?
        {
            Resolved::Link(link) => Ok(Opening {
                media: Media::Cdn(Cdn::new(self.client.clone(), link.url, link.size)),
                expires: Some(link.expires),
            }),
            Resolved::Direct(direct) => {
                let (pool, media) = direct.into_parts();
                Ok(Opening {
                    media: Media::Nntp(Nntp::new(pool, media)),
                    expires: None,
                })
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
    link_expires: Option<i64>,
    used: AtomicI64,
    scripts: Flights<usize, Arc<Script>, String>,
    pictures: Flights<usize, Bytes, String>,
}

impl<M> Opened<M> {
    pub fn fresh(&self, now: i64) -> bool {
        let used = self.used.load(Ordering::Relaxed);
        now.saturating_sub(used) < OPEN_LIFETIME_SECONDS
            && self
                .link_expires
                .is_none_or(|expires| now < expires.saturating_sub(LINK_MARGIN_SECONDS))
    }

    pub fn touch(&self, now: i64) {
        self.used.fetch_max(now, Ordering::Relaxed);
    }
}

pub struct Play<M> {
    pub user: UserId,
    pub opened: Arc<Opened<M>>,
    pub decision: Decision,
    pub profile: DeviceProfile,
    pub audio: Option<usize>,
    pub subtitle: Option<usize>,
    pub max_bitrate: Option<u64>,
    pub starts: Vec<Duration>,
    stop: Arc<Stop>,
    transcode: tokio::sync::Mutex<Option<Transcode>>,
    init: Arc<watch::Sender<Option<Bytes>>>,
    fonts: PathBuf,
    used: AtomicI64,
    next_preloaded: AtomicBool,
}

impl<M> Play<M> {
    pub fn claim_next_preload(&self) -> bool {
        !self.next_preloaded.swap(true, Ordering::Relaxed)
    }

    fn burn(&self) -> Option<usize> {
        self.decision
            .subtitle
            .as_ref()
            .filter(|subtitle| subtitle.method == crabby_media::DeliveryMethod::Encode)
            .map(|subtitle| subtitle.index)
    }

    fn idle(&self, now: i64) -> bool {
        now.saturating_sub(self.used.load(Ordering::Relaxed)) >= IDLE_TRANSCODE_SECONDS
    }
}

pub struct Request<M> {
    pub id: String,
    pub user: UserId,
    pub opened: Arc<Opened<M>>,
    pub decision: Decision,
    pub profile: DeviceProfile,
    pub audio: Option<usize>,
    pub subtitle: Option<usize>,
    pub max_bitrate: Option<u64>,
}

impl<M> Drop for Play<M> {
    fn drop(&mut self) {
        self.stop.stop();
        if self.burn().is_none() {
            return;
        }
        let fonts = std::mem::take(&mut self.fonts);
        let remove = move || {
            let _ = std::fs::remove_dir_all(fonts);
        };
        match Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(remove)),
            Err(_) => remove(),
        }
    }
}

pub fn segment_starts<M>(opened: &Opened<M>, output: Option<&Output>) -> Vec<Duration> {
    let (Some(output), Some(duration)) = (output, opened.info.duration) else {
        return Vec::new();
    };
    let length = Duration::from_secs(u64::from(output.segment_seconds));
    match output.video {
        VideoPlan::Copy => copy_boundaries(duration, length, &opened.keyframes)
            .unwrap_or_else(|| boundaries(duration, length)),
        VideoPlan::Encode(_) => boundaries(duration, length),
    }
}

async fn blocking<M, T, F>(opened: Arc<Opened<M>>, limit: Duration, work: F) -> Result<T, String>
where
    M: Upstream,
    T: Send + 'static,
    F: FnOnce(&mut Demuxer, &AtomicBool) -> Result<T, String> + Send + 'static,
{
    let stop = Stop::new();
    let _halt = Halt(Arc::clone(&stop));
    let runtime = Handle::current();
    let task = tokio::task::spawn_blocking(move || {
        let flag = stop.flag();
        let reader = Reader::new(
            Arc::clone(&opened.upstream),
            Arc::clone(&opened.spans),
            stop,
            runtime,
        );
        let mut demuxer =
            crabby_media::open(reader, Arc::clone(&flag)).map_err(|error| error.to_string())?;
        work(&mut demuxer, &flag)
    });
    match tokio::time::timeout(limit, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("the media work stopped".to_owned()),
        Err(_) => Err("the media work took too long".to_owned()),
    }
}

struct Work<M> {
    opened: Arc<Opened<M>>,
    output: Output,
    starts: Vec<Duration>,
    burn: Option<usize>,
    fonts: PathBuf,
    init: Arc<watch::Sender<Option<Bytes>>>,
    runtime: Handle,
}

impl<M: Upstream> Work<M> {
    fn start(
        self,
        first: usize,
        stop: Arc<Stop>,
    ) -> Result<crabby_media::Session, crabby_pipeline::Error> {
        let flag = stop.flag();
        let reader = Reader::new(
            Arc::clone(&self.opened.upstream),
            Arc::clone(&self.opened.spans),
            stop,
            self.runtime,
        );
        let demuxer = crabby_media::open(reader, Arc::clone(&flag))?;
        let burn = match self.burn {
            Some(stream) => {
                if flag.load(Ordering::Relaxed) {
                    return Err(crabby_pipeline::Error::Stopped);
                }
                std::fs::create_dir_all(&self.fonts)
                    .map_err(|error| crabby_pipeline::Error::Media(error.to_string()))?;
                crabby_media::write_fonts(&demuxer, &self.opened.info, &self.fonts)?;
                Some(Burn {
                    stream,
                    directory: self.fonts,
                })
            }
            None => None,
        };
        let session = crabby_media::Session::start(
            demuxer,
            &self.opened.info,
            Plan {
                output: &self.output,
                starts: &self.starts,
                first,
                encoder: media::ENCODER,
                burn,
                cancel: flag,
            },
        )?;
        if let Some(init) = session.init() {
            self.init.send_if_modified(|known| {
                let empty = known.is_none();
                if empty {
                    *known = Some(init);
                }
                empty
            });
        }
        Ok(session)
    }
}

struct Halt(Arc<Stop>);

impl Drop for Halt {
    fn drop(&mut self) {
        self.0.stop();
    }
}

struct Sessions<M> {
    entries: HashMap<String, Arc<Play<M>>>,
    order: VecDeque<String>,
}

impl<M> Sessions<M> {
    fn remove_oldest(&mut self, wanted: impl Fn(&Play<M>) -> bool) -> Option<Arc<Play<M>>> {
        let Self { entries, order } = self;
        let position = order
            .iter()
            .position(|id| entries.get(id).is_some_and(|play| wanted(play)))?;
        let id = order.remove(position)?;
        entries.remove(&id)
    }

    fn touch(&mut self, id: &str) {
        if let Some(position) = self.order.iter().position(|known| known == id)
            && let Some(known) = self.order.remove(position)
        {
            self.order.push_back(known);
        }
    }
}

type OpenKey = (ItemKey, Taste);

pub struct Playback<R: Releases> {
    releases: Arc<R>,
    opened: Flights<OpenKey, Arc<Opened<R::Media>>, String>,
    sessions: Mutex<Sessions<R::Media>>,
    transcoders: Transcoders,
    preloads: Arc<Semaphore>,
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
    let positive = |minutes: &u32| *minutes > 0;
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
                    .filter(positive)
                    .or(details.runtime_minutes.filter(positive))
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
    let _halt = Halt(Arc::clone(&stop));
    let runtime = Handle::current();
    let work = tokio::task::spawn_blocking(move || probe(upstream, spans, stop, runtime));
    match tokio::time::timeout(PROBE_LIMIT, work).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("the probe stopped".to_owned()),
        Err(_) => Err("the probe took too long".to_owned()),
    }
}

fn open_wait() -> Duration {
    let attempts = u32::try_from(MAX_ATTEMPTS).unwrap_or(u32::MAX);
    (torbox::UNCACHED_WAIT + PROBE_LIMIT).saturating_mul(attempts) + SEARCH_ALLOWANCE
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
        let (upstream, link_expires) = match releases.open(&release, wanted, now).await {
            Ok(opening) => (Arc::new(opening.media), opening.expires),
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
                    link_expires,
                    used: AtomicI64::new(crate::web::now()),
                    scripts: Flights::new(MAX_SCRIPTS),
                    pictures: Flights::new(MAX_PICTURES),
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
            transcoders: Transcoders::default(),
            preloads: Arc::new(Semaphore::new(MAX_PRELOADS)),
        }
    }

    pub fn preload<S: Source + 'static>(
        self: &Arc<Self>,
        meta: &Arc<Meta<S>>,
        key: ItemKey,
        taste: Taste,
    ) {
        let Ok(permit) = Arc::clone(&self.preloads).try_acquire_owned() else {
            return;
        };
        let playback = Arc::clone(self);
        let meta = Arc::clone(meta);
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(error) = playback.open(&meta, key, taste, crate::web::now()).await {
                eprintln!("{}: a preload failed: {error}", crate::NAME);
            }
        });
    }

    pub fn end(&self, id: &str, user: UserId) -> bool {
        let ended = {
            let mut sessions = lock(&self.sessions);
            if !sessions
                .entries
                .get(id)
                .is_some_and(|play| play.user == user)
            {
                return false;
            }
            sessions.order.retain(|known| known != id);
            sessions.entries.remove(id)
        };
        drop(ended);
        true
    }

    pub async fn open<S: Source>(
        &self,
        meta: &Meta<S>,
        key: ItemKey,
        taste: Taste,
        now: i64,
    ) -> Result<Arc<Opened<R::Media>>, String> {
        let flight_key = (key, taste);
        if let Some(mut flight) = self.opened.get(&flight_key) {
            match tokio::time::timeout(open_wait(), flight.wait()).await {
                Ok(Some(Ok(opened))) if opened.fresh(now) => {
                    opened.touch(now);
                    return Ok(opened);
                }
                Ok(Some(Err(error))) => return Err(error),
                Ok(_) => {}
                Err(_) => return Err(SLOW_OPEN.to_owned()),
            }
        }
        let target = target(meta, key, now)
            .await
            .ok_or_else(|| "the item is not known".to_owned())?;
        let releases = Arc::clone(&self.releases);
        let mut flight = self.opened.renew(
            flight_key,
            |opened| opened.fresh(now),
            open_release(releases, key, target, taste, now),
        );
        let opened = tokio::time::timeout(open_wait(), flight.wait())
            .await
            .map_err(|_| SLOW_OPEN.to_owned())?
            .unwrap_or_else(|| Err("the open stopped".to_owned()))?;
        opened.touch(now);
        Ok(opened)
    }

    pub fn remember(&self, request: Request<R::Media>) {
        let starts = segment_starts(&request.opened, request.decision.output.as_ref());
        let play = Arc::new(Play {
            user: request.user,
            opened: request.opened,
            decision: request.decision,
            profile: request.profile,
            audio: request.audio,
            subtitle: request.subtitle,
            max_bitrate: request.max_bitrate,
            starts,
            stop: Stop::new(),
            transcode: tokio::sync::Mutex::new(None),
            init: Arc::new(watch::Sender::new(None)),
            fonts: std::env::temp_dir().join(format!("{FONT_DIRECTORY_PREFIX}{}", request.id)),
            used: AtomicI64::new(crate::web::now()),
            next_preloaded: AtomicBool::new(false),
        });
        let user = request.user;
        let evicted = {
            let mut sessions = lock(&self.sessions);
            let mut evicted = Vec::new();
            while sessions
                .entries
                .values()
                .filter(|known| known.user == user)
                .count()
                >= MAX_USER_SESSIONS
            {
                let Some(oldest) = sessions.remove_oldest(|known| known.user == user) else {
                    break;
                };
                evicted.push(oldest);
            }
            while sessions.entries.len() >= MAX_SESSIONS {
                let Some(oldest) = sessions.remove_oldest(|_| true) else {
                    break;
                };
                evicted.push(oldest);
            }
            sessions.order.push_back(request.id.clone());
            evicted.extend(sessions.entries.insert(request.id, play));
            evicted
        };
        drop(evicted);
    }

    pub fn session(&self, id: &str, user: UserId, now: i64) -> Option<Arc<Play<R::Media>>> {
        let mut sessions = lock(&self.sessions);
        let play = sessions
            .entries
            .get(id)
            .filter(|play| play.user == user)
            .cloned()?;
        sessions.touch(id);
        drop(sessions);
        play.used.fetch_max(now, Ordering::Relaxed);
        play.opened.touch(now);
        Some(play)
    }

    pub fn latest(&self, user: UserId, key: ItemKey) -> Option<Arc<Play<R::Media>>> {
        let sessions = lock(&self.sessions);
        sessions
            .order
            .iter()
            .rev()
            .filter_map(|id| sessions.entries.get(id))
            .find(|play| play.user == user && play.opened.key == key)
            .cloned()
    }

    fn release_idle(&self, now: i64) {
        let idle: Vec<Arc<Play<R::Media>>> = lock(&self.sessions)
            .entries
            .values()
            .filter(|play| play.idle(now))
            .cloned()
            .collect();
        for play in idle {
            if let Ok(mut current) = play.transcode.try_lock() {
                current.take();
            }
        }
    }

    fn work(&self, play: &Play<R::Media>, output: Output) -> Work<R::Media> {
        Work {
            opened: Arc::clone(&play.opened),
            output,
            starts: play.starts.clone(),
            burn: play.burn(),
            fonts: play.fonts.clone(),
            init: Arc::clone(&play.init),
            runtime: Handle::current(),
        }
    }

    async fn launch(
        &self,
        play: &Play<R::Media>,
        output: Output,
        index: usize,
    ) -> Result<Transcode, String> {
        self.release_idle(crate::web::now());
        let work = self.work(play, output);
        let started = self.transcoders.start(
            move |stop| work.start(index, stop),
            index,
            Arc::clone(&play.stop),
        );
        tokio::time::timeout(PERMIT_WAIT, started)
            .await
            .map_err(|_| "no transcode is free".to_owned())?
            .map_err(|error| error.to_string())
    }

    async fn reach(
        &self,
        play: &Play<R::Media>,
        current: &mut Option<Transcode>,
        index: usize,
    ) -> Result<Option<Bytes>, String> {
        let Some(output) = play.decision.output.clone() else {
            return Ok(None);
        };
        if index >= play.starts.len() {
            return Ok(None);
        }
        for _ in 0..MAX_RESTARTS {
            let transcode = match current {
                Some(transcode) => transcode,
                None => current.insert(self.launch(play, output.clone(), index).await?),
            };
            match transcode.segment(index).await {
                Ok(Lookup::Ready(segment)) => return Ok(Some(segment.data)),
                Ok(Lookup::End) => return Ok(None),
                Ok(Lookup::Restart | Lookup::Skipped) => *current = None,
                Err(error) => {
                    *current = None;
                    return Err(error.to_string());
                }
            }
        }
        Err("the transcode did not reach the segment".to_owned())
    }

    pub async fn segment(
        &self,
        play: &Play<R::Media>,
        index: usize,
    ) -> Result<Option<Bytes>, String> {
        let mut current = play.transcode.lock().await;
        self.reach(play, &mut current, index).await
    }

    pub async fn init(&self, play: &Play<R::Media>) -> Result<Option<Bytes>, String> {
        let mut ready = play.init.subscribe();
        if let Some(init) = ready.borrow().clone() {
            return Ok(Some(init));
        }
        let Some(output) = play.decision.output.clone() else {
            return Ok(None);
        };
        {
            let mut current = play.transcode.lock().await;
            if current.is_none() && ready.borrow().is_none() {
                let first = 0;
                *current = Some(self.launch(play, output, first).await?);
            }
        }
        match tokio::time::timeout(INIT_LIMIT, ready.wait_for(Option::is_some)).await {
            Ok(Ok(init)) => Ok(init.clone()),
            Ok(Err(_)) => Ok(None),
            Err(_) => Err("the init segment took too long".to_owned()),
        }
    }

    pub async fn script(
        &self,
        opened: &Arc<Opened<R::Media>>,
        index: usize,
    ) -> Result<Arc<Script>, String> {
        if let Some(mut flight) = opened.scripts.get(&index)
            && let Some(Ok(script)) = flight.wait().await
        {
            return Ok(script);
        }
        let shared = Arc::clone(opened);
        let mut flight = opened.scripts.start(index, async move {
            blocking(shared, SCRIPT_LIMIT, move |demuxer, cancel| {
                crabby_media::read_text(demuxer, index, cancel)
                    .map(Arc::new)
                    .map_err(|error| error.to_string())
            })
            .await
        });
        flight
            .wait()
            .await
            .unwrap_or_else(|| Err("the subtitle read stopped".to_owned()))
    }

    pub async fn image_subtitle(
        &self,
        opened: &Arc<Opened<R::Media>>,
        index: usize,
    ) -> Result<Bytes, String> {
        if let Some(mut flight) = opened.pictures.get(&index)
            && let Some(Ok(data)) = flight.wait().await
        {
            return Ok(data);
        }
        let shared = Arc::clone(opened);
        let mut flight = opened.pictures.start(index, async move {
            blocking(shared, SCRIPT_LIMIT, move |demuxer, cancel| {
                crabby_media::extract_sup(demuxer, index, cancel).map_err(|error| error.to_string())
            })
            .await
        });
        flight
            .wait()
            .await
            .unwrap_or_else(|| Err("the subtitle read stopped".to_owned()))
    }

    pub async fn attachment(
        &self,
        opened: &Arc<Opened<R::Media>>,
        index: usize,
    ) -> Result<Option<Bytes>, String> {
        blocking(Arc::clone(opened), ATTACHMENT_LIMIT, move |demuxer, _| {
            Ok(demuxer.attachment(index).map(Bytes::from))
        })
        .await
    }
}
