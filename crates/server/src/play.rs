use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::Bytes;
use crabby_config::{AnimeAudio, Language};
use crabby_config::{media, torbox};
use crabby_egress::{Lanes, Priority};
use crabby_media::{
    Allow, AudioPlan, Burn, Decision, Demuxer, DeviceProfile, Kind, MediaInfo, MediaSegment,
    Output, Plan, Preference, Script, SegmentType, VideoPlan, boundaries, copy_boundaries, decide,
    default_tracks,
};
use crabby_meta::{Details, ItemKey, Mapping, Meta, Numbering, SeasonSummary, Source};
use crabby_parse::Date;
use crabby_pipeline::{
    Cause, Cdn, Fault, Feed, Flight, Flights, GONE_STATUSES, Lookup, Nntp, Reader, Spans, Stop,
    Timeline, Transcode, Transcoders, Upstream,
};
use crabby_sources::{
    AniList, Found, Http, Identity, LINK_RESERVE_SECONDS, Link, Patience, Query, Resolved,
    Resolver, Taste, Title, Wanted, seadex::SeaDex,
};
use crabby_store::{Store, UserId};
use crabby_usenet::Connect;
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::media_cache::{Claim, MediaCache};
use crate::picked::{self, Standing};
use crate::probes::{Probed, Probes};
use crate::upstream::Later;
pub use crate::upstream::Media;

const MAX_ATTEMPTS: usize = 3;
const INDEX_ALLOWANCE: u64 = 8 * 1024 * 1024;
const MAX_SESSIONS: usize = 64;
const MAX_OPENED: usize = 16;
const MAX_STREAMED_ITEMS: usize = MAX_OPENED;
const MAX_LEASE_INTERVAL_SECONDS: u64 = 10 * 60;
const LEASES_PER_IDLE_TIME: u64 = 4;
const LEASE_INTERVAL_SECONDS: i64 = {
    let share = torbox::IDLE_REMOVAL.as_secs() / LEASES_PER_IDLE_TIME;
    let seconds = if share < MAX_LEASE_INTERVAL_SECONDS {
        share
    } else {
        MAX_LEASE_INTERVAL_SECONDS
    };
    seconds.cast_signed()
};
const DEFAULT_EPISODE_MINUTES: u32 = 45;
const YEAR_DIGITS: usize = 4;
pub(crate) const SEARCH_LANGUAGE: Language = Language::En;
const PROBE_LIMIT: Duration = Duration::from_secs(20);
const SPARE_LIMIT: Duration = Duration::from_secs(10 * 60);
const OPEN_LIFETIME_SECONDS: i64 = 30 * 60;
const ABANDONED_SECONDS: i64 = 24 * 60 * 60;
const FALLBACK_REST_SECONDS: i64 = 30;
const CHECK_LIMIT: Duration = Duration::from_secs(5);
const SLOW_CHECK: &str = "the check for a better release took too long";
const NO_BETTER: &str = "no better release can start now";
const LINK_MARGIN_SECONDS: i64 = 5 * 60;
const SEARCH_ALLOWANCE: Duration = Duration::from_secs(120);
const MAX_USER_SESSIONS: usize = 16;
const SLOW_OPEN: &str = "the open took too long";
const LOST_RELEASE: &str = "the release of the playback is gone";
const RESUMED_RELEASES: usize = 1;
const SPECIALS_SEASON: u16 = 0;
const MAX_SCRIPTS: usize = 8;
const EXTRACTION_LIMIT: Duration = Duration::from_secs(900);
const KEPT_RANGE_BYTES: u64 = 32 * 1024 * 1024;
pub(crate) const MAX_TEXT_READS: u32 = 300;
const SCRIPT_LIMIT: Duration = Duration::from_secs(300);
const PARALLEL_RANGES: usize = 8;
const CANCEL_CHECK: Duration = Duration::from_millis(100);
const ATTACHMENT_LIMIT: Duration = Duration::from_secs(20);
const ATTACHMENT_SETS: usize = 1;
const ATTACHMENT_HOLD: Duration = Duration::from_secs(60);
const MAX_RESTARTS: usize = 2;
const FONT_DIRECTORY_PREFIX: &str = "crabby-fonts-";
const MAX_PICTURES: usize = 4;
const IDLE_TRANSCODE_SECONDS: i64 = 120;
const PERMIT_WAIT: Duration = Duration::from_secs(20);
const INIT_LIMIT: Duration = Duration::from_secs(20);
const MAX_PRELOADS: usize = 4;
const MAX_CHECKS: usize = 4;
const PRELOAD_HOLD: Duration = SPARE_LIMIT;
const CHANGED_SIZE: &str = "the stored release has a new size";
const OPEN_STOPPED: &str = "the open stopped";
const SPARE_ATTACHMENT_TURNS: usize = 1;
const SLOW_ATTACHMENTS: &str = "the fonts were not read in time";
static SPARE_ATTACHMENT_READS: Semaphore = Semaphore::const_new(SPARE_ATTACHMENT_TURNS);
static DISK_FILLS: Semaphore = Semaphore::const_new(DISK_FILL_TURNS);
const UNEXPECTED_DIRECT: &str = "a stored release has no download link";
const PRELOAD_RETRY_SECONDS: i64 = 10 * 60;
const MAX_PRELOAD_FAILURES: usize = 256;
const MAX_ENDED_SESSIONS: usize = 64;
const MAX_CANDIDATES: usize = 8;
const MAX_FAILOVERS: usize = 2;
const MAX_REOPENS: usize = 4;
pub(crate) const DEAD_HOLD_SECONDS: i64 = 7 * 24 * 60 * 60;
const PROBE_HOLD_SECONDS: i64 = 60 * 60;
const SLOW_PROBE_HOLD_SECONDS: i64 = 10 * 60;
const KIBIBYTE: u64 = 1024;
const CHECK_BYTES: u64 = 4 * 1024;
const PROBE_TAIL_BYTES: u64 = 1024 * 1024;
const HEDGE_DELAY: Duration = Duration::from_secs(2);
const PREPARE_HEAD_START: Duration = Duration::from_secs(30);
const FONT_PACK_BYTES: u64 = 48 * 1024 * 1024;
pub(crate) const ASS_CODECS: [&str; 2] = ["ass", "ssa"];
const FONT_CHOICE_WAIT: Duration = Duration::from_secs(2);
const RESUME_SECONDS: u64 = 25;
const MAX_KEYFRAME_GAP: Duration = Duration::from_secs(30);
const MIN_RESUME_BYTES: u64 = 8 * 1024 * 1024;
const MAX_RESUME_BYTES: u64 = 32 * 1024 * 1024;
const RESUME_FETCH_LIMIT: Duration = Duration::from_secs(60);
const DISK_PART_BYTES: u64 = 8 * 1024 * 1024;
const DISK_SECONDS: u64 = 20;
const FIRST_DISK_SECONDS: u64 = 2 * media::SEGMENT_SECONDS as u64;
const MAX_DISK_BYTES: u64 = 192 * 1024 * 1024;
const CLAIM_RETRY: Duration = Duration::from_secs(1);
const DISK_FILL_TURNS: usize = 1;
const CLAIM_WAIT: Duration = Duration::from_secs(30);
const FILL_WINDOW_BYTES: u64 = 2 * DISK_PART_BYTES;
const FAILOVER_WAIT: Duration = Duration::from_secs(8);
const MIN_TAIL: Duration = Duration::from_secs(1);
const NOT_READY: &str = "the next release is not ready";
const BUSY: &str = "no transcode is free";
const FRAME_RATE_TOLERANCE: f64 = 0.01;
const DURATION_TOLERANCE_SECONDS: f64 = 5.0;

type Attachments = Arc<HashMap<usize, Bytes>>;
type AttachedFonts = Arc<HashMap<usize, crabby_media::FontNames>>;

pub trait Releases: Send + Sync + 'static {
    type Media: Upstream;

    fn find(
        &self,
        query: Query,
        title: Title,
        taste: Taste,
        now: i64,
    ) -> impl Future<Output = Hits> + Send;

    fn open(
        &self,
        found: &Found,
        wanted: Wanted,
        now: i64,
        patience: Patience,
    ) -> impl Future<Output = Result<Opening<Self::Media>, Refusal>> + Send;

    fn forget(&self, _: &Found, _: Wanted) {}

    fn touch(&self, _: &Found, _: i64) {}

    fn cache(&self, _: &Found, _: Wanted) -> Option<(Arc<MediaCache>, String)> {
        None
    }
}

pub struct Hits {
    pub releases: Vec<Found>,
    pub complete: bool,
}

impl From<crabby_sources::Selection> for Hits {
    fn from(selection: crabby_sources::Selection) -> Self {
        Self {
            complete: selection.report.complete(),
            releases: selection.ranked,
        }
    }
}

pub struct Opening<M> {
    pub media: M,
    pub expires: Option<i64>,
    pub lease: Option<Lease>,
}

pub struct Lease {
    keep: Box<dyn Fn(i64) + Send + Sync>,
    kept: AtomicI64,
}

impl Lease {
    pub fn new(keep: impl Fn(i64) + Send + Sync + 'static, now: i64) -> Self {
        Self {
            keep: Box::new(keep),
            kept: AtomicI64::new(now),
        }
    }

    fn renew(&self, now: i64) {
        let last = self.kept.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= LEASE_INTERVAL_SECONDS
            && self
                .kept
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            (self.keep)(now);
        }
    }
}

pub struct Refusal {
    pub reason: String,
    pub dead: bool,
    pub tried: bool,
    pub preparing: bool,
}

fn dead_source(error: &crabby_sources::Error) -> bool {
    match error {
        crabby_sources::Error::NoFile
        | crabby_sources::Error::Failed
        | crabby_sources::Error::NoLink
        | crabby_sources::Error::Incomplete(_) => true,
        crabby_sources::Error::Status(status) => GONE_STATUSES.contains(status),
        crabby_sources::Error::Usenet(error) => error.lost(),
        _ => false,
    }
}

pub(crate) fn refused(error: &crabby_sources::Error) -> Refusal {
    Refusal {
        reason: error.to_string(),
        dead: dead_source(error),
        tried: *error != crabby_sources::Error::Quota,
        preparing: matches!(
            error,
            crabby_sources::Error::Repairing | crabby_sources::Error::Preparing
        ),
    }
}

#[derive(Clone)]
struct Marks(Arc<Store>);

impl Marks {
    fn name(key: ItemKey, release: &Found) -> String {
        format!("{}:{}", crate::items::id(key), release.identity.text())
    }

    fn marked(&self, key: ItemKey, release: &Found, now: i64) -> bool {
        match self.0.failure(&Self::name(key, release), now) {
            Ok(mark) => mark.is_some(),
            Err(error) => {
                eprintln!("{}: a failure mark cannot be read: {error}", crate::NAME);
                false
            }
        }
    }

    fn mark(&self, key: ItemKey, release: &Found, reason: &str, hold: i64) {
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let store = Arc::clone(&self.0);
        let name = Self::name(key, release);
        let reason = reason.to_owned();
        let until = crate::web::now().saturating_add(hold);
        drop(runtime.spawn(async move {
            if let Err(error) = store.mark_failure(&name, &reason, until).await {
                eprintln!("{}: a failure mark cannot be stored: {error}", crate::NAME);
            }
        }));
    }
}

pub struct Live<H: Http, C: Connect> {
    http: Arc<H>,
    resolver: Arc<Resolver<H, C>>,
    lanes: Arc<Lanes>,
    picks: Arc<SeaDex>,
    cache: Option<Arc<MediaCache>>,
}

fn link_lease<H: Http, C: Connect>(
    resolver: &Arc<Resolver<H, C>>,
    link: impl Fn() -> Option<Link> + Send + Sync + 'static,
    now: i64,
) -> Lease {
    let resolver = Arc::clone(resolver);
    Lease::new(
        move |now| {
            let Ok(runtime) = Handle::try_current() else {
                return;
            };
            let Some(link) = link() else {
                return;
            };
            let resolver = Arc::clone(&resolver);
            drop(runtime.spawn(async move {
                if let Err(error) = resolver.keep(&link, now).await {
                    eprintln!("{}: a download cannot be kept: {error}", crate::NAME);
                }
            }));
        },
        now,
    )
}

fn link_failure(error: &crabby_sources::Error) -> crabby_pipeline::Error {
    if dead_source(error) {
        crabby_pipeline::Error::Dead(error.to_string())
    } else {
        crabby_pipeline::Error::Upstream(error.to_string())
    }
}

impl<H: Http, C: Connect> Live<H, C> {
    pub fn new(
        http: Arc<H>,
        resolver: Arc<Resolver<H, C>>,
        lanes: Arc<Lanes>,
        picks: Arc<SeaDex>,
        cache: Option<Arc<MediaCache>>,
    ) -> Self {
        Self {
            http,
            resolver,
            lanes,
            picks,
            cache,
        }
    }

    fn stored(&self, found: &Found, wanted: Wanted) -> Option<(Arc<MediaCache>, String, u64)> {
        let cache = self.cache.as_ref()?;
        let name = MediaCache::name(found, wanted);
        let size = cache.size(&name)?;
        cache.covering(&name, 0)?;
        Some((Arc::clone(cache), name, size))
    }

    fn later(
        &self,
        found: &Found,
        wanted: Wanted,
        (cache, name, size): (Arc<MediaCache>, String, u64),
        now: i64,
    ) -> Opening<Media<C>> {
        let (sender, receiver) = watch::channel(None);
        let resolver = Arc::clone(&self.resolver);
        let lanes = Arc::clone(&self.lanes);
        let found = found.clone();
        let forgotten = (Arc::clone(&cache), name.clone());
        let task = tokio::spawn(async move {
            let linked = match resolver.resolve(&found, wanted, now, Patience::Long).await {
                Ok(Resolved::Link(link)) if link.size == size => {
                    Ok((Cdn::new(lanes, &link.url, link.size), link))
                }
                Ok(Resolved::Link(_)) => {
                    let (cache, name) = forgotten;
                    drop(tokio::task::spawn_blocking(move || cache.remove(&name)));
                    Err(crabby_pipeline::Error::Dead(CHANGED_SIZE.to_owned()))
                }
                Ok(Resolved::Direct(_)) => Err(crabby_pipeline::Error::Upstream(
                    UNEXPECTED_DIRECT.to_owned(),
                )),
                Err(error) => Err(link_failure(&error)),
            };
            sender.send_replace(Some(linked));
        });
        let link = receiver.clone();
        let lease = link_lease(
            &self.resolver,
            move || match link.borrow().as_ref() {
                Some(Ok((_, link))) => Some(link.clone()),
                _ => None,
            },
            now,
        );
        Opening {
            media: Media::later(Later::new(size, receiver, task)).stored(cache, name),
            expires: Some(now.saturating_add(LINK_RESERVE_SECONDS)),
            lease: Some(lease),
        }
    }
}

impl<H: Http, C: Connect> Releases for Live<H, C> {
    type Media = Media<C>;

    fn forget(&self, found: &Found, wanted: Wanted) {
        self.resolver.forget(found, wanted);
    }

    fn cache(&self, found: &Found, wanted: Wanted) -> Option<(Arc<MediaCache>, String)> {
        let cache = self.cache.as_ref()?;
        Some((Arc::clone(cache), MediaCache::name(found, wanted)))
    }

    fn touch(&self, found: &Found, now: i64) {
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let resolver = Arc::clone(&self.resolver);
        let found = found.clone();
        drop(runtime.spawn(async move {
            if let Err(error) = resolver.touch(&found, now).await {
                eprintln!(
                    "{}: a better release cannot be added in the background: {error}",
                    crate::NAME
                );
            }
        }));
    }

    async fn find(&self, query: Query, title: Title, taste: Taste, now: i64) -> Hits {
        let Some(profile) = crabby_sources::profile(&title, taste) else {
            eprintln!("{}: no TRaSH profile fits the user", crate::NAME);
            return Hits {
                releases: Vec::new(),
                complete: false,
            };
        };
        let picks = title
            .anilist
            .and_then(|cour| self.picks.torrents(cour.id))
            .unwrap_or_else(|| Arc::from([]));
        let selection = crabby_sources::select(
            &self.http,
            &self.resolver,
            &query,
            &title,
            &profile,
            picks,
            now,
        )
        .await;
        for (source, error) in &selection.report.failed {
            eprintln!("{}: the source {source} failed: {error}", crate::NAME);
        }
        selection.into()
    }

    async fn open(
        &self,
        found: &Found,
        wanted: Wanted,
        now: i64,
        patience: Patience,
    ) -> Result<Opening<Media<C>>, Refusal> {
        if matches!(found.identity, Identity::Torrent(_))
            && let Some(stored) = self.stored(found, wanted)
        {
            return Ok(self.later(found, wanted, stored, now));
        }
        let opening = match self
            .resolver
            .resolve(found, wanted, now, patience)
            .await
            .map_err(|error| refused(&error))?
        {
            Resolved::Link(link) => {
                let kept = link.clone();
                let lease = link_lease(&self.resolver, move || Some(kept.clone()), now);
                Opening {
                    media: Media::cdn(Cdn::new(Arc::clone(&self.lanes), &link.url, link.size)),
                    expires: Some(link.expires),
                    lease: Some(lease),
                }
            }
            Resolved::Direct(direct) => {
                let (pool, media) = direct.into_parts();
                Opening {
                    media: Media::nntp(Nntp::new(pool, media)),
                    expires: None,
                    lease: None,
                }
            }
        };
        Ok(match &self.cache {
            Some(cache) => Opening {
                media: opening
                    .media
                    .stored(Arc::clone(cache), MediaCache::name(found, wanted)),
                ..opening
            },
            None => opening,
        })
    }
}

#[derive(Clone)]
struct Lineup {
    key: ItemKey,
    taste: Taste,
    wanted: Wanted,
    anime: bool,
    original_language: Option<String>,
    preload: bool,
}

impl Lineup {
    fn of((key, taste): OpenKey, target: &Target, preload: bool) -> Self {
        Self {
            key,
            taste,
            wanted: target.title.wanted,
            anime: target.title.anime,
            original_language: Some(target.original_language.clone())
                .filter(|code| !code.is_empty()),
            preload,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Ranked {
    pub(crate) rank: usize,
    pub(crate) release: Found,
}

impl Ranked {
    fn first(release: Found) -> Self {
        Self { rank: 0, release }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Start,
    Continue,
    Preload,
}

type Merit = (bool, usize);

#[derive(Clone)]
struct Awaited {
    merit: Merit,
    release: Identity,
}

#[derive(Clone)]
enum Pick {
    Search(Query, Title),
    Known {
        releases: Vec<Ranked>,
        awaited: Option<Awaited>,
        waits_for: Option<Identity>,
    },
}

pub struct Opened<M> {
    pub key: ItemKey,
    pub release: Found,
    rank: usize,
    awaited: Option<Awaited>,
    waits_for: Mutex<Option<Identity>>,
    sure: bool,
    pub upstream: Arc<M>,
    pub spans: Arc<Spans>,
    pub info: MediaInfo,
    pub keyframes: Vec<Duration>,
    points: Vec<(Duration, u64)>,
    pub cues: Arc<[Duration]>,
    pub original_language: Option<String>,
    pub anime: bool,
    taste: Taste,
    wanted: Wanted,
    pub(crate) candidates: Vec<Ranked>,
    better: Mutex<Option<Found>>,
    fallback: AtomicBool,
    settled: AtomicI64,
    previewed: AtomicI64,
    failed: AtomicBool,
    link_expires: Option<i64>,
    expired: AtomicBool,
    unopened: AtomicBool,
    lease: Option<Lease>,
    used: AtomicI64,
    pub(crate) scripts: Flights<usize, Option<Arc<Script>>, String>,
    kept: Arc<Mutex<Kept>>,
    pictures: Flights<usize, Bytes, String>,
    attachments: Flights<(), Attachments, String>,
    spare_attachments: AtomicBool,
    fonts: tokio::sync::OnceCell<AttachedFonts>,
    claimed: watch::Sender<bool>,
}

#[derive(Default)]
pub(crate) struct Kept {
    ranges: HashMap<(u64, u64), Bytes>,
    bytes: u64,
}

impl Kept {
    fn get(&self, range: &Range<u64>) -> Option<Bytes> {
        self.ranges.get(&(range.start, range.end)).cloned()
    }

    fn keep(&mut self, range: &Range<u64>, data: &Bytes) {
        let length = data.len() as u64;
        let key = (range.start, range.end);
        if self.bytes.saturating_add(length) > KEPT_RANGE_BYTES || self.ranges.contains_key(&key) {
            return;
        }
        self.bytes += length;
        self.ranges.insert(key, data.clone());
    }

    pub(crate) fn forget(&mut self, ranges: &[Range<u64>]) {
        for range in ranges {
            if let Some(data) = self.ranges.remove(&(range.start, range.end)) {
                self.bytes -= data.len() as u64;
            }
        }
    }
}

impl<M> Opened<M> {
    fn recent(&self, now: i64) -> bool {
        now.saturating_sub(self.used.load(Ordering::Relaxed)) < OPEN_LIFETIME_SECONDS
    }

    pub fn expired(&self) -> bool {
        self.expired.load(Ordering::Relaxed)
    }

    pub fn fresh(&self, now: i64) -> bool {
        self.recent(now)
            && !self.expired()
            && self
                .link_expires
                .is_none_or(|expires| now < expires.saturating_sub(LINK_MARGIN_SECONDS))
    }

    fn claim(&self) -> bool {
        let first = !self.claimed.send_replace(true);
        if self.spare_attachments.swap(false, Ordering::Relaxed) {
            self.attachments.cancel(&());
        }
        first
    }

    pub(crate) fn is_claimed(&self) -> bool {
        *self.claimed.borrow()
    }

    async fn until_claimed(&self) {
        let mut claimed = self.claimed.subscribe();
        let _ = claimed.wait_for(|claimed| *claimed).await;
    }

    pub fn touch(&self, now: i64) {
        self.used.fetch_max(now, Ordering::Relaxed);
        if let Some(lease) = &self.lease {
            lease.renew(now);
        }
    }

    #[cfg(test)]
    pub fn idle(&self) {
        self.used
            .fetch_sub(OPEN_LIFETIME_SECONDS, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn age_lease(&self) {
        if let Some(lease) = &self.lease {
            lease
                .kept
                .fetch_sub(LEASE_INTERVAL_SECONDS, Ordering::Relaxed);
        }
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    fn usable(&self, now: i64) -> bool {
        !self.failed() && self.fresh(now)
    }

    fn ranked(&self) -> Ranked {
        Ranked {
            rank: self.rank,
            release: self.release.clone(),
        }
    }

    pub(crate) fn is_fallback(&self) -> bool {
        self.fallback.load(Ordering::Relaxed)
    }

    fn merit(&self) -> Merit {
        (self.release.format_score < 0, self.rank)
    }

    fn awaited(&self) -> Option<Awaited> {
        let best = self.awaited.clone()?;
        if !self.is_fallback() {
            return Some(best).filter(|best| best.merit >= self.merit());
        }
        Some(Awaited {
            release: self.waits_for().unwrap_or(best.release),
            ..best
        })
    }

    fn waits_for(&self) -> Option<Identity> {
        lock(&self.waits_for).clone()
    }

    fn fallback_wait(&self) -> Option<Identity> {
        self.waits_for().filter(|_| self.is_fallback())
    }

    fn settle(&self, now: i64) {
        self.settled.fetch_max(now, Ordering::Relaxed);
    }

    fn follow(&self, previous: &Self) {
        let settled = previous.settled.load(Ordering::Relaxed);
        self.settled.store(settled, Ordering::Relaxed);
        let previewed = previous.previewed.load(Ordering::Relaxed);
        self.previewed.store(previewed, Ordering::Relaxed);
    }

    fn rested(&self, now: i64) -> bool {
        now.saturating_sub(self.settled.load(Ordering::Relaxed)) >= FALLBACK_REST_SECONDS
    }

    fn preview(&self, now: i64) {
        self.previewed.fetch_max(now, Ordering::Relaxed);
    }

    fn unviewed(&self, now: i64) -> bool {
        now.saturating_sub(self.previewed.load(Ordering::Relaxed)) >= FALLBACK_REST_SECONDS
    }

    #[cfg(test)]
    pub fn rest(&self) {
        self.settled
            .fetch_sub(FALLBACK_REST_SECONDS, Ordering::Relaxed);
        self.previewed
            .fetch_sub(FALLBACK_REST_SECONDS, Ordering::Relaxed);
    }

    fn lineup(&self) -> Lineup {
        Lineup {
            key: self.key,
            taste: self.taste,
            wanted: self.wanted,
            anime: self.anime,
            original_language: self.original_language.clone(),
            preload: false,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Choice {
    pub allow: Allow,
    pub burn_in: bool,
    pub max_audio_channels: Option<u16>,
    pub language: Language,
    pub anime_audio: AnimeAudio,
}

struct Switch<M> {
    opened: Arc<Opened<M>>,
    output: Output,
    burn: Option<usize>,
}

fn video_rate(info: &MediaInfo) -> Option<f64> {
    info.streams.iter().find_map(|stream| match &stream.kind {
        Kind::Video(video) if !stream.picture() => video.frame_rate,
        _ => None,
    })
}

fn near(first: Option<f64>, second: Option<f64>, tolerance: f64) -> bool {
    match (first, second) {
        (Some(first), Some(second)) => (first - second).abs() <= tolerance,
        (None, None) => true,
        _ => false,
    }
}

type Picture = (Option<bool>, Option<[Option<String>; 3]>);

fn picture(info: &MediaInfo, tone_map: bool) -> Option<Picture> {
    info.streams.iter().find_map(|stream| match &stream.kind {
        Kind::Video(video) if !stream.picture() => Some((
            video.anamorphic,
            (!tone_map).then(|| {
                [
                    video.color_primaries.clone(),
                    video.color_transfer.clone(),
                    video.color_space.clone(),
                ]
            }),
        )),
        _ => None,
    })
}

fn same_audio(
    old: &MediaInfo,
    index: usize,
    new: &MediaInfo,
    default: Option<usize>,
) -> Option<usize> {
    let stream = old.streams.iter().find(|stream| stream.index == index)?;
    let Kind::Audio(audio) = &stream.kind else {
        return None;
    };
    let matching: Vec<_> = new
        .streams
        .iter()
        .filter(|candidate| {
            matches!(candidate.kind, Kind::Audio(_)) && candidate.language == stream.language
        })
        .collect();
    let found = matching
        .iter()
        .find(|candidate| {
            matches!(&candidate.kind, Kind::Audio(next) if next.channels == audio.channels)
        })
        .or_else(|| matching.first())
        .map(|candidate| candidate.index);
    match (found, &stream.language) {
        (Some(index), _) => Some(index),
        (None, None) => default,
        (None, Some(_)) => None,
    }
}

fn alternatives<M>(
    active: &Opened<M>,
    fault: Fault,
    encoded: bool,
    refused: &[Identity],
) -> Vec<Ranked> {
    let mut known = Vec::with_capacity(active.candidates.len() + 1);
    if fault == Fault::Expired && !refused.contains(&active.release.identity) {
        known.push(active.ranked());
    }
    if encoded {
        known.extend(
            active
                .candidates
                .iter()
                .filter(|candidate| {
                    candidate.release.cached
                        && candidate.release.identity != active.release.identity
                        && !refused.contains(&candidate.release.identity)
                })
                .cloned(),
        );
    }
    known
}

fn same_file<M>(old: &Opened<M>, new: &Opened<M>) -> bool {
    old.release.identity == new.release.identity && old.info == new.info
}

fn finished<M>(flight: Flight<Arc<Opened<M>>, String>) -> Option<Arc<Opened<M>>> {
    flight.peek().and_then(Result::ok)
}

fn check_keys<M>(kept: &Opened<M>) -> [CheckKey; 2] {
    [false, true].map(|preload| CheckKey {
        open: (kept.key, kept.taste),
        release: kept.release.identity.clone(),
        preload,
    })
}

fn interchangeable(old: (&MediaInfo, &Output), new: (&MediaInfo, &Output)) -> bool {
    let ((old_info, old_output), (new_info, new_output)) = (old, new);
    let (VideoPlan::Encode(before), VideoPlan::Encode(after)) =
        (&old_output.video, &new_output.video)
    else {
        return false;
    };
    let video = before.codec == after.codec
        && before.width == after.width
        && before.height == after.height
        && before.max_level == after.max_level
        && before.tone_map == after.tone_map
        && picture(old_info, before.tone_map) == picture(new_info, after.tone_map);
    let audio = match (old_output.audio, new_output.audio) {
        (
            Some((
                _,
                AudioPlan::Encode {
                    codec, channels, ..
                },
            )),
            Some((
                _,
                AudioPlan::Encode {
                    codec: next_codec,
                    channels: next_channels,
                    ..
                },
            )),
        ) => codec == next_codec && channels == next_channels,
        (None, None) => true,
        _ => false,
    };
    let seconds = |info: &MediaInfo| info.duration.map(|duration| duration.as_secs_f64());
    video
        && audio
        && old_output.segments == new_output.segments
        && old_output.segment_seconds == new_output.segment_seconds
        && near(
            video_rate(old_info),
            video_rate(new_info),
            FRAME_RATE_TOLERANCE,
        )
        && near(
            seconds(old_info),
            seconds(new_info),
            DURATION_TOLERANCE_SECONDS,
        )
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
    choice: Choice,
    switch: Mutex<Option<Switch<M>>>,
    failing: Mutex<Option<Fault>>,
    refused: Mutex<Vec<Identity>>,
    reopens: Flights<usize, Arc<Opened<M>>, String>,
    resumed: Flights<(), Arc<Opened<M>>, String>,
    lost: AtomicBool,
    missed: AtomicBool,
    cause: Arc<Cause>,
    stop: Arc<Stop>,
    transcode: tokio::sync::Mutex<Option<Transcode>>,
    init: Arc<watch::Sender<Option<Bytes>>>,
    fonts: PathBuf,
    used: AtomicI64,
    usage: Arc<Usage>,
    next_preloaded: AtomicBool,
}

impl<M> Play<M> {
    pub fn ended(&self) -> Arc<Stop> {
        Arc::clone(&self.stop)
    }

    pub fn claim_next_preload(&self) -> bool {
        !self.next_preloaded.swap(true, Ordering::Relaxed)
    }

    pub fn return_next_preload(&self) {
        self.next_preloaded.store(false, Ordering::Relaxed);
    }

    fn streamed(&self) {
        self.used.fetch_max(crate::web::now(), Ordering::Relaxed);
    }

    fn lose(&self) -> String {
        self.lost.store(true, Ordering::Relaxed);
        LOST_RELEASE.to_owned()
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    pub fn stale(&self, now: i64) -> bool {
        !self.usage.lasts(now)
    }

    fn is_abandoned(&self, now: i64) -> bool {
        self.stale(now)
            && now.saturating_sub(self.usage.last.load(Ordering::SeqCst)) >= ABANDONED_SECONDS
    }

    pub fn streaming(&self) -> Streaming {
        Streaming::new(&self.usage)
    }

    #[cfg(test)]
    pub fn leave(&self, seconds: i64) {
        self.usage
            .last
            .store(crate::web::now() - seconds, Ordering::SeqCst);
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

    pub fn active(&self) -> Arc<Opened<M>> {
        lock(&self.switch).as_ref().map_or_else(
            || Arc::clone(&self.opened),
            |switch| Arc::clone(&switch.opened),
        )
    }

    fn playing(&self) -> Option<(Arc<Opened<M>>, Output, Option<usize>)> {
        let output = self.decision.output.as_ref()?;
        Some(match lock(&self.switch).as_ref() {
            Some(switch) => (
                Arc::clone(&switch.opened),
                switch.output.clone(),
                switch.burn,
            ),
            None => (Arc::clone(&self.opened), output.clone(), self.burn()),
        })
    }

    #[cfg(test)]
    pub fn transcoding(&self) -> bool {
        self.transcode
            .try_lock()
            .map_or(true, |transcode| transcode.is_some())
    }

    fn encoded(&self) -> bool {
        matches!(
            self.decision.output.as_ref().map(|output| &output.video),
            Some(VideoPlan::Encode(_))
        )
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
    pub choice: Choice,
}

impl<M> Drop for Play<M> {
    fn drop(&mut self) {
        self.stop.stop();
        let switched = lock(&self.switch)
            .as_ref()
            .is_some_and(|switch| switch.burn.is_some());
        if self.burn().is_none() && !switched {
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

type Open<M> = fn(Reader<M>, Arc<AtomicBool>) -> Result<Demuxer, crabby_media::Error>;

async fn blocking<M, T, F>(
    opened: Arc<Opened<M>>,
    (open, limit, lane): (Open<M>, Duration, Lane),
    work: F,
) -> Result<T, String>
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
        let reader = lane.reader(Reader::new(
            Arc::clone(&opened.upstream),
            Arc::clone(&opened.spans),
            stop,
            runtime,
        ));
        let mut demuxer = open(reader, Arc::clone(&flag)).map_err(|error| error.to_string())?;
        work(&mut demuxer, &flag)
    });
    match tokio::time::timeout(limit, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("the media work stopped".to_owned()),
        Err(_) => Err("the media work took too long".to_owned()),
    }
}

fn joined(parts: Vec<Bytes>) -> Bytes {
    if parts.len() == 1 {
        return parts.into_iter().next().unwrap_or_default();
    }
    Bytes::from(parts.concat())
}

pub(crate) async fn ranges<U: Upstream>(
    (upstream, spans, kept): (Arc<U>, Arc<Spans>, &Mutex<Kept>),
    wanted: Vec<Range<u64>>,
    cancel: &AtomicBool,
) -> Result<Vec<Bytes>, crabby_pipeline::Error> {
    let permits = Arc::new(Semaphore::new(PARALLEL_RANGES));
    let mut tasks = JoinSet::new();
    let mut found = vec![Bytes::new(); wanted.len()];
    for (position, range) in wanted.into_iter().enumerate() {
        if let Some(data) = lock(kept).get(&range) {
            found[position] = data;
            continue;
        }
        let upstream = Arc::clone(&upstream);
        let spans = Arc::clone(&spans);
        let permits = Arc::clone(&permits);
        tasks.spawn(async move {
            let _permit = permits
                .acquire_owned()
                .await
                .map_err(|_| crabby_pipeline::Error::Stopped)?;
            let length = range.end.saturating_sub(range.start);
            let mut feed = Feed::start_with_priority(
                upstream,
                Some(spans),
                (range.start, range.end),
                length,
                Priority::Background,
            );
            let mut parts = Vec::new();
            while let Some(chunk) = feed.recv().await {
                parts.push(chunk?.data);
            }
            Ok::<_, crabby_pipeline::Error>((position, range, joined(parts)))
        });
    }
    let mut check = tokio::time::interval(CANCEL_CHECK);
    loop {
        tokio::select! {
            done = tasks.join_next() => {
                let Some(done) = done else {
                    return Ok(found);
                };
                let (position, range, data) = done
                    .map_err(|error| crabby_pipeline::Error::Upstream(error.to_string()))??;
                lock(kept).keep(&range, &data);
                found[position] = data;
            }
            _ = check.tick() => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(crabby_pipeline::Error::Stopped);
                }
            }
        }
    }
}

fn upstream_fault(error: &crabby_pipeline::Error) -> bool {
    matches!(
        error,
        crabby_pipeline::Error::Upstream(_)
            | crabby_pipeline::Error::RateLimited(_)
            | crabby_pipeline::Error::Expired(_)
            | crabby_pipeline::Error::Dead(_)
    )
}

type ScriptFlight = Flight<Option<Arc<Script>>, String>;

fn extraction<M: Upstream>(opened: &Arc<Opened<M>>, index: usize) -> ScriptFlight {
    let shared = Arc::clone(opened);
    let upstream = Arc::clone(&opened.upstream);
    let spans = Arc::clone(&opened.spans);
    let kept = Arc::clone(&opened.kept);
    let runtime = Handle::current();
    opened.scripts.start(index, async move {
        blocking(
            shared,
            (crabby_media::open, EXTRACTION_LIMIT, Lane::Warm),
            move |demuxer, cancel| {
                read_indexed(demuxer, index, (&upstream, &spans, &kept), &runtime, cancel)
                    .map(|script| script.map(Arc::new))
                    .map_err(|error| error.to_string())
            },
        )
        .await
    })
}

fn whole_read<M: Upstream>(opened: &Arc<Opened<M>>, index: usize) -> ScriptFlight {
    let shared = Arc::clone(opened);
    opened.scripts.renew(index, Option::is_some, async move {
        blocking(
            shared,
            (crabby_media::open, SCRIPT_LIMIT, Lane::Warm),
            move |demuxer, cancel| {
                crabby_media::read_text(demuxer, index, cancel)
                    .map(|script| Some(Arc::new(script)))
                    .map_err(|error| error.to_string())
            },
        )
        .await
    })
}

async fn waited(
    deadline: tokio::time::Instant,
    mut flight: ScriptFlight,
) -> Result<Option<Arc<Script>>, String> {
    match tokio::time::timeout_at(deadline, flight.wait()).await {
        Ok(Some(read)) => read,
        Ok(None) => Err("the subtitle read stopped".to_owned()),
        Err(_) => Err("the subtitle is still read in the background".to_owned()),
    }
}

pub(crate) fn read_indexed<U: Upstream>(
    demuxer: &mut Demuxer,
    index: usize,
    source: (&Arc<U>, &Arc<Spans>, &Mutex<Kept>),
    runtime: &Handle,
    cancel: &AtomicBool,
) -> Result<Option<Script>, crabby_media::Error> {
    let (upstream, spans, kept) = source;
    let size = upstream.size();
    let mut upstream_failed = false;
    let mut asked = Vec::new();
    let mut fetch = |wanted: &[Range<u64>]| {
        asked.extend_from_slice(wanted);
        runtime
            .block_on(ranges(
                (Arc::clone(upstream), Arc::clone(spans), kept),
                wanted.to_vec(),
                cancel,
            ))
            .map_err(|error| match error {
                crabby_pipeline::Error::Stopped => crabby_media::Error::Cancelled,
                other => {
                    upstream_failed |= upstream_fault(&other);
                    crabby_media::Error::Io(other.to_string())
                }
            })
    };
    let read = crabby_media::read_text_indexed(demuxer, index, size, &mut fetch, cancel);
    let resumed = match &read {
        Err(crabby_media::Error::Cancelled) => true,
        Err(crabby_media::Error::Io(_)) => upstream_failed,
        _ => false,
    };
    if !resumed {
        lock(kept).forget(&asked);
    }
    let reason = match read {
        Ok(crabby_media::Indexed::Read(script)) => return Ok(Some(script)),
        Ok(crabby_media::Indexed::Unusable(reason)) => reason.to_owned(),
        Err(crabby_media::Error::Io(error)) if !upstream_failed => {
            format!("a range read failed: {error}")
        }
        Err(error) => return Err(error),
    };
    eprintln!(
        "{}: the subtitle {index} cannot be read by index ({reason})",
        crate::NAME
    );
    Ok(None)
}

struct Work<M> {
    opened: Arc<Opened<M>>,
    output: Output,
    starts: Vec<Duration>,
    burn: Option<usize>,
    fonts: PathBuf,
    init: Arc<watch::Sender<Option<Bytes>>>,
    cause: Arc<Cause>,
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
        )
        .reporting(self.cause);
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
                encoder: crabby_media::session_encoder(&self.output),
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

#[derive(Default)]
struct Usage {
    running: AtomicUsize,
    last: AtomicI64,
}

impl Usage {
    fn note(&self, now: i64) {
        self.last.fetch_max(now, Ordering::SeqCst);
    }

    fn lasts(&self, now: i64) -> bool {
        self.running.load(Ordering::SeqCst) > 0
            || now.saturating_sub(self.last.load(Ordering::SeqCst)) < OPEN_LIFETIME_SECONDS
    }
}

pub struct Streaming(Arc<Usage>);

impl Streaming {
    fn new(usage: &Arc<Usage>) -> Self {
        usage.running.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(usage))
    }
}

impl Drop for Streaming {
    fn drop(&mut self) {
        self.0.note(crate::web::now());
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Streamed<M> {
    opened: Arc<Opened<M>>,
    usage: Arc<Usage>,
}

impl<M> Streamed<M> {
    fn held(&self, now: i64) -> Option<Arc<Opened<M>>> {
        (self.usage.lasts(now) && !self.opened.failed()).then(|| Arc::clone(&self.opened))
    }
}

fn make_room<M>(streamed: &mut HashMap<OpenKey, Streamed<M>>) {
    while streamed.len() >= MAX_STREAMED_ITEMS {
        let oldest = streamed
            .iter()
            .filter(|(_, item)| item.usage.running.load(Ordering::SeqCst) == 0)
            .min_by_key(|(_, item)| item.usage.last.load(Ordering::SeqCst))
            .map(|(key, _)| *key);
        let Some(oldest) = oldest else {
            return;
        };
        streamed.remove(&oldest);
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CheckKey {
    open: OpenKey,
    release: Identity,
    preload: bool,
}

pub type Preloading<M> = oneshot::Receiver<Arc<Opened<M>>>;

enum Launch {
    Busy,
    Failed(crabby_pipeline::Error),
}

pub struct Playback<R: Releases> {
    releases: Arc<R>,
    marks: Marks,
    pub(crate) probes: Arc<Probes>,
    store: Arc<Store>,
    preload_failures: Mutex<HashMap<(ItemKey, Taste), i64>>,
    ended: Mutex<VecDeque<String>>,
    reports: Mutex<()>,
    opened: Flights<OpenKey, Arc<Opened<R::Media>>, String>,
    preloaded: Flights<OpenKey, Arc<Opened<R::Media>>, String>,
    checks: Flights<CheckKey, Arc<Opened<R::Media>>, String>,
    streamed: Mutex<HashMap<OpenKey, Streamed<R::Media>>>,
    sessions: Mutex<Sessions<R::Media>>,
    transcoders: Transcoders,
    preloads: Arc<Semaphore>,
    head_start: Duration,
    check_limit: Duration,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn year(date: Option<&str>) -> Option<u16> {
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

pub(crate) fn absolute_number(seasons: &[SeasonSummary], season: u16, episode: u16) -> Option<u16> {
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
            anilist: summary
                .anime
                .then(|| anilist(&meta.mapping(), key))
                .flatten(),
        },
        original_language: summary.original_language.clone(),
    })
}

pub(crate) fn anilist(mapping: &Mapping, key: ItemKey) -> Option<AniList> {
    match key {
        ItemKey::Movie(id) => Some(AniList {
            id: mapping.movie(id)?.anilist?,
            episode: None,
        }),
        ItemKey::Episode {
            show,
            season,
            episode,
        } => {
            let found = mapping.episode(show, season, episode)?;
            Some(AniList {
                id: found.ids.anilist?,
                episode: match found.numbering {
                    Numbering::Relative(number) => Some(number),
                    Numbering::Absolute => None,
                },
            })
        }
        _ => None,
    }
}

#[derive(Debug)]
pub(crate) struct ProbeFailure {
    reason: String,
    pub(crate) hold: Option<i64>,
    pub(crate) expired: bool,
}

impl ProbeFailure {
    fn passing(reason: &str) -> Self {
        Self {
            reason: reason.to_owned(),
            hold: None,
            expired: false,
        }
    }

    fn unfinished(reason: &str, hold: i64, cause: &Cause) -> Self {
        match cause.take() {
            Some(upstream) => Self::upstream(&upstream),
            None => Self {
                reason: reason.to_owned(),
                hold: Some(hold),
                expired: false,
            },
        }
    }

    fn upstream(upstream: &crabby_pipeline::Error) -> Self {
        Self {
            hold: (upstream.fault() == Fault::Dead).then_some(DEAD_HOLD_SECONDS),
            reason: upstream.to_string(),
            expired: upstream.fault() == Fault::Expired,
        }
    }
}

fn probe<M: Upstream>(
    upstream: Arc<M>,
    spans: Arc<Spans>,
    stop: Arc<Stop>,
    runtime: Handle,
    cause: Arc<Cause>,
    lane: Lane,
) -> Result<Probed, ProbeFailure> {
    let flag = stop.flag();
    let tail = if upstream.size() > media::PROBE_BYTES.saturating_add(PROBE_TAIL_BYTES) {
        PROBE_TAIL_BYTES
    } else {
        0
    };
    let reader = Reader::new(upstream, spans, stop, runtime)
        .recording()
        .reporting(Arc::clone(&cause));
    let reader = lane.reader(reader).prefetching(tail);
    let demuxer = crabby_media::open(reader, flag).map_err(|error| match cause.take() {
        Some(upstream) => ProbeFailure::upstream(&upstream),
        None => ProbeFailure {
            reason: error.to_string(),
            hold: Some(PROBE_HOLD_SECONDS),
            expired: false,
        },
    })?;
    Ok(Probed {
        info: demuxer.info(),
        keyframes: demuxer.keyframes(),
        points: demuxer.seek_points(),
        cues: demuxer.cue_starts(),
        spans: None,
    })
}

async fn probed<M: Upstream>(
    upstream: Arc<M>,
    spans: Arc<Spans>,
    lane: Lane,
) -> Result<Probed, ProbeFailure> {
    let stop = Stop::new();
    let _halt = Halt(Arc::clone(&stop));
    let runtime = Handle::current();
    let cause = Arc::new(Cause::default());
    let recorded = Arc::clone(&cause);
    let read = Arc::clone(&spans);
    let work =
        tokio::task::spawn_blocking(move || probe(upstream, spans, stop, runtime, recorded, lane));
    match tokio::time::timeout(lane.limit(), work).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) if error.is_cancelled() => Err(ProbeFailure::passing("the probe stopped")),
        Ok(Err(_)) => Err(ProbeFailure::unfinished(
            "the probe failed",
            PROBE_HOLD_SECONDS,
            &cause,
        )),
        Err(_) => {
            let reason = format!(
                "the probe took too long after {} KiB",
                read.bytes() / KIBIBYTE
            );
            match lane {
                Lane::Spare | Lane::Kept => Err(ProbeFailure::passing(&reason)),
                Lane::Open | Lane::Warm => Err(ProbeFailure::unfinished(
                    &reason,
                    SLOW_PROBE_HOLD_SECONDS,
                    &cause,
                )),
            }
        }
    }
}

pub(crate) async fn checked<M: Upstream>(
    upstream: Arc<M>,
    spans: Arc<Spans>,
    priority: Priority,
) -> Result<(), ProbeFailure> {
    let end = CHECK_BYTES.min(upstream.size());
    let mut feed = Feed::start_with_priority(upstream, None, (0, end), end, priority);
    let read = async {
        while let Some(item) = feed.recv().await {
            let chunk = item?;
            spans.insert(chunk.offset, chunk.data);
        }
        Ok::<(), crabby_pipeline::Error>(())
    };
    let spare = priority == Priority::Spare;
    let limit = if spare { SPARE_LIMIT } else { PROBE_LIMIT };
    match tokio::time::timeout(limit, read).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(ProbeFailure::upstream(&error)),
        Err(_) => Err(ProbeFailure {
            reason: "the start of the file took too long".to_owned(),
            hold: (!spare).then_some(SLOW_PROBE_HOLD_SECONDS),
            expired: false,
        }),
    }
}

fn fast(release: &Found) -> bool {
    release.immediate && release.format_score >= 0
}

fn better(candidates: &[Candidate]) -> Option<&Found> {
    let mut clear = candidates
        .iter()
        .filter(|candidate| !candidate.marked)
        .map(|candidate| &candidate.release);
    let front = clear.next().filter(|front| !front.immediate)?;
    clear.any(fast).then_some(front)
}

fn open_wait() -> Duration {
    torbox::UNCACHED_WAIT + PROBE_LIMIT + SEARCH_ALLOWANCE
}

fn probe_spans() -> Arc<Spans> {
    Arc::new(Spans::new(
        media::PROBE_BYTES + INDEX_ALLOWANCE + MAX_RESUME_BYTES,
    ))
}

pub(crate) fn resume_range(
    size: u64,
    duration: Option<Duration>,
    points: &[(Duration, u64)],
    resume: Duration,
) -> Option<Range<u64>> {
    byte_range(
        (size, duration, points),
        resume,
        (RESUME_SECONDS, MIN_RESUME_BYTES, MAX_RESUME_BYTES),
    )
}

pub(crate) fn disk_range(
    size: u64,
    duration: Option<Duration>,
    points: &[(Duration, u64)],
    position: Duration,
) -> Option<Range<u64>> {
    disk_range_for(size, duration, points, (position, DISK_SECONDS))
}

pub(crate) fn disk_range_for(
    size: u64,
    duration: Option<Duration>,
    points: &[(Duration, u64)],
    (position, seconds): (Duration, u64),
) -> Option<Range<u64>> {
    let lead = Duration::from_secs(u64::from(media::SEGMENT_SECONDS));
    let begin = position.saturating_sub(lead);
    let keyframes_before = points.partition_point(|(time, _)| *time <= begin);
    let (keyframe, _) = *points.get(keyframes_before.checked_sub(1)?)?;
    let before_position = position
        .saturating_sub(keyframe)
        .as_secs()
        .saturating_add(1);
    let runtime = duration?.as_secs().max(1);
    let bytes_before = u128::from(size) * u128::from(before_position) / u128::from(runtime);
    let most = MAX_DISK_BYTES.saturating_add(u64::try_from(bytes_before).unwrap_or(u64::MAX));
    byte_range(
        (size, duration, points),
        begin,
        (before_position + seconds, MIN_RESUME_BYTES, most),
    )
}

fn byte_range(
    (size, duration, points): (u64, Option<Duration>, &[(Duration, u64)]),
    resume: Duration,
    (wanted_seconds, min_bytes, max_bytes): (u64, u64, u64),
) -> Option<Range<u64>> {
    let seconds = duration?.as_secs();
    if seconds == 0 {
        return None;
    }
    let before = points.partition_point(|(time, _)| *time <= resume);
    let (time, start) = *points.get(before.checked_sub(1)?)?;
    if resume.saturating_sub(time) > MAX_KEYFRAME_GAP {
        return None;
    }
    let length = u128::from(size) * u128::from(wanted_seconds) / u128::from(seconds);
    let length =
        u64::try_from(length).map_or(max_bytes, |length| length.clamp(min_bytes, max_bytes));
    let end = start.saturating_add(length).min(size);
    (start < end).then_some(start..end)
}

async fn prefetch_resume<M: Upstream>(opened: &Opened<M>, resume: Duration) {
    let Some(range) = resume_range(
        opened.upstream.size(),
        opened.info.duration,
        &opened.points,
        resume,
    ) else {
        return;
    };
    if opened.is_claimed() {
        return;
    }
    let room = opened.spans.free();
    if room < MIN_RESUME_BYTES {
        return;
    }
    let length = (range.end - range.start).min(room);
    let mut feed = Feed::start_with_priority(
        Arc::clone(&opened.upstream),
        Some(Arc::clone(&opened.spans)),
        (range.start, range.start + length),
        length,
        Priority::Spare,
    );
    let fill = async {
        tokio::select! {
            () = opened.until_claimed() => {}
            () = async {
                while let Some(Ok(chunk)) = feed.recv().await {
                    if !opened.spans.insert(chunk.offset, chunk.data) {
                        return;
                    }
                }
            } => {}
        }
    };
    if tokio::time::timeout(RESUME_FETCH_LIMIT, fill)
        .await
        .is_err()
    {
        eprintln!("{}: the resume point was not fetched in time", crate::NAME);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Memory(Option<Duration>),
    Disk(Duration),
}

fn span_runs(spans: &Spans) -> Vec<(u64, Vec<Bytes>)> {
    let mut runs = Vec::new();
    let mut at = 0;
    loop {
        if spans.get(at).is_none() {
            match spans.next_start(at) {
                Some(start) => at = start,
                None => return runs,
            }
        }
        let start = at;
        let mut chunks = Vec::new();
        while at - start < DISK_PART_BYTES
            && let Some(data) = spans.get(at)
        {
            at += data.len() as u64;
            chunks.push(data);
        }
        runs.push((start, chunks));
    }
}

async fn write_part(
    (cache, name): &(Arc<MediaCache>, String),
    size: u64,
    start: u64,
    chunks: Vec<Bytes>,
) {
    let cache = Arc::clone(cache);
    let name = name.clone();
    let written =
        tokio::task::spawn_blocking(move || cache.write(&name, size, start, &chunks)).await;
    if let Ok(Err(error)) = written {
        eprintln!("{}: media cannot be stored: {error}", crate::NAME);
    }
}

async fn claimed(stored: &(Arc<MediaCache>, String)) -> Option<Claim> {
    let waited = async {
        loop {
            if let Some(claim) = stored.0.claim(&stored.1) {
                return claim;
            }
            tokio::time::sleep(CLAIM_RETRY).await;
        }
    };
    tokio::time::timeout(CLAIM_WAIT, waited).await.ok()
}

pub(crate) fn skip_targets(
    segments: &[MediaSegment],
    duration: Option<Duration>,
    after: Duration,
) -> Vec<Duration> {
    segments
        .iter()
        .filter(|segment| matches!(segment.kind, SegmentType::Intro | SegmentType::Recap))
        .map(|segment| segment.end)
        .filter(|end| *end > after && duration.is_none_or(|duration| *end < duration))
        .collect()
}

pub(crate) fn gaps(stored: &(Arc<MediaCache>, String), range: &Range<u64>) -> Vec<Range<u64>> {
    let mut gaps = Vec::new();
    let mut at = range.start;
    while at < range.end {
        if let Some((start, length)) = stored.0.covering(&stored.1, at) {
            at = start + length;
            continue;
        }
        let end = stored
            .0
            .next_start(&stored.1, at)
            .map_or(range.end, |next| next.min(range.end));
        gaps.push(at..end);
        at = end;
    }
    gaps
}

async fn store_fonts<M: Upstream>(opened: &Arc<Opened<M>>) -> Result<(), String> {
    let _turn = tokio::time::timeout(SPARE_LIMIT, SPARE_ATTACHMENT_READS.acquire())
        .await
        .map_err(|_| SLOW_ATTACHMENTS.to_owned())?
        .map_err(|error| error.to_string())?;
    blocking(
        Arc::clone(opened),
        (crabby_media::open_header, SPARE_LIMIT, Lane::Kept),
        |demuxer, _| Ok(demuxer.attachments().len()),
    )
    .await
    .map(drop)
}

async fn keep_on_disk<M: Upstream>(
    opened: &Arc<Opened<M>>,
    stored: (Arc<MediaCache>, String),
    positions: &[Duration],
    fonts: bool,
) -> Option<crabby_pipeline::Error> {
    let with_fonts = fonts && font_pack(&opened.info) && ass_tracks(&opened.info).next().is_some();
    let Some(_claim) = claimed(&stored).await else {
        if with_fonts {
            warm_fonts(opened);
        }
        return None;
    };
    if with_fonts && let Err(error) = store_fonts(opened).await {
        eprintln!(
            "{}: the fonts of a title were not stored: {error}",
            crate::NAME
        );
    }
    let Ok(Ok(_fill)) = tokio::time::timeout(SPARE_LIMIT, DISK_FILLS.acquire()).await else {
        eprintln!("{}: a title had no turn to be stored", crate::NAME);
        return None;
    };
    let work = async {
        let size = opened.upstream.size();
        for (start, chunks) in span_runs(&opened.spans) {
            if !stored
                .0
                .covered(&stored.1, start, start + chunks_length(&chunks))
            {
                write_part(&stored, size, start, chunks).await;
            }
        }
        for seconds in [FIRST_DISK_SECONDS, DISK_SECONDS] {
            for position in positions {
                let Some(range) = disk_range_for(
                    size,
                    opened.info.duration,
                    &opened.points,
                    (*position, seconds),
                ) else {
                    continue;
                };
                for gap in gaps(&stored, &range) {
                    if let Some(error) = store_range(opened, &stored, size, gap).await {
                        return Some(error);
                    }
                }
            }
        }
        None
    };
    match tokio::time::timeout(SPARE_LIMIT, work).await {
        Ok(failure) => failure,
        Err(_) => {
            eprintln!("{}: a title was not stored in time", crate::NAME);
            None
        }
    }
}

async fn store_range<M: Upstream>(
    opened: &Opened<M>,
    stored: &(Arc<MediaCache>, String),
    size: u64,
    range: Range<u64>,
) -> Option<crabby_pipeline::Error> {
    let mut feed = Feed::start_with_priority(
        Arc::clone(&opened.upstream),
        Some(Arc::clone(&opened.spans)),
        (range.start, range.end),
        FILL_WINDOW_BYTES,
        Priority::Spare,
    );
    let _held = Held::new(stored);
    let mut start = range.start;
    let mut chunks = Vec::new();
    let mut failure = None;
    while let Some(item) = feed.recv().await {
        let chunk = match item {
            Ok(chunk) => chunk,
            Err(error) => {
                failure = Some(error);
                break;
            }
        };
        stored.0.hold(&stored.1, chunk.offset, chunk.data.clone());
        chunks.push(chunk.data);
        let length = chunks_length(&chunks);
        if length >= DISK_PART_BYTES {
            write_part(stored, size, start, std::mem::take(&mut chunks)).await;
            start += length;
            stored.0.release(&stored.1, start);
        }
    }
    if !chunks.is_empty() {
        write_part(stored, size, start, chunks).await;
    }
    failure
}

struct Held<'a>(&'a (Arc<MediaCache>, String));

impl<'a> Held<'a> {
    fn new(stored: &'a (Arc<MediaCache>, String)) -> Self {
        stored.0.start_holding(&stored.1);
        Self(stored)
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.0.forget_held(&self.0.1);
    }
}

fn chunks_length(chunks: &[Bytes]) -> u64 {
    chunks.iter().map(|chunk| chunk.len() as u64).sum()
}

#[derive(Clone, Copy)]
enum Lane {
    Open,
    Warm,
    Spare,
    Kept,
}

impl Lane {
    const fn limit(self) -> Duration {
        match self {
            Self::Open | Self::Warm => PROBE_LIMIT,
            Self::Spare | Self::Kept => SPARE_LIMIT,
        }
    }

    const fn priority(self) -> Priority {
        match self {
            Self::Open => Priority::Playback,
            Self::Warm => Priority::Background,
            Self::Spare | Self::Kept => Priority::Spare,
        }
    }

    const fn header(self) -> Self {
        match self {
            Self::Open | Self::Warm => Self::Warm,
            Self::Spare => Self::Spare,
            Self::Kept => Self::Kept,
        }
    }

    fn reader<M: Upstream>(self, reader: Reader<M>) -> Reader<M> {
        match self {
            Self::Open => reader,
            Self::Warm => reader.background(),
            Self::Spare => reader.spare(),
            Self::Kept => reader.spare().recording(),
        }
    }
}

fn warm<M: Upstream>(upstream: Arc<M>, spans: Arc<Spans>, lane: Lane) {
    let Ok(runtime) = Handle::try_current() else {
        return;
    };
    drop(runtime.spawn(async move {
        if let Err(failure) = probed(upstream, spans, lane).await {
            eprintln!(
                "{}: the header of a known release cannot be read: {}",
                crate::NAME,
                failure.reason
            );
        }
    }));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    Now,
    Later,
    Never,
}

#[derive(Clone, Copy)]
enum Beside {
    Stalled,
    Slow,
}

struct Candidate {
    rank: usize,
    release: Found,
    marked: bool,
    asked: bool,
}

impl Candidate {
    fn ranked(self) -> Ranked {
        Ranked {
            rank: self.rank,
            release: self.release,
        }
    }
}

fn place(candidate: &Candidate) -> (bool, bool, usize) {
    (candidate.marked, !fast(&candidate.release), candidate.rank)
}

fn merit(candidate: &Candidate) -> Merit {
    (candidate.release.format_score < 0, candidate.rank)
}

fn awaited(candidate: &Candidate) -> Awaited {
    Awaited {
        merit: merit(candidate),
        release: candidate.release.identity.clone(),
    }
}

fn best_of(awaited: impl IntoIterator<Item = Awaited>) -> Option<Awaited> {
    awaited.into_iter().min_by_key(|best| best.merit)
}

fn ahead(candidate: &Candidate, opened: Merit) -> bool {
    !candidate.marked && merit(candidate) < opened
}

struct Again<M> {
    opened: Arc<Opened<M>>,
    limit: Merit,
}

impl<M> Again<M> {
    fn stays(&self, order: &Order, store: &Store, now: i64, sure: bool) -> String {
        let best = order
            .unsettled(&[])
            .filter(|best| best.merit < self.limit)
            .map(|best| best.release);
        if sure {
            self.opened
                .fallback
                .store(best.is_some(), Ordering::Relaxed);
        }
        let mut waits_for = lock(&self.opened.waits_for);
        if sure || waits_for.is_none() {
            *waits_for = best;
        }
        drop(waits_for);
        remember(store, &self.opened, now, sure);
        NO_BETTER.to_owned()
    }
}

fn remember<M>(store: &Store, opened: &Opened<M>, now: i64, sure: bool) {
    if opened.failed() {
        return;
    }
    let (key, taste) = (opened.key, opened.taste);
    let fallback = opened.is_fallback() || (!sure && picked::waits(store, key, taste, now));
    if fallback && !opened.is_claimed() {
        opened.fallback.store(true, Ordering::Relaxed);
        return;
    }
    let waits_for = opened.waits_for();
    let standing = if fallback {
        Standing::Fallback(waits_for.as_ref())
    } else {
        Standing::Chosen
    };
    let waits = picked::save(store, key, taste, &opened.release, now, standing);
    opened.fallback.store(waits, Ordering::Relaxed);
}

struct Order {
    queue: VecDeque<Candidate>,
    held: Vec<Candidate>,
    left: Vec<Candidate>,
    cut: Vec<Candidate>,
    prepared: Vec<Identity>,
    attempts: usize,
    limit: Option<Merit>,
    spared: Option<Awaited>,
    delayed: Option<Awaited>,
    preload: bool,
    patient: bool,
}

impl Order {
    fn new(mut queue: Vec<Candidate>, searched: bool, preload: bool, limit: Option<Merit>) -> Self {
        if searched {
            queue.sort_by_key(place);
        } else {
            queue.sort_by_key(|candidate| candidate.marked);
        }
        let cut = queue.split_off(queue.len().min(MAX_CANDIDATES + 1));
        Self {
            queue: queue.into(),
            held: Vec::new(),
            left: Vec::new(),
            cut,
            prepared: Vec::new(),
            attempts: 0,
            limit,
            spared: None,
            delayed: None,
            preload,
            patient: false,
        }
    }

    fn has_budget(&self, release: &Found) -> bool {
        release.cached
            || self.prepared.contains(&release.identity)
            || self.attempts + self.prepared.len() < MAX_ATTEMPTS
    }

    fn turn(&self, candidate: &Candidate) -> Turn {
        let release = &candidate.release;
        if self.limit.is_some_and(|limit| !ahead(candidate, limit)) {
            return Turn::Never;
        }
        if self.patient {
            return if self.has_budget(release) {
                Turn::Now
            } else {
                Turn::Never
            };
        }
        let waits = candidate.marked
            || !release.immediate
            || (release.format_score < 0 && !self.held.is_empty())
            || !self.has_budget(release);
        if waits {
            Turn::Later
        } else if self.preload && !release.cached {
            Turn::Never
        } else {
            Turn::Now
        }
    }

    fn settle(&mut self) {
        while let Some(candidate) = self.queue.front() {
            let turn = self.turn(candidate);
            if turn == Turn::Now {
                return;
            }
            if turn == Turn::Never && self.preload {
                self.left.extend(self.queue.drain(..));
                return;
            }
            let Some(candidate) = self.queue.pop_front() else {
                return;
            };
            if turn == Turn::Later {
                self.held.push(candidate);
            } else {
                self.left.push(candidate);
            }
        }
    }

    fn charge(&mut self, release: &Found) {
        if !release.cached && !self.prepared.contains(&release.identity) {
            self.prepared.push(release.identity.clone());
        }
    }

    fn next(&mut self) -> Option<Candidate> {
        self.settle();
        let candidate = self.queue.pop_front()?;
        if self.patient {
            self.charge(&candidate.release);
        }
        Some(candidate)
    }

    fn wait(&mut self) -> bool {
        if self.patient || self.preload || self.held.is_empty() {
            return false;
        }
        self.patient = true;
        self.held.sort_by_key(|candidate| candidate.rank);
        self.queue.extend(self.held.drain(..));
        true
    }

    fn prepared(&mut self, mut candidate: Candidate) -> Candidate {
        candidate.release.preparing = true;
        candidate.release.immediate = false;
        candidate.asked = true;
        self.charge(&candidate.release);
        candidate
    }

    fn fail(&mut self, candidate: &Candidate, tried: bool, settled: bool) {
        self.attempts += usize::from(tried);
        self.prepared
            .retain(|identity| *identity != candidate.release.identity);
        if !settled {
            let failed = awaited(candidate);
            if !candidate.marked && !candidate.release.immediate {
                self.delayed = best_of(self.delayed.take().into_iter().chain([failed.clone()]));
            }
            self.spared = best_of(self.spared.take().into_iter().chain([failed]));
        }
    }

    fn beside(&mut self, running: &[Running]) -> Option<Beside> {
        if self.preload || self.attempts + running.len() >= MAX_ATTEMPTS {
            return None;
        }
        self.settle();
        let next = self.queue.front()?;
        let cached = running
            .iter()
            .filter(|entry| entry.candidate.release.cached)
            .count();
        if running.len() == 1 && cached == 1 && next.release.cached {
            Some(Beside::Stalled)
        } else if self.patient && cached == 0 && !next.marked && next.release.format_score >= 0 {
            Some(Beside::Slow)
        } else {
            None
        }
    }

    fn unopened<'a>(&'a self, running: &'a [Running]) -> impl Iterator<Item = &'a Candidate> {
        self.left
            .iter()
            .chain(&self.queue)
            .chain(&self.held)
            .chain(&self.cut)
            .chain(running.iter().map(|entry| &entry.candidate))
            .filter(|candidate| !candidate.marked)
    }

    fn awaited<'a>(&'a self, running: &'a [Running]) -> Option<&'a Candidate> {
        self.unopened(running)
            .filter(|candidate| !candidate.release.immediate)
            .min_by_key(|candidate| merit(candidate))
    }

    fn unsettled(&self, running: &[Running]) -> Option<Awaited> {
        best_of(
            self.unopened(running)
                .map(awaited)
                .chain(self.spared.clone()),
        )
    }

    fn held_back(&self) -> bool {
        self.preload
            && self.limit.is_some_and(|limit| {
                self.unopened(&[]).any(|candidate| {
                    merit(candidate) < limit
                        && candidate.release.immediate
                        && !candidate.release.cached
                })
            })
    }

    fn rest(mut self) -> Vec<Ranked> {
        self.left.extend(self.queue);
        self.left.extend(self.held);
        self.left.sort_by_key(place);
        self.left.into_iter().map(Candidate::ranked).collect()
    }
}

struct Stores<R> {
    releases: Arc<R>,
    marks: Marks,
    probes: Arc<Probes>,
}

async fn open_release<R: Releases>(
    stores: Stores<R>,
    lineup: Lineup,
    pick: Pick,
    now: i64,
    head_start: Duration,
    again: Option<Arc<Opened<R::Media>>>,
) -> Result<Arc<Opened<R::Media>>, String> {
    let Stores {
        releases,
        marks,
        probes,
    } = stores;
    let timeline = Arc::new(Timeline::new());
    let Lineup {
        key,
        taste,
        wanted,
        anime,
        original_language,
        preload,
    } = lineup;
    let searched = matches!(pick, Pick::Search(..));
    let (ranked, carried, known_wait, complete) = match pick {
        Pick::Search(query, title) => {
            let hits = releases.find(query, title, taste, now).await;
            timeline.mark("search");
            let ranked = hits
                .releases
                .into_iter()
                .enumerate()
                .map(|(rank, release)| Ranked { rank, release })
                .collect();
            (ranked, None, None, hits.complete)
        }
        Pick::Known {
            releases,
            awaited,
            waits_for,
        } => (releases, awaited, waits_for, false),
    };
    let known_waits = known_wait.is_some();
    let waited_for = again
        .as_ref()
        .and_then(|again| again.waits_for())
        .or(known_wait)
        .or_else(|| picked::awaited(&marks.0, key, taste, now));
    let seen = ranked
        .iter()
        .any(|known| Some(&known.release.identity) == waited_for.as_ref());
    let sure = complete || seen;
    let candidates: Vec<Candidate> = ranked
        .into_iter()
        .map(|Ranked { rank, release }| Candidate {
            rank,
            marked: marks.marked(key, &release, now),
            release,
            asked: false,
        })
        .collect();
    let early = better(&candidates).filter(|_| searched).cloned();
    if !preload && let Some(early) = &early {
        releases.touch(early, now);
    }
    let again = match again {
        Some(opened) => {
            let Some(limit) = candidates
                .iter()
                .find(|candidate| candidate.release.identity == opened.release.identity)
                .map(merit)
            else {
                opened.settle(now);
                remember(&marks.0, &opened, now, false);
                return Err("the search did not find the open release".to_owned());
            };
            Some(Again { opened, limit })
        }
        None => None,
    };
    let limit = again.as_ref().map(|again| again.limit);
    let mut order = Order::new(candidates, searched, preload, limit);
    if order.queue.is_empty() {
        return Err("no release was found".to_owned());
    }
    if preload && again.is_none() {
        order.settle();
        if order.queue.is_empty() {
            return Err("no cached release can start now".to_owned());
        }
    }
    let opener = Opener {
        releases,
        probes,
        timeline: Arc::clone(&timeline),
        wanted,
        now,
        lane: if preload { Lane::Spare } else { Lane::Open },
    };
    let mut last = String::new();
    let mut renewed = Vec::new();
    let mut flight = JoinSet::new();
    let mut running: Vec<Running> = Vec::new();
    let mut next_start = Instant::now();
    loop {
        if running.is_empty() {
            if order.attempts >= MAX_ATTEMPTS {
                break;
            }
            match order.next() {
                Some(candidate) => {
                    running.push(opener.launch(&mut flight, candidate));
                    next_start = Instant::now() + head_start;
                }
                None if again.is_none() && order.wait() => {
                    eprintln!(
                        "{}: no release can start now, so the open waits for one",
                        crate::NAME
                    );
                    continue;
                }
                None => break,
            }
        }
        let joined = match order.beside(&running) {
            Some(beside) => {
                let limit = match beside {
                    Beside::Stalled => Instant::now() + HEDGE_DELAY,
                    Beside::Slow => next_start,
                };
                if let Ok(joined) = tokio::time::timeout_at(limit, flight.join_next_with_id()).await
                {
                    joined
                } else {
                    let slow = match beside {
                        Beside::Stalled => running.first_mut().is_some_and(stalled),
                        Beside::Slow => true,
                    };
                    if slow && let Some(candidate) = order.next() {
                        eprintln!(
                            "{}: a release is slow to open, so the next one opens too",
                            crate::NAME
                        );
                        running.push(opener.launch(&mut flight, candidate));
                        next_start = Instant::now() + head_start;
                    }
                    continue;
                }
            }
            None => flight.join_next_with_id().await,
        };
        let Some(joined) = joined else {
            break;
        };
        let (id, tried) = joined.unwrap_or_else(|error| {
            (
                error.id(),
                Tried::Failed(ProbeFailure::passing("the open stopped")),
            )
        });
        let Some(index) = running.iter().position(|entry| entry.id == id) else {
            continue;
        };
        let candidate = running.remove(index).candidate;
        match tried {
            Tried::Refused(refusal) if refusal.preparing && !candidate.asked => {
                eprintln!(
                    "{}: a release is not ready: {}",
                    crate::NAME,
                    refusal.reason
                );
                last = refusal.reason;
                let candidate = order.prepared(candidate);
                if order.patient {
                    running.push(opener.launch(&mut flight, candidate));
                } else {
                    order.held.push(candidate);
                }
            }
            Tried::Refused(refusal) => {
                next_start = Instant::now();
                order.fail(&candidate, refusal.tried, refusal.dead);
                eprintln!(
                    "{}: a release cannot be opened: {}",
                    crate::NAME,
                    refusal.reason
                );
                if refusal.dead {
                    marks.mark(key, &candidate.release, &refusal.reason, DEAD_HOLD_SECONDS);
                }
                last = refusal.reason;
            }
            Tried::Failed(failure) => {
                next_start = Instant::now();
                let again_soon = failure.expired && !renewed.contains(&candidate.release.identity);
                order.fail(&candidate, true, failure.hold.is_some() || again_soon);
                eprintln!(
                    "{}: a release cannot be probed: {}",
                    crate::NAME,
                    failure.reason
                );
                if let Some(hold) = failure.hold {
                    marks.mark(key, &candidate.release, &failure.reason, hold);
                }
                opener.releases.forget(&candidate.release, wanted);
                if again_soon {
                    renewed.push(candidate.release.identity.clone());
                    order.queue.push_front(candidate);
                }
                last = failure.reason;
            }
            Tried::Ready(ready) => {
                flight.abort_all();
                let Ready {
                    upstream,
                    expires: link_expires,
                    lease,
                    probed,
                    spans,
                    saved,
                    key: probe_key,
                } = *ready;
                timeline.mark(if saved { "reuse" } else { "probe" });
                eprintln!("{}: opened a release in {timeline}", crate::NAME);
                opener
                    .probes
                    .remember(&probe_key, &probed, &spans, !saved, now);
                let Probed {
                    info,
                    keyframes,
                    points,
                    cues,
                    ..
                } = probed;
                let reached = merit(&candidate);
                let waiting = order.awaited(&running).filter(|_| searched);
                let hoped = waiting.map(awaited);
                let awaited = if again.is_some() {
                    order
                        .unsettled(&running)
                        .filter(|best| best.merit < reached)
                        .or(hoped)
                } else {
                    let slow = running.iter().map(|entry| awaited(&entry.candidate));
                    let missed = best_of(order.spared.clone().into_iter().chain(slow))
                        .filter(|missed| waited_for.is_some() && missed.merit < reached);
                    best_of(
                        [hoped, order.delayed.clone(), carried.clone(), missed]
                            .into_iter()
                            .flatten(),
                    )
                };
                let best = awaited
                    .clone()
                    .filter(|best| best.merit < reached)
                    .map(|best| best.release)
                    .filter(|best| *best != candidate.release.identity);
                let waited_out = picked::waited_out(&marks.0, key, taste, now);
                let undecided = !sure && (known_waits || (again.is_some() && waited_out.is_none()));
                let decided = searched
                    && !preload
                    && again.is_none()
                    && waited_out.as_ref() == Some(&candidate.release.identity);
                let fallback = !decided && (best.is_some() || undecided);
                let waits_for = if sure { best } else { waited_for.or(best) };
                let noted = waiting
                    .filter(|waiting| merit(waiting) < reached)
                    .map(|waiting| waiting.release.clone());
                if !preload
                    && let Some(noted) = &noted
                    && early
                        .as_ref()
                        .is_none_or(|early| early.identity != noted.identity)
                {
                    opener.releases.touch(noted, now);
                }
                let mut candidates = order.rest();
                candidates.extend(running.drain(..).map(|entry| entry.candidate.ranked()));
                return Ok(Arc::new(Opened {
                    key,
                    rank: candidate.rank,
                    awaited,
                    waits_for: Mutex::new(waits_for),
                    sure,
                    release: Found {
                        preparing: false,
                        immediate: true,
                        ..candidate.release
                    },
                    upstream,
                    spans,
                    info,
                    keyframes,
                    points,
                    cues: cues.into(),
                    original_language,
                    anime,
                    taste,
                    wanted,
                    candidates,
                    better: Mutex::new(noted.filter(|_| preload)),
                    fallback: AtomicBool::new(fallback),
                    settled: AtomicI64::new(now),
                    previewed: AtomicI64::new(0),
                    failed: AtomicBool::new(false),
                    link_expires,
                    expired: AtomicBool::new(false),
                    unopened: AtomicBool::new(false),
                    lease,
                    used: AtomicI64::new(crate::web::now()),
                    scripts: Flights::new(MAX_SCRIPTS),
                    kept: Arc::default(),
                    pictures: Flights::new(MAX_PICTURES),
                    attachments: Flights::new(ATTACHMENT_SETS),
                    spare_attachments: AtomicBool::new(false),
                    fonts: tokio::sync::OnceCell::new(),
                    claimed: watch::Sender::new(false),
                }));
            }
        }
    }
    let Some(again) = again else {
        return Err(last);
    };
    if let Some(waiting) = order
        .awaited(&[])
        .filter(|waiting| merit(waiting) < again.limit)
    {
        if preload {
            *lock(&again.opened.better) = Some(waiting.release.clone());
        } else if early
            .as_ref()
            .is_none_or(|early| early.identity != waiting.release.identity)
        {
            opener.releases.touch(&waiting.release, now);
        }
    }
    if !order.held_back() {
        again.opened.settle(now);
    }
    Err(again.stays(&order, &marks.0, now, sure))
}

struct Opener<R> {
    releases: Arc<R>,
    probes: Arc<Probes>,
    timeline: Arc<Timeline>,
    wanted: Wanted,
    now: i64,
    lane: Lane,
}

impl<R: Releases> Opener<R> {
    fn launch(&self, flight: &mut JoinSet<Tried<R::Media>>, candidate: Candidate) -> Running {
        let spans = probe_spans();
        let patience = if candidate.asked {
            Patience::Long
        } else {
            Patience::Brief
        };
        let id = flight
            .spawn(attempt(
                Arc::clone(&self.releases),
                Arc::clone(&self.probes),
                Arc::clone(&self.timeline),
                (candidate.release.clone(), self.wanted, self.now, patience),
                (Arc::clone(&spans), self.lane),
            ))
            .id();
        Running {
            id,
            candidate,
            spans,
            seen: 0,
        }
    }
}

struct Running {
    id: tokio::task::Id,
    candidate: Candidate,
    spans: Arc<Spans>,
    seen: u64,
}

struct Ready<M> {
    upstream: Arc<M>,
    expires: Option<i64>,
    lease: Option<Lease>,
    probed: Probed,
    spans: Arc<Spans>,
    saved: bool,
    key: String,
}

enum Tried<M> {
    Ready(Box<Ready<M>>),
    Refused(Refusal),
    Failed(ProbeFailure),
}

fn stalled(entry: &mut Running) -> bool {
    let bytes = entry.spans.bytes();
    let stalled = bytes == entry.seen && !entry.spans.is_full();
    entry.seen = bytes;
    stalled
}

async fn attempt<R: Releases>(
    releases: Arc<R>,
    probes: Arc<Probes>,
    timeline: Arc<Timeline>,
    (release, wanted, now, patience): (Found, Wanted, i64, Patience),
    (fresh, lane): (Arc<Spans>, Lane),
) -> Tried<R::Media> {
    let opening = match releases.open(&release, wanted, now, patience).await {
        Ok(opening) => opening,
        Err(refusal) => return Tried::Refused(refusal),
    };
    timeline.mark("resolve");
    let upstream = Arc::new(opening.media);
    let key = Probes::key(&release, wanted, upstream.size());
    let known = probes.get(&key);
    let saved = known.is_some();
    let outcome = match known {
        Some(Probed {
            info,
            keyframes,
            points,
            cues,
            spans: Some(spans),
        }) => Ok((
            Probed {
                info,
                keyframes,
                points,
                cues,
                spans: None,
            },
            spans,
        )),
        Some(probed) => checked(Arc::clone(&upstream), Arc::clone(&fresh), lane.priority())
            .await
            .map(|()| {
                warm(Arc::clone(&upstream), Arc::clone(&fresh), lane.header());
                (probed, fresh)
            }),
        None => probed(Arc::clone(&upstream), Arc::clone(&fresh), lane)
            .await
            .map(|probed| (probed, fresh)),
    };
    match outcome {
        Ok((probed, spans)) => Tried::Ready(Box::new(Ready {
            upstream,
            expires: opening.expires,
            lease: opening.lease,
            probed,
            spans,
            saved,
            key,
        })),
        Err(failure) => Tried::Failed(failure),
    }
}

impl<R: Releases> Playback<R> {
    pub fn new(releases: Arc<R>, store: Arc<Store>) -> Self {
        Self {
            releases,
            probes: Arc::new(Probes::new(Arc::clone(&store))),
            marks: Marks(Arc::clone(&store)),
            store,
            preload_failures: Mutex::new(HashMap::new()),
            ended: Mutex::new(VecDeque::new()),
            reports: Mutex::new(()),
            opened: Flights::new(MAX_OPENED),
            preloaded: Flights::new(MAX_PRELOADS),
            checks: Flights::new(MAX_CHECKS),
            streamed: Mutex::new(HashMap::new()),
            sessions: Mutex::new(Sessions {
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
            transcoders: Transcoders::default(),
            preloads: Arc::new(Semaphore::new(MAX_PRELOADS)),
            head_start: PREPARE_HEAD_START,
            check_limit: CHECK_LIMIT,
        }
    }

    #[cfg(test)]
    pub fn with_check_limit(mut self, check_limit: Duration) -> Self {
        self.check_limit = check_limit;
        self
    }

    #[cfg(test)]
    pub fn with_head_start(mut self, head_start: Duration) -> Self {
        self.head_start = head_start;
        self
    }

    #[cfg(test)]
    pub fn looks(&self) -> usize {
        self.checks.len()
    }

    #[cfg(test)]
    pub fn pause_streams(&self, key: ItemKey, taste: Taste) {
        self.last_stream_at(key, taste, 0);
    }

    #[cfg(test)]
    pub fn last_stream_at(&self, key: ItemKey, taste: Taste, last: i64) {
        if let Some(item) = lock(&self.streamed).get(&(key, taste)) {
            item.usage.last.store(last, Ordering::SeqCst);
        }
    }

    #[cfg(test)]
    pub fn streamed_items(&self) -> Vec<(ItemKey, Taste)> {
        lock(&self.streamed).keys().copied().collect()
    }

    pub fn preload<S: Source + 'static>(
        self: &Arc<Self>,
        meta: &Arc<Meta<S>>,
        key: ItemKey,
        taste: Taste,
        keep: Keep,
    ) -> Option<Preloading<R::Media>> {
        let now = crate::web::now();
        if lock(&self.preload_failures)
            .get(&(key, taste))
            .is_some_and(|failed| now.saturating_sub(*failed) < PRELOAD_RETRY_SECONDS)
        {
            return None;
        }
        let Ok(permit) = Arc::clone(&self.preloads).try_acquire_owned() else {
            return None;
        };
        let playback = Arc::clone(self);
        let meta = Arc::clone(meta);
        let (opened_now, receiver) = oneshot::channel();
        drop(tokio::spawn(async move {
            let opened = tokio::time::timeout(
                PRELOAD_HOLD,
                playback.open_as(&meta, key, taste, now, Purpose::Preload),
            )
            .await;
            drop(permit);
            let failed = match opened {
                Ok(Ok(opened)) => {
                    let cache = playback.releases.cache(&opened.release, opened.wanted);
                    let to_disk = matches!(keep, Keep::Disk(_)) && cache.is_some();
                    if !to_disk && !opened.is_claimed() {
                        warm_fonts(&opened);
                    }
                    drop(opened_now.send(Arc::clone(&opened)));
                    match (keep, cache) {
                        (Keep::Memory(None), _) => {}
                        (Keep::Memory(Some(resume)), _) | (Keep::Disk(resume), None) => {
                            prefetch_resume(&opened, resume).await;
                        }
                        (Keep::Disk(_), Some(_)) => {}
                    }
                    None
                }
                Ok(Err(error)) if error == OPEN_STOPPED => None,
                Ok(Err(error)) => Some(error),
                Err(_) => Some(SLOW_OPEN.to_owned()),
            };
            if let Some(error) = failed {
                playback.preloaded.cancel_running(&(key, taste));
                eprintln!("{}: a preload failed: {error}", crate::NAME);
                let mut failures = lock(&playback.preload_failures);
                if failures.len() >= MAX_PRELOAD_FAILURES {
                    failures.clear();
                }
                failures.insert((key, taste), now);
            }
        }));
        Some(receiver)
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
        if let Some(play) = &ended
            && let Some(shared) = self.known(play.opened.key, play.opened.taste)
        {
            shared.settle(crate::web::now());
        }
        drop(ended);
        let mut ended = lock(&self.ended);
        if ended.len() >= MAX_ENDED_SESSIONS {
            ended.pop_front();
        }
        ended.push_back(id.to_owned());
        true
    }

    pub fn free(&self, id: &str, user: UserId) {
        let play = lock(&self.sessions)
            .entries
            .get(id)
            .filter(|play| play.user == user)
            .cloned();
        if let Some(play) = play {
            drop(tokio::spawn(async move {
                let freed = play.transcode.lock().await.take();
                drop(freed);
            }));
        }
    }

    fn usable_pick(&self, key: ItemKey, taste: Taste, now: i64) -> Option<Found> {
        picked::fresh(&self.store, key, taste, now)
            .filter(|found| !self.marks.marked(key, found, now))
    }

    fn kept_pick(&self, key: ItemKey, taste: Taste, now: i64) -> Option<Found> {
        picked::kept(&self.store, key, taste, now)
            .filter(|found| !self.marks.marked(key, found, now))
    }

    pub fn saved_release(&self, key: ItemKey, taste: Taste, now: i64) -> Option<Identity> {
        self.usable_pick(key, taste, now)
            .map(|found| found.identity)
    }

    pub fn known(&self, key: ItemKey, taste: Taste) -> Option<Arc<Opened<R::Media>>> {
        let finished =
            |flights: &Flights<OpenKey, Arc<Opened<R::Media>>, String>| -> Option<Arc<Opened<R::Media>>> {
                flights.get(&(key, taste))?.peek()?.ok()
            };
        finished(&self.opened).or_else(|| finished(&self.preloaded))
    }

    fn opening(&self, key: OpenKey, now: i64) -> bool {
        self.opened
            .get(&key)
            .is_some_and(|flight| match flight.peek() {
                None => true,
                Some(Ok(opened)) => opened.usable(now),
                Some(Err(_)) => false,
            })
    }

    fn adopted(&self, key: OpenKey, now: i64) -> Option<Arc<Opened<R::Media>>> {
        let opened = match self.preloaded.get(&key)?.peek() {
            Some(Ok(opened)) => opened,
            Some(Err(_)) => return None,
            None => {
                self.preloaded.cancel_running(&key);
                return None;
            }
        };
        if !opened.usable(now) {
            self.preloaded.cancel(&key);
            return (!self.opening(key, now)).then_some(opened);
        }
        let kept = self
            .opened
            .put(key, |known| known.usable(now), Arc::clone(&opened));
        self.preloaded.cancel(&key);
        kept.peek().and_then(Result::ok)
    }

    pub fn has_ended(&self, id: &str) -> bool {
        lock(&self.ended).iter().any(|known| known == id)
    }

    pub fn report_lock(&self) -> std::sync::MutexGuard<'_, ()> {
        lock(&self.reports)
    }

    pub async fn start<S: Source>(
        &self,
        meta: &Meta<S>,
        key: ItemKey,
        taste: Taste,
        now: i64,
    ) -> Result<Arc<Opened<R::Media>>, String> {
        let opened = self.open_as(meta, key, taste, now, Purpose::Start).await?;
        Ok(self.taken(opened, now))
    }

    pub async fn open<S: Source>(
        &self,
        meta: &Meta<S>,
        key: ItemKey,
        taste: Taste,
        now: i64,
    ) -> Result<(Arc<Opened<R::Media>>, Streaming), String> {
        let opened = self
            .open_as(meta, key, taste, now, Purpose::Continue)
            .await?;
        let (opened, streaming) = self.streaming((key, taste), opened, now);
        Ok((self.taken(opened, now), streaming))
    }

    fn streaming(
        &self,
        key: OpenKey,
        opened: Arc<Opened<R::Media>>,
        now: i64,
    ) -> (Arc<Opened<R::Media>>, Streaming) {
        let mut streamed = lock(&self.streamed);
        if let Some(item) = streamed.get_mut(&key).filter(|item| item.usage.lasts(now)) {
            if !item.opened.usable(now) {
                item.opened = opened;
            }
            return (Arc::clone(&item.opened), Streaming::new(&item.usage));
        }
        let shared = self.opened.get(&key).and_then(finished);
        let opened = shared.unwrap_or(opened);
        let usage = Arc::default();
        let streaming = Streaming::new(&usage);
        streamed.remove(&key);
        make_room(&mut streamed);
        streamed.insert(
            key,
            Streamed {
                opened: Arc::clone(&opened),
                usage,
            },
        );
        (opened, streaming)
    }

    fn streams(&self, key: OpenKey, now: i64) -> bool {
        lock(&self.streamed)
            .get(&key)
            .is_some_and(|item| item.usage.lasts(now))
    }

    fn streamed_release(&self, key: OpenKey, now: i64) -> Option<Arc<Opened<R::Media>>> {
        let mut streamed = lock(&self.streamed);
        streamed.retain(|_, item| {
            item.usage.lasts(now) && !item.opened.unopened.load(Ordering::Relaxed)
        });
        streamed.get(&key)?.held(now)
    }

    pub async fn resume(
        &self,
        play: &Play<R::Media>,
        now: i64,
    ) -> Result<Arc<Opened<R::Media>>, String> {
        let held = &play.opened;
        let own = play.resumed.get(&()).and_then(finished);
        let shared = self
            .opened
            .get(&(held.key, held.taste))
            .and_then(finished)
            .filter(|shared| same_file(held, shared));
        let gone = play.lost.load(Ordering::Relaxed)
            || held.failed()
            || shared.is_some_and(|shared| shared.failed())
            || own.as_ref().is_some_and(|own| own.failed());
        if gone {
            return Err(play.lose());
        }
        let own = match own.filter(|own| own.usable(now)) {
            Some(own) => own,
            None => self.reopened(play, now).await?,
        };
        own.touch(now);
        play.usage.note(now);
        Ok(own)
    }

    async fn reopened(
        &self,
        play: &Play<R::Media>,
        now: i64,
    ) -> Result<Arc<Opened<R::Media>>, String> {
        let held = Arc::clone(&play.opened);
        if play.missed.load(Ordering::Relaxed) && self.marks.marked(held.key, &held.release, now) {
            return Err(if play.stale(now) {
                play.lose()
            } else {
                LOST_RELEASE.to_owned()
            });
        }
        let known = Pick::Known {
            releases: vec![held.ranked()],
            awaited: None,
            waits_for: None,
        };
        let open = open_release(
            self.stores(),
            held.lineup(),
            known,
            now,
            self.head_start,
            None,
        );
        let work = async move {
            let own = open.await?;
            if same_file(&held, &own) {
                Ok(own)
            } else {
                Err(LOST_RELEASE.to_owned())
            }
        };
        let mut flight = play.resumed.renew((), |own| own.usable(now), work);
        let opened = tokio::time::timeout(open_wait(), flight.wait())
            .await
            .map_err(|_| SLOW_OPEN.to_owned())?
            .unwrap_or_else(|| Err(OPEN_STOPPED.to_owned()));
        match opened {
            Ok(own) => {
                own.claim();
                Ok(own)
            }
            Err(error) if error == LOST_RELEASE => Err(play.lose()),
            Err(_) if play.is_abandoned(now) => Err(play.lose()),
            Err(error) => {
                play.missed.store(true, Ordering::Relaxed);
                Err(error)
            }
        }
    }

    fn waited_out(&self, opened: &Opened<R::Media>, now: i64) -> bool {
        opened.is_fallback()
            && picked::waited_out(&self.store, opened.key, opened.taste, now)
                .is_some_and(|release| release == opened.release.identity)
    }

    fn taken(&self, opened: Arc<Opened<R::Media>>, now: i64) -> Arc<Opened<R::Media>> {
        if opened.claim() && !self.waited_out(&opened, now) {
            remember(&self.store, &opened, now, opened.sure);
        }
        opened.settle(now);
        self.add_better(&opened, now);
        opened
    }

    fn stores(&self) -> Stores<R> {
        Stores {
            releases: Arc::clone(&self.releases),
            marks: self.marks.clone(),
            probes: Arc::clone(&self.probes),
        }
    }

    fn in_use(&self, opened: &Opened<R::Media>, now: i64) -> bool {
        self.streams((opened.key, opened.taste), now)
            || lock(&self.sessions)
                .entries
                .values()
                .any(|play| (play.opened.key, play.opened.taste) == (opened.key, opened.taste))
    }

    fn add_better(&self, opened: &Opened<R::Media>, now: i64) {
        let better = lock(&opened.better).take();
        if let Some(better) = better {
            self.releases.touch(&better, now);
        }
    }

    async fn open_as<S: Source>(
        &self,
        meta: &Meta<S>,
        key: ItemKey,
        taste: Taste,
        now: i64,
        purpose: Purpose,
    ) -> Result<Arc<Opened<R::Media>>, String> {
        let preload = purpose == Purpose::Preload;
        let flight_key = (key, taste);
        let streamed = self.streamed_release(flight_key, now);
        if let Some(opened) = streamed.as_ref().filter(|opened| opened.usable(now)) {
            opened.touch(now);
            return Ok(Arc::clone(opened));
        }
        let mut previous = None;
        let ready = if preload {
            self.preloaded.get(&flight_key).and_then(finished)
        } else {
            self.adopted(flight_key, now)
        };
        if let Some(mut opened) = ready {
            if opened.usable(now) {
                opened = self.checked(meta, opened, now, purpose).await;
                if opened.usable(now) {
                    opened.touch(now);
                    return Ok(opened);
                }
            }
            previous = Some(opened);
        }
        if let Some(mut flight) = self.opened.get(&flight_key) {
            match tokio::time::timeout(open_wait(), flight.wait()).await {
                Ok(Some(Ok(mut opened))) => {
                    if opened.usable(now) {
                        opened = self.checked(meta, opened, now, purpose).await;
                        if opened.usable(now) {
                            opened.touch(now);
                            return Ok(opened);
                        }
                    }
                    previous = Some(opened);
                }
                Ok(Some(Err(reason))) => return Err(reason),
                Ok(None) => {}
                Err(_) => return Err(SLOW_OPEN.to_owned()),
            }
        }
        if let Some(previous) = streamed.or(previous) {
            if !preload {
                self.add_better(&previous, now);
            }
            let lineup = Lineup {
                preload,
                ..previous.lineup()
            };
            let due = purpose != Purpose::Continue
                && previous.is_fallback()
                && !self.in_use(&previous, now);
            if due
                && let Some(found) = self
                    .looked(&previous, now, purpose)
                    .filter(|found| found.usable(now))
            {
                found.touch(now);
                return Ok(found);
            }
            let chosen = due && self.usable_pick(key, taste, now).is_some();
            if previous.failed() && !previous.candidates.is_empty() && !chosen {
                let known = Pick::Known {
                    releases: previous.candidates.clone(),
                    awaited: previous.awaited(),
                    waits_for: previous.fallback_wait(),
                };
                return self.start_open(lineup, known, None, now).await;
            }
            let lasting = previous.recent(now) || self.streams(flight_key, now);
            if !previous.failed() && lasting && !chosen {
                let mut known = Vec::with_capacity(previous.candidates.len() + 1);
                known.push(previous.ranked());
                known.extend(previous.candidates.iter().cloned());
                let known = Pick::Known {
                    releases: known,
                    awaited: previous.awaited(),
                    waits_for: previous.fallback_wait(),
                };
                let opened = self.start_open(lineup, known, Some(previous), now).await?;
                let opened = self.checked(meta, opened, now, purpose).await;
                opened.touch(now);
                return Ok(opened);
            }
        }
        let target = target(meta, key, now)
            .await
            .ok_or_else(|| "the item is not known".to_owned())?;
        let lineup = Lineup::of(flight_key, &target, preload);
        let saved = if purpose == Purpose::Continue {
            self.kept_pick(key, taste, now)
        } else {
            self.usable_pick(key, taste, now)
        };
        if let Some(found) = saved {
            let saved = Pick::Known {
                releases: vec![Ranked::first(found)],
                awaited: None,
                waits_for: None,
            };
            match self.start_open(lineup.clone(), saved, None, now).await {
                Ok(opened) => return Ok(opened),
                Err(error) => eprintln!(
                    "{}: the saved release of {} does not open, so a search starts: {error}",
                    crate::NAME,
                    crate::items::id(key)
                ),
            }
        }
        let search = Pick::Search(target.query, target.title);
        self.start_open(lineup, search, None, now).await
    }

    async fn checked<S: Source>(
        &self,
        meta: &Meta<S>,
        kept: Arc<Opened<R::Media>>,
        now: i64,
        purpose: Purpose,
    ) -> Arc<Opened<R::Media>> {
        if purpose == Purpose::Continue || !kept.is_fallback() || self.in_use(&kept, now) {
            return kept;
        }
        if let Some(found) = self.looked(&kept, now, purpose) {
            return found;
        }
        let [look, preview] = check_keys(&kept);
        if purpose == Purpose::Preload {
            return self.viewed(meta, kept, (preview, look), now).await;
        }
        self.checks.cancel(&preview);
        if !kept.rested(now) {
            return kept;
        }
        match self.check(meta, &kept, &look, now).await {
            Ok(found) => self.replaced(&kept, found, now),
            Err(error) => {
                eprintln!(
                    "{}: the release {} stays open: {error}",
                    crate::NAME,
                    kept.release.title
                );
                kept
            }
        }
    }

    async fn viewed<S: Source>(
        &self,
        meta: &Meta<S>,
        kept: Arc<Opened<R::Media>>,
        (preview, look): (CheckKey, CheckKey),
        now: i64,
    ) -> Arc<Opened<R::Media>> {
        if self
            .checks
            .get(&look)
            .is_some_and(|flight| flight.is_running())
        {
            return kept;
        }
        if !(kept.rested(now) && kept.unviewed(now)) {
            return kept;
        }
        kept.preview(now);
        match self.check(meta, &kept, &preview, now).await {
            Ok(found) => found,
            Err(error) => {
                eprintln!(
                    "{}: the release {} stays open: {error}",
                    crate::NAME,
                    kept.release.title
                );
                kept
            }
        }
    }

    fn looked(
        &self,
        kept: &Arc<Opened<R::Media>>,
        now: i64,
        purpose: Purpose,
    ) -> Option<Arc<Opened<R::Media>>> {
        let keys = check_keys(kept);
        let found = keys.iter().find_map(|key| {
            self.checks
                .get(key)
                .and_then(finished)
                .filter(|found| found.usable(now))
        })?;
        if purpose == Purpose::Preload {
            return Some(found);
        }
        Some(self.replaced(kept, found, now))
    }

    fn replaced(
        &self,
        kept: &Arc<Opened<R::Media>>,
        found: Arc<Opened<R::Media>>,
        now: i64,
    ) -> Arc<Opened<R::Media>> {
        let key = (kept.key, kept.taste);
        let opened = {
            let streamed = lock(&self.streamed);
            if let Some(held) = streamed.get(&key).and_then(|item| item.held(now)) {
                return held;
            }
            let stays =
                |known: &Arc<Opened<R::Media>>| known.usable(now) && !Arc::ptr_eq(known, kept);
            let shared = self.opened.put(key, stays, Arc::clone(&found));
            shared.peek().and_then(Result::ok).unwrap_or(found)
        };
        if !Arc::ptr_eq(&opened, kept) {
            for check in check_keys(kept) {
                self.checks.cancel(&check);
            }
            eprintln!(
                "{}: the release {} replaces the release {}",
                crate::NAME,
                opened.release.title,
                kept.release.title
            );
        }
        opened
    }

    async fn check<S: Source>(
        &self,
        meta: &Meta<S>,
        kept: &Arc<Opened<R::Media>>,
        key: &CheckKey,
        now: i64,
    ) -> Result<Arc<Opened<R::Media>>, String> {
        let preload = key.preload;
        let look = async {
            let target = target(meta, kept.key, now)
                .await
                .ok_or_else(|| "the item is not known".to_owned())?;
            let work = open_release(
                self.stores(),
                Lineup::of(key.open, &target, preload),
                Pick::Search(target.query, target.title),
                now,
                self.head_start,
                Some(Arc::clone(kept)),
            );
            let store = Arc::clone(&self.store);
            let usable = |found: &Arc<Opened<R::Media>>| found.usable(now);
            let mut flight = self.checks.renew(key.clone(), usable, async move {
                let found = work.await?;
                remember(&store, &found, now, found.sure);
                Ok(found)
            });
            flight
                .wait()
                .await
                .unwrap_or_else(|| Err(OPEN_STOPPED.to_owned()))
        };
        let limit = if preload {
            PRELOAD_HOLD
        } else {
            self.check_limit
        };
        tokio::time::timeout(limit, look)
            .await
            .map_err(|_| SLOW_CHECK.to_owned())?
    }

    async fn start_open(
        &self,
        lineup: Lineup,
        pick: Pick,
        previous: Option<Arc<Opened<R::Media>>>,
        now: i64,
    ) -> Result<Arc<Opened<R::Media>>, String> {
        let opened = self.fly(lineup, pick, previous, now).await?;
        opened.touch(now);
        Ok(opened)
    }

    async fn fly(
        &self,
        lineup: Lineup,
        pick: Pick,
        previous: Option<Arc<Opened<R::Media>>>,
        now: i64,
    ) -> Result<Arc<Opened<R::Media>>, String> {
        let flight_key = (lineup.key, lineup.taste);
        let preload = lineup.preload;
        let flights = if preload && !self.opening(flight_key, now) {
            &self.preloaded
        } else {
            &self.opened
        };
        let work = open_release(self.stores(), lineup, pick, now, self.head_start, None);
        let store = Arc::clone(&self.store);
        let mut flight = flights.renew(flight_key, |opened| opened.usable(now), async move {
            let opened = work.await;
            if let Some(previous) = &previous {
                match &opened {
                    Ok(opened) => opened.follow(previous),
                    Err(_) if preload => {}
                    Err(_) => previous.unopened.store(true, Ordering::Relaxed),
                }
            }
            let opened = opened?;
            remember(&store, &opened, now, opened.sure);
            Ok(opened)
        });
        tokio::time::timeout(open_wait(), flight.wait())
            .await
            .map_err(|_| SLOW_OPEN.to_owned())?
            .unwrap_or_else(|| Err(OPEN_STOPPED.to_owned()))
    }

    pub fn fail(&self, opened: &Opened<R::Media>, reason: &str) {
        if opened.failed.swap(true, Ordering::Relaxed) {
            return;
        }
        eprintln!(
            "{}: the release {} of {} is gone: {reason}",
            crate::NAME,
            opened.release.title,
            crate::items::id(opened.key)
        );
        self.marks
            .mark(opened.key, &opened.release, reason, DEAD_HOLD_SECONDS);
        if picked::load(&self.store, opened.key, opened.taste)
            .is_some_and(|pick| pick.found.identity == opened.release.identity)
        {
            picked::forget(&self.store, opened.key, opened.taste);
        }
        if let Some((cache, name)) = self.releases.cache(&opened.release, opened.wanted)
            && let Ok(runtime) = Handle::try_current()
        {
            drop(runtime.spawn_blocking(move || cache.remove(&name)));
        }
    }

    pub async fn keep_title(
        &self,
        opened: &Arc<Opened<R::Media>>,
        (from, with_start): (Duration, bool),
        segments: &[MediaSegment],
    ) {
        let targets = skip_targets(segments, opened.info.duration, from);
        let Some(stored) = self.releases.cache(&opened.release, opened.wanted) else {
            for target in targets {
                prefetch_resume(opened, target).await;
            }
            return;
        };
        let size = opened.upstream.size();
        let positions: Vec<Duration> = with_start
            .then_some(from)
            .into_iter()
            .chain(targets)
            .filter(|position| {
                disk_range(size, opened.info.duration, &opened.points, *position)
                    .is_some_and(|range| !stored.0.covered(&stored.1, range.start, range.end))
            })
            .collect();
        if positions.is_empty() {
            if with_start && !opened.is_claimed() {
                warm_fonts(opened);
            }
            return;
        }
        if let Some(error) = keep_on_disk(opened, stored, &positions, with_start).await {
            self.note(opened, &error);
        }
    }

    pub fn note(&self, opened: &Opened<R::Media>, error: &crabby_pipeline::Error) {
        match error.fault() {
            Fault::Dead => self.fail(opened, &error.to_string()),
            Fault::Expired if !opened.expired.swap(true, Ordering::Relaxed) => {
                self.releases.forget(&opened.release, opened.wanted);
            }
            _ => {}
        }
    }

    fn switched(
        &self,
        play: &Play<R::Media>,
        next: &Arc<Opened<R::Media>>,
    ) -> Option<Switch<R::Media>> {
        let (active, old, old_burn) = play.playing()?;
        if same_file(&active, next) {
            return Some(Switch {
                opened: Arc::clone(next),
                output: old,
                burn: old_burn,
            });
        }
        let choice = play.choice;
        let defaults = default_tracks(
            &next.info,
            &Preference {
                language: choice.language,
                anime: next.anime,
                anime_audio: choice.anime_audio,
                original_language: next.original_language.as_deref(),
            },
        );
        let audio = match old.audio {
            Some((index, _)) => Some(same_audio(&active.info, index, &next.info, defaults.audio)?),
            None => None,
        };
        let subtitle = match old_burn {
            Some(index) => {
                let stream = active
                    .info
                    .streams
                    .iter()
                    .find(|stream| stream.index == index)?;
                let found = next.info.streams.iter().find(|candidate| {
                    matches!(candidate.kind, Kind::Subtitle(_))
                        && candidate.language == stream.language
                        && candidate.forced == stream.forced
                })?;
                Some(found.index)
            }
            None => None,
        };
        let mut request = crabby_media::Request::new(&play.profile);
        request.encoder = crabby_media::usable_encoder();
        request.audio = audio;
        request.subtitle = subtitle;
        request.max_bitrate = play.max_bitrate;
        request.max_audio_channels = choice.max_audio_channels;
        request.burn_in = choice.burn_in || old_burn.is_some();
        request.allow = Allow {
            direct_play: false,
            direct_stream: false,
            video_copy: false,
            audio_copy: false,
            ..choice.allow
        };
        let decision = decide(&next.info, &request).ok()?;
        let output = decision.output?;
        let burn = decision
            .subtitle
            .filter(|subtitle| subtitle.method == crabby_media::DeliveryMethod::Encode)
            .map(|subtitle| subtitle.index);
        let long_enough = next.info.duration.is_some_and(|duration| {
            play.starts
                .last()
                .is_none_or(|last| duration >= last.saturating_add(MIN_TAIL))
        });
        if burn.is_some() != old_burn.is_some()
            || !long_enough
            || !interchangeable((&active.info, &old), (&next.info, &output))
        {
            eprintln!(
                "{}: the next release gives another output; no failover",
                crate::NAME
            );
            return None;
        }
        Some(Switch {
            opened: Arc::clone(next),
            output,
            burn,
        })
    }

    async fn failover(&self, play: &Play<R::Media>, fault: Fault) -> bool {
        let active = play.active();
        let now = crate::web::now();
        let flight_key = Arc::as_ptr(&active).addr();
        let mut flight = if let Some(flight) = play.reopens.get(&flight_key) {
            flight
        } else {
            let known = alternatives(&active, fault, play.encoded(), &lock(&play.refused));
            if known.is_empty() {
                eprintln!("{}: no failover: no release is left to try", crate::NAME);
                *lock(&play.failing) = None;
                return false;
            }
            if fault == Fault::Expired {
                self.releases.forget(&active.release, active.wanted);
            }
            play.reopens.start(
                flight_key,
                open_release(
                    self.stores(),
                    active.lineup(),
                    Pick::Known {
                        releases: known,
                        awaited: active.awaited(),
                        waits_for: active.fallback_wait(),
                    },
                    now,
                    self.head_start,
                    None,
                ),
            )
        };
        let next = match tokio::time::timeout(FAILOVER_WAIT, flight.wait()).await {
            Err(_) => {
                eprintln!("{}: {NOT_READY} yet", crate::NAME);
                return false;
            }
            Ok(Some(Ok(next))) => next,
            Ok(Some(Err(error))) => {
                eprintln!("{}: no failover: {error}", crate::NAME);
                *lock(&play.failing) = None;
                return false;
            }
            Ok(None) => {
                *lock(&play.failing) = None;
                return false;
            }
        };
        let switch = self.switched(play, &next);
        *lock(&play.failing) = None;
        let Some(switch) = switch else {
            let mut refused = lock(&play.refused);
            if !refused.contains(&next.release.identity) {
                refused.push(next.release.identity.clone());
            }
            drop(refused);
            play.reopens.cancel(&flight_key);
            return false;
        };
        eprintln!(
            "{}: the playback changes to the release {}",
            crate::NAME,
            next.release.title
        );
        *lock(&play.switch) = Some(switch);
        true
    }

    async fn recover(&self, play: &Play<R::Media>, error: &crabby_pipeline::Error) -> bool {
        let fault = error.fault();
        if fault == Fault::Ignored {
            return false;
        }
        if fault == Fault::Dead {
            self.fail(&play.active(), &error.to_string());
        }
        if !play.encoded() && fault != Fault::Expired {
            return false;
        }
        eprintln!("{}: the transcode failed: {error}", crate::NAME);
        *lock(&play.failing) = Some(fault);
        self.failover(play, fault).await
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
            choice: request.choice,
            switch: Mutex::new(None),
            failing: Mutex::new(None),
            refused: Mutex::new(Vec::new()),
            reopens: Flights::new(MAX_REOPENS),
            resumed: Flights::new(RESUMED_RELEASES),
            lost: AtomicBool::new(false),
            missed: AtomicBool::new(false),
            cause: Arc::new(Cause::default()),
            stop: Stop::new(),
            transcode: tokio::sync::Mutex::new(None),
            init: Arc::new(watch::Sender::new(None)),
            fonts: std::env::temp_dir().join(format!("{FONT_DIRECTORY_PREFIX}{}", request.id)),
            used: AtomicI64::new(crate::web::now()),
            usage: Arc::new(Usage {
                running: AtomicUsize::new(0),
                last: AtomicI64::new(crate::web::now()),
            }),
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
        self.session_of(id, user, None, now)
    }

    pub fn session_of(
        &self,
        id: &str,
        user: UserId,
        key: Option<ItemKey>,
        now: i64,
    ) -> Option<Arc<Play<R::Media>>> {
        let mut sessions = lock(&self.sessions);
        let play = sessions
            .entries
            .get(id)
            .filter(|play| play.user == user && key.is_none_or(|key| play.opened.key == key))
            .cloned()?;
        sessions.touch(id);
        drop(sessions);
        self.used(&play, now);
        Some(play)
    }

    pub fn used(&self, play: &Play<R::Media>, now: i64) {
        play.usage.note(now);
        play.opened.touch(now);
        let active = play.active();
        if !Arc::ptr_eq(&active, &play.opened) {
            active.touch(now);
        }
        self.opened.get(&(play.opened.key, play.opened.taste));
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
        let (opened, output, burn) = play
            .playing()
            .unwrap_or_else(|| (Arc::clone(&play.opened), output, play.burn()));
        Work {
            opened,
            output,
            starts: play.starts.clone(),
            burn,
            fonts: play.fonts.clone(),
            init: Arc::clone(&play.init),
            cause: Arc::clone(&play.cause),
            runtime: Handle::current(),
        }
    }

    async fn launch(
        &self,
        play: &Play<R::Media>,
        output: Output,
        index: usize,
    ) -> Result<Transcode, Launch> {
        self.release_idle(crate::web::now());
        play.cause.take();
        let work = self.work(play, output);
        let started = self.transcoders.start(
            move |stop| work.start(index, stop),
            index,
            Arc::clone(&play.stop),
        );
        match tokio::time::timeout(PERMIT_WAIT, started).await {
            Err(_) => Err(Launch::Busy),
            Ok(Ok(transcode)) => Ok(transcode),
            Ok(Err(error)) => Err(Launch::Failed(play.cause.take().unwrap_or(error))),
        }
    }

    async fn begin(
        &self,
        play: &Play<R::Media>,
        output: &Output,
        index: usize,
        failovers: &mut usize,
    ) -> Result<Transcode, String> {
        loop {
            let pending = *lock(&play.failing);
            if let Some(fault) = pending {
                let switched = self.failover(play, fault).await;
                let waiting = lock(&play.failing).is_some();
                if !switched && waiting {
                    return Err(NOT_READY.to_owned());
                }
            }
            match self.launch(play, output.clone(), index).await {
                Ok(transcode) => return Ok(transcode),
                Err(Launch::Busy) => return Err(BUSY.to_owned()),
                Err(Launch::Failed(error)) => {
                    if *failovers < MAX_FAILOVERS && self.recover(play, &error).await {
                        *failovers += 1;
                        continue;
                    }
                    return Err(error.to_string());
                }
            }
        }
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
        let mut failovers = 0;
        for _ in 0..MAX_RESTARTS + MAX_FAILOVERS {
            let transcode = match current {
                Some(transcode) => transcode,
                None => current.insert(self.begin(play, &output, index, &mut failovers).await?),
            };
            match transcode.segment(index).await {
                Ok(Lookup::Ready(segment)) => return Ok(Some(segment.data)),
                Ok(Lookup::End) => return Ok(None),
                Ok(Lookup::Restart | Lookup::Skipped) => *current = None,
                Err(crabby_pipeline::Error::Stopped) => {
                    *current = None;
                    return Err(crabby_pipeline::Error::Stopped.to_string());
                }
                Err(error) => {
                    *current = None;
                    let error = play.cause.take().unwrap_or(error);
                    if failovers < MAX_FAILOVERS && self.recover(play, &error).await {
                        failovers += 1;
                        continue;
                    }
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
        play.streamed();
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
        play.streamed();
        {
            let first = 0;
            let mut failovers = 0;
            let mut current = play.transcode.lock().await;
            if ready.borrow().is_none() {
                match current.as_ref() {
                    None => {
                        *current = Some(self.begin(play, &output, first, &mut failovers).await?);
                    }
                    Some(transcode) if transcode.ended() => {
                        self.reach(play, &mut current, first).await?;
                    }
                    Some(_) => {}
                }
            }
        }
        match tokio::time::timeout(INIT_LIMIT, ready.wait_for(Option::is_some)).await {
            Ok(Ok(init)) => Ok(init.clone()),
            Ok(Err(_)) => Ok(None),
            Err(_) => Err("the init segment took too long".to_owned()),
        }
    }

    pub fn prepare_script(&self, opened: &Arc<Opened<R::Media>>, index: usize) {
        drop(extraction(opened, index));
    }

    pub async fn script(
        &self,
        opened: &Arc<Opened<R::Media>>,
        index: usize,
    ) -> Result<Arc<Script>, String> {
        let deadline = tokio::time::Instant::now() + SCRIPT_LIMIT;
        if let Some(script) = waited(deadline, extraction(opened, index)).await? {
            return Ok(script);
        }
        waited(deadline, whole_read(opened, index))
            .await?
            .ok_or_else(|| "the subtitle cannot be read".to_owned())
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
            blocking(
                shared,
                (crabby_media::open, SCRIPT_LIMIT, Lane::Warm),
                move |demuxer, cancel| {
                    crabby_media::extract_sup(demuxer, index, cancel)
                        .map_err(|error| error.to_string())
                },
            )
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
        let attachments = attachment_set(opened)
            .wait()
            .await
            .unwrap_or_else(|| Err("the attachment read stopped".to_owned()))?;
        Ok(attachments.get(&index).cloned())
    }

    pub async fn used_fonts(
        &self,
        opened: &Arc<Opened<R::Media>>,
        subtitle: usize,
    ) -> Option<HashSet<usize>> {
        if !font_pack(&opened.info) {
            return None;
        }
        let mut others = Vec::new();
        for index in ass_tracks(&opened.info).filter(|index| *index != subtitle) {
            others.push(opened.scripts.get(&index)?);
        }
        let choice = async {
            let mut scripts = vec![self.script(opened, subtitle).await.ok()?];
            for mut other in others {
                scripts.push(other.wait().await?.ok().flatten()?);
            }
            let fonts = font_names(opened).await?;
            crabby_media::used_fonts(scripts.iter().map(AsRef::as_ref), &fonts)
        };
        let used = tokio::time::timeout(FONT_CHOICE_WAIT, choice)
            .await
            .ok()
            .flatten()?;
        eprintln!(
            "{}: the client gets {} of the attached fonts",
            crate::NAME,
            used.len()
        );
        Some(used)
    }
}

fn font_pack(info: &MediaInfo) -> bool {
    let bytes: u64 = info
        .streams
        .iter()
        .filter_map(|stream| match &stream.kind {
            Kind::Attachment(attachment) if crabby_media::font_extension(attachment).is_some() => {
                u64::try_from(attachment.size).ok()
            }
            _ => None,
        })
        .sum();
    bytes > FONT_PACK_BYTES
}

fn ass_tracks(info: &MediaInfo) -> impl Iterator<Item = usize> + '_ {
    info.streams
        .iter()
        .filter(|stream| {
            matches!(stream.kind, Kind::Subtitle(_)) && ASS_CODECS.contains(&stream.codec.as_str())
        })
        .map(|stream| stream.index)
}

async fn font_names<M: Upstream>(opened: &Arc<Opened<M>>) -> Option<AttachedFonts> {
    opened
        .fonts
        .get_or_try_init(|| async {
            let attachments = attachment_set(opened)
                .wait()
                .await
                .unwrap_or_else(|| Err("the attachment read stopped".to_owned()))?;
            Ok::<_, String>(Arc::new(crabby_media::attached_fonts(
                &opened.info,
                &attachments,
            )))
        })
        .await
        .ok()
        .cloned()
}

fn attachment_set<M: Upstream>(opened: &Arc<Opened<M>>) -> Flight<Attachments, String> {
    let held = Arc::downgrade(opened);
    let (lane, limit) = if opened.is_claimed() {
        (Lane::Warm, ATTACHMENT_LIMIT)
    } else {
        (Lane::Spare, SPARE_LIMIT)
    };
    let spare = matches!(lane, Lane::Spare);
    let flight = opened.attachments.start((), async move {
        let _turn = if spare {
            Some(
                tokio::time::timeout(SPARE_LIMIT, SPARE_ATTACHMENT_READS.acquire())
                    .await
                    .map_err(|_| SLOW_ATTACHMENTS.to_owned())?
                    .map_err(|error| error.to_string())?,
            )
        } else {
            None
        };
        let shared = held.upgrade().ok_or_else(|| OPEN_STOPPED.to_owned())?;
        let read = blocking(
            shared,
            (crabby_media::open_header, limit, lane),
            |demuxer, _| Ok(Arc::new(demuxer.attachments())),
        )
        .await;
        if spare && let Some(opened) = held.upgrade() {
            opened.spare_attachments.store(false, Ordering::Relaxed);
        }
        if read.is_ok() {
            tokio::spawn(async move {
                tokio::time::sleep(ATTACHMENT_HOLD).await;
                if let Some(opened) = held.upgrade() {
                    opened.attachments.cancel(&());
                }
            });
        }
        read
    });
    if spare {
        opened.spare_attachments.store(true, Ordering::Relaxed);
        if opened.is_claimed() && opened.spare_attachments.swap(false, Ordering::Relaxed) {
            opened.attachments.cancel(&());
        }
    }
    flight
}

fn warm_fonts<M: Upstream>(opened: &Arc<Opened<M>>) {
    if font_pack(&opened.info) && ass_tracks(&opened.info).next().is_some() {
        let opened = Arc::clone(opened);
        tokio::spawn(async move { font_names(&opened).await });
    }
}
