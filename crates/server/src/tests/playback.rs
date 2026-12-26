use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use crabby_meta::{ItemKey, Mapping};
use crabby_pipeline::{Sink, Upstream};
use crabby_sources::{AniList, Found, Identity, InfoHash, Patience, Query, Taste, Title, Wanted};
use serde_json::{Value, json};

use super::catalog::{ANIME_SHOW, ARRIVAL, ARRIVAL_MINUTES, BRAVE, COASTLINE, SKIP_INTRO};
use super::{Harness, body_json, signed, text, web_header};
use crate::app::Viewer;
use crate::external::External;
use crate::items::{TICKS_PER_SECOND, id};
use crate::media_cache::MediaCache;
use crate::picked::Standing;
use crate::play::checked;
use crate::play::{
    Hits, Keep, Lease, Opening, Play, Playback, Refusal, Releases, anilist, refused,
};
use crate::probes::{Probed, Probes};
use crate::web;
use crabby_subtitles::{
    BoxFuture, Candidate, Match, Matches, Provider, Query as SubtitleQuery, Service, SourceName,
    Subtitle, Thresholds, Video, read_download,
};

const CLIP: &[u8] = include_bytes!("../../tests/data/clip.mkv");
const DUBBED: &[u8] = include_bytes!("../../tests/data/dubbed.mkv");
const BARE: &[u8] = include_bytes!("../../tests/data/bare.mkv");
const CLIP_SECONDS: i64 = 6;
const MEDIA_FOLDER: &str = "media";
const DISK_BUDGET: u64 = 64 * 1024 * 1024;
const LEASE_AGE_SECONDS: i64 = 11 * 60;
const SLOW_SEARCH: std::time::Duration = std::time::Duration::from_millis(300);
const SHORT_CHECK: std::time::Duration = std::time::Duration::from_millis(100);
const CLIP_WIDTH: u32 = 64;
const CLIP_SEGMENTS: usize = 6;
const SUBTITLE_INDEX: usize = 2;
const CUE_ARROW: &[u8] = b" --> ";
const ATTACHMENT_INDEX: usize = 3;
const ATTACHMENT_TEXT: &str = "synthetic attachment\n";
const TRANSPORT_SYNC: u8 = 0x47;
const FILE_TYPE_BOX: &[u8] = b"ftyp";
const BOX_TYPE: std::ops::Range<usize> = 4..8;
const RANGE_END: usize = 99;
const RANGE_START: usize = 10;
const SUFFIX_LENGTH: usize = 100;
const BODY_LIMIT: usize = 1 << 20;
const CHUNK_BYTES: usize = 1024;
const BROKEN: &str = "Broken.Release.2016.1080p.WEB-DL-GRP";
const WORKING: &str = "Working.Release.2016.1080p.WEB-DL-GRP";
const FLAKY: &str = "Flaky.Release.2016.1080p.WEB-DL-GRP";
const FLAKY_HASH: &str = "3333333333333333333333333333333333333333";
const FLAKY_NUMERATOR: usize = 3;
const FLAKY_DENOMINATOR: usize = 4;
const BROKEN_HASH: &str = "1111111111111111111111111111111111111111";
const WORKING_HASH: &str = "2222222222222222222222222222222222222222";
const BUSY: &str = "Busy.Release.2016.1080p.WEB-DL-GRP";
const BUSY_HASH: &str = "4444444444444444444444444444444444444444";
const EXPIRING: &str = "Expiring.Release.2016.1080p.WEB-DL-GRP";
const EXPIRING_HASH: &str = "5555555555555555555555555555555555555555";
const BETTER: &str = "Better.Release.2016.2160p.WEB-DL-GRP";
const BETTER_HASH: &str = "6666666666666666666666666666666666666666";
const NEGATIVE_SCORE: i32 = -1;
const STALLED: &str = "Stalled.Release.2016.1080p.WEB-DL-GRP";
const STALLED_HASH: &str = "9999999999999999999999999999999999999999";
const HEDGED_OPEN_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);
const SLOW_LINK: &str = "Slow.Link.Release.2016.1080p.WEB-DL-GRP";
const SLOW_LINK_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SLOW_LINK_DELAY: std::time::Duration = std::time::Duration::from_secs(5);
const MIDDLE: &str = "Middle.Release.2016.1080p.WEB-DL-GRP";
const MIDDLE_HASH: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const REFUSED: &str = "Refused.Release.2016.2160p.WEB-DL-GRP";
const MAX_OPEN_ATTEMPTS: usize = 3;
const SLOW_BETTER_DELAY: std::time::Duration = std::time::Duration::from_millis(2500);
const SLOW_WORKING_DELAY: std::time::Duration = std::time::Duration::from_millis(300);
const CROWD: &str = "Crowd.Release.2016.1080p.WEB-DL-GRP";
const MANY_RELEASES: usize = 12;
const SPARE: &str = "Spare.Release.2016.1080p.WEB-DL-GRP";
const SPARE_HASH: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const PREPARING: &str = "Preparing.Release.2016.2160p.WEB-DL-GRP";
const PREPARING_HASHES: [&str; 4] = [
    "cccccccccccccccccccccccccccccccccccccccc",
    "dddddddddddddddddddddddddddddddddddddddd",
    "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
    "ffffffffffffffffffffffffffffffffffffffff",
];
const PREPARE_DELAY: std::time::Duration = std::time::Duration::from_secs(1);
const ASKED_PREPARING: usize = 3;
const LIMITED: &str = "Limited.Release.2016.1080p.WEB-DL-GRP";
const LIMITED_HASHES: [&str; 3] = [
    "6666666666666666666666666666666666666666",
    "7777777777777777777777777777777777777777",
    "8888888888888888888888888888888888888888",
];
const REQUIRED_STREAM_FIELDS: [&str; 10] = [
    "IsOriginal",
    "IsTextSubtitleStream",
    "SupportsExternalStream",
    "VideoRange",
    "VideoRangeType",
    "AudioSpatialFormat",
    "IsInterlaced",
    "IsExternal",
    "IsDefault",
    "Index",
];
const MISSING_MOVIE: u32 = 999_999;
const OPEN_RELEASES: usize = 16;
const POLL_ROUNDS: usize = 100;
const POLL_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);
const NEAR_END_TENTHS: i64 = 9;
const TENTHS: i64 = 10;
const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_HOUR: i64 = 60 * SECONDS_PER_MINUTE;
const DAY_SECONDS: i64 = 24 * SECONDS_PER_HOUR;
const HALF_HOUR_SECONDS: i64 = SECONDS_PER_HOUR / 2;
const CHOICE_DAYS: i64 = 14;
const TICKS_PER_MILLISECOND: i64 = TICKS_PER_SECOND / 1000;
const LONGER_FILE_SECONDS: i64 = 60;
const MARK_SECONDS: i64 = 60;
const SHORT_MARK_SECONDS: i64 = 3;
const SHIFT_SECONDS: i64 = 3;
const LATER_SEGMENT: usize = 3;
const FIRST_CUE_TICKS: i64 = TICKS_PER_SECOND;
const USER_SESSIONS: usize = 16;
const MISSING_EPISODE: u16 = 99;
const SESSION_DIGITS: usize = 32;
const EPISODE_MINUTES: u32 = 50;
const EMPTY_MOVIE: &str = "Brave Test";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Failure {
    Dead,
    Passing,
    Expired,
}

pub struct Clip {
    bytes: &'static [u8],
    available: usize,
    failure: Failure,
    fetches: Arc<AtomicUsize>,
}

impl Upstream for Clip {
    fn size(&self) -> u64 {
        self.bytes.len() as u64
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), crabby_pipeline::Error> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        let data = Bytes::from_static(self.bytes);
        let end = usize::try_from(end)
            .unwrap_or(self.bytes.len())
            .min(self.bytes.len());
        while let Ok(at) = usize::try_from(sink.offset())
            && at < end
        {
            if at >= self.available {
                return Err(match self.failure {
                    Failure::Dead => crabby_pipeline::Error::Dead("missing articles".to_owned()),
                    Failure::Passing => {
                        crabby_pipeline::Error::Upstream("a busy server".to_owned())
                    }
                    Failure::Expired => {
                        crabby_pipeline::Error::Expired("an expired link".to_owned())
                    }
                });
            }
            let stop = (at + CHUNK_BYTES).min(end).min(self.available);
            sink.push(data.slice(at..stop)).await?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Clips {
    searched: Mutex<Vec<(Query, Title)>>,
    searches_started: AtomicUsize,
    opens: AtomicUsize,
    fetches: Arc<AtomicUsize>,
    flaky: AtomicBool,
    uncached: AtomicBool,
    busy: AtomicBool,
    limited: AtomicBool,
    expiring: AtomicBool,
    expired: AtomicBool,
    probe_expiring: AtomicBool,
    always_expiring: AtomicBool,
    vanishing: AtomicBool,
    slow: AtomicBool,
    gated: AtomicBool,
    gate: tokio::sync::Notify,
    partial: AtomicBool,
    stuck_search: AtomicBool,
    broken_search: AtomicBool,
    disk: Mutex<Option<Arc<MediaCache>>>,
    stalled: AtomicBool,
    slow_link: AtomicBool,
    links_finished: AtomicUsize,
    better: AtomicBool,
    low_better: AtomicBool,
    ready_better: AtomicBool,
    direct_better: AtomicBool,
    broken_better: AtomicBool,
    busy_better: AtomicBool,
    busy_ahead: AtomicUsize,
    slow_better: AtomicBool,
    slow_working: AtomicBool,
    busy_working: AtomicBool,
    better_reads: Mutex<std::collections::VecDeque<Failure>>,
    middle: AtomicBool,
    waiting_middle: AtomicBool,
    busy_middle: AtomicBool,
    stuck_better: AtomicBool,
    vanished: AtomicBool,
    dropped: AtomicBool,
    spare: AtomicBool,
    waiting_spare: AtomicBool,
    crowd: AtomicUsize,
    negative: AtomicBool,
    bare: AtomicBool,
    dubbed: AtomicBool,
    dubbed_better: AtomicBool,
    touched: Mutex<Vec<String>>,
    kept: Arc<Mutex<Vec<String>>>,
    forgotten: Mutex<Vec<String>>,
    preparing: AtomicUsize,
    unasked: AtomicBool,
    behind: AtomicBool,
    after_working: AtomicBool,
    late: AtomicBool,
    stuck: AtomicBool,
    slow_prepare: AtomicBool,
    opened: Mutex<Vec<(String, Patience)>>,
}

impl Clips {
    fn bytes(&self) -> &'static [u8] {
        if self.bare.load(Ordering::SeqCst) {
            BARE
        } else if self.dubbed.load(Ordering::SeqCst) {
            DUBBED
        } else {
            CLIP
        }
    }

    fn forgotten(&self) -> Vec<String> {
        self.forgotten.lock().expect("the forgotten links").clone()
    }

    fn searched(&self) -> Vec<(Query, Title)> {
        self.searched.lock().expect("the searches").clone()
    }

    fn take_kept(&self) -> Vec<String> {
        std::mem::take(&mut *self.kept.lock().expect("the leases"))
    }

    fn opened(&self) -> Vec<(String, Patience)> {
        self.opened.lock().expect("the opened releases").clone()
    }

    fn touched(&self) -> Vec<String> {
        self.touched.lock().expect("the touched releases").clone()
    }

    fn unread_better(&self, failures: impl IntoIterator<Item = Failure>) {
        self.better_reads
            .lock()
            .expect("the reads")
            .extend(failures);
    }
}

fn found(title: &str, hash: &str) -> Found {
    Found {
        title: title.to_owned(),
        identity: Identity::Torrent(InfoHash::parse(hash).expect("a hash")),
        size: 1,
        seeders: None,
        peers: None,
        age_hours: None,
        file_index: None,
        filename: None,
        nzb: None,
        origins: vec!["test"],
        cached: true,
        preparing: false,
        immediate: true,
        format_score: 0,
    }
}

impl Releases for Clips {
    type Media = Clip;

    async fn find(&self, query: Query, title: Title, _: Taste, _: i64) -> Hits {
        let complete = !self.partial.load(Ordering::SeqCst);
        let empty = query.title == EMPTY_MOVIE;
        self.searches_started.fetch_add(1, Ordering::SeqCst);
        if self.slow.load(Ordering::SeqCst) {
            tokio::time::sleep(SLOW_SEARCH).await;
        }
        if self.gated.load(Ordering::SeqCst) {
            self.gate.notified().await;
        }
        if self.stuck_search.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        assert!(
            !self.broken_search.load(Ordering::SeqCst),
            "a test stops the search"
        );
        self.searched
            .lock()
            .expect("the searches")
            .push((query, title));
        if empty || self.vanished.load(Ordering::SeqCst) {
            return Hits {
                releases: Vec::new(),
                complete,
            };
        }
        let mut working = found(WORKING, WORKING_HASH);
        working.cached = !self.uncached.load(Ordering::SeqCst);
        working.immediate = working.cached;
        let mut ranked = vec![found(BROKEN, BROKEN_HASH), working];
        if self.dropped.load(Ordering::SeqCst) {
            ranked.pop();
        }
        if self.spare.load(Ordering::SeqCst) {
            let mut spare = found(SPARE, SPARE_HASH);
            spare.cached = !self.waiting_spare.load(Ordering::SeqCst);
            spare.immediate = spare.cached;
            ranked.push(spare);
        }
        for index in 0..self.crowd.load(Ordering::SeqCst) {
            ranked.push(found(CROWD, &format!("c{index:039x}")));
        }
        if self.negative.load(Ordering::SeqCst) {
            for release in &mut ranked {
                release.format_score = NEGATIVE_SCORE;
            }
        }
        if self.better.load(Ordering::SeqCst) {
            let mut better = found(BETTER, BETTER_HASH);
            better.cached = self.ready_better.load(Ordering::SeqCst);
            better.immediate = better.cached || self.direct_better.load(Ordering::SeqCst);
            if self.low_better.load(Ordering::SeqCst) {
                better.format_score = NEGATIVE_SCORE;
            }
            ranked.insert(0, better);
        }
        if self.middle.load(Ordering::SeqCst) {
            let mut middle = found(MIDDLE, MIDDLE_HASH);
            middle.cached = !self.waiting_middle.load(Ordering::SeqCst);
            middle.immediate = middle.cached;
            ranked.insert(1, middle);
        }
        for index in 0..self.busy_ahead.load(Ordering::SeqCst) {
            ranked.insert(0, found(REFUSED, &format!("d{index:039x}")));
        }
        if self.flaky.load(Ordering::SeqCst) {
            ranked.insert(0, found(FLAKY, FLAKY_HASH));
        }
        if self.busy.load(Ordering::SeqCst) {
            ranked.insert(0, found(BUSY, BUSY_HASH));
        }
        if self.limited.load(Ordering::SeqCst) {
            for hash in LIMITED_HASHES {
                ranked.insert(0, found(LIMITED, hash));
            }
        }
        if self.expiring.load(Ordering::SeqCst) {
            ranked.insert(0, found(EXPIRING, EXPIRING_HASH));
        }
        if self.stalled.load(Ordering::SeqCst) {
            ranked.insert(0, found(STALLED, STALLED_HASH));
        }
        if self.slow_link.load(Ordering::SeqCst) {
            ranked.insert(0, found(SLOW_LINK, SLOW_LINK_HASH));
            ranked.push(found(SPARE, SPARE_HASH));
        }
        let preparing = self.preparing.load(Ordering::SeqCst);
        let place = if self.after_working.load(Ordering::SeqCst) {
            ranked
                .iter()
                .position(|release| release.title == WORKING)
                .map_or(ranked.len(), |working| working + 1)
        } else {
            usize::from(self.behind.load(Ordering::SeqCst))
        };
        for hash in PREPARING_HASHES.iter().take(preparing) {
            let mut release = found(PREPARING, hash);
            release.cached = false;
            release.immediate = !self.unasked.load(Ordering::SeqCst);
            ranked.insert(place, release);
        }
        Hits {
            releases: ranked,
            complete,
        }
    }

    async fn open(
        &self,
        found: &Found,
        _: Wanted,
        _: i64,
        patience: Patience,
    ) -> Result<Opening<Clip>, Refusal> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        self.opened
            .lock()
            .expect("the opened releases")
            .push((found.title.clone(), patience));
        if found.title == PREPARING {
            if patience == Patience::Brief {
                return Err(Refusal {
                    reason: "TorBox repairs the release".to_owned(),
                    dead: false,
                    tried: true,
                    preparing: true,
                });
            }
            if self.late.load(Ordering::SeqCst) {
                return Err(Refusal {
                    reason: "TorBox did not repair the release in time".to_owned(),
                    dead: false,
                    tried: true,
                    preparing: true,
                });
            }
            if self.stuck.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            if self.slow_prepare.load(Ordering::SeqCst) {
                tokio::time::sleep(PREPARE_DELAY).await;
            }
        }
        if found.title == BETTER && self.slow_better.load(Ordering::SeqCst) {
            tokio::time::sleep(SLOW_BETTER_DELAY).await;
        }
        if found.title == WORKING && self.slow_working.load(Ordering::SeqCst) {
            tokio::time::sleep(SLOW_WORKING_DELAY).await;
        }
        let stalled = (found.title == STALLED && self.stalled.load(Ordering::SeqCst))
            || (found.title == BETTER && self.stuck_better.load(Ordering::SeqCst));
        if stalled {
            std::future::pending::<()>().await;
        }
        if found.title == SLOW_LINK {
            tokio::time::sleep(SLOW_LINK_DELAY).await;
            self.links_finished.fetch_add(1, Ordering::SeqCst);
        }
        let gone = found.title == EXPIRING
            && self.vanishing.load(Ordering::SeqCst)
            && self.expired.load(Ordering::SeqCst);
        let broken = found.title == BROKEN
            || (found.title == BETTER && self.broken_better.load(Ordering::SeqCst));
        if broken || gone {
            return Err(Refusal {
                reason: "a dead link".to_owned(),
                dead: true,
                tried: true,
                preparing: false,
            });
        }
        let busy = found.title == REFUSED
            || (found.title == BETTER && self.busy_better.load(Ordering::SeqCst))
            || (found.title == MIDDLE && self.busy_middle.load(Ordering::SeqCst))
            || (found.title == WORKING && self.busy_working.load(Ordering::SeqCst));
        if busy {
            return Err(Refusal {
                reason: "a busy service".to_owned(),
                dead: false,
                tried: true,
                preparing: false,
            });
        }
        if found.title == LIMITED {
            return Err(Refusal {
                reason: "the indexer limit is used".to_owned(),
                dead: false,
                tried: false,
                preparing: false,
            });
        }
        let clip = if found.title == BETTER && self.dubbed_better.load(Ordering::SeqCst) {
            DUBBED
        } else {
            self.bytes()
        };
        let length = clip.len();
        let available = if found.title == FLAKY {
            length * FLAKY_NUMERATOR / FLAKY_DENOMINATOR
        } else if found.title == BUSY
            || (found.title == EXPIRING && self.always_expiring.load(Ordering::SeqCst))
        {
            0
        } else if found.title == EXPIRING && !self.expired.swap(true, Ordering::SeqCst) {
            if self.probe_expiring.load(Ordering::SeqCst) {
                0
            } else {
                length * FLAKY_NUMERATOR / FLAKY_DENOMINATOR
            }
        } else {
            length
        };
        let failure = match found.title.as_str() {
            BUSY => Failure::Passing,
            EXPIRING => Failure::Expired,
            _ => Failure::Dead,
        };
        let unread = (found.title == BETTER)
            .then(|| self.better_reads.lock().expect("the reads").pop_front())
            .flatten();
        let (available, failure) = match unread {
            Some(failure) => (0, failure),
            None => (available, failure),
        };
        let kept = Arc::clone(&self.kept);
        let title = found.title.clone();
        Ok(Opening {
            media: Clip {
                bytes: clip,
                available,
                failure,
                fetches: Arc::clone(&self.fetches),
            },
            expires: None,
            lease: Some(Lease::new(
                move |_| {
                    kept.lock().expect("the leases").push(title.clone());
                },
                web::now() - LEASE_AGE_SECONDS,
            )),
        })
    }

    fn touch(&self, found: &Found, _: i64) {
        self.touched
            .lock()
            .expect("the touched releases")
            .push(found.title.clone());
    }

    fn cache(&self, found: &Found, wanted: Wanted) -> Option<(Arc<MediaCache>, String)> {
        let disk = self.disk.lock().expect("the disk cache").clone()?;
        Some((disk, MediaCache::name(found, wanted)))
    }

    fn forget(&self, found: &Found, _: Wanted) {
        self.forgotten
            .lock()
            .expect("the forgotten links")
            .push(found.title.clone());
    }
}

struct Client {
    harness: Harness,
    header: String,
    token: String,
}

impl Client {
    async fn new() -> Self {
        let harness = Harness::new().await;
        let token = harness.token("web-1").await;
        let header = web_header(&token, "web-1");
        Self {
            harness,
            header,
            token,
        }
    }

    async fn info(&self, key: ItemKey, body: &Value) -> (StatusCode, Value) {
        let path = format!("/Items/{}/PlaybackInfo", id(key));
        let response = self
            .harness
            .send(signed(
                "POST",
                &path,
                &self.header,
                Body::from(body.to_string()),
            ))
            .await;
        let status = response.status();
        let value = if status == StatusCode::OK {
            body_json(response).await
        } else {
            Value::Null
        };
        (status, value)
    }

    async fn fetch(&self, method: &str, path: &str, range: Option<&str>) -> Response {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, &self.header);
        if let Some(range) = range {
            request = request.header(header::RANGE, range);
        }
        self.harness
            .send(request.body(Body::empty()).expect("a request"))
            .await
    }

    async fn speaks(&self, language: crabby_config::Language) {
        let preferences = json!({ "language": language.code() }).to_string();
        self.harness
            .auth
            .store()
            .upsert_user("subject-1", "Alice <i>", &preferences, web::now())
            .await
            .expect("a user");
    }

    async fn session(&self, key: ItemKey, profile: &Value) -> (String, Value) {
        let (status, value) = self.info(key, profile).await;
        assert_eq!(status, StatusCode::OK);
        let session = value["PlaySessionId"]
            .as_str()
            .expect("a session")
            .to_owned();
        (session, value["MediaSources"][0].clone())
    }
}

async fn data(response: Response) -> Bytes {
    axum::body::to_bytes(response.into_body(), BODY_LIMIT)
        .await
        .expect("a body")
}

fn header_text(response: &Response, name: header::HeaderName) -> &str {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

fn segment_profile(container: &str) -> Value {
    json!({
        "DeviceProfile": {
            "DirectPlayProfiles": [{"Container": "mp4", "Type": "Video", "VideoCodec": "hevc"}],
            "TranscodingProfiles": [{
                "Container": container, "Type": "Video", "VideoCodec": "h264", "AudioCodec": "aac",
                "Protocol": "hls", "Context": "Streaming", "SegmentLength": 1
            }],
            "SubtitleProfiles": [{"Format": "vtt", "Method": "External"}],
        }
    })
}

fn direct_profile() -> Value {
    json!({
        "DeviceProfile": {
            "MaxStreamingBitrate": 120_000_000,
            "DirectPlayProfiles": [{"Container": "mkv,webm", "Type": "Video", "VideoCodec": "h264"}],
            "TranscodingProfiles": [{
                "Container": "ts", "Type": "Video", "VideoCodec": "h264", "AudioCodec": "aac",
                "Protocol": "hls", "Context": "Streaming"
            }],
        }
    })
}

fn transcode_profile() -> Value {
    json!({
        "DeviceProfile": {
            "DirectPlayProfiles": [{"Container": "mp4", "Type": "Video", "VideoCodec": "hevc"}],
            "TranscodingProfiles": [{
                "Container": "ts", "Type": "Video", "VideoCodec": "h264", "AudioCodec": "aac",
                "Protocol": "hls", "Context": "Streaming"
            }],
        }
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn playback_info_probes_the_first_working_release_and_reuses_it() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (status, value) = client.info(movie, &direct_profile()).await;
    assert_eq!(status, StatusCode::OK);
    let session = value["PlaySessionId"].as_str().expect("a session");
    assert_eq!(session.len(), SESSION_DIGITS);
    assert!(session.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let source = &value["MediaSources"][0];
    assert_eq!(source["Id"], json!(id(movie)));
    assert_eq!(source["Container"], json!("mkv"));
    assert_eq!(source["Size"], json!(CLIP.len()));
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(source["SupportsDirectPlay"], json!(true));
    assert_eq!(source["SupportsDirectStream"], json!(true));
    let ticks = source["RunTimeTicks"].as_i64().expect("a runtime");
    assert!(
        (CLIP_SECONDS * TICKS_PER_SECOND..(CLIP_SECONDS + 1) * TICKS_PER_SECOND).contains(&ticks)
    );
    assert!(source.get("TranscodingUrl").is_none());
    let video = &source["MediaStreams"][0];
    assert_eq!(video["Type"], json!("Video"));
    assert_eq!(video["Codec"], json!("h264"));
    assert_eq!(video["Width"], json!(CLIP_WIDTH));
    assert_eq!(video["VideoRangeType"], json!("SDR"));
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(-1));
    assert_eq!(source["SupportsTranscoding"], json!(true));
    assert_eq!(source["TranscodingSubProtocol"], json!("http"));
    for stream in source["MediaStreams"].as_array().expect("the streams") {
        for name in REQUIRED_STREAM_FIELDS {
            assert!(!stream[name].is_null(), "{name} is missing");
        }
    }
    let audio = &source["MediaStreams"][1];
    assert_eq!(audio["Type"], json!("Audio"));
    assert_eq!(audio["IsOriginal"], json!(true));
    assert_eq!(audio["VideoRange"], json!("Unknown"));
    assert_eq!(video["IsOriginal"], json!(false));
    let attachment = source["MediaAttachments"][0]["DeliveryUrl"]
        .as_str()
        .expect("an attachment URL");
    assert!(attachment.contains(&format!("api_key={}", client.token)));
    assert!(attachment.contains("DeviceId=web-1"));

    let searched = client.harness.releases.searched();
    assert_eq!(searched.len(), 1);
    let (query, title) = &searched[0];
    assert_eq!(query.imdb.as_deref(), Some("tt0000101"));
    assert_eq!(query.wanted, Wanted::Movie);
    assert_eq!(title.names, ["Arrival Test"]);
    assert_eq!(title.year, Some(2016));
    assert_eq!(i64::from(title.runtime_minutes), ARRIVAL_MINUTES);
    assert_eq!(client.harness.releases.opens.load(Ordering::SeqCst), 2);

    let (status, again) = client.info(movie, &transcode_profile()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(client.harness.releases.searched().len(), 1);
    assert_eq!(client.harness.releases.opens.load(Ordering::SeqCst), 2);
    let source = &again["MediaSources"][0];
    assert_eq!(source["SupportsDirectPlay"], json!(false));
    assert_eq!(source["SupportsTranscoding"], json!(true));
    assert_eq!(source["TranscodingSubProtocol"], json!("hls"));
    assert_eq!(source["TranscodingContainer"], json!("ts"));
    let url = source["TranscodingUrl"]
        .as_str()
        .expect("a transcoding URL");
    let other = again["PlaySessionId"].as_str().expect("a session");
    assert_ne!(other, session);
    assert!(url.starts_with(&format!("/videos/{}/master.m3u8?", id(movie))));
    assert!(url.contains(&format!("PlaySessionId={other}")));
    assert!(url.contains(&format!("api_key={}", client.token)));
    assert!(url.contains("DeviceId=web-1"));
    let user = client.harness.user.id;
    assert!(
        client
            .harness
            .play
            .session(other, user, web::now())
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn another_viewer_of_an_opened_release_reuses_its_probe() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (status, first) = client.info(movie, &direct_profile()).await;
    assert_eq!(status, StatusCode::OK);
    let fetches = client.harness.releases.fetches.load(Ordering::SeqCst);
    assert!(fetches > 0);
    client.speaks(crabby_config::Language::De).await;
    let (status, second) = client.info(movie, &direct_profile()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(client.harness.releases.searched().len(), 2);
    assert_eq!(
        client.harness.releases.fetches.load(Ordering::SeqCst),
        fetches
    );
    assert_eq!(
        first["MediaSources"][0]["RunTimeTicks"],
        second["MediaSources"][0]["RunTimeTicks"]
    );
    assert_eq!(
        first["MediaSources"][0]["MediaStreams"][0],
        second["MediaSources"][0]["MediaStreams"][0]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn playback_info_searches_an_episode_with_its_numbers_and_air_date() {
    let client = Client::new().await;
    let episode = ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: 2,
    };
    let (status, value) = client.info(episode, &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let source = &value["MediaSources"][0];
    assert_eq!(source["Id"], json!(id(episode)));
    assert_eq!(source["SupportsDirectPlay"], json!(true));
    assert_eq!(source["SupportsTranscoding"], json!(true));
    assert_eq!(source["DefaultAudioStreamIndex"], json!(1));
    assert_eq!(source["MediaStreams"][2]["DeliveryMethod"], json!("Embed"));
    assert!(source.get("TranscodingUrl").is_none());
    let searched = client.harness.releases.searched();
    let (query, title) = &searched[0];
    let wanted = Wanted::Episode {
        season: 1,
        episode: 2,
        absolute: None,
    };
    assert_eq!(query.wanted, wanted);
    assert_eq!(query.year, None);
    assert_eq!(title.wanted, wanted);
    assert_eq!(title.runtime_minutes, EPISODE_MINUTES);
    assert_eq!(
        title.air_date,
        Some(crabby_parse::Date {
            year: 2020,
            month: 1,
            day: 8,
        })
    );
    assert!(!title.anime);
    assert_eq!(title.anilist, None);
}

#[test]
fn each_cour_and_anime_movie_has_its_anilist_entry() {
    const SHOW: u32 = 100;
    const ABSOLUTE_SHOW: u32 = 300;
    const MOVIE: u32 = 200;
    let mapping = Mapping::parse(
        json!([
            {"type": "TV", "anilist_id": 10, "themoviedb_id": {"tv": SHOW}, "season": {"tmdb": 1}},
            {"type": "TV", "anilist_id": 11, "themoviedb_id": {"tv": SHOW}, "season": {"tmdb": 1},
             "episode_offset": {"tmdb": 12}},
            {"type": "Movie", "anilist_id": 12, "themoviedb_id": {"movie": [MOVIE]}},
            {"type": "TV", "anilist_id": 13, "themoviedb_id": {"tv": ABSOLUTE_SHOW}},
        ])
        .to_string()
        .as_bytes(),
    )
    .expect("a mapping");
    let episode = |show, season, episode| {
        anilist(
            &mapping,
            ItemKey::Episode {
                show,
                season,
                episode,
            },
        )
    };
    assert_eq!(
        episode(SHOW, 1, 12),
        Some(AniList {
            id: 10,
            episode: Some(12)
        })
    );
    assert_eq!(
        episode(SHOW, 1, 13),
        Some(AniList {
            id: 11,
            episode: Some(1)
        })
    );
    assert_eq!(
        episode(ABSOLUTE_SHOW, 2, 5),
        Some(AniList {
            id: 13,
            episode: None
        })
    );
    assert_eq!(
        anilist(&mapping, ItemKey::Movie(MOVIE)),
        Some(AniList {
            id: 12,
            episode: None
        })
    );
    assert_eq!(episode(SHOW, 2, 1), None);
    assert_eq!(anilist(&mapping, ItemKey::Show(SHOW)), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn playback_info_refuses_missing_hidden_and_unplayable_items() {
    let client = Client::new().await;
    let (status, value) = client.info(ItemKey::Movie(BRAVE), &direct_profile()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ErrorCode"], json!("NoCompatibleStream"));
    assert_eq!(value["MediaSources"], json!([]));

    let anime = ItemKey::Episode {
        show: ANIME_SHOW,
        season: 1,
        episode: 1,
    };
    let (status, _) = client.info(anime, &json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = client.info(ItemKey::Show(COASTLINE), &json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = client
        .info(ItemKey::Movie(MISSING_MOVIE), &direct_profile())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let missing = ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: MISSING_EPISODE,
    };
    let (status, _) = client.info(missing, &direct_profile()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, value) = client
        .info(ItemKey::Movie(ARRIVAL), &json!({"EnableDirectPlay": false}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["ErrorCode"], json!("NoCompatibleStream"));

    let response = client
        .harness
        .send(signed(
            "POST",
            &format!("/Items/{}/PlaybackInfo", id(ItemKey::Movie(ARRIVAL))),
            "MediaBrowser Client=\"Jellyfin Web\", DeviceId=\"web-1\"",
            Body::empty(),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = client
        .harness
        .send(signed(
            "POST",
            &format!("/Items/{}/PlaybackInfo", id(ItemKey::Movie(ARRIVAL))),
            &client.header,
            Body::from("{not json"),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        client
            .harness
            .releases
            .searched()
            .iter()
            .all(|(query, _)| query.title == EMPTY_MOVIE)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_play_serves_the_file_and_byte_ranges() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, _) = client.session(movie, &direct_profile()).await;
    let item = id(movie);
    let path = format!(
        "/Videos/{item}/stream.mkv?Static=true&MediaSourceId={item}&PlaySessionId={session}"
    );
    let whole = client.fetch("GET", &path, None).await;
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(header_text(&whole, header::ACCEPT_RANGES), "bytes");
    assert_eq!(
        header_text(&whole, header::CONTENT_TYPE),
        "video/x-matroska"
    );
    assert_eq!(
        header_text(&whole, header::CONTENT_LENGTH),
        CLIP.len().to_string()
    );
    assert_eq!(data(whole).await, CLIP);

    let part = client
        .fetch(
            "GET",
            &path,
            Some(&format!("bytes={RANGE_START}-{RANGE_END}")),
        )
        .await;
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header_text(&part, header::CONTENT_RANGE),
        format!("bytes {RANGE_START}-{RANGE_END}/{}", CLIP.len())
    );
    assert_eq!(data(part).await, &CLIP[RANGE_START..=RANGE_END]);

    let suffix = client
        .fetch("GET", &path, Some(&format!("bytes=-{SUFFIX_LENGTH}")))
        .await;
    assert_eq!(suffix.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(data(suffix).await, &CLIP[CLIP.len() - SUFFIX_LENGTH..]);

    let reversed = client
        .fetch(
            "GET",
            &path,
            Some(&format!("bytes={RANGE_END}-{RANGE_START}")),
        )
        .await;
    assert_eq!(reversed.status(), StatusCode::OK);

    let beyond = client
        .fetch("GET", &path, Some(&format!("bytes={}-", CLIP.len())))
        .await;
    assert_eq!(beyond.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        header_text(&beyond, header::CONTENT_RANGE),
        format!("bytes */{}", CLIP.len())
    );

    let head = client.fetch("HEAD", &path, None).await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        header_text(&head, header::CONTENT_LENGTH),
        CLIP.len().to_string()
    );
    assert!(data(head).await.is_empty());

    let plain = client
        .fetch("GET", &format!("/Videos/{item}/stream?static=true"), None)
        .await;
    assert_eq!(plain.status(), StatusCode::OK);
    assert_eq!(data(plain).await, CLIP);

    let keyed = client
        .harness
        .send(
            Request::get(format!(
                "/Videos/{item}/stream?DeviceId=web-1&api_key={}",
                client.token
            ))
            .body(Body::empty())
            .expect("a request"),
        )
        .await;
    assert_eq!(keyed.status(), StatusCode::OK);
    let other_device = client
        .harness
        .send(
            Request::get(format!(
                "/Videos/{item}/stream?DeviceId=web-2&api_key={}",
                client.token
            ))
            .body(Body::empty())
            .expect("a request"),
        )
        .await;
    assert_eq!(other_device.status(), StatusCode::UNAUTHORIZED);
    let anonymous = client
        .harness
        .send(
            Request::get(format!("/Videos/{item}/stream"))
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let hidden = ItemKey::Episode {
        show: ANIME_SHOW,
        season: 1,
        episode: 1,
    };
    let response = client
        .fetch("GET", &format!("/Videos/{}/stream", id(hidden)), None)
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

fn lines(text: &str) -> Vec<&str> {
    text.lines().filter(|line| !line.starts_with('#')).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn hls_serves_playlists_and_transport_segments_and_restarts_on_a_seek() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &segment_profile("ts")).await;
    let url = source["TranscodingUrl"]
        .as_str()
        .expect("a transcoding URL");
    let master = client.fetch("GET", url, None).await;
    assert_eq!(master.status(), StatusCode::OK);
    assert_eq!(
        header_text(&master, header::CONTENT_TYPE),
        "application/vnd.apple.mpegurl"
    );
    let master = text(master).await;
    assert!(master.contains("#EXT-X-STREAM-INF:BANDWIDTH="));
    let main = lines(&master)[0].to_owned();
    assert!(main.starts_with("main.m3u8?"));
    assert!(main.contains(&format!("PlaySessionId={session}")));

    let base = format!("/videos/{}/", id(movie));
    let playlist = text(client.fetch("GET", &format!("{base}{main}"), None).await).await;
    assert!(playlist.contains("#EXT-X-ENDLIST"));
    let segments = lines(&playlist);
    assert_eq!(segments.len(), CLIP_SEGMENTS);
    assert!(segments[0].starts_with("hls1/main/0.ts?"));

    for index in [0, 1, 4, 2] {
        let response = client
            .fetch("GET", &format!("{base}{}", segments[index]), None)
            .await;
        assert_eq!(response.status(), StatusCode::OK, "segment {index}");
        assert_eq!(header_text(&response, header::CONTENT_TYPE), "video/mp2t");
        let body = data(response).await;
        assert_eq!(body.first(), Some(&TRANSPORT_SYNC), "segment {index}");
    }
    let query = segments[0]
        .split_once('?')
        .map(|(_, query)| query)
        .unwrap_or_default();
    for missing in [
        format!("{base}hls1/main/{CLIP_SEGMENTS}.ts?{query}"),
        format!("{base}hls1/main/0.mp4?{query}"),
        format!("{base}hls1/main/-1.mp4?{query}"),
        format!("{base}hls1/main/0.ts?PlaySessionId=0123"),
    ] {
        let response = client.fetch("GET", &missing, None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{missing}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_media_url_works_with_only_the_token() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (session, source) = client.session(movie, &segment_profile("ts")).await;
    let attachment = source["MediaAttachments"][0]["DeliveryUrl"]
        .as_str()
        .and_then(|url| url.split_once('?'))
        .map(|(path, _)| path.to_owned())
        .expect("an attachment URL");
    let base = format!("/Videos/{item}");
    let query = format!("PlaySessionId={session}");
    let status = async |uri: String| {
        client
            .harness
            .send(Request::get(uri).body(Body::empty()).expect("a request"))
            .await
            .status()
    };
    let token = format!("ApiKey={}", client.token);
    let stranger = "0123456789abcdef0123456789abcdef";
    for path in [
        format!("{base}/stream.mkv"),
        format!("{base}/master.m3u8"),
        format!("{base}/main.m3u8"),
        format!("{base}/hls1/main/0.ts"),
        format!("{base}/{item}/Subtitles/{SUBTITLE_INDEX}/0/Stream.vtt"),
        attachment,
    ] {
        let uri = format!("{path}?{query}&{token}");
        assert_eq!(status(uri.clone()).await, StatusCode::OK, "{path}");
        for (extra, expected) in [
            ("DeviceId=web-1".to_owned(), StatusCode::OK),
            ("DeviceId=web-2".to_owned(), StatusCode::UNAUTHORIZED),
            (format!("UserId={stranger}"), StatusCode::FORBIDDEN),
        ] {
            let found = status(format!("{uri}&{extra}")).await;
            assert_eq!(found, expected, "{path} with {extra}");
        }
        for token in ["", "&ApiKey=", "&ApiKey=0123"] {
            let found = status(format!("{path}?{query}{token}")).await;
            assert_eq!(found, StatusCode::UNAUTHORIZED, "{path} with {token}");
        }
        for (device, expected) in [
            ("web-1", StatusCode::OK),
            ("web-2", StatusCode::UNAUTHORIZED),
        ] {
            let request = Request::get(uri.clone())
                .header(header::AUTHORIZATION, web_header(&client.token, device))
                .body(Body::empty())
                .expect("a request");
            let found = client.harness.send(request).await.status();
            assert_eq!(found, expected, "{path} with the header of {device}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_other_route_refuses_a_token_without_a_device() {
    let client = Client::new().await;
    let item = id(ItemKey::Movie(ARRIVAL));
    let read = [
        "/DisplayPreferences/usersettings",
        "/Genres",
        "/Genres/Drama",
        "/Items",
        "/Items/ITEM",
        "/Items/ITEM/Images",
        "/Items/ITEM/PlaybackInfo",
        "/Items/ITEM/Similar",
        "/Items/Latest",
        "/MediaSegments/ITEM",
        "/Movies/Recommendations",
        "/Persons",
        "/Persons/ITEM",
        "/Playback/BitrateTest",
        "/Search/Hints",
        "/Shows/ITEM/Episodes",
        "/Shows/ITEM/Seasons",
        "/Shows/NextUp",
        "/System/Info",
        "/UserItems/ITEM/UserData",
        "/UserItems/Resume",
        "/Users/ITEM",
        "/Users/Me",
        "/UserViews",
    ]
    .map(|path| (Method::GET, path));
    let sent = [
        "/DisplayPreferences/usersettings",
        "/Items/ITEM/PlaybackInfo",
        "/QuickConnect/Authorize",
        "/Sessions/Playing",
        "/Sessions/Playing/Ping",
        "/Sessions/Playing/Progress",
        "/Sessions/Playing/Stopped",
        "/UserFavoriteItems/ITEM",
        "/UserItems/ITEM/UserData",
        "/UserPlayedItems/ITEM",
    ]
    .map(|path| (Method::POST, path));
    let removed = [
        "/UserFavoriteItems/ITEM",
        "/UserPlayedItems/ITEM",
        "/Videos/ActiveEncodings",
    ]
    .map(|path| (Method::DELETE, path));
    for (method, path) in read.into_iter().chain(sent).chain(removed) {
        let uri = format!("{}?ApiKey={}", path.replace("ITEM", &item), client.token);
        let request = Request::builder()
            .method(method.clone())
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .expect("a request");
        let found = client.harness.send(request).await.status();
        assert_eq!(found, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_burned_in_transcode_uses_the_codec_of_the_usable_encoder() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let profile = json!({
        "SubtitleStreamIndex": SUBTITLE_INDEX,
        "DeviceProfile": {
            "DirectPlayProfiles": [{"Container": "mkv", "Type": "Video", "VideoCodec": "h264"}],
            "TranscodingProfiles": [{
                "Container": "ts", "Type": "Video", "VideoCodec": "hevc,h264", "AudioCodec": "aac",
                "Protocol": "hls", "Context": "Streaming", "SegmentLength": 1
            }],
            "SubtitleProfiles": [{"Format": "srt", "Method": "Encode"}],
        }
    });
    let (_, source) = client.session(movie, &profile).await;
    let url = source["TranscodingUrl"]
        .as_str()
        .expect("a transcoding URL");
    let (codec, tag) = match crabby_media::usable_encoder() {
        crabby_config::Encoder::Software => ("h264", "avc1."),
        crabby_config::Encoder::Qsv => ("hevc", "hvc1."),
    };
    assert!(url.contains(&format!("VideoCodec={codec}&")), "{url}");
    let master = text(client.fetch("GET", url, None).await).await;
    assert!(master.contains(&format!("CODECS=\"{tag}")), "{master}");
}

#[tokio::test(flavor = "multi_thread")]
async fn hls_in_fmp4_serves_the_init_segment() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &segment_profile("mp4")).await;
    assert_eq!(source["TranscodingContainer"], json!("mp4"));
    let url = source["TranscodingUrl"]
        .as_str()
        .expect("a transcoding URL");
    let query = url
        .split_once('?')
        .map(|(_, query)| query)
        .unwrap_or_default();
    let base = format!("/videos/{}/", id(movie));
    let playlist = text(
        client
            .fetch("GET", &format!("{base}main.m3u8?{query}"), None)
            .await,
    )
    .await;
    assert!(playlist.contains(&format!("#EXT-X-MAP:URI=\"hls1/main/-1.mp4?{query}\"")));
    let init = client
        .fetch("GET", &format!("{base}hls1/main/-1.mp4?{query}"), None)
        .await;
    assert_eq!(init.status(), StatusCode::OK);
    let init = data(init).await;
    assert_eq!(&init[BOX_TYPE], FILE_TYPE_BOX);
    let later = client
        .fetch(
            "GET",
            &format!("{base}hls1/main/{LATER_SEGMENT}.mp4?{query}"),
            None,
        )
        .await;
    assert_eq!(later.status(), StatusCode::OK);
    assert!(!data(later).await.is_empty());
    let again = client
        .fetch("GET", &format!("{base}hls1/main/-1.mp4?{query}"), None)
        .await;
    assert_eq!(data(again).await, init);
}

#[tokio::test(flavor = "multi_thread")]
async fn subtitles_and_attachments_come_from_the_file() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    let subtitle = source["MediaStreams"]
        .as_array()
        .expect("streams")
        .iter()
        .find(|stream| stream["Index"] == json!(SUBTITLE_INDEX))
        .expect("a subtitle stream")
        .clone();
    assert_eq!(subtitle["Type"], json!("Subtitle"));
    assert_eq!(subtitle["DeliveryMethod"], json!("External"));
    let url = subtitle["DeliveryUrl"].as_str().expect("a delivery URL");
    assert!(url.ends_with(&format!("api_key={}", client.token)));
    assert!(url.contains("PlaySessionId="));
    let events = client
        .harness
        .send(
            Request::get(url.replace(".vtt", ".js"))
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(events.status(), StatusCode::OK);
    assert!(header_text(&events, header::CONTENT_TYPE).starts_with("application/json"));
    let events = body_json(events).await;
    assert_eq!(events["TrackEvents"][0]["Text"], json!("First line"));
    assert_eq!(
        events["TrackEvents"][0]["StartPositionTicks"],
        json!(FIRST_CUE_TICKS)
    );
    assert_eq!(events["TrackEvents"][1]["Text"], json!("Second line"));
    let vtt = client
        .harness
        .send(Request::get(url).body(Body::empty()).expect("a request"))
        .await;
    assert_eq!(vtt.status(), StatusCode::OK);
    assert!(header_text(&vtt, header::CONTENT_TYPE).starts_with("text/vtt"));
    let vtt = text(vtt).await;
    assert!(vtt.starts_with("WEBVTT"));
    assert!(vtt.contains("First line"));
    assert!(vtt.contains("Second line"));

    let srt = text(
        client
            .fetch(
                "GET",
                &format!("/Videos/{item}/{item}/Subtitles/{SUBTITLE_INDEX}/Stream.srt"),
                None,
            )
            .await,
    )
    .await;
    assert!(srt.contains("00:00:01,000 --> 00:00:02,500"));
    let shifted = text(
        client
            .fetch(
                "GET",
                &format!(
                    "/Videos/{item}/{item}/Subtitles/{SUBTITLE_INDEX}/{}/Stream.srt",
                    SHIFT_SECONDS * TICKS_PER_SECOND
                ),
                None,
            )
            .await,
    )
    .await;
    assert!(!shifted.contains("First line"));
    assert!(shifted.contains("00:00:01,000 --> 00:00:02,000"));
    for missing in [
        format!("/Videos/{item}/{item}/Subtitles/{SUBTITLE_INDEX}/Stream.xyz"),
        format!("/Videos/{item}/{item}/Subtitles/{SUBTITLE_INDEX}/Stream.sup"),
        format!("/Videos/{item}/{item}/Subtitles/{SUBTITLE_INDEX}/Stream.pgssub"),
        format!("/Videos/{item}/{item}/Subtitles/1/Stream.vtt"),
        format!(
            "/Videos/{item}/{}/Subtitles/{SUBTITLE_INDEX}/Stream.vtt",
            id(ItemKey::Movie(BRAVE))
        ),
        format!("/Videos/{item}/{item}/Attachments/0"),
    ] {
        let response = client.fetch("GET", &missing, None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{missing}");
    }

    let attachment = client
        .fetch(
            "GET",
            &format!("/Videos/{item}/{item}/Attachments/{ATTACHMENT_INDEX}"),
            None,
        )
        .await;
    assert_eq!(attachment.status(), StatusCode::OK);
    assert_eq!(
        header_text(&attachment, header::CONTENT_TYPE),
        "application/octet-stream"
    );
    assert_eq!(
        header_text(&attachment, header::X_CONTENT_TYPE_OPTIONS),
        "nosniff"
    );
    assert_eq!(text(attachment).await, ATTACHMENT_TEXT);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_keeps_only_the_most_recently_used_sessions() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let user = client.harness.user.id;
    let (first, _) = client.session(movie, &transcode_profile()).await;
    let (second, _) = client.session(movie, &transcode_profile()).await;
    for _ in 0..USER_SESSIONS - 1 {
        assert!(
            client
                .harness
                .play
                .session(&first, user, web::now())
                .is_some()
        );
        client.session(movie, &transcode_profile()).await;
    }
    let play = &client.harness.play;
    assert!(play.session(&first, user, web::now()).is_some());
    assert!(play.session(&second, user, web::now()).is_none());
}

impl Client {
    async fn report(&self, path: &str, body: &Value) -> StatusCode {
        self.harness
            .send(signed(
                "POST",
                path,
                &self.header,
                Body::from(body.to_string()),
            ))
            .await
            .status()
    }

    fn watch_state(&self, key: ItemKey) -> Option<crabby_store::WatchState> {
        let app = self.harness.app();
        app.store()
            .watch_state(self.harness.user.id, &id(key))
            .expect("a watch state")
    }
}

async fn eventually(check: impl Fn() -> bool) -> bool {
    for _ in 0..POLL_ROUNDS {
        if check() {
            return true;
        }
        tokio::time::sleep(POLL_PAUSE).await;
    }
    check()
}

async fn settled(counter: &AtomicUsize) -> usize {
    let mut seen = counter.load(Ordering::SeqCst);
    for _ in 0..POLL_ROUNDS {
        tokio::time::sleep(POLL_PAUSE).await;
        let now = counter.load(Ordering::SeqCst);
        if now == seen {
            break;
        }
        seen = now;
    }
    seen
}

#[tokio::test(flavor = "multi_thread")]
async fn playback_reports_update_the_watch_state_and_end_the_session() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let user = client.harness.user.id;
    let (session, _) = client.session(movie, &transcode_profile()).await;
    let report = |position: i64| json!({"ItemId": item, "PlaySessionId": session, "PositionTicks": position});
    assert_eq!(
        client.report("/Sessions/Playing", &report(0)).await,
        StatusCode::NO_CONTENT
    );
    let middle = CLIP_SECONDS / 2 * TICKS_PER_SECOND;
    assert_eq!(
        client
            .report("/Sessions/Playing/Progress", &report(middle))
            .await,
        StatusCode::NO_CONTENT
    );
    let state = client.watch_state(movie).expect("a state");
    assert_eq!(state.position_ticks, middle);
    assert!(!state.played);
    let ping = client
        .fetch(
            "POST",
            &format!("/Sessions/Playing/Ping?playSessionId={session}"),
            None,
        )
        .await;
    assert_eq!(ping.status(), StatusCode::NO_CONTENT);
    let end = CLIP_SECONDS * TICKS_PER_SECOND;
    assert_eq!(
        client
            .report("/Sessions/Playing/Stopped", &report(end))
            .await,
        StatusCode::NO_CONTENT
    );
    let state = client.watch_state(movie).expect("a state");
    assert!(state.played);
    assert_eq!(state.position_ticks, 0);
    assert_eq!(state.play_count, 1);
    assert!(
        client
            .harness
            .play
            .session(&session, user, web::now())
            .is_none()
    );

    let (again, _) = client.session(movie, &transcode_profile()).await;
    let early = json!({"ItemId": item, "PlaySessionId": again, "PositionTicks": 1});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &early).await,
        StatusCode::NO_CONTENT
    );
    let state = client.watch_state(movie).expect("a state");
    assert!(state.played);
    assert_eq!(state.position_ticks, 0);
    assert_eq!(
        client
            .report("/Sessions/Playing/Progress", &json!({"PositionTicks": 1}))
            .await,
        StatusCode::BAD_REQUEST
    );
    let anime = ItemKey::Episode {
        show: ANIME_SHOW,
        season: 1,
        episode: 1,
    };
    let hidden = json!({"ItemId": id(anime), "PositionTicks": 1});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &hidden).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_probe_that_fails_for_a_passing_reason_does_not_mark_the_release() {
    let client = Client::new().await;
    client.harness.releases.busy.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert!(eventually(|| client.marked(movie, BROKEN_HASH)).await);
    tokio::time::sleep(POLL_PAUSE).await;
    assert!(!client.marked(movie, BUSY_HASH));
    let forgotten = client.harness.releases.forgotten();
    assert!(forgotten.contains(&BUSY.to_owned()), "{forgotten:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_release_does_not_hold_back_the_next_cached_one() {
    let client = Client::new().await;
    client
        .harness
        .releases
        .stalled
        .store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) =
        tokio::time::timeout(HEDGED_OPEN_LIMIT, client.session(movie, &direct_profile()))
            .await
            .expect("a hedged open");
    assert_eq!(source["Name"], json!(WORKING));
    assert!(!client.marked(movie, STALLED_HASH));
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_loses_a_hedge_stops_and_is_tried_last() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.slow_link.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    let candidates: Vec<&str> = play
        .opened
        .candidates
        .iter()
        .map(|candidate| candidate.release.title.as_str())
        .collect();
    assert_eq!(candidates, [SPARE, SLOW_LINK]);
    assert!(play.opened.is_claimed());
    tokio::time::sleep(SLOW_LINK_DELAY + POLL_PAUSE).await;
    assert_eq!(releases.links_finished.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn releases_refused_by_an_indexer_limit_do_not_use_the_attempts() {
    let client = Client::new().await;
    client
        .harness
        .releases
        .limited
        .store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    tokio::time::sleep(POLL_PAUSE).await;
    for hash in LIMITED_HASHES {
        assert!(!client.marked(movie, hash));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transcode_session_keeps_its_download() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &transcode_profile()).await;
    let releases = &client.harness.releases;
    assert!(!releases.take_kept().is_empty());
    client.age_leases(&session);
    client.ping(&session).await;
    assert_eq!(
        releases.take_kept(),
        [source["Name"].as_str().expect("a name")]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_takes_a_fast_release_and_adds_the_better_one_in_the_background() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let (_, source) = client
        .session(ItemKey::Movie(ARRIVAL), &direct_profile())
        .await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(
        *releases.touched.lock().expect("the touched releases"),
        [BETTER]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preload_takes_a_fast_release_and_the_playback_adds_the_better_one() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
    let taste = Viewer::new(client.harness.user.clone()).taste();
    assert!(eventually(|| client.harness.play.known(movie, taste).is_some()).await);
    assert_eq!(
        releases.opened(),
        expected(&[(BROKEN, Patience::Brief), (WORKING, Patience::Brief)])
    );
    assert!(releases.touched().is_empty());
    let store = &client.harness.store;
    assert!(crate::picked::load(store, movie, taste).is_none());
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(releases.opened().len(), 2);
    assert_eq!(releases.touched(), [BETTER]);
    assert!(chosen(&client, movie).is_none());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    let (_, again) = client.session(movie, &direct_profile()).await;
    assert_eq!(again["Name"], json!(WORKING));
    assert_eq!(releases.touched(), [BETTER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_without_the_preloaded_release_adds_the_better_one() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
    let taste = Viewer::new(client.harness.user.clone()).taste();
    assert!(eventually(|| client.harness.play.known(movie, taste).is_some()).await);
    assert!(releases.touched().is_empty());
    let restarted = Playback::new(Arc::clone(releases), Arc::clone(&client.harness.store));
    let opened = restarted
        .open(&client.harness.meta, movie, taste, crate::web::now())
        .await
        .expect("an open")
        .0;
    assert_eq!(opened.release.title, WORKING);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(releases.touched(), [BETTER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preload_does_not_open_a_release_with_a_failure_mark() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client
        .harness
        .app()
        .store()
        .mark_failure(
            &mark(movie, WORKING_HASH),
            "a test",
            web::now() + MARK_SECONDS,
        )
        .await
        .expect("a failure mark");
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
    assert!(eventually(|| releases.opened().len() == 1).await);
    tokio::time::sleep(POLL_PAUSE).await;
    assert_eq!(releases.opened(), expected(&[(BROKEN, Patience::Brief)]));
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(BETTER));
}

async fn preload(client: &Client, movie: ItemKey) {
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preload_stops_at_a_release_that_is_not_cached() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.preparing.store(1, Ordering::SeqCst);
    releases.behind.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    preload(&client, movie).await;
    assert!(eventually(|| releases.opened().len() == 1).await);
    tokio::time::sleep(POLL_PAUSE).await;
    assert_eq!(releases.opened(), expected(&[(BROKEN, Patience::Brief)]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preload_with_the_known_releases_opens_the_one_a_playback_starts_with() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.stalled.store(true, Ordering::SeqCst);
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) =
        tokio::time::timeout(HEDGED_OPEN_LIMIT, client.session(movie, &direct_profile()))
            .await
            .expect("an open beside the stalled release");
    assert_eq!(source["Name"], json!(WORKING));
    let candidates = candidates_of(&client, &session);
    let titles: Vec<&str> = candidates
        .iter()
        .map(|found| found.title.as_str())
        .collect();
    assert_eq!(titles, [BETTER, STALLED]);
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    client.harness.play.fail(&play.opened, "a test");
    releases.stalled.store(false, Ordering::SeqCst);
    let asked = releases.opened().len();
    preload(&client, movie).await;
    assert!(eventually(|| releases.opened().len() > asked).await);
    assert_eq!(
        releases.opened()[asked..],
        expected(&[(STALLED, Patience::Brief)])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_adds_the_better_release_when_the_preloaded_link_expired() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    preload(&client, movie).await;
    let taste = Viewer::new(client.harness.user.clone()).taste();
    let play = &client.harness.play;
    assert!(eventually(|| play.known(movie, taste).is_some()).await);
    let preloaded = play.known(movie, taste).expect("the preloaded release");
    play.note(
        &preloaded,
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    let opened = play
        .open(&client.harness.meta, movie, taste, web::now())
        .await
        .expect("an open")
        .0;
    assert_eq!(opened.release.title, WORKING);
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(releases.touched(), [BETTER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_opened_after_a_wait_is_asked_first_when_its_link_expires() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.preparing.store(1, Ordering::SeqCst);
    releases.unasked.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client
        .harness
        .app()
        .store()
        .mark_failure(
            &mark(movie, WORKING_HASH),
            "a test",
            web::now() + SHORT_MARK_SECONDS,
        )
        .await
        .expect("a failure mark");
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(PREPARING));
    assert!(eventually(|| !client.marked(movie, WORKING_HASH)).await);
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    client.harness.play.note(
        &play.opened,
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    let asked = releases.opened().len();
    let _ = client.session(movie, &direct_profile()).await;
    assert_eq!(
        releases.opened()[asked],
        (PREPARING.to_owned(), Patience::Brief)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preload_does_not_ask_a_release_that_is_not_cached() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.preparing.store(1, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
    assert!(eventually(|| releases.searched().len() == 1).await);
    tokio::time::sleep(POLL_PAUSE).await;
    assert!(releases.opened().is_empty());
    assert!(releases.touched().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_does_not_prefer_a_fast_release_with_a_negative_score() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.negative.store(true, Ordering::SeqCst);
    let (_, source) = client
        .session(ItemKey::Movie(ARRIVAL), &direct_profile())
        .await;
    assert_eq!(source["Name"], json!(BETTER));
    assert!(
        releases
            .touched
            .lock()
            .expect("the touched releases")
            .is_empty()
    );
}

fn expected(opens: &[(&str, Patience)]) -> Vec<(String, Patience)> {
    opens
        .iter()
        .map(|(title, patience)| ((*title).to_owned(), *patience))
        .collect()
}

fn candidates_of(client: &Client, session: &str) -> Vec<Found> {
    client
        .harness
        .play
        .session(session, client.harness.user.id, web::now())
        .expect("the session")
        .opened
        .candidates
        .iter()
        .map(|candidate| candidate.release.clone())
        .collect()
}

#[test]
fn a_release_that_torbox_prepares_is_refused_without_a_mark() {
    for error in [
        crabby_sources::Error::Repairing,
        crabby_sources::Error::Preparing,
    ] {
        let refusal = refused(&error);
        assert!(refusal.preparing, "{error}");
        assert!(refusal.tried, "{error}");
        assert!(!refusal.dead, "{error}");
    }
    let late = refused(&crabby_sources::Error::Timeout);
    assert!(!late.preparing && late.tried && !late.dead);
    let failed = refused(&crabby_sources::Error::Failed);
    assert!(!failed.preparing && failed.tried && failed.dead);
    let limited = refused(&crabby_sources::Error::Quota);
    assert!(!limited.preparing && !limited.tried && !limited.dead);
}

#[tokio::test(flavor = "multi_thread")]
async fn releases_that_torbox_prepares_do_not_use_the_attempts() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases
        .preparing
        .store(PREPARING_HASHES.len(), Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(
        releases.opened(),
        expected(&[
            (PREPARING, Patience::Brief),
            (PREPARING, Patience::Brief),
            (PREPARING, Patience::Brief),
            (BROKEN, Patience::Brief),
            (WORKING, Patience::Brief),
        ])
    );
    let candidates = candidates_of(&client, &session);
    let (left, held) = candidates.split_at(1);
    assert!(candidates.iter().all(|found| found.title == PREPARING));
    assert!(left.iter().all(|found| found.immediate && !found.preparing));
    assert_eq!(held.len(), ASKED_PREPARING);
    assert!(held.iter().all(|found| !found.immediate && found.preparing));
    tokio::time::sleep(POLL_PAUSE).await;
    for hash in PREPARING_HASHES {
        assert!(!client.marked(movie, hash));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_waits_for_a_prepared_release_before_it_takes_a_marked_one() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.preparing.store(1, Ordering::SeqCst);
    releases.slow_prepare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client
        .harness
        .app()
        .store()
        .mark_failure(
            &mark(movie, WORKING_HASH),
            "a test",
            web::now() + MARK_SECONDS,
        )
        .await
        .expect("a failure mark");
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(PREPARING));
    assert_eq!(
        releases.opened(),
        expected(&[
            (PREPARING, Patience::Brief),
            (BROKEN, Patience::Brief),
            (PREPARING, Patience::Long),
        ])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_was_not_asked_is_asked_before_the_open_waits_for_it() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.preparing.store(1, Ordering::SeqCst);
    releases.unasked.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client
        .harness
        .app()
        .store()
        .mark_failure(
            &mark(movie, WORKING_HASH),
            "a test",
            web::now() + MARK_SECONDS,
        )
        .await
        .expect("a failure mark");
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(PREPARING));
    assert_eq!(
        releases.opened(),
        expected(&[
            (BROKEN, Patience::Brief),
            (PREPARING, Patience::Brief),
            (PREPARING, Patience::Long),
        ])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_release_gets_a_head_start_and_then_the_next_one_opens_too() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.preparing.store(1, Ordering::SeqCst);
    releases.stuck.store(true, Ordering::SeqCst);
    releases.uncached.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let started = std::time::Instant::now();
    let (session, source) =
        tokio::time::timeout(HEDGED_OPEN_LIMIT, client.session(movie, &direct_profile()))
            .await
            .expect("an open beside the slow release");
    assert!(started.elapsed() >= super::HEAD_START);
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(
        releases.opened(),
        expected(&[
            (PREPARING, Patience::Brief),
            (BROKEN, Patience::Brief),
            (PREPARING, Patience::Long),
            (WORKING, Patience::Brief),
        ])
    );
    let candidates = candidates_of(&client, &session);
    let titles: Vec<&str> = candidates
        .iter()
        .map(|found| found.title.as_str())
        .collect();
    assert_eq!(titles, [PREPARING]);
    assert!(chosen(&client, movie).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_with_a_negative_score_does_not_replace_a_prepared_one() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.preparing.store(1, Ordering::SeqCst);
    releases.slow_prepare.store(true, Ordering::SeqCst);
    releases.negative.store(true, Ordering::SeqCst);
    let (_, source) = client
        .session(ItemKey::Movie(ARRIVAL), &direct_profile())
        .await;
    assert_eq!(source["Name"], json!(PREPARING));
    assert_eq!(
        releases.opened(),
        expected(&[(PREPARING, Patience::Brief), (PREPARING, Patience::Long)])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_open_with_the_known_releases_asks_the_waiting_ones_in_turn() {
    let client = flaky_client().await;
    let releases = &client.harness.releases;
    releases.preparing.store(1, Ordering::SeqCst);
    releases.uncached.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(FLAKY));
    let candidates = candidates_of(&client, &session);
    let titles: Vec<&str> = candidates
        .iter()
        .map(|found| found.title.as_str())
        .collect();
    assert_eq!(titles, [BROKEN, PREPARING, WORKING]);
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    assert!(play.opened.release.immediate && !play.opened.release.preparing);
    client.harness.play.fail(&play.opened, "a test");
    let (_, again) = client.session(movie, &direct_profile()).await;
    assert_eq!(again["Name"], json!(PREPARING));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(
        releases.opened(),
        expected(&[
            (PREPARING, Patience::Brief),
            (FLAKY, Patience::Brief),
            (BROKEN, Patience::Brief),
            (PREPARING, Patience::Brief),
            (PREPARING, Patience::Long),
        ])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_that_waits_asks_no_more_releases_than_the_attempts_allow() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases
        .preparing
        .store(PREPARING_HASHES.len(), Ordering::SeqCst);
    releases.unasked.store(true, Ordering::SeqCst);
    releases.slow_prepare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client
        .harness
        .app()
        .store()
        .mark_failure(
            &mark(movie, WORKING_HASH),
            "a test",
            web::now() + MARK_SECONDS,
        )
        .await
        .expect("a failure mark");
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(PREPARING));
    assert_eq!(
        releases.opened(),
        expected(&[
            (BROKEN, Patience::Brief),
            (PREPARING, Patience::Brief),
            (PREPARING, Patience::Long),
            (PREPARING, Patience::Brief),
            (PREPARING, Patience::Long),
        ])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preload_opens_only_cached_releases() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.uncached.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
    assert!(eventually(|| releases.opens.load(Ordering::SeqCst) == 1).await);
    tokio::time::sleep(POLL_PAUSE).await;
    assert_eq!(releases.opens.load(Ordering::SeqCst), 1);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_after_a_failed_preload_opens_the_release_itself() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.uncached.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
    assert!(eventually(|| releases.searched().len() == 1).await);
    tokio::time::sleep(POLL_PAUSE).await;
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_does_not_wait_for_a_running_preload() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.slow.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
    assert!(eventually(|| releases.searches_started.load(Ordering::SeqCst) == 1).await);
    releases.slow.store(false, Ordering::SeqCst);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searches_started.load(Ordering::SeqCst), 2);
    tokio::time::sleep(SLOW_SEARCH * 2).await;
    assert_eq!(releases.searched().len(), 1, "the preload was not stopped");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_with_a_resume_point_stores_the_title_on_disk() {
    let client = Client::new().await;
    let root = client.harness.directory.join(MEDIA_FOLDER);
    let disk = Arc::new(MediaCache::open(root, DISK_BUDGET).expect("a cache"));
    *client.harness.releases.disk.lock().expect("the disk cache") = Some(Arc::clone(&disk));
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, _) = client.session(movie, &direct_profile()).await;
    let middle = CLIP_SECONDS / 2 * TICKS_PER_SECOND;
    let stopped = json!({"ItemId": id(movie), "PlaySessionId": session, "PositionTicks": middle});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &stopped).await,
        StatusCode::NO_CONTENT
    );
    let name = MediaCache::name(&found(WORKING, WORKING_HASH), Wanted::Movie);
    let size = CLIP.len() as u64;
    assert!(eventually(|| disk.covered(&name, 0, size)).await);
}

fn chosen(client: &Client, movie: ItemKey) -> Option<String> {
    let taste = Viewer::new(client.harness.user.clone()).taste();
    crate::picked::fresh(&client.harness.store, movie, taste, web::now()).map(|found| found.title)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_is_not_saved_as_the_chosen_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert!(chosen(&client, movie).is_none());
    releases.better.store(false, Ordering::SeqCst);
    let restarted = Playback::new(Arc::clone(releases), Arc::clone(&client.harness.store));
    assert_eq!(started(&restarted, &client, movie).await, WORKING);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_is_saved_when_the_waiting_one_has_a_negative_score() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.low_better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_is_saved_when_the_waiting_one_has_a_failure_mark() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client
        .harness
        .app()
        .store()
        .mark_failure(
            &mark(movie, BETTER_HASH),
            "a test",
            web::now() + MARK_SECONDS,
        )
        .await
        .expect("a failure mark");
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_stays_one_when_its_link_expires() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    client.harness.play.note(
        &play.opened,
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    let asked = releases.opened().len();
    let (_, again) = client.session(movie, &direct_profile()).await;
    assert_eq!(again["Name"], json!(WORKING));
    assert_eq!(
        releases.opened()[asked..],
        expected(&[(WORKING, Patience::Brief)])
    );
    assert_eq!(releases.searched().len(), 1);
    assert!(chosen(&client, movie).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_release_after_a_failed_one_is_a_fallback_while_a_better_one_waits() {
    let client = flaky_client().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(FLAKY));
    assert_eq!(chosen(&client, movie).as_deref(), Some(FLAKY));
    assert!(releases.touched().is_empty());
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    client.harness.play.fail(&play.opened, "a test");
    let (_, again) = client.session(movie, &direct_profile()).await;
    assert_eq!(again["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert!(chosen(&client, movie).is_none());
}

impl Client {
    fn taste(&self) -> Taste {
        Viewer::new(self.harness.user.clone()).taste()
    }

    fn open_release(&self, movie: ItemKey) -> Arc<crate::play::Opened<Clip>> {
        self.harness
            .play
            .known(movie, self.taste())
            .expect("an open release")
    }

    fn end(&self, session: &str) {
        assert!(self.harness.play.end(session, self.harness.user.id));
    }

    async fn preloaded(&self, movie: ItemKey) -> Arc<crate::play::Opened<Clip>> {
        self.harness
            .play
            .preload(&self.harness.meta, movie, self.taste(), Keep::Memory(None))
            .expect("a preload")
            .await
            .expect("a release")
    }

    async fn keeps_open(&self, movie: ItemKey, title: &str) -> bool {
        let open = || {
            self.harness
                .play
                .known(movie, self.taste())
                .is_some_and(|opened| opened.release.title == title)
        };
        eventually(open).await
    }

    async fn fallback(&self, movie: ItemKey) -> String {
        self.harness.releases.better.store(true, Ordering::SeqCst);
        let (session, source) = self.session(movie, &direct_profile()).await;
        assert_eq!(source["Name"], json!(WORKING));
        assert!(self.open_release(movie).is_fallback());
        assert!(eventually(|| self.marked(movie, BROKEN_HASH)).await);
        session
    }

    fn expire(&self, session: &str) {
        let play = self
            .harness
            .play
            .session(session, self.harness.user.id, web::now())
            .expect("the session");
        self.harness.play.note(
            &play.opened,
            &crabby_pipeline::Error::Expired("a test".to_owned()),
        );
    }

    fn waits_with(&self, movie: ItemKey) -> Option<String> {
        crate::picked::load(&self.harness.store, movie, self.taste())
            .filter(|_| chosen(self, movie).is_none())
            .map(|pick| pick.found.title)
    }

    fn waits(&self, movie: ItemKey) -> bool {
        crate::picked::waits(&self.harness.store, movie, self.taste(), web::now())
    }

    fn wait_since_yesterday(&self, movie: ItemKey) {
        let store = &self.harness.store;
        crate::picked::forget(store, movie, self.taste());
        let waits = crate::picked::save(
            store,
            movie,
            self.taste(),
            &found(WORKING, WORKING_HASH),
            web::now() - DAY_SECONDS,
            Standing::Fallback(None),
        );
        assert!(waits);
    }

    async fn rested_fallback(&self, movie: ItemKey) {
        let session = self.fallback(movie).await;
        self.end(&session);
        self.open_release(movie).rest();
    }

    async fn plays(&self, movie: ItemKey) -> Value {
        self.session(movie, &direct_profile()).await.1["Name"].clone()
    }

    async fn plays_and_rests(&self, movie: ItemKey) -> Value {
        let (session, source) = self.session(movie, &direct_profile()).await;
        self.end(&session);
        let title = source["Name"].clone();
        assert!(
            self.keeps_open(movie, title.as_str().unwrap_or_default())
                .await
        );
        self.open_release(movie).rest();
        title
    }
}

fn asked(releases: &Clips, title: &str) -> usize {
    releases
        .opened()
        .iter()
        .filter(|(asked, _)| asked == title)
        .count()
}

async fn give_mark(client: &Client, movie: ItemKey, hash: &str) {
    client
        .harness
        .app()
        .store()
        .mark_failure(&mark(movie, hash), "a test", web::now() + MARK_SECONDS)
        .await
        .expect("a failure mark");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_is_a_fallback_when_the_better_one_did_not_get_ready_in_the_open() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.busy_better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    give_mark(&client, movie, WORKING_HASH).await;
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(asked(releases, BETTER), 1);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    client.end(&session);
    client.open_release(movie).rest();
    releases.busy_better.store(false, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_awaited_release_ends_the_wait_when_it_did_not_get_ready_in_the_open() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.busy_better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    give_mark(&client, movie, WORKING_HASH).await;
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(asked(releases, BETTER), 1);
    assert!(client.open_release(movie).is_fallback());
    client.end(&session);
    client.open_release(movie).rest();
    releases.busy_better.store(false, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert!(client.keeps_open(movie, BETTER).await);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_known_release_is_a_fallback_when_a_better_one_did_not_get_ready_in_the_open() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    releases.preparing.store(1, Ordering::SeqCst);
    releases.after_working.store(true, Ordering::SeqCst);
    releases.late.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert!(!client.open_release(movie).is_fallback());
    give_mark(&client, movie, SPARE_HASH).await;
    client
        .harness
        .play
        .fail(&client.open_release(movie), "a test");
    assert_eq!(client.plays(movie).await, json!(SPARE));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(asked(releases, PREPARING), 2);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    assert_eq!(client.waits_with(movie).as_deref(), Some(SPARE));
}

async fn opens_after_two_releases_that_did_not_get_ready(low_score_first: bool) -> Client {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.low_better.store(true, Ordering::SeqCst);
    releases.busy_better.store(true, Ordering::SeqCst);
    releases.preparing.store(1, Ordering::SeqCst);
    releases.behind.store(low_score_first, Ordering::SeqCst);
    releases.late.store(true, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    releases.uncached.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    give_mark(&client, movie, MIDDLE_HASH).await;
    give_mark(&client, movie, BROKEN_HASH).await;
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(MIDDLE));
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(asked(releases, PREPARING), 2);
    assert_eq!(asked(releases, BROKEN), 0);
    assert_eq!(asked(releases, WORKING), 0);
    client
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_waits_for_the_second_release_that_did_not_get_ready_when_it_is_the_better_one() {
    let client = opens_after_two_releases_that_did_not_get_ready(true).await;
    assert!(client.open_release(ItemKey::Movie(ARRIVAL)).is_fallback());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_waits_for_the_first_release_that_did_not_get_ready_when_it_is_the_better_one() {
    let client = opens_after_two_releases_that_did_not_get_ready(false).await;
    assert!(client.open_release(ItemKey::Movie(ARRIVAL)).is_fallback());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_is_the_choice_when_a_better_one_that_can_start_fails_for_now() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.busy_better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(asked(releases, BETTER), 1);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_is_the_choice_when_a_better_one_with_a_failure_mark_did_not_get_ready() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.busy_better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    give_mark(&client, movie, WORKING_HASH).await;
    give_mark(&client, movie, BETTER_HASH).await;
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(asked(releases, BETTER), 1);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_does_not_end_the_wait_when_a_source_of_its_search_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.better.store(false, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert_eq!(releases.searched().len(), 2);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    releases.partial.store(false, Ordering::SeqCst);
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 3);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_better_release_does_not_end_the_wait_when_a_source_of_the_search_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.better.store(false, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(MIDDLE));
    client.end(&session);
    assert!(client.keeps_open(movie, MIDDLE).await);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    assert_eq!(client.waits_with(movie).as_deref(), Some(MIDDLE));
    releases.partial.store(false, Ordering::SeqCst);
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert!(client.keeps_open(movie, BETTER).await);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_awaited_release_ends_the_wait_when_a_source_of_the_search_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        let (session, source) = client.session(movie, &direct_profile()).await;
        assert_eq!(source["Name"], json!(BETTER));
        client.end(&session);
        assert!(client.keeps_open(movie, BETTER).await);
        assert!(!client.open_release(movie).is_fallback());
        assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
        client.open_release(movie).rest();
    }
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_awaited_release_ends_the_wait_after_the_fallback_among_many_releases_opened_again() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.crowd.store(MANY_RELEASES, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(asked(releases, WORKING), 2);
    assert!(client.keeps_open(movie, BETTER).await);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_awaited_release_ends_the_wait_of_a_release_that_a_look_opened() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.middle.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(MIDDLE));
    client.end(&session);
    assert!(client.keeps_open(movie, MIDDLE).await);
    assert!(client.open_release(movie).is_fallback());
    client.open_release(movie).rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert!(client.keeps_open(movie, BETTER).await);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_awaited_release_ends_the_wait_after_the_fallback_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client
        .harness
        .play
        .fail(&client.open_release(movie), "a test");
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(SPARE));
    client.end(&session);
    assert!(client.open_release(movie).is_fallback());
    assert_eq!(releases.searched().len(), 1);
    client.open_release(movie).rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert!(client.keeps_open(movie, BETTER).await);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_awaited_release_ends_the_wait_after_a_long_time_without_a_playback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.open_release(movie).idle();
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(started(&client.harness.play, &client, movie).await, BETTER);
        assert!(!client.open_release(movie).is_fallback());
        assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
        client.open_release(movie).rest();
    }
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_awaited_release_ends_the_wait_after_a_restart() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.partial.store(true, Ordering::SeqCst);
    releases.better.store(false, Ordering::SeqCst);
    let restarted = || Playback::new(Arc::clone(releases), Arc::clone(&client.harness.store));
    assert_eq!(started(&restarted(), &client, movie).await, WORKING);
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(started(&restarted(), &client, movie).await, BETTER);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_that_sees_the_awaited_release_decides_the_wait_although_a_source_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.partial.store(true, Ordering::SeqCst);
    releases.low_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

async fn waits_for_middle_first(client: &Client, movie: ItemKey) {
    let releases = &client.harness.releases;
    releases.middle.store(true, Ordering::SeqCst);
    releases.waiting_middle.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
    assert!(client.open_release(movie).is_fallback());
}

fn finds_middle_ready_without_the_better_release(releases: &Clips) {
    releases.better.store(false, Ordering::SeqCst);
    releases.waiting_middle.store(false, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_was_awaited_before_a_better_one_does_not_end_the_wait() {
    for after_a_restart in [false, true] {
        let client = Client::new().await;
        let releases = &client.harness.releases;
        let movie = ItemKey::Movie(ARRIVAL);
        waits_for_middle_first(&client, movie).await;
        releases.better.store(true, Ordering::SeqCst);
        assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
        finds_middle_ready_without_the_better_release(releases);
        if after_a_restart {
            let restarted = Playback::new(Arc::clone(releases), Arc::clone(&client.harness.store));
            assert_eq!(started(&restarted, &client, movie).await, MIDDLE);
        } else {
            assert_eq!(client.plays_and_rests(movie).await, json!(MIDDLE));
            assert!(client.open_release(movie).is_fallback());
        }
        assert_eq!(releases.searched().len(), 3);
        assert_eq!(client.waits_with(movie).as_deref(), Some(MIDDLE));
        releases.better.store(true, Ordering::SeqCst);
        releases.ready_better.store(true, Ordering::SeqCst);
        if !after_a_restart {
            assert_eq!(client.plays(movie).await, json!(BETTER));
            assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
        }
    }
}

async fn starts_after_a_restart(client: &Client, movie: ItemKey) -> String {
    let harness = &client.harness;
    let restarted = Playback::new(Arc::clone(&harness.releases), Arc::clone(&harness.store));
    started(&restarted, client, movie).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_complete_search_after_a_restart_decides_which_release_is_awaited() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    waits_for_middle_first(&client, movie).await;
    releases.better.store(true, Ordering::SeqCst);
    assert_eq!(starts_after_a_restart(&client, movie).await, WORKING);
    finds_middle_ready_without_the_better_release(releases);
    assert_eq!(starts_after_a_restart(&client, movie).await, MIDDLE);
    assert_eq!(client.waits_with(movie).as_deref(), Some(MIDDLE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_that_does_not_see_the_awaited_release_does_not_choose_another_one_to_await() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.better.store(false, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    releases.waiting_middle.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    assert_eq!(starts_after_a_restart(&client, movie).await, WORKING);
    releases.waiting_middle.store(false, Ordering::SeqCst);
    assert_eq!(starts_after_a_restart(&client, movie).await, MIDDLE);
    assert_eq!(client.waits_with(movie).as_deref(), Some(MIDDLE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_that_finds_nothing_better_keeps_the_awaited_release_when_a_source_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.better.store(false, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
    assert!(client.open_release(movie).is_fallback());
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_without_a_known_release_awaits_the_first_better_one_that_a_look_sees() {
    let client = opens_the_release_of_a_wait(true).await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.open_release(movie).rest();
    releases.better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
    assert!(client.open_release(movie).is_fallback());
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_awaits_the_best_release_that_did_not_open() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.slow_better.store(true, Ordering::SeqCst);
    releases.busy_better.store(true, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    releases.busy_middle.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
    assert_eq!(asked(releases, MIDDLE), 1);
    assert_eq!(asked(releases, BETTER), 1);
    releases.busy_middle.store(false, Ordering::SeqCst);
    finds_middle_ready_without_the_better_release(releases);
    assert_eq!(client.plays_and_rests(movie).await, json!(MIDDLE));
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_awaited_release_ends_the_wait_when_it_opens_in_place_of_the_fallback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    releases.busy_working.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.streams(movie).await.release.title, BETTER);
    assert!(!client.open_release(movie).is_fallback());
    assert!(!client.waits(movie));
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_release_after_a_failed_fallback_waits_for_a_release_that_the_search_did_not_see() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.open_release(movie).idle();
    releases.better.store(false, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(MIDDLE));
    client
        .harness
        .play
        .fail(&client.open_release(movie), "a test");
    assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

async fn takes_the_better_release_next(client: &Client, movie: ItemKey) {
    client.harness.play.pause_streams(movie, client.taste());
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(chosen(client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_during_a_stream_does_not_make_a_fallback_the_choice_when_its_wait_runs_out() {
    for link_ran_out in [false, true] {
        let client = Client::new().await;
        let releases = &client.harness.releases;
        let movie = ItemKey::Movie(ARRIVAL);
        client.rested_fallback(movie).await;
        let response = client.direct(movie).await;
        if link_ran_out {
            client.harness.play.note(
                &client.open_release(movie),
                &crabby_pipeline::Error::Expired("a test".to_owned()),
            );
        } else {
            client.open_release(movie).idle();
        }
        client.wait_since_yesterday(movie);
        releases.ready_better.store(true, Ordering::SeqCst);
        assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
        assert!(chosen(&client, movie).is_none());
        drop(response);
        takes_the_better_release_next(&client, movie).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_after_a_restart_does_not_make_a_fallback_the_choice_when_its_wait_runs_out() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let harness = &client.harness;
    let releases = &harness.releases;
    let restarted = Playback::new(Arc::clone(releases), Arc::clone(&harness.store));
    let streams = || restarted.open(&harness.meta, movie, client.taste(), web::now());
    let (streamed, first) = streams().await.expect("an open");
    client.wait_since_yesterday(movie);
    restarted.note(
        &streamed,
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    let (streamed, second) = streams().await.expect("an open");
    assert_eq!(streamed.release.title, WORKING);
    assert!(chosen(&client, movie).is_none());
    drop((first, second));
    restarted.pause_streams(movie, client.taste());
    streamed.rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(started(&restarted, &client, movie).await, BETTER);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_after_the_wait_makes_the_same_release_the_choice() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.wait_since_yesterday(movie);
    let harness = &client.harness;
    let releases = &harness.releases;
    let restarted = Playback::new(Arc::clone(releases), Arc::clone(&harness.store));
    let streams = || restarted.open(&harness.meta, movie, client.taste(), web::now());
    let (streamed, streaming) = streams().await.expect("an open");
    assert_eq!(streamed.release.title, WORKING);
    assert!(!streamed.is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
    drop(streaming);
    restarted.pause_streams(movie, client.taste());
    streamed.idle();
    releases.ready_better.store(true, Ordering::SeqCst);
    let (streamed, _streaming) = streams().await.expect("an open");
    assert_eq!(streamed.release.title, WORKING);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_after_the_wait_does_not_make_the_release_the_choice() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.wait_since_yesterday(movie);
    client.open_release(movie).idle();
    let viewed = client.preloaded(movie).await;
    assert_eq!(viewed.release.title, WORKING);
    assert!(chosen(&client, movie).is_none());
    client
        .harness
        .releases
        .ready_better
        .store(true, Ordering::SeqCst);
    viewed.rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_fallback_starts_its_own_wait_after_the_one_of_another_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.wait_since_yesterday(movie);
    client.open_release(movie).idle();
    releases.middle.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(MIDDLE));
    assert!(client.open_release(movie).is_fallback());
    assert_eq!(client.waits_with(movie).as_deref(), Some(MIDDLE));
    assert!(client.waits(movie));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_does_not_wait_for_itself() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    releases.middle.store(true, Ordering::SeqCst);
    releases.waiting_middle.store(true, Ordering::SeqCst);
    client.rested_fallback(movie).await;
    releases.better.store(false, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    releases.busy_working.store(true, Ordering::SeqCst);
    releases.broken_better.store(true, Ordering::SeqCst);
    releases.waiting_middle.store(false, Ordering::SeqCst);
    assert_eq!(client.streams(movie).await.release.title, MIDDLE);
    assert!(!client.open_release(movie).is_fallback());
    assert!(!client.waits(movie));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_that_cannot_open_the_awaited_release_for_the_moment_keeps_the_wait() {
    for source_failed in [false, true] {
        let client = Client::new().await;
        let releases = &client.harness.releases;
        let movie = ItemKey::Movie(ARRIVAL);
        client.rested_fallback(movie).await;
        client.open_release(movie).idle();
        releases.partial.store(source_failed, Ordering::SeqCst);
        releases.ready_better.store(true, Ordering::SeqCst);
        releases.busy_better.store(true, Ordering::SeqCst);
        assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
        assert!(client.open_release(movie).is_fallback());
        assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
        releases.busy_better.store(false, Ordering::SeqCst);
        takes_the_better_release_next(&client, movie).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_in_which_the_awaited_release_is_slow_keeps_the_wait() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.open_release(movie).idle();
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.stuck_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
    assert!(client.open_release(movie).is_fallback());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    releases.stuck_better.store(false, Ordering::SeqCst);
    takes_the_better_release_next(&client, movie).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_after_the_wait_ends_it_when_the_awaited_release_cannot_open_for_the_moment() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.wait_since_yesterday(movie);
    client.open_release(movie).idle();
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.busy_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_starts_the_wait_of_a_fallback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    assert_eq!(client.streams(movie).await.release.title, WORKING);
    assert!(client.open_release(movie).is_fallback());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_search_with_a_failed_source_saves_the_awaited_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(starts_after_a_restart(&client, movie).await, BETTER);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_after_a_restart_keeps_the_awaited_release() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let harness = &client.harness;
    let releases = &harness.releases;
    let restarted = Playback::new(Arc::clone(releases), Arc::clone(&harness.store));
    let (streamed, streaming) = restarted
        .open(&harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open");
    assert_eq!(streamed.release.title, WORKING);
    drop(streaming);
    restarted.pause_streams(movie, client.taste());
    streamed.rest();
    releases.partial.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(started(&restarted, &client, movie).await, BETTER);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_does_not_make_a_fallback_the_choice_when_its_wait_runs_out() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let response = client.direct(movie).await;
    client.open_release(movie).idle();
    client.wait_since_yesterday(movie);
    assert_eq!(client.direct(movie).await.status(), StatusCode::OK);
    drop(response);
    assert!(client.keeps_open(movie, WORKING).await);
    assert!(chosen(&client, movie).is_none());
    client.harness.play.pause_streams(movie, client.taste());
    client.open_release(movie).rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_release_after_a_failed_fallback_waits_for_the_release_that_the_last_look_awaited() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    waits_for_middle_first(&client, movie).await;
    releases.better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(WORKING));
    client
        .harness
        .play
        .fail(&client.open_release(movie), "a test");
    assert_eq!(client.plays_and_rests(movie).await, json!(SPARE));
    assert!(client.open_release(movie).is_fallback());
    finds_middle_ready_without_the_better_release(releases);
    assert_eq!(client.plays_and_rests(movie).await, json!(MIDDLE));
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    assert_eq!(releases.searched().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_that_does_not_see_the_awaited_release_does_not_end_a_wait_that_is_not_saved() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    client.open_release(movie).rest();
    assert!(client.waits_with(movie).is_none());
    releases.better.store(false, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(MIDDLE));
    assert!(client.open_release(movie).is_fallback());
    assert_eq!(client.waits_with(movie).as_deref(), Some(MIDDLE));
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_after_the_wait_ran_out_does_not_make_a_release_wait_when_a_source_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.wait_since_yesterday(movie);
    releases.better.store(false, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(MIDDLE));
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(MIDDLE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_better_release_that_did_not_open_in_a_look_ends_the_wait_later() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.busy_better.store(true, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(MIDDLE));
    assert!(client.open_release(movie).is_fallback());
    releases.busy_better.store(false, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(BETTER));
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_wait_keeps_the_awaited_release_of_each_kind() {
    let client = Client::new().await;
    let store = &client.harness.store;
    let movie = ItemKey::Movie(ARRIVAL);
    let release = found(WORKING, WORKING_HASH);
    let first = web::now();
    let awaited = |now| crate::picked::awaited(store, movie, client.taste(), now);
    let torrent = found(BETTER, BETTER_HASH).identity;
    for identity in [torrent, Identity::nzb("https://example.org/a.nzb")] {
        let standing = Standing::Fallback(Some(&identity));
        assert!(crate::picked::save(
            store,
            movie,
            client.taste(),
            &release,
            first,
            standing
        ));
        assert_eq!(awaited(first), Some(identity));
        assert_eq!(awaited(first + DAY_SECONDS), None);
    }
}

#[test]
fn a_search_is_complete_only_when_no_source_failed() {
    let selection = |failed| crabby_sources::Selection {
        ranked: vec![found(WORKING, WORKING_HASH)],
        report: crabby_sources::Report {
            found: Vec::new(),
            failed,
        },
    };
    let partial = Hits::from(selection(vec![(
        "a source",
        crabby_sources::Error::Timeout,
    )]));
    assert!(!partial.complete);
    assert_eq!(partial.releases.len(), 1);
    assert_eq!(partial.releases[0].title, WORKING);
    assert!(Hits::from(selection(Vec::new())).complete);
}

async fn plays_after_a_wait_of_another_release(age_seconds: i64) -> Client {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    assert!(crate::picked::save(
        &client.harness.store,
        movie,
        client.taste(),
        &found(SPARE, SPARE_HASH),
        web::now() - age_seconds,
        Standing::Fallback(None)
    ));
    client
        .harness
        .releases
        .partial
        .store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    client
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_that_ran_out_does_not_make_a_release_wait_when_a_source_of_the_search_failed() {
    let client = plays_after_a_wait_of_another_release(DAY_SECONDS + 1).await;
    let movie = ItemKey::Movie(ARRIVAL);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_that_did_not_run_out_makes_a_release_wait_when_a_source_of_the_search_failed() {
    let client = plays_after_a_wait_of_another_release(DAY_SECONDS - MARK_SECONDS).await;
    let movie = ItemKey::Movie(ARRIVAL);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_does_not_make_a_fallback_the_choice_when_a_source_of_its_search_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    assert!(client.open_release(movie).is_fallback());
    client.open_release(movie).rest();
    releases.better.store(false, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    assert_eq!(releases.searched().len(), 2);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
}

async fn opens_the_release_of_a_wait(partial: bool) -> Client {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    assert!(crate::picked::save(
        &client.harness.store,
        movie,
        client.taste(),
        &found(WORKING, WORKING_HASH),
        web::now(),
        Standing::Fallback(None)
    ));
    client
        .harness
        .releases
        .partial
        .store(partial, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert_eq!(client.harness.releases.searched().len(), 1);
    client
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_search_does_not_end_the_wait_when_one_of_its_sources_failed() {
    let client = opens_the_release_of_a_wait(true).await;
    let movie = ItemKey::Movie(ARRIVAL);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_search_ends_the_wait_when_it_finds_no_better_release() {
    let client = opens_the_release_of_a_wait(false).await;
    let movie = ItemKey::Movie(ARRIVAL);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_opens_again_without_a_search_does_not_end_the_wait() {
    let client = opens_the_release_of_a_wait(true).await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(asked(releases, WORKING), 2);
    assert_eq!(releases.searched().len(), 1);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_does_not_look_for_the_better_release_while_a_playback_runs() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.fallback(movie).await;
    client.open_release(movie).rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_waits_longer_for_a_look_than_a_playback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let play = Arc::new(impatient(&client));
    assert_eq!(started(&play, &client, movie).await, WORKING);
    rest(&play, &client, movie);
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.slow.store(true, Ordering::SeqCst);
    assert_eq!(viewed_title(&play, &client, movie).await, BETTER);
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_does_not_ask_for_a_waiting_release_that_is_not_better() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    assert_eq!(releases.touched(), [BETTER]);
    releases.better.store(false, Ordering::SeqCst);
    releases.spare.store(true, Ordering::SeqCst);
    releases.waiting_spare.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(releases.touched(), [BETTER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_ends_the_look_when_only_a_lower_release_needs_a_playback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.preparing.store(1, Ordering::SeqCst);
    releases.after_working.store(true, Ordering::SeqCst);
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, PREPARING), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_playback_takes_the_better_release_when_it_is_ready() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(client.harness.play.looks(), 0);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert!(client.keeps_open(movie, BETTER).await);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_playback_takes_a_better_release_that_starts_without_a_download() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.direct_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_for_another_open_release_is_not_used() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    preload(&client, movie).await;
    assert!(eventually(|| chosen(&client, movie).as_deref() == Some(BETTER)).await);
    assert_eq!(releases.searched().len(), 2);
    let first = client.open_release(movie);
    assert_eq!(first.release.title, WORKING);
    client.harness.play.fail(&first, "a test");
    let harness = &client.harness;
    let next = harness
        .play
        .open(&harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open")
        .0;
    assert_eq!(next.release.title, SPARE);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(SPARE));
    assert_eq!(releases.searched().len(), 2);
    client.end(&session);
    assert!(client.keeps_open(movie, SPARE).await);
    harness.play.pause_streams(movie, client.taste());
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 3);
    assert_eq!(asked(releases, BETTER), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_takes_the_better_release_of_a_page_view_when_the_fallback_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.preloaded(movie).await.release.title, BETTER);
    client
        .harness
        .play
        .fail(&client.open_release(movie), "a test");
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, SPARE), 0);
    assert_eq!(asked(releases, BETTER), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_looks_for_the_better_release_when_the_link_of_the_fallback_ran_out() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, WORKING), 2);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_does_not_look_right_after_a_playback_when_the_link_of_the_fallback_ran_out() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.end(&session);
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(asked(releases, WORKING), 2);
    assert!(client.open_release(movie).is_fallback());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_takes_the_better_release_of_a_page_view_when_the_link_of_the_fallback_ran_out()
{
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    let looked = client.preloaded(movie).await;
    assert_eq!(looked.release.title, BETTER);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    assert_eq!(client.preloaded(movie).await.release.title, BETTER);
    assert_eq!(client.open_release(movie).release.title, WORKING);
    releases.take_kept();
    looked.age_lease();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.take_kept(), [BETTER]);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, WORKING), 1);
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(client.harness.play.looks(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_keeps_the_fallback_of_a_running_playback_when_its_link_ran_out() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.open_release(movie).rest();
    let mut better = found(BETTER, BETTER_HASH);
    better.cached = true;
    let store = &client.harness.store;
    assert!(!crate::picked::save(
        store,
        movie,
        client.taste(),
        &better,
        web::now(),
        Standing::Chosen
    ));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    client.expire(&session);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(asked(releases, BETTER), 0);
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_does_not_look_again_right_after_one_when_the_link_of_the_fallback_ran_out() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.direct_better.store(true, Ordering::SeqCst);
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    assert_eq!(releases.searched().len(), 2);
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, WORKING), 2);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_opens_again_after_its_link_ran_out_keeps_the_other_releases() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert_eq!(asked(releases, WORKING), 2);
    client
        .harness
        .play
        .fail(&client.open_release(movie), "a test");
    assert_eq!(client.plays(movie).await, json!(SPARE));
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_opens_the_next_release_without_a_search_when_the_preloaded_one_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let first = client.preloaded(movie).await;
    assert_eq!(first.release.title, WORKING);
    client.harness.play.fail(&first, "a test");
    assert_eq!(client.preloaded(movie).await.release.title, SPARE);
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(asked(releases, WORKING), 1);
}

impl Client {
    async fn streams(&self, movie: ItemKey) -> Arc<crate::play::Opened<Clip>> {
        let harness = &self.harness;
        harness
            .play
            .open(&harness.meta, movie, self.taste(), web::now())
            .await
            .expect("an open")
            .0
    }
}

async fn streams_after_an_error(client: &Client, movie: ItemKey) -> Option<String> {
    let harness = &client.harness;
    for _ in 0..POLL_ROUNDS {
        tokio::time::sleep(POLL_PAUSE).await;
        let opened = harness
            .play
            .open(&harness.meta, movie, client.taste(), web::now())
            .await;
        if let Ok((opened, _)) = opened {
            return Some(opened.release.title.clone());
        }
    }
    None
}

async fn streams_the_choice_without_its_link(client: &Client, movie: ItemKey) {
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays_and_rests(movie).await, json!(BETTER));
    client.open_release(movie).idle();
    let streamed = client.streams(movie).await;
    assert_eq!(streamed.release.title, BETTER);
    client.harness.play.note(
        &streamed,
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_opens_another_release_after_the_one_of_a_stream_did_not_open_again() {
    for dead in [false, true] {
        let client = Client::new().await;
        let releases = &client.harness.releases;
        let movie = ItemKey::Movie(ARRIVAL);
        streams_the_choice_without_its_link(&client, movie).await;
        if dead {
            releases.broken_better.store(true, Ordering::SeqCst);
        } else {
            releases.busy_better.store(true, Ordering::SeqCst);
        }
        assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
        let next = streams_after_an_error(&client, movie).await;
        assert_eq!(next.as_deref(), Some(WORKING));
        assert_eq!(client.plays(movie).await, json!(WORKING));
        assert_eq!(releases.searched().len(), 2);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_opens_another_release_after_the_client_of_a_stream_did_not_wait_for_the_error() {
    for starts in [false, true] {
        let client = Client::new().await;
        let releases = &client.harness.releases;
        let movie = ItemKey::Movie(ARRIVAL);
        streams_the_choice_without_its_link(&client, movie).await;
        releases.broken_better.store(true, Ordering::SeqCst);
        releases.slow_better.store(true, Ordering::SeqCst);
        let impatient = tokio::time::timeout(POLL_PAUSE, client.direct(movie)).await;
        assert!(impatient.is_err());
        if starts {
            let (_, value) = client.info(movie, &direct_profile()).await;
            assert_eq!(value["ErrorCode"], json!("NoCompatibleStream"));
        }
        assert!(eventually(|| client.marked(movie, BETTER_HASH)).await);
        let opens = asked(releases, BETTER);
        let next = streams_after_an_error(&client, movie).await;
        assert_eq!(next.as_deref(), Some(WORKING));
        assert_eq!(asked(releases, BETTER), opens);
        assert_eq!(releases.searched().len(), 2);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_is_searched_again_after_no_release_opened_in_place_of_the_failed_one_of_a_stream()
{
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    let streamed = client.streams(movie).await;
    assert_eq!(streamed.release.title, BETTER);
    client.harness.play.fail(&streamed, "a test");
    assert!(eventually(|| client.marked(movie, BETTER_HASH)).await);
    releases.busy_working.store(true, Ordering::SeqCst);
    assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
    releases.spare.store(true, Ordering::SeqCst);
    let next = streams_after_an_error(&client, movie).await;
    assert_eq!(next.as_deref(), Some(SPARE));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_that_opens_nothing_does_not_take_the_file_from_a_stream() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let streamed = client.streams(movie).await;
    client.harness.play.note(
        &streamed,
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    let harness = &client.harness;
    for (item, taste) in other_items(&client).into_iter().take(OPEN_RELEASES) {
        harness
            .play
            .start(&harness.meta, item, taste, web::now())
            .await
            .expect("an open");
    }
    crate::picked::forget(&harness.store, movie, client.taste());
    let searches = releases.searched().len();
    releases.busy_working.store(true, Ordering::SeqCst);
    let view = harness
        .play
        .preload(&harness.meta, movie, client.taste(), Keep::Memory(None));
    assert!(view.expect("a preload").await.is_err());
    releases.busy_working.store(false, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    let next = streams_after_an_error(&client, movie).await;
    assert_eq!(next.as_deref(), Some(WORKING));
    assert_eq!(releases.searched().len(), searches);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_gets_no_file_of_a_hidden_item() {
    let client = Client::new().await;
    let hidden = ItemKey::Episode {
        show: ANIME_SHOW,
        season: 1,
        episode: 1,
    };
    assert_eq!(client.direct(hidden).await.status(), StatusCode::NOT_FOUND);
    assert!(client.harness.releases.searched().is_empty());
    client
        .harness
        .auth
        .store()
        .upsert_user(
            "subject-1",
            "Alice <i>",
            r#"{"categories":["anime"]}"#,
            web::now(),
        )
        .await
        .expect("the user");
    assert_eq!(client.direct(hidden).await.status(), StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_keeps_its_file_when_a_new_playback_starts() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let streamed = client.streams(movie).await;
    assert_eq!(streamed.release.title, WORKING);
    assert!(streamed.is_fallback());
    streamed.rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(client.streams(movie).await.release.title, WORKING);
    client.harness.play.pause_streams(movie, client.taste());
    streamed.rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_keeps_its_file_when_a_new_playback_opens_it_again() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let streamed = client.streams(movie).await;
    assert_eq!(streamed.release.title, WORKING);
    streamed.rest();
    client.harness.play.note(
        &streamed,
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    releases.ready_better.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert_eq!(asked(releases, WORKING), 2);
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(client.streams(movie).await.release.title, WORKING);
    assert_eq!(asked(releases, WORKING), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_keeps_its_file_when_it_starts_while_a_look_runs() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.gated.store(true, Ordering::SeqCst);
    let play = Arc::clone(&client.harness.play);
    let meta = Arc::clone(&client.harness.meta);
    let taste = client.taste();
    let started = tokio::spawn(async move {
        play.start(&meta, movie, taste, web::now())
            .await
            .map(|opened| opened.release.title.clone())
    });
    assert!(eventually(|| releases.searches_started.load(Ordering::SeqCst) == 2).await);
    let streamed = client.streams(movie).await;
    assert_eq!(streamed.release.title, WORKING);
    releases.gate.notify_one();
    assert_eq!(
        started.await.expect("a playback start").as_deref(),
        Ok(WORKING)
    );
    assert_eq!(client.streams(movie).await.release.title, WORKING);
    assert_eq!(client.harness.play.looks(), 1);
    client.harness.play.pause_streams(movie, client.taste());
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, BETTER), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_request_of_a_stream_without_a_session_keeps_its_file() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let harness = &client.harness;
    let (streamed, body) = harness
        .play
        .open(&harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open");
    assert_eq!(streamed.release.title, WORKING);
    harness.play.pause_streams(movie, client.taste());
    streamed.idle();
    streamed.rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert_eq!(asked(releases, WORKING), 2);
    assert_eq!(releases.searched().len(), 1);
    drop(body);
    client.open_release(movie).rest();
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert_eq!(client.streams(movie).await.release.title, WORKING);
    assert_eq!(releases.searched().len(), 1);
    harness.play.pause_streams(movie, client.taste());
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

async fn starts_while_a_stream_changes(
    client: &Client,
    movie: ItemKey,
    change: impl FnOnce(&Arc<crate::play::Opened<Clip>>),
) -> Arc<crate::play::Opened<Clip>> {
    let releases = &client.harness.releases;
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.gated.store(true, Ordering::SeqCst);
    let play = Arc::clone(&client.harness.play);
    let meta = Arc::clone(&client.harness.meta);
    let taste = client.taste();
    let start = tokio::spawn(async move { play.start(&meta, movie, taste, web::now()).await });
    assert!(eventually(|| releases.searches_started.load(Ordering::SeqCst) == 2).await);
    let streamed = client.streams(movie).await;
    assert_eq!(streamed.release.title, WORKING);
    change(&streamed);
    releases.gate.notify_one();
    start.await.expect("a playback start").expect("an open")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_keeps_its_file_when_its_link_runs_out_while_a_look_runs() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let given = starts_while_a_stream_changes(&client, movie, |streamed| {
        client.harness.play.note(
            streamed,
            &crabby_pipeline::Error::Expired("a test".to_owned()),
        );
    })
    .await;
    assert_eq!(given.release.title, WORKING);
    assert!(!given.expired());
    let next = client.streams(movie).await;
    assert_eq!(next.release.title, WORKING);
    assert!(Arc::ptr_eq(&given, &next));
    assert_eq!(asked(&client.harness.releases, WORKING), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_better_release_replaces_the_file_of_a_stream_that_failed_while_the_look_ran() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let given = starts_while_a_stream_changes(&client, movie, |streamed| {
        client.harness.play.fail(streamed, "a test");
    })
    .await;
    assert_eq!(given.release.title, BETTER);
    assert!(client.keeps_open(movie, BETTER).await);
    assert_eq!(asked(&client.harness.releases, BETTER), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_better_release_replaces_the_file_of_a_stream_that_ended_while_the_look_ran() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let given = starts_while_a_stream_changes(&client, movie, |_| {
        client.harness.play.pause_streams(movie, client.taste());
    })
    .await;
    assert_eq!(given.release.title, BETTER);
    assert!(client.keeps_open(movie, BETTER).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_opens_a_preloaded_release_again_when_its_link_runs_out_while_a_look_runs() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let preloaded = client.preloaded(movie).await;
    assert_eq!(preloaded.release.title, WORKING);
    preloaded.rest();
    releases.gated.store(true, Ordering::SeqCst);
    let play = Arc::clone(&client.harness.play);
    let meta = Arc::clone(&client.harness.meta);
    let taste = client.taste();
    let start = tokio::spawn(async move { play.start(&meta, movie, taste, web::now()).await });
    assert!(eventually(|| releases.searches_started.load(Ordering::SeqCst) == 2).await);
    client.harness.play.note(
        &preloaded,
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    releases.gated.store(false, Ordering::SeqCst);
    releases.gate.notify_one();
    let given = start.await.expect("a playback start").expect("an open");
    assert_eq!(given.release.title, WORKING);
    assert!(!given.expired());
}

fn other_items(client: &Client) -> Vec<(ItemKey, Taste)> {
    let episode = |episode| ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode,
    };
    let mut items = Vec::new();
    for language in crabby_config::Language::ALL {
        for quality in crabby_config::Quality::ALL {
            for anime_audio in crabby_config::AnimeAudio::ALL {
                let taste = Taste {
                    language: *language,
                    quality: *quality,
                    anime_audio: *anime_audio,
                };
                if taste != client.taste() {
                    items.push((ItemKey::Movie(ARRIVAL), taste));
                }
                items.extend([(episode(1), taste), (episode(2), taste)]);
            }
        }
    }
    items
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_keeps_its_file_when_many_other_releases_open() {
    for link_ran_out in [false, true] {
        let client = Client::new().await;
        let releases = &client.harness.releases;
        let movie = ItemKey::Movie(ARRIVAL);
        client.rested_fallback(movie).await;
        let play = &client.harness.play;
        let meta = &client.harness.meta;
        let streamed = client.streams(movie).await;
        assert_eq!(streamed.release.title, WORKING);
        releases.ready_better.store(true, Ordering::SeqCst);
        for (item, taste) in other_items(&client).into_iter().take(OPEN_RELEASES) {
            play.start(meta, item, taste, web::now())
                .await
                .expect("an open");
        }
        assert!(play.known(movie, client.taste()).is_none());
        if link_ran_out {
            play.note(
                &streamed,
                &crabby_pipeline::Error::Expired("a test".to_owned()),
            );
        }
        assert_eq!(viewed_title(play, &client, movie).await, WORKING);
        assert_eq!(started(play, &client, movie).await, WORKING);
        assert_eq!(client.streams(movie).await.release.title, WORKING);
        assert_eq!(asked(releases, WORKING), 1 + usize::from(link_ran_out));
        play.pause_streams(movie, client.taste());
        streamed.rest();
        if let Some(open) = play.known(movie, client.taste()) {
            open.rest();
        }
        assert_eq!(started(play, &client, movie).await, BETTER);
        assert_eq!(client.streams(movie).await.release.title, BETTER);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_running_streams_without_a_session_keep_their_files_above_the_limit() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let play = &client.harness.play;
    let meta = &client.harness.meta;
    let first = web::now();
    let (_, body) = play
        .open(meta, movie, client.taste(), first)
        .await
        .expect("an open");
    let others = other_items(&client);
    for (index, (item, taste)) in others.iter().take(OPEN_RELEASES + 1).enumerate() {
        drop(
            play.open(meta, *item, *taste, first)
                .await
                .expect("an open"),
        );
        let last = first + i64::try_from(index).expect("an index");
        play.last_stream_at(*item, *taste, last);
    }
    let kept = play.streamed_items();
    assert_eq!(kept.len(), OPEN_RELEASES);
    assert!(kept.contains(&(movie, client.taste())));
    assert!(!kept.contains(&others[0]));
    assert!(!kept.contains(&others[1]));
    assert!(kept.contains(&others[2]));
    drop(body);
    let (item, taste) = others[0];
    play.start(meta, item, taste, first + DAY_SECONDS)
        .await
        .expect("an open");
    assert!(play.streamed_items().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_response_that_is_not_sent_to_its_end_keeps_the_file_of_a_stream_without_a_session() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let response = client.direct(movie).await;
    assert_eq!(response.status(), StatusCode::OK);
    let harness = &client.harness;
    harness.play.pause_streams(movie, client.taste());
    client.open_release(movie).rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert_eq!(releases.searched().len(), 1);
    drop(response);
    harness.play.pause_streams(movie, client.taste());
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_gives_the_better_release_when_another_playback_took_the_fallback_meanwhile() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.gated.store(true, Ordering::SeqCst);
    let play = Arc::clone(&client.harness.play);
    let meta = Arc::clone(&client.harness.meta);
    let taste = client.taste();
    let started = tokio::spawn(async move {
        play.start(&meta, movie, taste, web::now())
            .await
            .map(|opened| opened.release.title.clone())
    });
    assert!(eventually(|| releases.searches_started.load(Ordering::SeqCst) == 2).await);
    assert_eq!(client.streams(movie).await.release.title, WORKING);
    client.harness.play.pause_streams(movie, taste);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    releases.gate.notify_one();
    assert_eq!(
        started.await.expect("a playback start").as_deref(),
        Ok(BETTER)
    );
    assert_eq!(client.open_release(movie).release.title, BETTER);
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_keeps_its_file_when_its_link_ran_out_and_a_better_release_is_ready()
 {
    for look_is_usable in [true, false] {
        let client = Client::new().await;
        let releases = &client.harness.releases;
        let movie = ItemKey::Movie(ARRIVAL);
        client.rested_fallback(movie).await;
        releases.ready_better.store(true, Ordering::SeqCst);
        let looked = client.preloaded(movie).await;
        assert_eq!(looked.release.title, BETTER);
        if !look_is_usable {
            looked.idle();
        }
        let streamed = client.streams(movie).await;
        assert_eq!(streamed.release.title, WORKING);
        client.harness.play.note(
            &streamed,
            &crabby_pipeline::Error::Expired("a test".to_owned()),
        );
        let (session, source) = client.session(movie, &direct_profile()).await;
        assert_eq!(source["Name"], json!(WORKING));
        client.end(&session);
        assert_eq!(client.streams(movie).await.release.title, WORKING);
        assert_eq!(releases.searched().len(), 2);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_takes_the_waiting_release_again_after_a_restart() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.end(&session);
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    releases.ready_better.store(true, Ordering::SeqCst);
    let restarted = Playback::new(Arc::clone(releases), Arc::clone(&client.harness.store));
    let streamed = restarted
        .open(&client.harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open")
        .0;
    assert_eq!(streamed.release.title, WORKING);
    assert!(streamed.is_fallback());
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    restarted.pause_streams(movie, client.taste());
    streamed.rest();
    assert_eq!(started(&restarted, &client, movie).await, BETTER);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_searches_again_after_a_restart_when_the_wait_ran_out() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client.wait_since_yesterday(movie);
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    assert_eq!(client.streams(movie).await.release.title, BETTER);
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(asked(releases, WORKING), 0);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_searches_again_after_a_restart_when_a_release_waits() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.end(&session);
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    releases.ready_better.store(true, Ordering::SeqCst);
    let restarted = Arc::new(Playback::new(
        Arc::clone(releases),
        Arc::clone(&client.harness.store),
    ));
    let found = restarted
        .preload(
            &client.harness.meta,
            movie,
            client.taste(),
            Keep::Memory(None),
        )
        .expect("a preload")
        .await
        .expect("a release");
    assert_eq!(found.release.title, BETTER);
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_does_not_take_a_waiting_release_that_has_a_failure_mark() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.end(&session);
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    give_mark(&client, movie, WORKING_HASH).await;
    let restarted = Playback::new(Arc::clone(releases), Arc::clone(&client.harness.store));
    let streamed = restarted
        .open(&client.harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open")
        .0;
    assert_eq!(streamed.release.title, SPARE);
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_request_without_a_session_keeps_the_fallback_when_its_link_ran_out() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.preloaded(movie).await.release.title, BETTER);
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    let harness = &client.harness;
    let next = harness
        .play
        .open(&harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open")
        .0;
    assert_eq!(next.release.title, WORKING);
    assert_eq!(asked(releases, WORKING), 2);
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_takes_the_chosen_release_when_the_fallback_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    let looked = client.preloaded(movie).await;
    assert_eq!(looked.release.title, BETTER);
    looked.idle();
    client
        .harness
        .play
        .fail(&client.open_release(movie), "a test");
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(asked(releases, SPARE), 0);
    assert_eq!(asked(releases, BETTER), 2);
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_takes_the_chosen_release_when_the_link_of_the_fallback_ran_out() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    let looked = client.preloaded(movie).await;
    assert_eq!(looked.release.title, BETTER);
    looked.idle();
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, WORKING), 1);
    assert_eq!(asked(releases, BETTER), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_keeps_the_lease_of_the_better_release_of_a_page_view() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    let looked = client.preloaded(movie).await;
    assert_eq!(looked.release.title, BETTER);
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    looked.age_lease();
    releases.take_kept();
    assert_eq!(started(&client.harness.play, &client, movie).await, BETTER);
    assert_eq!(releases.take_kept(), [BETTER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_opens_the_fallback_again_when_the_chosen_release_has_a_failure_mark() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.end(&session);
    crate::picked::save(
        &client.harness.store,
        movie,
        client.taste(),
        &found(BETTER, BETTER_HASH),
        web::now(),
        Standing::Chosen,
    );
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    give_mark(&client, movie, BETTER_HASH).await;
    client.harness.play.note(
        &client.open_release(movie),
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(asked(releases, WORKING), 2);
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_looks_again_after_the_look_of_a_playback_stopped() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.broken_search.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.end(&session);
    assert_eq!(releases.searches_started.load(Ordering::SeqCst), 2);
    releases.broken_search.store(false, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    client.open_release(movie).rest();
    assert_eq!(client.preloaded(movie).await.release.title, BETTER);
    assert_eq!(releases.searches_started.load(Ordering::SeqCst), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_saves_the_better_release_of_a_page_view_when_it_takes_it() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.preloaded(movie).await.release.title, BETTER);
    let kept = client.open_release(movie);
    let store = &client.harness.store;
    assert!(crate::picked::save(
        store,
        movie,
        client.taste(),
        &kept.release,
        web::now(),
        Standing::Fallback(None)
    ));
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_with_a_failed_release_is_not_used() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    let looked = client.preloaded(movie).await;
    assert_eq!(looked.release.title, BETTER);
    client.harness.play.fail(&looked, "a test");
    assert!(eventually(|| client.marked(movie, BETTER_HASH)).await);
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 3);
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_that_runs_keeps_its_release_when_the_better_one_is_ready() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.open_release(movie).rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(asked(releases, BETTER), 0);
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    assert!(Arc::ptr_eq(&play.opened, &client.open_release(movie)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_stays_open_while_the_better_release_is_not_ready() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let before = client.open_release(movie);
    let asked_before = releases.opened();
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(releases.opened(), asked_before);
    assert!(Arc::ptr_eq(&before, &client.open_release(movie)));
    assert!(before.is_fallback());
    assert!(chosen(&client, movie).is_none());
    assert_eq!(releases.touched(), [BETTER, BETTER]);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_stays_open_when_the_new_search_finds_nothing() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let before = client.open_release(movie);
    releases.vanished.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert!(Arc::ptr_eq(&before, &client.open_release(movie)));
    assert!(before.is_fallback());
    releases.vanished.store(false, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    client.end(&session);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_stays_open_when_the_new_search_does_not_find_it() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.dropped.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, BETTER), 0);
    assert!(client.open_release(movie).is_fallback());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_is_chosen_when_the_better_release_gets_a_failure_mark() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let before = client.open_release(movie);
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.broken_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(asked(releases, WORKING), 1);
    assert!(Arc::ptr_eq(&before, &client.open_release(movie)));
    assert!(eventually(|| client.marked(movie, BETTER_HASH)).await);
    assert!(!before.is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_better_release_that_fails_without_a_mark_is_tried_again_in_a_later_playback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let before = client.open_release(movie);
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.busy_better.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(asked(releases, BETTER), 1);
    assert!(Arc::ptr_eq(&before, &client.open_release(movie)));
    assert!(before.is_fallback());
    assert!(chosen(&client, movie).is_none());
    releases.busy_better.store(false, Ordering::SeqCst);
    client.end(&session);
    before.rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(asked(releases, BETTER), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_is_chosen_when_no_better_release_waits_any_more() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.better.store(false, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
    client.end(&session);
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lower_release_does_not_replace_the_open_one() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.uncached.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, SPARE), 0);
    assert!(client.open_release(movie).is_fallback());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_stays_open_when_no_release_can_start_now() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let before = client.open_release(movie);
    let asked_before = releases.opened();
    releases.uncached.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(releases.opened(), asked_before);
    assert!(Arc::ptr_eq(&before, &client.open_release(movie)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_is_chosen_when_the_better_release_cannot_be_read() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.unread_better([Failure::Dead]);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert!(eventually(|| client.marked(movie, BETTER_HASH)).await);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_is_chosen_when_the_better_release_expires_and_then_cannot_be_read() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.unread_better([Failure::Expired, Failure::Dead]);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(asked(releases, BETTER), 2);
    assert!(eventually(|| client.marked(movie, BETTER_HASH)).await);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_better_release_that_cannot_be_read_now_is_tried_again_in_a_later_playback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.unread_better([Failure::Passing]);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert!(!client.marked(movie, BETTER_HASH));
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    client.end(&session);
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_that_the_search_does_not_find_is_chosen_after_one_day() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.dropped.store(true, Ordering::SeqCst);
    client.wait_since_yesterday(movie);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_playback_adds_the_waiting_release_behind_one_that_fails_without_a_mark() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    assert_eq!(releases.touched(), [BETTER]);
    releases.busy_ahead.store(1, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(asked(releases, REFUSED), 1);
    assert_eq!(releases.touched(), [BETTER, BETTER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_release_after_a_failed_better_one_is_a_fallback_while_another_one_waits() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    releases.waiting_middle.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(BETTER));
    assert!(client.keeps_open(movie, BETTER).await);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    client.harness.play.fail(&play.opened, "a test");
    let (_, again) = client.session(movie, &direct_profile()).await;
    assert_eq!(again["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_release_after_a_failed_better_one_is_chosen_when_no_release_waits() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(BETTER));
    assert_eq!(asked(releases, MIDDLE), 0);
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    client.harness.play.fail(&play.opened, "a test");
    releases.busy_middle.store(true, Ordering::SeqCst);
    let (_, again) = client.session(movie, &direct_profile()).await;
    assert_eq!(again["Name"], json!(WORKING));
    assert_eq!(asked(releases, MIDDLE), 1);
    assert_eq!(releases.searched().len(), 2);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_playback_waits_for_a_better_release_that_opens_slowly() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.slow_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(asked(releases, WORKING), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_does_not_wait_for_a_better_release_that_does_not_open() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let play = impatient(&client);
    assert_eq!(started(&play, &client, movie).await, WORKING);
    rest(&play, &client, movie);
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.stuck_better.store(true, Ordering::SeqCst);
    assert_eq!(started(&play, &client, movie).await, WORKING);
    assert_eq!(asked(releases, BETTER), 1);
    let kept = play.known(movie, client.taste()).expect("an open release");
    assert!(kept.is_fallback());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_opens_beside_a_stalled_better_one_is_a_fallback_too() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.stuck_better.store(true, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(MIDDLE));
    assert!(client.keeps_open(movie, MIDDLE).await);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    releases.stuck_better.store(false, Ordering::SeqCst);
    client.end(&session);
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_that_uses_all_attempts_keeps_the_fallback_until_one_day_is_over() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases
        .busy_ahead
        .store(MAX_OPEN_ATTEMPTS, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(asked(releases, REFUSED), MAX_OPEN_ATTEMPTS);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    client.end(&session);
    client.open_release(movie).rest();
    client.wait_since_yesterday(movie);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_request_does_not_look_for_the_better_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    let opened = client
        .harness
        .play
        .open(&client.harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open")
        .0;
    assert_eq!(opened.release.title, WORKING);
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_playback_delays_the_look_for_the_better_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.open_release(movie).rest();
    client.end(&session);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preload_opens_the_better_release_and_the_next_playback_takes_it() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    preload(&client, movie).await;
    assert!(eventually(|| chosen(&client, movie).as_deref() == Some(BETTER)).await);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(client.open_release(movie).release.title, WORKING);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, BETTER), 1);
    assert!(client.keeps_open(movie, BETTER).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_takes_a_preloaded_fallback_without_a_look_right_after_the_preload() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    preload(&client, movie).await;
    assert!(client.keeps_open(movie, WORKING).await);
    releases.ready_better.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(releases.touched(), [BETTER]);
    client.end(&session);
    assert!(client.keeps_open(movie, WORKING).await);
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_looks_for_the_better_release_when_the_preloaded_fallback_rested() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    client.open_release(movie).rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    assert_eq!(asked(releases, BETTER), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_looks_for_the_better_release_when_the_preloaded_fallback_rested() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    assert_eq!(client.preloaded(movie).await.release.title, WORKING);
    assert_eq!(releases.searched().len(), 1);
    client.open_release(movie).rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.preloaded(movie).await.release.title, BETTER);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(client.open_release(movie).release.title, WORKING);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, BETTER), 1);
}

#[tokio::test]
async fn a_playback_makes_the_better_release_of_a_page_view_the_open_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let play = &client.harness.play;
    assert_eq!(viewed_title(play, &client, movie).await, WORKING);
    rest(play, &client, movie);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(viewed_title(play, &client, movie).await, BETTER);
    assert_eq!(started(play, &client, movie).await, BETTER);
    assert_eq!(client.open_release(movie).release.title, BETTER);
    assert_eq!(started(play, &client, movie).await, BETTER);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(play.looks(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preload_looks_for_the_better_release_only_after_a_rest() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    preload(&client, movie).await;
    assert!(eventually(|| releases.searched().len() == 2).await);
    preload(&client, movie).await;
    assert_eq!(settled(&releases.searches_started).await, 2);
    assert!(client.open_release(movie).is_fallback());
    client.open_release(movie).rest();
    preload(&client, movie).await;
    assert!(eventually(|| releases.searched().len() == 3).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_that_fails_comes_again_only_after_a_rest() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.vanished.store(true, Ordering::SeqCst);
    preload(&client, movie).await;
    assert!(eventually(|| releases.searched().len() == 2).await);
    preload(&client, movie).await;
    assert_eq!(settled(&releases.searches_started).await, 2);
    assert_eq!(client.open_release(movie).release.title, WORKING);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_does_not_wait_for_the_look_that_a_preload_started() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.stuck_search.store(true, Ordering::SeqCst);
    preload(&client, movie).await;
    assert!(eventually(|| releases.searches_started.load(Ordering::SeqCst) == 2).await);
    releases.stuck_search.store(false, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(settled(&releases.searches_started).await, 3);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(client.harness.play.looks(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_does_not_open_a_release_that_only_a_playback_can_start() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.direct_better.store(true, Ordering::SeqCst);
    let kept = client.preloaded(movie).await;
    assert_eq!(kept.release.title, WORKING);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, BETTER), 0);
    assert!(kept.is_fallback());
    preload(&client, movie).await;
    assert_eq!(settled(&releases.searches_started).await, 2);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_does_not_look_again_after_a_page_view_that_found_no_better_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    assert_eq!(releases.touched(), [BETTER]);
    let kept = client.preloaded(movie).await;
    assert_eq!(kept.release.title, WORKING);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(releases.touched(), [BETTER]);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(releases.touched(), [BETTER, BETTER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_does_not_look_again_after_a_page_view_that_used_all_attempts() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases
        .busy_ahead
        .store(MAX_OPEN_ATTEMPTS + 1, Ordering::SeqCst);
    let kept = client.preloaded(movie).await;
    assert_eq!(kept.release.title, WORKING);
    assert_eq!(asked(releases, REFUSED), MAX_OPEN_ATTEMPTS);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, REFUSED), MAX_OPEN_ATTEMPTS);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_does_not_look_again_after_a_page_view_that_did_not_find_the_open_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.dropped.store(true, Ordering::SeqCst);
    let kept = client.preloaded(movie).await;
    assert_eq!(kept.release.title, WORKING);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_does_not_look_right_after_a_playback_ended() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.end(&session);
    let kept = client.preloaded(movie).await;
    assert_eq!(kept.release.title, WORKING);
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_does_not_start_the_wait_of_the_fallback_that_it_opens() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.middle.store(true, Ordering::SeqCst);
    let found = client.preloaded(movie).await;
    assert_eq!(found.release.title, MIDDLE);
    assert!(found.is_fallback());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    assert_eq!(client.plays(movie).await, json!(MIDDLE));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(client.waits_with(movie).as_deref(), Some(MIDDLE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_saves_a_release_that_is_not_a_fallback() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    assert!(chosen(&client, movie).is_none());
    let opened = client.preloaded(movie).await;
    assert_eq!(opened.release.title, WORKING);
    assert!(!opened.is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn page_views_do_not_start_the_wait_of_a_fallback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    for searches in 1..=2 {
        assert_eq!(client.preloaded(movie).await.release.title, WORKING);
        assert_eq!(releases.searched().len(), searches);
        client.open_release(movie).rest();
    }
    assert!(client.open_release(movie).is_fallback());
    assert!(client.waits_with(movie).is_none());
    assert!(chosen(&client, movie).is_none());
    let later = web::now() + DAY_SECONDS + 1;
    let opened = opened_after_a_restart(&client, movie, later).await;
    assert_eq!(opened.release.title, WORKING);
    assert!(opened.is_fallback());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_does_not_start_a_wait_when_a_source_of_its_search_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.better.store(false, Ordering::SeqCst);
    releases.middle.store(true, Ordering::SeqCst);
    releases.partial.store(true, Ordering::SeqCst);
    let found = client.preloaded(movie).await;
    assert_eq!(found.release.title, MIDDLE);
    assert!(found.is_fallback());
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    assert_eq!(client.plays(movie).await, json!(MIDDLE));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(client.waits_with(movie).as_deref(), Some(MIDDLE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_starts_the_wait_of_a_fallback_that_a_page_view_opened() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let preloaded = client.preloaded(movie).await;
    assert_eq!(preloaded.release.title, WORKING);
    assert!(preloaded.is_fallback());
    assert!(client.waits_with(movie).is_none());
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(client.waits_with(movie).as_deref(), Some(WORKING));
    assert!(client.keeps_open(movie, WORKING).await);
    assert!(client.open_release(movie).is_fallback());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_that_does_not_look_does_not_end_the_wait() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.wait_since_yesterday(movie);
    client.end(&session);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_fails_while_a_look_runs_is_not_saved() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let play = impatient(&client);
    assert_eq!(started(&play, &client, movie).await, WORKING);
    rest(&play, &client, movie);
    releases.gated.store(true, Ordering::SeqCst);
    assert_eq!(started(&play, &client, movie).await, WORKING);
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(play.looks(), 1);
    let kept = play.known(movie, client.taste()).expect("an open release");
    play.fail(&kept, "a test");
    let saved = || crate::picked::load(&client.harness.store, movie, client.taste()).is_some();
    assert!(!saved());
    releases.gate.notify_one();
    assert!(eventually(|| play.looks() == 0).await);
    assert_eq!(releases.searched().len(), 2);
    assert!(!saved());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_better_release_replaces_another_release_only_when_that_one_expired_while_the_look_ran() {
    for (expired, given) in [(true, BETTER), (false, SPARE)] {
        let client = Client::new().await;
        let releases = &client.harness.releases;
        releases.spare.store(true, Ordering::SeqCst);
        let movie = ItemKey::Movie(ARRIVAL);
        client.rested_fallback(movie).await;
        let kept = client.open_release(movie);
        releases.ready_better.store(true, Ordering::SeqCst);
        releases.slow_better.store(true, Ordering::SeqCst);
        let play = &client.harness.play;
        let changed = async {
            assert!(eventually(|| asked(releases, BETTER) == 1).await);
            play.fail(&kept, "a test");
            assert_eq!(started(play, &client, movie).await, SPARE);
            if expired {
                play.note(
                    &client.open_release(movie),
                    &crabby_pipeline::Error::Expired("a test".to_owned()),
                );
            }
        };
        let (name, ()) = tokio::join!(client.plays(movie), changed);
        assert_eq!(name, json!(given));
        assert!(client.keeps_open(movie, given).await);
        assert_eq!(asked(releases, BETTER), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_does_not_look_while_a_playback_looks() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.slow_better.store(true, Ordering::SeqCst);
    let viewed = async {
        assert!(eventually(|| asked(releases, BETTER) == 1).await);
        preload(&client, movie).await;
    };
    let (name, ()) = tokio::join!(client.plays(movie), viewed);
    assert_eq!(name, json!(BETTER));
    assert_eq!(settled(&releases.searches_started).await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_page_view_gets_the_better_release_that_the_first_one_opened() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.preloaded(movie).await.release.title, BETTER);
    assert_eq!(client.preloaded(movie).await.release.title, BETTER);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(client.open_release(movie).release.title, WORKING);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(client.harness.play.looks(), 0);
}

fn impatient(client: &Client) -> Playback<Clips> {
    Playback::new(
        Arc::clone(&client.harness.releases),
        Arc::clone(&client.harness.store),
    )
    .with_check_limit(SHORT_CHECK)
}

async fn started(play: &Playback<Clips>, client: &Client, movie: ItemKey) -> String {
    play.start(&client.harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open")
        .release
        .title
        .clone()
}

fn rest(play: &Playback<Clips>, client: &Client, movie: ItemKey) {
    play.known(movie, client.taste())
        .expect("an open release")
        .rest();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_does_not_wait_for_a_slow_look() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let play = impatient(&client);
    assert_eq!(started(&play, &client, movie).await, WORKING);
    rest(&play, &client, movie);
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.stuck_search.store(true, Ordering::SeqCst);
    assert_eq!(started(&play, &client, movie).await, WORKING);
    assert_eq!(releases.searches_started.load(Ordering::SeqCst), 2);
    assert_eq!(started(&play, &client, movie).await, WORKING);
    assert_eq!(releases.searches_started.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_look_goes_on_and_the_next_playback_takes_its_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let play = impatient(&client);
    assert_eq!(started(&play, &client, movie).await, WORKING);
    rest(&play, &client, movie);
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.slow.store(true, Ordering::SeqCst);
    assert_eq!(started(&play, &client, movie).await, WORKING);
    assert!(eventually(|| chosen(&client, movie).as_deref() == Some(BETTER)).await);
    assert_eq!(started(&play, &client, movie).await, BETTER);
    assert_eq!(releases.searches_started.load(Ordering::SeqCst), 2);
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(play.looks(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_view_gets_the_release_of_a_slow_look_of_a_playback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let play = Arc::new(impatient(&client));
    assert_eq!(started(&play, &client, movie).await, WORKING);
    rest(&play, &client, movie);
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.slow.store(true, Ordering::SeqCst);
    assert_eq!(started(&play, &client, movie).await, WORKING);
    assert!(eventually(|| chosen(&client, movie).as_deref() == Some(BETTER)).await);
    let viewed = viewed(&play, &client, movie).await;
    assert_eq!(viewed.release.title, BETTER);
    assert_eq!(releases.searches_started.load(Ordering::SeqCst), 2);
    viewed.idle();
    rest(&play, &client, movie);
    assert_eq!(viewed_title(&play, &client, movie).await, BETTER);
    assert_eq!(releases.searches_started.load(Ordering::SeqCst), 3);
    assert_eq!(asked(releases, BETTER), 2);
}

async fn viewed(
    play: &Arc<Playback<Clips>>,
    client: &Client,
    movie: ItemKey,
) -> Arc<crate::play::Opened<Clip>> {
    play.preload(
        &client.harness.meta,
        movie,
        client.taste(),
        Keep::Memory(None),
    )
    .expect("a preload")
    .await
    .expect("a release")
}

async fn viewed_title(play: &Arc<Playback<Clips>>, client: &Client, movie: ItemKey) -> String {
    viewed(play, client, movie).await.release.title.clone()
}

async fn opened_after_a_restart(
    client: &Client,
    movie: ItemKey,
    now: i64,
) -> Arc<crate::play::Opened<Clip>> {
    Playback::new(
        Arc::clone(&client.harness.releases),
        Arc::clone(&client.harness.store),
    )
    .start(&client.harness.meta, movie, client.taste(), now)
    .await
    .expect("an open")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fallback_is_chosen_when_the_better_release_is_not_ready_after_one_day() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let first = web::now();
    assert!(
        opened_after_a_restart(&client, movie, first)
            .await
            .is_fallback()
    );
    let early = first + DAY_SECONDS - SECONDS_PER_HOUR;
    assert!(
        opened_after_a_restart(&client, movie, early)
            .await
            .is_fallback()
    );
    assert_eq!(releases.searched().len(), 2);
    let late = opened_after_a_restart(&client, movie, first + DAY_SECONDS).await;
    assert_eq!(late.release.title, WORKING);
    assert!(!late.is_fallback());
    assert_eq!(releases.searched().len(), 3);
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
    let later = first + DAY_SECONDS + SECONDS_PER_HOUR;
    let reused = opened_after_a_restart(&client, movie, later).await;
    assert_eq!(reused.release.title, WORKING);
    assert_eq!(releases.searched().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_choice_that_ran_out_starts_a_new_wait() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let long_ago = web::now() - CHOICE_DAYS * DAY_SECONDS;
    crate::picked::save(
        &client.harness.store,
        movie,
        client.taste(),
        &found(WORKING, WORKING_HASH),
        long_ago,
        Standing::Fallback(None),
    );
    let opened = opened_after_a_restart(&client, movie, web::now()).await;
    assert_eq!(opened.release.title, WORKING);
    assert_eq!(releases.searched().len(), 1);
    assert!(opened.is_fallback());
    assert!(chosen(&client, movie).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_does_not_start_at_the_choice_of_another_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let other = Found {
        cached: false,
        ..found(SPARE, SPARE_HASH)
    };
    crate::picked::save(
        &client.harness.store,
        movie,
        client.taste(),
        &other,
        web::now() - DAY_SECONDS,
        Standing::Fallback(None),
    );
    let opened = opened_after_a_restart(&client, movie, web::now()).await;
    assert_eq!(opened.release.title, WORKING);
    assert!(opened.is_fallback());
    assert!(chosen(&client, movie).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_was_the_choice_before_waits_again_for_a_better_one() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let before = Found {
        cached: false,
        ..found(WORKING, WORKING_HASH)
    };
    crate::picked::save(
        &client.harness.store,
        movie,
        client.taste(),
        &before,
        web::now() - DAY_SECONDS,
        Standing::Chosen,
    );
    let opened = opened_after_a_restart(&client, movie, web::now()).await;
    assert_eq!(opened.release.title, WORKING);
    assert_eq!(releases.searched().len(), 1);
    assert!(opened.is_fallback());
    assert!(chosen(&client, movie).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_choice_ends_two_weeks_after_its_first_save() {
    let client = Client::new().await;
    let store = &client.harness.store;
    let movie = ItemKey::Movie(ARRIVAL);
    let taste = client.taste();
    let release = found(WORKING, WORKING_HASH);
    let first = web::now();
    let lifetime = CHOICE_DAYS * DAY_SECONDS;
    crate::picked::save(store, movie, taste, &release, first, Standing::Chosen);
    crate::picked::save(
        store,
        movie,
        taste,
        &release,
        first + lifetime - 1,
        Standing::Chosen,
    );
    assert!(crate::picked::fresh(store, movie, taste, first + lifetime - 1).is_some());
    assert!(crate::picked::fresh(store, movie, taste, first + lifetime).is_none());
    crate::picked::save(
        store,
        movie,
        taste,
        &release,
        first + lifetime,
        Standing::Chosen,
    );
    assert!(crate::picked::fresh(store, movie, taste, first + lifetime).is_some());
    let other = found(SPARE, SPARE_HASH);
    crate::picked::save(
        store,
        movie,
        taste,
        &other,
        first + lifetime + 1,
        Standing::Chosen,
    );
    assert!(crate::picked::fresh(store, movie, taste, first + 2 * lifetime).is_some());
    assert!(crate::picked::fresh(store, movie, taste, first + 2 * lifetime + 1).is_none());
}

fn usenet_release(title: &str) -> Found {
    Found {
        identity: Identity::nzb(title),
        ..found(title, BETTER_HASH)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_ends_when_a_release_that_cannot_be_saved_opens() {
    let client = Client::new().await;
    let store = &client.harness.store;
    let movie = ItemKey::Movie(ARRIVAL);
    let taste = client.taste();
    let fallback = found(WORKING, WORKING_HASH);
    let first = web::now();
    assert!(crate::picked::save(
        store,
        movie,
        taste,
        &fallback,
        first,
        Standing::Fallback(None)
    ));
    let better = usenet_release(BETTER);
    assert!(!crate::picked::save(
        store,
        movie,
        taste,
        &better,
        first,
        Standing::Chosen
    ));
    let later = first + DAY_SECONDS;
    assert!(crate::picked::save(
        store,
        movie,
        taste,
        &fallback,
        later,
        Standing::Fallback(None)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_choice_stays_when_a_release_that_cannot_be_saved_opens() {
    let client = Client::new().await;
    let store = &client.harness.store;
    let movie = ItemKey::Movie(ARRIVAL);
    let taste = client.taste();
    let now = web::now();
    crate::picked::save(
        store,
        movie,
        taste,
        &found(WORKING, WORKING_HASH),
        now,
        Standing::Chosen,
    );
    crate::picked::save(
        store,
        movie,
        taste,
        &usenet_release(BETTER),
        now,
        Standing::Chosen,
    );
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_takes_the_better_release_when_it_is_ready() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let first = web::now();
    assert!(
        opened_after_a_restart(&client, movie, first)
            .await
            .is_fallback()
    );
    releases.ready_better.store(true, Ordering::SeqCst);
    let next = opened_after_a_restart(&client, movie, first + SECONDS_PER_HOUR).await;
    assert_eq!(next.release.title, BETTER);
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_after_one_day_makes_the_fallback_the_chosen_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.wait_since_yesterday(movie);
    assert!(chosen(&client, movie).is_none());
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
    assert!(!client.open_release(movie).is_fallback());
    client.end(&session);
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_was_chosen_after_one_day_stays_chosen_when_its_link_expires() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    client.wait_since_yesterday(movie);
    let (session, _) = client.session(movie, &direct_profile()).await;
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
    client.expire(&session);
    let (_, again) = client.session(movie, &direct_profile()).await;
    assert_eq!(again["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_a_look_made_the_choice_stays_chosen_when_its_link_expires() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    releases.better.store(false, Ordering::SeqCst);
    let (session, _) = client.session(movie, &direct_profile()).await;
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
    client.expire(&session);
    let (_, again) = client.session(movie, &direct_profile()).await;
    assert_eq!(again["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_is_a_fallback_when_many_releases_can_start_at_once() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.crowd.store(MANY_RELEASES, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert!(client.open_release(movie).is_fallback());
    assert!(chosen(&client, movie).is_none());
    assert_eq!(releases.touched(), [BETTER]);
    client.end(&session);
    client.open_release(movie).rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_is_a_fallback_when_a_lower_release_waits_too() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.spare.store(true, Ordering::SeqCst);
    releases.waiting_spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert!(client.open_release(movie).is_fallback());
    assert_eq!(releases.touched(), [BETTER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_is_saved_when_only_a_lower_release_waits() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    releases.waiting_spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert!(!client.open_release(movie).is_fallback());
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
    assert!(releases.touched().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lower_release_does_not_replace_an_open_release_with_a_failure_mark() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let before = client.open_release(movie);
    releases.spare.store(true, Ordering::SeqCst);
    client
        .harness
        .app()
        .store()
        .mark_failure(
            &mark(movie, WORKING_HASH),
            "a test",
            web::now() + MARK_SECONDS,
        )
        .await
        .expect("a failure mark");
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    assert_eq!(asked(releases, SPARE), 0);
    assert!(Arc::ptr_eq(&before, &client.open_release(movie)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_adds_the_waiting_release_behind_one_that_fails_without_a_mark() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.limited.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert!(client.open_release(movie).is_fallback());
    assert_eq!(releases.touched(), [BETTER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_adds_the_waiting_release_that_a_preload_found_behind_a_failing_one() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.limited.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    preload(&client, movie).await;
    assert!(client.keeps_open(movie, WORKING).await);
    assert!(releases.touched().is_empty());
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(releases.touched(), [BETTER]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_choice_that_was_saved_without_a_wait_is_used() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let name = crate::ids::media(&["pick", "1", &id(movie), &format!("{:?}", client.taste())]);
    let saved = json!({
        "title": WORKING,
        "hash": WORKING_HASH,
        "size": 1,
        "file": null,
        "filename": null,
        "cached": true,
        "immediate": true,
        "score": 0,
        "saved": web::now(),
    });
    client
        .harness
        .store
        .put_probe(&name, saved.to_string().into_bytes().into(), web::now())
        .expect("a saved choice");
    assert_eq!(chosen(&client, movie).as_deref(), Some(WORKING));
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert!(client.harness.releases.searched().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_with_a_renewed_link_keeps_its_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    client.harness.play.note(
        &play.opened,
        &crabby_pipeline::Error::Expired("a test".to_owned()),
    );
    let renewed = client
        .harness
        .play
        .open(&client.harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open")
        .0;
    assert!(!Arc::ptr_eq(&renewed, &play.opened));
    assert!(renewed.is_fallback());
    renewed.rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(asked(releases, BETTER), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_playback_with_a_renewed_link_delays_the_look() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.expire(&session);
    let renewed = client
        .harness
        .play
        .open(&client.harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open")
        .0;
    renewed.rest();
    client.end(&session);
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_keeps_its_release_when_new_playbacks_moved_to_the_better_one() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.open_release(movie).idle();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
    client.expire(&session);
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(data(response).await.len(), CLIP.len());
    assert_eq!(asked(releases, WORKING), 2);
    assert_eq!(client.open_release(movie).release.title, BETTER);
    assert_eq!(chosen(&client, movie).as_deref(), Some(BETTER));
    let again = client.own_stream(movie, &session).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(asked(releases, WORKING), 2);
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_gets_its_release_again_when_the_better_one_is_not_open_any_more() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.open_release(movie).idle();
    releases.ready_better.store(true, Ordering::SeqCst);
    let (other, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(BETTER));
    client.end(&other);
    client.open_release(movie).idle();
    client.expire(&session);
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(data(response).await.len(), CLIP.len());
    assert_eq!(asked(releases, WORKING), 2);
    assert_eq!(asked(releases, BETTER), 1);
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_requests_of_a_session_open_its_release_again_only_once() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.expire(&session);
    releases.slow_working.store(true, Ordering::SeqCst);
    let second = async {
        assert!(eventually(|| asked(releases, WORKING) == 2).await);
        client.own_stream(movie, &session).await
    };
    let (first, second) = tokio::join!(client.own_stream(movie, &session), second);
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(asked(releases, WORKING), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_gets_no_file_that_changed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.open_release(movie).idle();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    client.expire(&session);
    releases.dubbed.store(true, Ordering::SeqCst);
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(asked(releases, WORKING), 2);
    releases.dubbed.store(false, Ordering::SeqCst);
    let again = client.own_stream(movie, &session).await;
    assert_eq!(again.status(), StatusCode::NOT_FOUND);
    assert_eq!(asked(releases, WORKING), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_a_session_opened_again_for_itself_stays_in_use() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.open_release(movie).idle();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    client.expire(&session);
    let harness = &client.harness;
    let play = harness
        .play
        .session(&session, harness.user.id, web::now())
        .expect("the session");
    let own = harness
        .play
        .resume(&play, web::now())
        .await
        .expect("the release of the session");
    assert_eq!(own.release.title, WORKING);
    assert!(own.is_claimed());
    releases.take_kept();
    own.age_lease();
    let again = harness
        .play
        .resume(&play, web::now())
        .await
        .expect("the release of the session");
    assert!(Arc::ptr_eq(&own, &again));
    assert!(releases.take_kept().iter().any(|title| title == WORKING));
    harness
        .play
        .note(&own, &crabby_pipeline::Error::Expired("a test".to_owned()));
    let renewed = harness
        .play
        .resume(&play, web::now())
        .await
        .expect("the release of the session");
    assert!(!Arc::ptr_eq(&own, &renewed));
    assert_eq!(renewed.release.title, WORKING);
    assert_eq!(asked(releases, WORKING), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_release_failed_gets_no_other_file() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    client.harness.play.fail(&play.opened, "a test");
    client.expire(&session);
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(asked(releases, WORKING), 1);
    assert_eq!(asked(releases, SPARE), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_release_failed_gets_no_file_when_another_release_is_open() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    client.harness.play.fail(&play.opened, "a test");
    assert_eq!(client.plays(movie).await, json!(SPARE));
    client.expire(&session);
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(asked(releases, WORKING), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_keeps_its_release_when_the_better_one_of_new_playbacks_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.open_release(movie).idle();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    client
        .harness
        .play
        .fail(&client.open_release(movie), "a test");
    client.expire(&session);
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(data(response).await.len(), CLIP.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_gets_its_release_again_when_another_playback_gave_it_a_failure_mark() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.speaks(crabby_config::Language::De).await;
    let (_, other) = client.session(movie, &direct_profile()).await;
    assert_eq!(other["Name"], json!(WORKING));
    let german = Taste {
        language: crabby_config::Language::De,
        ..client.taste()
    };
    let harness = &client.harness;
    harness.play.fail(
        &harness.play.known(movie, german).expect("an open release"),
        "a test",
    );
    assert!(eventually(|| client.marked(movie, WORKING_HASH)).await);
    client.expire(&session);
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(data(response).await.len(), CLIP.len());
    assert_eq!(asked(releases, WORKING), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_id_keeps_the_file_of_the_playback_after_a_long_pause() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.dubbed_better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    client.fallback(movie).await;
    assert_eq!(data(client.direct(movie).await).await.len(), CLIP.len());
    assert_eq!(asked(releases, WORKING), 1);
    client.open_release(movie).idle();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(data(client.direct(movie).await).await.len(), CLIP.len());
    assert_eq!(asked(releases, BETTER), 0);
    assert_eq!(asked(releases, WORKING), 2);
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_id_keeps_the_lease_of_the_playback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    releases.take_kept();
    client.open_release(movie).age_lease();
    assert_eq!(data(client.direct(movie).await).await.len(), CLIP.len());
    assert_eq!(releases.take_kept(), [WORKING]);
    assert_eq!(asked(releases, WORKING), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_id_keeps_the_file_when_the_new_link_was_idle() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.dubbed_better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.expire(&session);
    assert_eq!(data(client.direct(movie).await).await.len(), CLIP.len());
    assert_eq!(asked(releases, WORKING), 2);
    client.own_release(&session).await.idle();
    client.ping(&session).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(data(client.direct(movie).await).await.len(), CLIP.len());
    assert_eq!(asked(releases, BETTER), 0);
    assert_eq!(asked(releases, WORKING), 3);
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(client.open_release(movie).release.title, WORKING);
    assert!(client.open_release(movie).expired());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_id_passes_a_playback_that_lost_its_release_long_ago() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    let harness = &client.harness;
    let held = client.open_release(movie);
    harness
        .play
        .note(&held, &crabby_pipeline::Error::Expired("a test".to_owned()));
    harness.play.fail(&held, "a test");
    assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(releases.searched().len(), 1);
    let play = harness
        .play
        .latest(harness.user.id, movie)
        .expect("the session");
    play.leave(HALF_HOUR_SECONDS);
    for _ in 0..2 {
        assert_eq!(data(client.direct(movie).await).await.len(), CLIP.len());
    }
    assert_eq!(client.open_release(movie).release.title, SPARE);
    assert_eq!(asked(releases, SPARE), 1);
    client.ping(&session).await;
    assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
}

async fn playback_of_the_better_release(client: &Client, movie: ItemKey) -> Arc<Play<Clip>> {
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    releases.dubbed_better.store(true, Ordering::SeqCst);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(BETTER));
    client.expire(&session);
    let harness = &client.harness;
    let play = harness
        .play
        .latest(harness.user.id, movie)
        .expect("the session");
    play.opened.idle();
    play
}

async fn unused_playback_of_the_better_release(client: &Client, movie: ItemKey) -> Arc<Play<Clip>> {
    let play = playback_of_the_better_release(client, movie).await;
    play.leave(HALF_HOUR_SECONDS);
    play
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_id_passes_a_playback_that_was_not_used_for_a_day() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let play = playback_of_the_better_release(&client, movie).await;
    play.leave(DAY_SECONDS);
    releases.busy_better.store(true, Ordering::SeqCst);
    assert_eq!(client.direct(movie).await.status(), StatusCode::OK);
    assert_eq!(client.open_release(movie).release.title, WORKING);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_response_that_runs_for_more_than_a_day_keeps_its_playback() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let play = playback_of_the_better_release(&client, movie).await;
    let streaming = play.streaming();
    play.leave(DAY_SECONDS);
    releases.busy_better.store(true, Ordering::SeqCst);
    assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
    releases.busy_better.store(false, Ordering::SeqCst);
    tokio::time::sleep(POLL_PAUSE).await;
    assert_eq!(client.direct(movie).await.status(), StatusCode::OK);
    drop(streaming);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_of_a_stream_that_passed_a_lost_playback_does_not_bring_the_playback_back() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let play = playback_of_the_better_release(&client, movie).await;
    client.harness.play.fail(&play.opened, "a test");
    releases.broken_better.store(true, Ordering::SeqCst);
    assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
    play.leave(HALF_HOUR_SECONDS);
    assert_eq!(client.direct(movie).await.status(), StatusCode::OK);
    let report = json!({"ItemId": id(movie), "PositionTicks": TICKS_PER_SECOND});
    let status = client.report("/Sessions/Playing/Progress", &report).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(client.direct(movie).await.status(), StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_in_use_gets_its_release_back_after_the_failure_mark() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let play = playback_of_the_better_release(&client, movie).await;
    releases.busy_better.store(true, Ordering::SeqCst);
    assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
    give_mark(&client, movie, BETTER_HASH).await;
    assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
    releases.busy_better.store(false, Ordering::SeqCst);
    let without_mark = web::now() + MARK_SECONDS + 1;
    let opened = client.harness.play.resume(&play, without_mark).await;
    assert_eq!(opened.expect("the release").release.title, BETTER);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_id_does_not_pass_an_unused_playback_when_the_service_is_busy() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let play = unused_playback_of_the_better_release(&client, movie).await;
    releases.busy_better.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
    }
    assert!(play.stale(web::now()));
    assert_eq!(asked(releases, WORKING), 0);
    releases.busy_better.store(false, Ordering::SeqCst);
    assert_eq!(data(client.direct(movie).await).await.len(), DUBBED.len());
    assert!(!play.stale(web::now()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_id_passes_an_unused_playback_whose_release_is_dead() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    unused_playback_of_the_better_release(&client, movie).await;
    releases.broken_better.store(true, Ordering::SeqCst);
    assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
    assert!(eventually(|| client.marked(movie, BETTER_HASH)).await);
    for _ in 0..2 {
        assert_eq!(data(client.direct(movie).await).await.len(), CLIP.len());
    }
    assert_eq!(asked(releases, BETTER), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unused_playback_that_a_stream_passed_does_not_get_its_release_back() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let play = unused_playback_of_the_better_release(&client, movie).await;
    releases.busy_better.store(true, Ordering::SeqCst);
    assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
    give_mark(&client, movie, BETTER_HASH).await;
    assert_eq!(data(client.direct(movie).await).await.len(), CLIP.len());
    releases.busy_better.store(false, Ordering::SeqCst);
    let without_mark = web::now() + MARK_SECONDS + 1;
    assert!(
        client
            .harness
            .play
            .resume(&play, without_mark)
            .await
            .is_err()
    );
    assert_eq!(asked(releases, BETTER), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_id_does_not_pass_a_playback_that_still_sends_a_response() {
    for with_session_id in [true, false] {
        let client = Client::new().await;
        let releases = &client.harness.releases;
        releases.spare.store(true, Ordering::SeqCst);
        let movie = ItemKey::Movie(ARRIVAL);
        let (session, source) = client.session(movie, &direct_profile()).await;
        assert_eq!(source["Name"], json!(WORKING));
        let response = if with_session_id {
            client.own_stream(movie, &session).await
        } else {
            client.direct(movie).await
        };
        assert_eq!(response.status(), StatusCode::OK);
        let harness = &client.harness;
        let play = harness
            .play
            .latest(harness.user.id, movie)
            .expect("the session");
        play.leave(HALF_HOUR_SECONDS);
        play.opened.idle();
        harness.play.fail(&play.opened, "a test");
        assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
        drop(response);
        assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
        play.leave(HALF_HOUR_SECONDS);
        assert_eq!(client.direct(movie).await.status(), StatusCode::OK);
        assert_eq!(client.open_release(movie).release.title, SPARE);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_session_id_keeps_a_playback_in_use_that_opens_its_release_again() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.expire(&session);
    let harness = &client.harness;
    let play = harness
        .play
        .latest(harness.user.id, movie)
        .expect("the session");
    play.leave(HALF_HOUR_SECONDS);
    assert_eq!(data(client.direct(movie).await).await.len(), CLIP.len());
    assert_eq!(asked(releases, WORKING), 2);
    let own = harness
        .play
        .resume(&play, web::now())
        .await
        .expect("the release of the session");
    harness.play.fail(&own, "a test");
    assert_eq!(client.direct(movie).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_new_link_fails_gets_no_file_again() {
    let client = flaky_client().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(FLAKY));
    client.expire(&session);
    let first = client.own_stream(movie, &session).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert!(
        axum::body::to_bytes(first.into_body(), BODY_LIMIT)
            .await
            .is_err()
    );
    assert_eq!(asked(releases, FLAKY), 2);
    assert!(eventually(|| client.marked(movie, FLAKY_HASH)).await);
    for _ in 0..2 {
        let next = client.own_stream(movie, &session).await;
        assert_eq!(next.status(), StatusCode::NOT_FOUND);
    }
    assert_eq!(asked(releases, FLAKY), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_release_is_dead_asks_for_it_only_once() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(BETTER));
    client.expire(&session);
    releases.broken_better.store(true, Ordering::SeqCst);
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(eventually(|| client.marked(movie, BETTER_HASH)).await);
    releases.broken_better.store(false, Ordering::SeqCst);
    for _ in 0..2 {
        let response = client.own_stream(movie, &session).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    assert_eq!(asked(releases, BETTER), 2);
    assert_eq!(asked(releases, WORKING), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_asks_again_for_a_release_that_did_not_open_for_now() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    releases.ready_better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(BETTER));
    client.expire(&session);
    releases.busy_better.store(true, Ordering::SeqCst);
    for asks in [2, 3] {
        let response = client.own_stream(movie, &session).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(asked(releases, BETTER), asks);
    }
    releases.busy_better.store(false, Ordering::SeqCst);
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(data(response).await.len(), CLIP.len());
    assert_eq!(asked(releases, WORKING), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_gets_no_file_when_the_new_link_of_another_playback_failed() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.spare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    client.expire(&session);
    let harness = &client.harness;
    let renewed = harness
        .play
        .open(&harness.meta, movie, client.taste(), web::now())
        .await
        .expect("an open")
        .0;
    assert_eq!(asked(releases, WORKING), 2);
    harness.play.fail(&renewed, "a test");
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(client.plays(movie).await, json!(SPARE));
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(asked(releases, WORKING), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_does_not_wait_for_another_open_of_the_item() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.open_release(movie).idle();
    releases.stuck_search.store(true, Ordering::SeqCst);
    let harness = &client.harness;
    let other = harness
        .play
        .start(&harness.meta, movie, client.taste(), web::now());
    let own = async {
        assert!(eventually(|| releases.searches_started.load(Ordering::SeqCst) == 2).await);
        client.expire(&session);
        client.own_stream(movie, &session).await
    };
    tokio::select! {
        _ = other => panic!("the other open ended"),
        response = own => {
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(data(response).await.len(), CLIP.len());
        }
    }
    assert_eq!(asked(releases, WORKING), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_request_of_a_session_does_not_search() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    let session = client.fallback(movie).await;
    client.expire(&session);
    assert_eq!(
        client.own_stream(movie, &session).await.status(),
        StatusCode::OK
    );
    client.own_release(&session).await.idle();
    client.open_release(movie).idle();
    client.ping(&session).await;
    releases.ready_better.store(true, Ordering::SeqCst);
    let response = client.own_stream(movie, &session).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(data(response).await.len(), CLIP.len());
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(asked(releases, BETTER), 0);
    assert_eq!(client.open_release(movie).release.title, WORKING);
    assert!(client.waits_with(movie).is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_of_another_item_does_not_keep_a_fallback_in_use() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.rested_fallback(movie).await;
    let episode = ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: 1,
    };
    let (_, other) = client.session(episode, &direct_profile()).await;
    assert_eq!(other["Name"], json!(WORKING));
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_playback_with_another_taste_does_not_keep_a_fallback_in_use() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    let movie = ItemKey::Movie(ARRIVAL);
    client.fallback(movie).await;
    client.speaks(crabby_config::Language::De).await;
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 2);
    client.end(&session);
    let german = Taste {
        language: crabby_config::Language::De,
        ..client.taste()
    };
    client
        .harness
        .play
        .known(movie, german)
        .expect("an open release")
        .rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transcode_that_changed_to_a_fallback_keeps_it_when_the_better_one_is_ready() {
    let client = flaky_client().await;
    let releases = &client.harness.releases;
    releases.better.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let mut encoded = segment_profile("ts");
    encoded["AllowVideoStreamCopy"] = json!(false);
    encoded["AllowAudioStreamCopy"] = json!(false);
    let (transcode, source) = client.session(movie, &encoded).await;
    assert_eq!(source["Name"], json!(FLAKY));
    client.watch(movie, &source).await;
    assert!(eventually(|| client.marked(movie, FLAKY_HASH)).await);
    let (session, again) = client.session(movie, &direct_profile()).await;
    assert_eq!(again["Name"], json!(WORKING));
    assert!(client.open_release(movie).is_fallback());
    client.end(&session);
    client.open_release(movie).rest();
    releases.ready_better.store(true, Ordering::SeqCst);
    let (kept, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    client.end(&kept);
    client.end(&transcode);
    client.open_release(movie).rest();
    assert_eq!(client.plays(movie).await, json!(BETTER));
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_release_opens_after_a_restart_without_a_search() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    let releases = &client.harness.releases;
    assert_eq!(releases.searched().len(), 1);
    let restarted = Playback::new(Arc::clone(releases), Arc::clone(&client.harness.store));
    let taste = Viewer::new(client.harness.user.clone()).taste();
    let opened = restarted
        .open(&client.harness.meta, movie, taste, crate::web::now())
        .await
        .expect("an open")
        .0;
    assert_eq!(opened.release.title, WORKING);
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_the_details_preloads_the_release() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
    let releases = &client.harness.releases;
    let taste = Viewer::new(client.harness.user.clone()).taste();
    assert!(eventually(|| client.harness.play.known(movie, taste).is_some()).await);
    assert_eq!(releases.opens.load(Ordering::SeqCst), 2);
    let (status, _) = client.info(movie, &direct_profile()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(releases.opens.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_the_details_starts_the_subtitle_search_that_playback_uses() {
    let (client, searches, _) = external_client().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
    assert!(eventually(|| searches.load(Ordering::Relaxed) == 1).await);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&source).is_some());
    assert_eq!(searches.load(Ordering::Relaxed), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn browsing_runs_one_subtitle_search_at_a_time() {
    let (client, searches, _, gate) = gated_client(Failing::Slow, SourceName::Gestdown, None).await;
    let details = |movie| {
        let client = &client;
        async move {
            let answer = client
                .fetch(
                    "GET",
                    &format!("/Items/{}", id(ItemKey::Movie(movie))),
                    None,
                )
                .await;
            assert_eq!(answer.status(), StatusCode::OK);
        }
    };
    details(ARRIVAL).await;
    assert!(eventually(|| searches.load(Ordering::Relaxed) == 1).await);
    details(BRAVE).await;
    tokio::time::sleep(POLL_PAUSE).await;
    assert_eq!(searches.load(Ordering::Relaxed), 1);
    gate.add_permits(1);
    for _ in 0..POLL_ROUNDS {
        details(BRAVE).await;
        if searches.load(Ordering::Relaxed) == 2 {
            break;
        }
        tokio::time::sleep(POLL_PAUSE).await;
    }
    assert_eq!(searches.load(Ordering::Relaxed), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preloaded_release_starts_without_a_round_trip() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let details = client
        .fetch("GET", &format!("/Items/{}", id(movie)), None)
        .await;
    assert_eq!(details.status(), StatusCode::OK);
    let releases = &client.harness.releases;
    let taste = Viewer::new(client.harness.user.clone()).taste();
    assert!(eventually(|| client.harness.play.known(movie, taste).is_some()).await);
    let fetches = settled(&releases.fetches).await;
    assert!(fetches > 0);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(releases.opens.load(Ordering::SeqCst), 2);
    assert_eq!(releases.fetches.load(Ordering::SeqCst), fetches);
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_near_the_end_preloads_the_next_episode() {
    let client = Client::new().await;
    let first = ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: 1,
    };
    let (session, _) = client.session(first, &json!({})).await;
    let near = CLIP_SECONDS * TICKS_PER_SECOND * NEAR_END_TENTHS / TENTHS;
    let report = json!({"ItemId": id(first), "PlaySessionId": session, "PositionTicks": near});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &report).await,
        StatusCode::NO_CONTENT
    );
    let next = Wanted::Episode {
        season: 1,
        episode: 2,
        absolute: None,
    };
    let releases = &client.harness.releases;
    let searched_next = || {
        releases
            .searched()
            .iter()
            .filter(|(query, _)| query.wanted == next)
            .count()
    };
    assert!(eventually(|| searched_next() == 1).await);
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &report).await,
        StatusCode::NO_CONTENT
    );
    tokio::time::sleep(POLL_PAUSE).await;
    assert_eq!(searched_next(), 1);
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("the session");
    assert!(!play.claim_next_preload());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_episode_list_shows_the_progress_against_the_played_file() {
    let client = Client::new().await;
    let first = ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: 1,
    };
    let (session, _) = client.session(first, &json!({})).await;
    let middle = CLIP_SECONDS / 2 * TICKS_PER_SECOND;
    let report = json!({"ItemId": id(first), "PlaySessionId": session, "PositionTicks": middle});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &report).await,
        StatusCode::NO_CONTENT
    );
    let show = id(ItemKey::Show(COASTLINE));
    let response = client
        .fetch("GET", &format!("/Shows/{show}/Episodes?Season=1"), None)
        .await;
    let episodes: Value = serde_json::from_slice(&data(response).await).expect("the episodes");
    let user_data = &episodes["Items"][0]["UserData"];
    assert_eq!(user_data["PlaybackPositionTicks"], json!(middle));
    let percentage = user_data["PlayedPercentage"]
        .as_f64()
        .expect("a percentage");
    let half = 50.0;
    let tolerance = 5.0;
    assert!((percentage - half).abs() < tolerance, "{percentage}");
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_without_a_session_use_the_stored_file_runtime() {
    let client = Client::new().await;
    let first = ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: 1,
    };
    let (session, _) = client.session(first, &json!({})).await;
    let middle = CLIP_SECONDS / 2 * TICKS_PER_SECOND;
    let report = json!({"ItemId": id(first), "PlaySessionId": session, "PositionTicks": middle});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &report).await,
        StatusCode::NO_CONTENT
    );
    let file_runtime = client
        .watch_state(first)
        .and_then(|state| state.runtime_ticks)
        .expect("the file runtime");
    assert!(client.harness.play.end(&session, client.harness.user.id));
    let alone = json!({"ItemId": id(first), "PositionTicks": middle});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &alone).await,
        StatusCode::NO_CONTENT
    );
    let state = client.watch_state(first).expect("a state");
    assert_eq!(state.position_ticks, middle);
    assert_eq!(state.runtime_ticks, Some(file_runtime));
    let near_end = file_runtime * NEAR_END_TENTHS / TENTHS;
    let stopped = json!({"ItemId": id(first), "PositionTicks": near_end});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &stopped).await,
        StatusCode::NO_CONTENT
    );
    let state = client.watch_state(first).expect("a state");
    assert!(state.played);
    assert_eq!(state.runtime_ticks, Some(file_runtime));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_direct_play_report_without_a_session_preloads_the_next_episode() {
    let client = Client::new().await;
    let first = ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: 1,
    };
    client.session(first, &direct_profile()).await;
    let near = CLIP_SECONDS * TICKS_PER_SECOND * NEAR_END_TENTHS / TENTHS;
    let report = json!({"ItemId": id(first), "PositionTicks": near});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &report).await,
        StatusCode::NO_CONTENT
    );
    let next = Wanted::Episode {
        season: 1,
        episode: 2,
        absolute: None,
    };
    let releases = &client.harness.releases;
    assert!(
        eventually(|| releases
            .searched()
            .iter()
            .any(|(query, _)| query.wanted == next))
        .await
    );
}

async fn flaky_client() -> Client {
    let client = Client::new().await;
    client.harness.releases.flaky.store(true, Ordering::SeqCst);
    client
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_release_changes_to_the_next_candidate_during_a_transcode() {
    let client = flaky_client().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let mut encoded = segment_profile("ts");
    encoded["AllowVideoStreamCopy"] = json!(false);
    encoded["AllowAudioStreamCopy"] = json!(false);
    let (session, source) = client.session(movie, &encoded).await;
    assert_eq!(source["Name"], json!(FLAKY));
    client.watch(movie, &source).await;
    let releases = &client.harness.releases;
    assert_eq!(releases.searched().len(), 1);
    assert!(eventually(|| client.marked(movie, FLAKY_HASH)).await);
    releases.take_kept();
    client.age_leases(&session);
    client.ping(&session).await;
    assert!(releases.take_kept().iter().any(|title| title == WORKING));
    let (_, again) = client.session(movie, &encoded).await;
    assert_eq!(again["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_link_of_a_remux_reopens_the_same_release() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.expiring.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert_eq!(source["Name"], json!(EXPIRING));
    let url = source["TranscodingUrl"]
        .as_str()
        .expect("a transcoding URL");
    let master = text(client.fetch("GET", url, None).await).await;
    let main = lines(&master)[0].to_owned();
    let base = format!("/videos/{}/", id(movie));
    let playlist = text(client.fetch("GET", &format!("{base}{main}"), None).await).await;
    let segments = lines(&playlist);
    assert!(!segments.is_empty());
    let opens = releases.opens.load(Ordering::SeqCst);
    for (index, segment) in segments.iter().enumerate() {
        let response = client.fetch("GET", &format!("{base}{segment}"), None).await;
        assert_eq!(response.status(), StatusCode::OK, "segment {index}");
        let body = data(response).await;
        assert_eq!(body.first(), Some(&TRANSPORT_SYNC), "segment {index}");
    }
    assert_eq!(releases.opens.load(Ordering::SeqCst), opens + 1);
    assert!(!client.marked(movie, EXPIRING_HASH));
    assert_eq!(releases.searched().len(), 1);
    assert_eq!(releases.forgotten(), vec![EXPIRING.to_owned()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_link_of_a_direct_play_is_forgotten_and_opened_again() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.expiring.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(EXPIRING));
    let opens = releases.opens.load(Ordering::SeqCst);
    let response = client.direct(movie).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        axum::body::to_bytes(response.into_body(), BODY_LIMIT)
            .await
            .is_err()
    );
    assert!(eventually(|| releases.forgotten() == vec![EXPIRING.to_owned()]).await);
    let again = client.direct(movie).await;
    assert_eq!(again.status(), StatusCode::OK);
    let body = axum::body::to_bytes(again.into_body(), BODY_LIMIT)
        .await
        .expect("the whole clip");
    assert_eq!(body.len(), CLIP.len());
    assert_eq!(releases.opens.load(Ordering::SeqCst), opens + 1);
    assert!(!client.marked(movie, EXPIRING_HASH));
}

fn mark(movie: ItemKey, hash: &str) -> String {
    format!("{}:{hash}", id(movie))
}

impl Client {
    async fn watch(&self, movie: ItemKey, source: &Value) {
        let url = source["TranscodingUrl"]
            .as_str()
            .expect("a transcoding URL");
        let master = text(self.fetch("GET", url, None).await).await;
        let main = lines(&master)[0].to_owned();
        let base = format!("/videos/{}/", id(movie));
        let playlist = text(self.fetch("GET", &format!("{base}{main}"), None).await).await;
        let segments = lines(&playlist);
        assert!(!segments.is_empty());
        for (index, segment) in segments.iter().enumerate() {
            let response = self.fetch("GET", &format!("{base}{segment}"), None).await;
            assert_eq!(response.status(), StatusCode::OK, "segment {index}");
            let body = data(response).await;
            assert_eq!(body.first(), Some(&TRANSPORT_SYNC), "segment {index}");
        }
    }

    async fn own_release(&self, session: &str) -> Arc<crate::play::Opened<Clip>> {
        let harness = &self.harness;
        let play = harness
            .play
            .session(session, harness.user.id, web::now())
            .expect("the session");
        harness
            .play
            .resume(&play, web::now())
            .await
            .expect("the release of the session")
    }

    async fn own_stream(&self, movie: ItemKey, session: &str) -> Response {
        let item = id(movie);
        let path = format!(
            "/Videos/{item}/stream.mkv?Static=true&MediaSourceId={item}&PlaySessionId={session}"
        );
        self.fetch("GET", &path, None).await
    }

    fn age_leases(&self, session: &str) {
        let harness = &self.harness;
        let play = harness
            .play
            .session(session, harness.user.id, web::now())
            .expect("the session");
        play.opened.age_lease();
        play.active().age_lease();
    }

    async fn ping(&self, session: &str) {
        let ping = self
            .fetch(
                "POST",
                &format!("/Sessions/Playing/Ping?playSessionId={session}"),
                None,
            )
            .await;
        assert_eq!(ping.status(), StatusCode::NO_CONTENT);
    }

    fn marked(&self, movie: ItemKey, hash: &str) -> bool {
        self.harness
            .app()
            .store()
            .failure(&mark(movie, hash), web::now())
            .expect("the failure marks")
            .is_some()
    }

    async fn direct(&self, movie: ItemKey) -> Response {
        self.fetch(
            "GET",
            &format!("/Videos/{}/stream?static=true", id(movie)),
            None,
        )
        .await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_direct_play_keeps_its_release_and_records_the_failure_for_the_next_open() {
    let client = flaky_client().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(FLAKY));
    let releases = &client.harness.releases;
    let opens = releases.opens.load(Ordering::SeqCst);
    let response = client.direct(movie).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        axum::body::to_bytes(response.into_body(), BODY_LIMIT)
            .await
            .is_err()
    );
    assert!(eventually(|| client.marked(movie, FLAKY_HASH)).await);
    let again = client.direct(movie).await;
    assert_eq!(again.status(), StatusCode::OK);
    drop(again);
    assert_eq!(releases.opens.load(Ordering::SeqCst), opens);
    let (_, next) = client.session(movie, &direct_profile()).await;
    assert_eq!(next["Name"], json!(WORKING));
    assert_eq!(releases.searched().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_reported_by_the_client_does_not_mark_the_release() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    let stopped = json!({
        "ItemId": id(movie),
        "PlaySessionId": session,
        "PositionTicks": TICKS_PER_SECOND,
        "Failed": true,
    });
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &stopped).await,
        StatusCode::NO_CONTENT
    );
    let (_, again) = client.session(movie, &direct_profile()).await;
    assert_eq!(again["Name"], json!(WORKING));
    assert_eq!(client.harness.releases.searched().len(), 1);
    assert!(!client.marked(movie, WORKING_HASH));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_marked_release_is_tried_last_and_a_dead_link_is_marked() {
    let client = flaky_client().await;
    let movie = ItemKey::Movie(ARRIVAL);
    client
        .harness
        .app()
        .store()
        .mark_failure(
            &mark(movie, FLAKY_HASH),
            "a test",
            web::now() + MARK_SECONDS,
        )
        .await
        .expect("a failure mark");
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(WORKING));
    assert!(eventually(|| client.marked(movie, BROKEN_HASH)).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_just_after_the_end_does_not_resume_a_played_item() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let runtime = ARRIVAL_MINUTES * SECONDS_PER_MINUTE * TICKS_PER_SECOND;
    let end = json!({"ItemId": id(movie), "PositionTicks": runtime});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &end).await,
        StatusCode::NO_CONTENT
    );
    let paused = json!({"ItemId": id(movie), "PositionTicks": runtime * NEAR_END_TENTHS / TENTHS});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &paused).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &end).await,
        StatusCode::NO_CONTENT
    );
    let state = client.watch_state(movie).expect("a state");
    assert!(state.played);
    assert_eq!(state.position_ticks, 0);
    assert_eq!(state.play_count, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stop_of_a_rewatch_is_recorded() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let runtime = ARRIVAL_MINUTES * SECONDS_PER_MINUTE * TICKS_PER_SECOND;
    let earlier = web::now() - SECONDS_PER_HOUR;
    client
        .harness
        .app()
        .store()
        .set_watch_state(
            client.harness.user.id,
            &id(movie),
            crabby_store::WatchState {
                position_ticks: 0,
                played: true,
                play_count: 1,
                last_played: Some(earlier),
                runtime_ticks: None,
            },
        )
        .expect("a stored state");
    let near_end =
        json!({"ItemId": id(movie), "PositionTicks": runtime * NEAR_END_TENTHS / TENTHS});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &near_end).await,
        StatusCode::NO_CONTENT
    );
    let end = json!({"ItemId": id(movie), "PositionTicks": runtime});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &end).await,
        StatusCode::NO_CONTENT
    );
    let state = client.watch_state(movie).expect("a state");
    assert!(state.played);
    assert_eq!(state.position_ticks, 0);
    assert_eq!(state.play_count, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_after_the_encoding_is_deleted_is_recorded() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, _) = client.session(movie, &transcode_profile()).await;
    let deleted = client
        .fetch(
            "DELETE",
            &format!("/Videos/ActiveEncodings?playSessionId={session}"),
            None,
        )
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    let end = CLIP_SECONDS * TICKS_PER_SECOND;
    let stopped = json!({"ItemId": id(movie), "PlaySessionId": session, "PositionTicks": end});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &stopped).await,
        StatusCode::NO_CONTENT
    );
    assert!(client.watch_state(movie).expect("a state").played);
    let middle = ARRIVAL_MINUTES * SECONDS_PER_MINUTE * TICKS_PER_SECOND / 2;
    let late = json!({"ItemId": id(movie), "PlaySessionId": session, "PositionTicks": middle});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &late).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        client.watch_state(movie).expect("a state").position_ticks,
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_without_a_session_use_the_known_runtime() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let runtime = ARRIVAL_MINUTES * SECONDS_PER_MINUTE * TICKS_PER_SECOND;
    let middle = json!({"ItemId": id(movie), "PositionTicks": runtime / 2});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &middle).await,
        StatusCode::NO_CONTENT
    );
    let failed = json!({"ItemId": id(movie), "PositionTicks": 1, "Failed": true});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &failed).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        client.watch_state(movie).expect("a state").position_ticks,
        runtime / 2
    );
    let late =
        json!({"ItemId": id(movie), "PositionTicks": runtime * NEAR_END_TENTHS / TENTHS + 1});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &late).await,
        StatusCode::NO_CONTENT
    );
    let state = client.watch_state(movie).expect("a state");
    assert!(state.played);
    assert_eq!(state.position_ticks, 0);

    let other = ItemKey::Movie(BRAVE);
    let silent = json!({"ItemId": id(other)});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &silent).await,
        StatusCode::NO_CONTENT
    );
    assert!(client.watch_state(other).expect("a state").played);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_session_ignores_late_reports_and_other_items() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let user = client.harness.user.id;
    let (session, _) = client.session(movie, &direct_profile()).await;
    let elsewhere =
        json!({"ItemId": id(ItemKey::Movie(BRAVE)), "PlaySessionId": session, "PositionTicks": 1});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &elsewhere).await,
        StatusCode::NO_CONTENT
    );
    assert!(
        client
            .harness
            .play
            .session(&session, user, web::now())
            .is_some()
    );
    let end = CLIP_SECONDS * TICKS_PER_SECOND;
    let stopped = json!({"ItemId": id(movie), "PlaySessionId": session, "PositionTicks": end});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &stopped).await,
        StatusCode::NO_CONTENT
    );
    let middle = ARRIVAL_MINUTES * SECONDS_PER_MINUTE * TICKS_PER_SECOND / 2;
    let late = json!({"ItemId": id(movie), "PlaySessionId": session, "PositionTicks": middle});
    assert_eq!(
        client.report("/Sessions/Playing/Progress", &late).await,
        StatusCode::NO_CONTENT
    );
    let state = client.watch_state(movie).expect("a state");
    assert!(state.played);
    assert_eq!(state.position_ticks, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_the_active_encoding_keeps_the_session() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let user = client.harness.user.id;
    let (session, source) = client.session(movie, &transcode_profile()).await;
    let url = source["TranscodingUrl"]
        .as_str()
        .expect("a transcoding URL");
    let master = text(client.fetch("GET", url, None).await).await;
    let main = lines(&master)[0].to_owned();
    let base = format!("/videos/{}/", id(movie));
    let playlist = text(client.fetch("GET", &format!("{base}{main}"), None).await).await;
    let first = lines(&playlist)[0].to_owned();
    let segment = client.fetch("GET", &format!("{base}{first}"), None).await;
    assert_eq!(segment.status(), StatusCode::OK);
    let play = client
        .harness
        .play
        .session(&session, user, web::now())
        .expect("a session");
    assert!(play.transcoding());
    let response = client
        .fetch(
            "DELETE",
            &format!("/Videos/ActiveEncodings?deviceId=web-1&playSessionId={session}"),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(eventually(|| !play.transcoding()).await);
    assert!(
        client
            .harness
            .play
            .session(&session, user, web::now())
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn media_segments_come_from_the_stored_results_of_a_file_of_the_same_length() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["HasSegments"], json!(true));
    let runtime = source["RunTimeTicks"].as_i64().expect("a runtime");
    let client = &client;
    let stored = |duration: i64| {
        let value = json!({
            "Rule": crate::marks::RULE_VERSION,
            "Duration": duration / TICKS_PER_MILLISECOND,
            "Segments": [["Intro", 1000, 2000], ["Outro", 4000, 5000]],
        });
        client
            .harness
            .app()
            .store()
            .put_segments(&item, value.to_string().into_bytes().into(), web::now())
            .expect("stored segments");
    };
    let list = |query: &str| {
        let path = format!("/MediaSegments/{item}{query}");
        async move { body_json(client.fetch("GET", &path, None).await).await }
    };
    stored(runtime);
    let all = list("").await;
    assert_eq!(all["TotalRecordCount"], json!(2));
    assert_eq!(all["Items"][0]["Type"], json!("Intro"));
    assert_eq!(all["Items"][0]["ItemId"], json!(item));
    assert_eq!(all["Items"][0]["StartTicks"], json!(TICKS_PER_SECOND));
    assert_eq!(all["Items"][1]["EndTicks"], json!(5 * TICKS_PER_SECOND));
    assert_ne!(all["Items"][0]["Id"], all["Items"][1]["Id"]);
    let outros = list("?includeSegmentTypes=Outro").await;
    assert_eq!(outros["TotalRecordCount"], json!(1));
    assert_eq!(outros["Items"][0]["Type"], json!("Outro"));
    assert_eq!(outros["Items"][0]["Id"], all["Items"][1]["Id"]);
    stored(runtime + LONGER_FILE_SECONDS * TICKS_PER_SECOND);
    let looked_up = list("").await;
    assert_eq!(looked_up["TotalRecordCount"], json!(2), "{looked_up}");
    assert_eq!(
        looked_up["Items"][0]["StartTicks"],
        json!(SKIP_INTRO.0 * TICKS_PER_MILLISECOND)
    );
    assert_eq!(looked_up["Items"][1]["Type"], json!("Outro"));
    assert_eq!(looked_up["Items"][1]["EndTicks"], json!(runtime));
}

#[tokio::test(flavor = "multi_thread")]
async fn media_segments_of_an_episode_come_from_theintrodb() {
    let client = Client::new().await;
    let episode = ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: 1,
    };
    client.session(episode, &direct_profile()).await;
    let path = format!("/MediaSegments/{}", id(episode));
    let found = body_json(client.fetch("GET", &path, None).await).await;
    assert_eq!(found["TotalRecordCount"], json!(1), "{found}");
    assert_eq!(found["Items"][0]["Type"], json!("Intro"));
    assert_eq!(
        found["Items"][0]["EndTicks"],
        json!(SKIP_INTRO.1 * TICKS_PER_MILLISECOND)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_theintrodb_lookup_keeps_the_stored_segments() {
    let client = Client::new().await;
    client.harness.segments_down.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &direct_profile()).await;
    let runtime = source["RunTimeTicks"].as_i64().expect("a runtime");
    let value = json!({
        "Rule": crate::marks::RULE_VERSION,
        "Duration": runtime / TICKS_PER_MILLISECOND,
        "Segments": [["Intro", 1000, 2000]],
        "Checked": 0,
    });
    client
        .harness
        .app()
        .store()
        .put_segments(&item, value.to_string().into_bytes().into(), web::now())
        .expect("stored segments");
    let path = format!("/MediaSegments/{item}");
    let found = body_json(client.fetch("GET", &path, None).await).await;
    assert_eq!(found["TotalRecordCount"], json!(1), "{found}");
    assert_eq!(found["Items"][0]["StartTicks"], json!(TICKS_PER_SECOND));
    assert_eq!(client.harness.segment_calls.load(Ordering::SeqCst), 1);
    let again = body_json(client.fetch("GET", &path, None).await).await;
    assert_eq!(again["TotalRecordCount"], json!(1), "{again}");
    assert_eq!(client.harness.segment_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_own_session_with_an_expired_link_gets_the_same_file_again() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.expiring.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(EXPIRING));
    let item = id(movie);
    let path = format!(
        "/Videos/{item}/stream.mkv?Static=true&MediaSourceId={item}&PlaySessionId={session}"
    );
    let opens = releases.opens.load(Ordering::SeqCst);
    let response = client.fetch("GET", &path, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        axum::body::to_bytes(response.into_body(), BODY_LIMIT)
            .await
            .is_err()
    );
    assert!(eventually(|| releases.forgotten() == vec![EXPIRING.to_owned()]).await);
    let again = client.fetch("GET", &path, None).await;
    assert_eq!(again.status(), StatusCode::OK);
    let body = axum::body::to_bytes(again.into_body(), BODY_LIMIT)
        .await
        .expect("the whole clip");
    assert_eq!(body.len(), CLIP.len());
    assert_eq!(releases.opens.load(Ordering::SeqCst), opens + 1);
    assert!(client.open_release(movie).expired());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_expires_before_the_probe_is_renewed_once() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.expiring.store(true, Ordering::SeqCst);
    releases.probe_expiring.store(true, Ordering::SeqCst);
    let (_, source) = client
        .session(ItemKey::Movie(ARRIVAL), &direct_profile())
        .await;
    assert_eq!(source["Name"], json!(EXPIRING));
    assert_eq!(releases.forgotten(), vec![EXPIRING.to_owned()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_own_session_with_an_expired_link_gets_no_other_file() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.expiring.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, source) = client.session(movie, &direct_profile()).await;
    assert_eq!(source["Name"], json!(EXPIRING));
    let item = id(movie);
    let path = format!(
        "/Videos/{item}/stream.mkv?Static=true&MediaSourceId={item}&PlaySessionId={session}"
    );
    let response = client.fetch("GET", &path, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        axum::body::to_bytes(response.into_body(), BODY_LIMIT)
            .await
            .is_err()
    );
    assert!(eventually(|| releases.forgotten() == vec![EXPIRING.to_owned()]).await);
    releases.vanishing.store(true, Ordering::SeqCst);
    let again = client.fetch("GET", &path, None).await;
    assert_eq!(again.status(), StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_expires_at_each_probe_is_renewed_only_once() {
    let client = Client::new().await;
    let releases = &client.harness.releases;
    releases.expiring.store(true, Ordering::SeqCst);
    releases.always_expiring.store(true, Ordering::SeqCst);
    let _ = client
        .info(ItemKey::Movie(ARRIVAL), &direct_profile())
        .await;
    assert_eq!(
        releases.forgotten(),
        vec![EXPIRING.to_owned(), EXPIRING.to_owned()]
    );
}

const EXTERNAL_RELEASE: &str = "Arrival.Test.2016.1080p.WEB-DL-GRP";
const WEAK_RELEASE: &str = "Other.Film.DVDRip-NONE";
const EXTERNAL_TEXT: &str = "1\r\n00:00:01,000 --> 00:00:02,000\r\nExternal line\r\n";
const EXTERNAL_INDEX: usize = ATTACHMENT_INDEX + 1;
const TEST_RANGE_BYTES: u64 = 1_000;
static BLANK: [u8; CLIP.len()] = [0; CLIP.len()];
const BACKGROUND_READ_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const TIMED_LINES: u64 = 60;
const TIMED_LINE_MS: u64 = 800;
const FIRST_LINE_MS: u64 = 1_000;
const BD_DELAY_MS: u64 = 1_010;
const LINE_GAP_SEED: u64 = 0x9e37_79b9_7f4a_7c15;
const MIN_LINE_GAP_MS: u64 = 1_200;
const LINE_GAP_SPREAD_MS: u64 = 4_000;
const MILLISECONDS_PER_SECOND: u64 = 1_000;
const CLOCK_SECONDS_PER_MINUTE: u64 = 60;
const MINUTES_PER_HOUR: u64 = 60;
const UNUSED_EXTERNAL_INDEX: usize = EXTERNAL_INDEX + 1;

struct Subtitles {
    searches: Arc<AtomicUsize>,
    downloads: Arc<AtomicUsize>,
    failing: Failing,
    source: SourceName,
    text: Option<String>,
    gate: Arc<tokio::sync::Semaphore>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Failing {
    Nothing,
    Search,
    Download,
    Weak,
    Slow,
}

impl Provider for Subtitles {
    fn name(&self) -> SourceName {
        self.source
    }

    fn paused_for(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }

    fn search<'a>(
        &'a self,
        query: &'a SubtitleQuery<'a>,
    ) -> BoxFuture<'a, Result<Vec<Candidate>, crabby_subtitles::Error>> {
        self.searches.fetch_add(1, Ordering::Relaxed);
        let weak = self.failing == Failing::Weak;
        let candidate = Candidate {
            source: self.source,
            id: "external".to_owned(),
            language: query.language,
            hearing_impaired: false,
            forced: false,
            releases: vec![if weak { WEAK_RELEASE } else { EXTERNAL_RELEASE }.to_owned()],
            resolutions: Vec::new(),
            matches: if weak {
                Matches::of(&[Match::Title])
            } else {
                Matches::EMPTY
            },
            hash_verifiable: false,
        };
        let broken = self.failing == Failing::Search;
        let slow = self.failing == Failing::Slow;
        let gate = Arc::clone(&self.gate);
        Box::pin(async move {
            if slow {
                let _ = gate.acquire().await;
            }
            if broken {
                return Err(crabby_subtitles::Error::Status(StatusCode::BAD_GATEWAY));
            }
            Ok(vec![candidate])
        })
    }

    fn download<'a>(
        &'a self,
        _candidate: &'a Candidate,
        video: &'a Video,
    ) -> BoxFuture<'a, Result<Subtitle, crabby_subtitles::Error>> {
        self.downloads.fetch_add(1, Ordering::Relaxed);
        let text: &[u8] = if self.failing == Failing::Download {
            b"<html>limit</html>"
        } else {
            self.text.as_deref().unwrap_or(EXTERNAL_TEXT).as_bytes()
        };
        Box::pin(async move { read_download(text, video) })
    }
}

async fn external_client() -> (Client, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    subtitle_client(Failing::Nothing).await
}

async fn subtitle_client(failing: Failing) -> (Client, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    source_client(failing, SourceName::Gestdown).await
}

async fn source_client(
    failing: Failing,
    source: SourceName,
) -> (Client, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    text_client(failing, source, None).await
}

async fn text_client(
    failing: Failing,
    source: SourceName,
    text: Option<String>,
) -> (Client, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (client, searches, downloads, _) = gated_client(failing, source, text).await;
    (client, searches, downloads)
}

async fn gated_client(
    failing: Failing,
    source: SourceName,
    text: Option<String>,
) -> (
    Client,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    Arc<tokio::sync::Semaphore>,
) {
    let mut client = Client::new().await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let searches = Arc::new(AtomicUsize::new(0));
    let downloads = Arc::new(AtomicUsize::new(0));
    client.harness.subtitles = Arc::new(subtitle_service(
        &client,
        Subtitles {
            searches: Arc::clone(&searches),
            downloads: Arc::clone(&downloads),
            failing,
            source,
            text,
            gate: Arc::clone(&gate),
        },
    ));
    (client, searches, downloads, gate)
}

fn subtitle_service(client: &Client, provider: Subtitles) -> External {
    External::new(Service::new(
        vec![Box::new(provider)],
        Thresholds::from_settings(),
    ))
    .stored(Arc::clone(&client.harness.store))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_with_a_resume_point_looks_up_the_segments_and_the_subtitle() {
    let (client, _, downloads) = external_client().await;
    client.speaks(crabby_config::Language::De).await;
    let movie = ItemKey::Movie(ARRIVAL);
    let (session, _) = client.session(movie, &segment_profile("ts")).await;
    assert_eq!(client.harness.segment_calls.load(Ordering::SeqCst), 0);
    assert_eq!(downloads.load(Ordering::Relaxed), 0);
    let middle = CLIP_SECONDS / 2 * TICKS_PER_SECOND;
    let stopped = json!({"ItemId": id(movie), "PlaySessionId": session, "PositionTicks": middle});
    assert_eq!(
        client.report("/Sessions/Playing/Stopped", &stopped).await,
        StatusCode::NO_CONTENT
    );
    assert!(eventually(|| client.harness.segment_calls.load(Ordering::SeqCst) == 1).await);
    assert!(eventually(|| downloads.load(Ordering::Relaxed) == 1).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_downloaded_subtitle_is_used_again_after_a_restart() {
    let (mut client, _, downloads) = external_client().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&source).is_some());
    let path = format!("/Videos/{item}/{item}/Subtitles/{EXTERNAL_INDEX}/Stream.srt");
    assert!(
        text(client.fetch("GET", &path, None).await)
            .await
            .contains("External line")
    );
    assert_eq!(downloads.load(Ordering::Relaxed), 1);
    let searches = Arc::new(AtomicUsize::new(0));
    let restarted = Arc::new(AtomicUsize::new(0));
    client.harness.subtitles = Arc::new(subtitle_service(
        &client,
        Subtitles {
            searches: Arc::clone(&searches),
            downloads: Arc::clone(&restarted),
            failing: Failing::Search,
            source: SourceName::Gestdown,
            text: None,
            gate: Arc::new(tokio::sync::Semaphore::new(0)),
        },
    ));
    let (_, again) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&again).is_some());
    assert!(
        text(client.fetch("GET", &path, None).await)
            .await
            .contains("External line")
    );
    assert_eq!(restarted.load(Ordering::Relaxed), 0);
    assert_eq!(searches.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_release_is_not_opened_again_from_the_saved_choice() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let releases = &client.harness.releases;
    let taste = Viewer::new(client.harness.user.clone()).taste();
    let first = Playback::new(Arc::clone(releases), Arc::clone(&client.harness.store));
    let opened = first
        .open(&client.harness.meta, movie, taste, crate::web::now())
        .await
        .expect("an open")
        .0;
    assert_eq!(releases.searched().len(), 1);
    let store = &client.harness.store;
    assert!(crate::picked::load(store, movie, taste).is_some());
    first.fail(&opened, "the download is gone");
    assert!(crate::picked::load(store, movie, taste).is_none());
    let restarted = Playback::new(Arc::clone(releases), Arc::clone(store));
    restarted
        .open(&client.harness.meta, movie, taste, crate::web::now())
        .await
        .expect("an open");
    assert_eq!(releases.searched().len(), 2);
}

#[tokio::test]
async fn a_weak_subtitle_is_used_again_only_for_a_while() {
    use crate::saved;
    let harness = Harness::new().await;
    let store = &harness.store;
    let movie = ItemKey::Movie(ARRIVAL);
    let identity = Identity::Torrent(InfoHash::parse(WORKING_HASH).expect("a hash"));
    let lifetime = 3600;
    let saved_at = 1_000_000;
    let later = saved_at + lifetime;
    for (language, weak) in [
        (crabby_config::Language::De, true),
        (crabby_config::Language::En, false),
    ] {
        let subtitle = saved::Subtitle {
            text: Bytes::from_static(b"1\n00:00:01,000 --> 00:00:02,000\nLine\n"),
            source: SourceName::OpenSubtitles,
            hearing_impaired: false,
            weak,
        };
        saved::save(store, (movie, language, &identity), &subtitle, saved_at);
        let key = (movie, language, &identity);
        assert!(saved::load(store, key, lifetime, later - 1).is_some());
        assert_eq!(saved::load(store, key, lifetime, later).is_some(), !weak);
    }
    let other = Identity::Torrent(InfoHash::parse(FLAKY_HASH).expect("a hash"));
    let nothing = (movie, crabby_config::Language::En, &other);
    saved::save_missing(store, nothing, saved_at);
    assert!(matches!(
        saved::load(store, nothing, lifetime, later - 1),
        Some(saved::Saved::Missing)
    ));
    assert!(saved::load(store, nothing, lifetime, later).is_none());
}

fn external_index(source: &Value) -> usize {
    source["MediaStreams"]
        .as_array()
        .expect("streams")
        .iter()
        .filter(|stream| stream["IsExternal"] != json!(true))
        .count()
}

fn external_stream(source: &Value) -> Option<Value> {
    source["MediaStreams"]
        .as_array()
        .expect("streams")
        .iter()
        .find(|stream| stream["IsExternal"] == json!(true))
        .cloned()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_external_subtitle_is_listed_and_served_as_a_whole_file() {
    let (client, searches, downloads) = external_client().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    let stream = external_stream(&source).expect("an external subtitle");
    assert_eq!(stream["Index"], json!(EXTERNAL_INDEX));
    let streams = source["MediaStreams"].as_array().expect("streams");
    for (position, listed) in streams.iter().enumerate() {
        assert_eq!(listed["Index"], json!(position));
    }
    assert_eq!(streams[ATTACHMENT_INDEX]["Type"], json!("Data"));
    assert_eq!(stream["Type"], json!("Subtitle"));
    assert_eq!(stream["Language"], json!("eng"));
    assert_eq!(stream["IsTextSubtitleStream"], json!(true));
    assert_eq!(stream["DeliveryMethod"], json!("External"));
    for field in REQUIRED_STREAM_FIELDS {
        assert!(stream.get(field).is_some(), "{field}");
    }
    let url = stream["DeliveryUrl"].as_str().expect("a delivery URL");
    assert!(
        url.contains(&format!("/Subtitles/{}/", EXTERNAL_INDEX)),
        "{url}"
    );
    let vtt = client
        .harness
        .send(Request::get(url).body(Body::empty()).expect("a request"))
        .await;
    assert_eq!(vtt.status(), StatusCode::OK);
    assert!(header_text(&vtt, header::CONTENT_TYPE).starts_with("text/vtt"));
    let vtt = text(vtt).await;
    assert!(vtt.starts_with("WEBVTT"), "{vtt}");
    assert!(vtt.contains("External line"), "{vtt}");
    let srt = text(
        client
            .fetch(
                "GET",
                &format!(
                    "/Videos/{item}/{item}/Subtitles/{}/Stream.srt",
                    EXTERNAL_INDEX
                ),
                None,
            )
            .await,
    )
    .await;
    assert!(srt.contains("00:00:01,000 --> 00:00:02,000"), "{srt}");
    assert!(srt.contains("External line"), "{srt}");
    let (_, again) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&again).is_some());
    assert_eq!(searches.load(Ordering::Relaxed), 1);
    assert_eq!(downloads.load(Ordering::Relaxed), 1);
    let unused = client
        .fetch(
            "GET",
            &format!("/Videos/{item}/{item}/Subtitles/{UNUSED_EXTERNAL_INDEX}/Stream.vtt"),
            None,
        )
        .await;
    assert_eq!(unused.status(), StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_renders_ass_gets_a_fansub_subtitle_as_ass() {
    let mut profile = segment_profile("ts");
    profile["DeviceProfile"]["SubtitleProfiles"] = json!([
        {"Format": "vtt", "Method": "External"},
        {"Format": "ass", "Method": "External"},
        {"Format": "ssa", "Method": "External"},
        {"Format": "vtt", "Method": "Hls"}
    ]);
    let (plain_client, _, _) = external_client().await;
    let (_, plain) = plain_client
        .session(ItemKey::Movie(ARRIVAL), &profile)
        .await;
    let stream = external_stream(&plain).expect("an external subtitle");
    assert_eq!(stream["Codec"], json!("subrip"));
    assert!(
        stream["DeliveryUrl"]
            .as_str()
            .is_some_and(|url| url.contains("/Stream.vtt"))
    );
    let (client, _, _) = source_client(Failing::Nothing, SourceName::TsukiHime).await;
    let (_, source) = client.session(ItemKey::Movie(ARRIVAL), &profile).await;
    let stream = external_stream(&source).expect("an external subtitle");
    assert_eq!(stream["Codec"], json!("ass"));
    assert_eq!(stream["DeliveryMethod"], json!("External"));
    assert_eq!(stream["IsTextSubtitleStream"], json!(true));
    let url = stream["DeliveryUrl"].as_str().expect("a delivery URL");
    assert!(url.contains("/Stream.ass"), "{url}");
    let ass = client
        .harness
        .send(Request::get(url).body(Body::empty()).expect("a request"))
        .await;
    assert_eq!(ass.status(), StatusCode::OK);
    assert!(header_text(&ass, header::CONTENT_TYPE).starts_with("text/x-ssa"));
    let ass = text(ass).await;
    assert!(ass.starts_with("[Script Info]"), "{ass}");
    assert!(ass.contains(",External line"), "{ass}");
    let (_, plain) = client
        .session(ItemKey::Movie(ARRIVAL), &segment_profile("ts"))
        .await;
    let stream = external_stream(&plain).expect("an external subtitle");
    assert_eq!(stream["Codec"], json!("subrip"));
    assert!(
        stream["DeliveryUrl"]
            .as_str()
            .is_some_and(|url| url.contains("/Stream.vtt"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_external_subtitle_can_be_chosen_by_its_index() {
    let (client, _, _) = external_client().await;
    let mut profile = segment_profile("ts");
    profile["SubtitleStreamIndex"] = json!(EXTERNAL_INDEX);
    let (_, source) = client.session(ItemKey::Movie(ARRIVAL), &profile).await;
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(EXTERNAL_INDEX));
    assert!(source.get("TranscodingUrl").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn without_sources_no_external_subtitle_is_listed() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&source).is_none());
    let response = client
        .fetch(
            "GET",
            &format!(
                "/Videos/{item}/{item}/Subtitles/{}/Stream.vtt",
                EXTERNAL_INDEX
            ),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_weak_subtitle_is_offered_when_the_file_has_none() {
    let (client, searches, downloads) = subtitle_client(Failing::Weak).await;
    client.harness.releases.bare.store(true, Ordering::SeqCst);
    client.speaks(crabby_config::Language::De).await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    let german = external_index(&source);
    let stream = external_stream(&source).expect("a weak external subtitle");
    assert_eq!(stream["Index"], json!(german));
    assert_eq!(stream["Language"], json!("ger"));
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(german));
    assert_eq!(source["MediaStreams"][german]["IsExternal"], json!(true));
    let response = client
        .fetch(
            "GET",
            &format!("/Videos/{item}/{item}/Subtitles/{german}/Stream.vtt"),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let vtt = text(response).await;
    assert!(vtt.contains("External line"), "{vtt}");
    assert_eq!(searches.load(Ordering::Relaxed), 1);
    assert_eq!(downloads.load(Ordering::Relaxed), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_weak_subtitle_is_not_offered_beside_a_readable_one() {
    let (client, _, downloads) = subtitle_client(Failing::Weak).await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    let english = source["MediaStreams"]
        .as_array()
        .expect("streams")
        .iter()
        .any(|stream| {
            stream["Index"] == json!(SUBTITLE_INDEX) && stream["Language"] == json!("eng")
        });
    assert!(english);
    assert!(external_stream(&source).is_none());
    client.speaks(crabby_config::Language::De).await;
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&source).is_none());
    let german = external_index(&source);
    let response = client
        .fetch(
            "GET",
            &format!("/Videos/{item}/{item}/Subtitles/{german}/Stream.vtt"),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let embedded = client
        .fetch(
            "GET",
            &format!("/Videos/{item}/{item}/Subtitles/{SUBTITLE_INDEX}/Stream.vtt"),
            None,
        )
        .await;
    assert_eq!(
        axum::body::to_bytes(response.into_body(), BODY_LIMIT)
            .await
            .expect("a body"),
        axum::body::to_bytes(embedded.into_body(), BODY_LIMIT)
            .await
            .expect("a body")
    );
    assert_eq!(downloads.load(Ordering::Relaxed), 0);
}

fn embedding_profile() -> Value {
    json!({
        "DeviceProfile": {
            "MaxStreamingBitrate": 120_000_000,
            "DirectPlayProfiles": [{"Container": "mkv", "Type": "Video", "VideoCodec": "h264"}],
            "TranscodingProfiles": [{
                "Container": "ts", "Type": "Video", "VideoCodec": "h264", "AudioCodec": "aac",
                "Protocol": "hls", "Context": "Streaming"
            }],
            "SubtitleProfiles": [
                {"Format": "srt", "Method": "Embed"},
                {"Format": "vtt", "Method": "External"}
            ],
        }
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_without_external_subtitles_ignores_a_kept_download() {
    let (client, _, downloads) = external_client().await;
    client.harness.releases.dubbed.store(true, Ordering::SeqCst);
    client.speaks(crabby_config::Language::De).await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    let german = external_index(&source);
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(german));
    assert_eq!(source["MediaStreams"][german]["IsExternal"], json!(true));
    let response = client
        .fetch(
            "GET",
            &format!("/Videos/{item}/{item}/Subtitles/{german}/Stream.vtt"),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(downloads.load(Ordering::Relaxed), 1);
    let mut embed_only = embedding_profile();
    embed_only["DeviceProfile"]["SubtitleProfiles"] = json!([{"Format": "srt", "Method": "Embed"}]);
    let (_, source) = client.session(movie, &embed_only).await;
    assert!(external_stream(&source).is_none());
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(SUBTITLE_INDEX));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whole_file_client_gets_the_external_subtitle_first() {
    let (client, _, downloads) = external_client().await;
    client.harness.releases.dubbed.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&source).is_some());
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(EXTERNAL_INDEX));
    let mut chosen = segment_profile("ts");
    chosen["SubtitleStreamIndex"] = json!(SUBTITLE_INDEX);
    let (_, source) = client.session(movie, &chosen).await;
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(SUBTITLE_INDEX));
    assert_eq!(downloads.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_embedding_client_keeps_the_subtitle_of_the_file() {
    let (client, _, _) = external_client().await;
    client.harness.releases.dubbed.store(true, Ordering::SeqCst);
    let (_, source) = client
        .session(ItemKey::Movie(ARRIVAL), &embedding_profile())
        .await;
    assert!(external_stream(&source).is_some());
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(SUBTITLE_INDEX));
    let embedded = source["MediaStreams"]
        .as_array()
        .expect("streams")
        .iter()
        .find(|stream| stream["Index"] == json!(SUBTITLE_INDEX))
        .expect("the subtitle of the file")
        .clone();
    assert_eq!(embedded["DeliveryMethod"], json!("Embed"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whole_file_client_falls_back_to_the_file_without_a_good_subtitle() {
    let (client, _, _) = subtitle_client(Failing::Weak).await;
    client.harness.releases.dubbed.store(true, Ordering::SeqCst);
    let (_, source) = client
        .session(ItemKey::Movie(ARRIVAL), &segment_profile("ts"))
        .await;
    assert!(external_stream(&source).is_none());
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(SUBTITLE_INDEX));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_search_is_remembered_for_a_while() {
    let (client, searches, _) = subtitle_client(Failing::Search).await;
    let movie = ItemKey::Movie(ARRIVAL);
    for _ in 0..2 {
        let (_, source) = client.session(movie, &segment_profile("ts")).await;
        assert!(external_stream(&source).is_none());
    }
    assert_eq!(searches.load(Ordering::Relaxed), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_index_past_the_external_subtitle_is_not_served() {
    let (client, searches, downloads) = external_client().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&source).is_some());
    let other = external_index(&source) + 1;
    let response = client
        .fetch(
            "GET",
            &format!("/Videos/{item}/{item}/Subtitles/{other}/Stream.vtt"),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(searches.load(Ordering::Relaxed), 1);
    assert_eq!(downloads.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_download_gives_the_subtitle_of_the_file() {
    let (client, _, downloads) = subtitle_client(Failing::Download).await;
    client.harness.releases.dubbed.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(EXTERNAL_INDEX));
    let response = client
        .fetch(
            "GET",
            &format!(
                "/Videos/{item}/{item}/Subtitles/{}/Stream.vtt",
                EXTERNAL_INDEX
            ),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let embedded = client
        .fetch(
            "GET",
            &format!("/Videos/{item}/{item}/Subtitles/{SUBTITLE_INDEX}/Stream.vtt"),
            None,
        )
        .await;
    assert_eq!(embedded.status(), StatusCode::OK);
    let served = axum::body::to_bytes(response.into_body(), BODY_LIMIT)
        .await
        .expect("a body");
    assert!(
        served
            .windows(CUE_ARROW.len())
            .any(|part| part == CUE_ARROW)
    );
    assert_eq!(
        served,
        axum::body::to_bytes(embedded.into_body(), BODY_LIMIT)
            .await
            .expect("a body")
    );
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&source).is_none());
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(SUBTITLE_INDEX));
    let mut kept = segment_profile("ts");
    kept["SubtitleStreamIndex"] = json!(EXTERNAL_INDEX);
    let (_, source) = client.session(movie, &kept).await;
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(SUBTITLE_INDEX));
    assert_eq!(downloads.load(Ordering::Relaxed), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_download_is_remembered_for_a_while() {
    let (client, _, downloads) = subtitle_client(Failing::Download).await;
    client.harness.releases.bare.store(true, Ordering::SeqCst);
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&source).is_some());
    let external = external_index(&source);
    for format in ["vtt", "srt"] {
        let response = client
            .fetch(
                "GET",
                &format!("/Videos/{item}/{item}/Subtitles/{external}/Stream.{format}"),
                None,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&source).is_none());
    assert_eq!(downloads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_saved_probe_is_found_after_a_restart() {
    crabby_media::init().expect("FFmpeg");
    let directory = std::env::temp_dir().join(format!("crabby-probes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a test directory");
    let store = Arc::new(
        crabby_store::Store::open(
            &directory.join("state.sqlite"),
            &crabby_config::credentials::Secret::from(super::STORAGE_SECRET.to_owned()),
        )
        .expect("open the store"),
    );
    let demuxer = crabby_media::open(std::io::Cursor::new(CLIP), Arc::new(AtomicBool::new(false)))
        .expect("a probe");
    let info = demuxer.info();
    let keyframes = demuxer.keyframes();
    let points = demuxer.seek_points();
    assert_eq!(points.len(), keyframes.len());
    let cues = vec![
        std::time::Duration::from_millis(1_250),
        std::time::Duration::from_secs(4),
    ];
    let release = found(WORKING, WORKING_HASH);
    let size = CLIP.len() as u64;
    let key = Probes::key(&release, Wanted::Movie, size);
    let probes = Probes::new(Arc::clone(&store));
    let spans = Arc::new(crabby_pipeline::Spans::new(size));
    let probed = Probed {
        info: info.clone(),
        keyframes: keyframes.clone(),
        points: points.clone(),
        cues: cues.clone(),
        spans: None,
    };
    probes.remember(&key, &probed, &spans, true, web::now());
    assert!(probes.get(&key).expect("a known probe").spans.is_some());
    store.flush().await.expect("a flushed store");
    let reopened = Arc::new(
        crabby_store::Store::open(
            &directory.join("state.sqlite"),
            &crabby_config::credentials::Secret::from(super::STORAGE_SECRET.to_owned()),
        )
        .expect("open the store again"),
    );
    let restarted = Probes::new(reopened);
    let saved = restarted.get(&key).expect("a saved probe");
    assert_eq!(saved.info, info);
    assert_eq!(saved.keyframes, keyframes);
    assert_eq!(saved.points, points);
    assert_eq!(saved.cues, cues);
    assert!(saved.spans.is_none());
    drop(spans);
    assert!(probes.get(&key).expect("a known probe").spans.is_none());
    let other_file = Found {
        filename: Some("Other.mkv".to_owned()),
        ..release.clone()
    };
    assert!(
        restarted
            .get(&Probes::key(&other_file, Wanted::Movie, size))
            .is_none()
    );
    assert!(
        restarted
            .get(&Probes::key(&release, Wanted::Movie, size + 1))
            .is_none()
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_start_of_a_known_release_is_read_before_it_is_offered() {
    let clip = |available, failure| {
        Arc::new(Clip {
            bytes: CLIP,
            available,
            failure,
            fetches: Arc::new(AtomicUsize::new(0)),
        })
    };
    let budget = CLIP.len() as u64;
    let dead = checked(
        clip(0, Failure::Dead),
        Arc::new(crabby_pipeline::Spans::new(budget)),
        crabby_egress::Priority::Playback,
    )
    .await
    .expect_err("a dead link");
    assert_eq!(dead.hold, Some(crate::play::DEAD_HOLD_SECONDS));
    assert!(!dead.expired);
    let expired = checked(
        clip(0, Failure::Expired),
        Arc::new(crabby_pipeline::Spans::new(budget)),
        crabby_egress::Priority::Playback,
    )
    .await
    .expect_err("an expired link");
    assert!(expired.expired);
    let spans = Arc::new(crabby_pipeline::Spans::new(budget));
    let working = clip(CLIP.len(), Failure::Dead);
    checked(
        Arc::clone(&working),
        Arc::clone(&spans),
        crabby_egress::Priority::Playback,
    )
    .await
    .expect("a working link");
    assert!(spans.bytes() > 0);
    assert!(working.fetches.load(Ordering::SeqCst) > 0);
}

fn timed_line_starts() -> Vec<u64> {
    let mut state = LINE_GAP_SEED;
    let mut at = FIRST_LINE_MS;
    (0..TIMED_LINES)
        .map(|_| {
            let start = at;
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            at += MIN_LINE_GAP_MS + state % LINE_GAP_SPREAD_MS;
            start
        })
        .collect()
}

fn srt_clock(milliseconds: u64) -> String {
    let seconds = milliseconds / MILLISECONDS_PER_SECOND;
    let minutes = seconds / CLOCK_SECONDS_PER_MINUTE;
    format!(
        "{:02}:{:02}:{:02},{:03}",
        minutes / MINUTES_PER_HOUR,
        minutes % MINUTES_PER_HOUR,
        seconds % CLOCK_SECONDS_PER_MINUTE,
        milliseconds % MILLISECONDS_PER_SECOND
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn an_external_subtitle_moves_to_the_times_of_the_embedded_subtitles() {
    let starts = timed_line_starts();
    let lines: String = starts
        .iter()
        .enumerate()
        .map(|(number, start)| {
            format!(
                "{}\r\n{} --> {}\r\nTimed line {number}\r\n\r\n",
                number + 1,
                srt_clock(*start),
                srt_clock(start + TIMED_LINE_MS)
            )
        })
        .collect();
    let (client, _, downloads) =
        text_client(Failing::Nothing, SourceName::Gestdown, Some(lines)).await;
    let probed = Probed {
        cues: starts
            .iter()
            .map(|start| std::time::Duration::from_millis(start + BD_DELAY_MS))
            .collect(),
        ..file_probe(CLIP)
    };
    remember_probe(&client, CLIP, &probed);
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let (_, source) = client.session(movie, &segment_profile("ts")).await;
    assert!(external_stream(&source).is_some());
    let srt = text(
        client
            .fetch(
                "GET",
                &format!("/Videos/{item}/{item}/Subtitles/{EXTERNAL_INDEX}/Stream.srt"),
                None,
            )
            .await,
    )
    .await;
    assert_eq!(downloads.load(Ordering::Relaxed), 1);
    for (number, start) in starts.iter().enumerate() {
        let moved = start + BD_DELAY_MS;
        let line = format!(
            "{} --> {}\nTimed line {number}",
            srt_clock(moved),
            srt_clock(moved + TIMED_LINE_MS)
        );
        assert!(srt.contains(&line), "{line} in {srt}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_range_is_kept_for_the_next_subtitle_read() {
    let fetches = Arc::new(AtomicUsize::new(0));
    let clip = Arc::new(Clip {
        bytes: CLIP,
        available: CLIP.len(),
        failure: Failure::Passing,
        fetches: Arc::clone(&fetches),
    });
    let spans = Arc::new(crabby_pipeline::Spans::new(0));
    let kept = Mutex::new(crate::play::Kept::default());
    let cancel = AtomicBool::new(false);
    let wanted = vec![
        0..TEST_RANGE_BYTES,
        TEST_RANGE_BYTES * 2..TEST_RANGE_BYTES * 3,
    ];
    let read = |wanted: Vec<std::ops::Range<u64>>| {
        crate::play::ranges(
            (Arc::clone(&clip), Arc::clone(&spans), &kept),
            wanted,
            &cancel,
        )
    };
    let first = read(wanted.clone()).await.expect("the ranges");
    let fetched = fetches.load(Ordering::SeqCst);
    assert!(fetched >= wanted.len());
    let again = read(wanted.clone()).await.expect("the kept ranges");
    assert_eq!(again, first);
    assert_eq!(fetches.load(Ordering::SeqCst), fetched);
    let end = usize::try_from(TEST_RANGE_BYTES).expect("a length");
    assert_eq!(again[0], CLIP[..end]);
    kept.lock().expect("the kept ranges").forget(&wanted[..1]);
    read(wanted).await.expect("the ranges");
    assert!(fetches.load(Ordering::SeqCst) > fetched);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chosen_embedded_text_subtitle_is_read_before_it_is_asked() {
    let client = Client::new().await;
    let movie = ItemKey::Movie(ARRIVAL);
    let item = id(movie);
    let profile = json!({
        "SubtitleStreamIndex": SUBTITLE_INDEX,
        "DeviceProfile": {
            "MaxStreamingBitrate": 120_000_000,
            "DirectPlayProfiles": [{"Container": "mkv,webm", "Type": "Video", "VideoCodec": "h264"}],
            "TranscodingProfiles": [{
                "Container": "ts", "Type": "Video", "VideoCodec": "h264", "AudioCodec": "aac",
                "Protocol": "hls", "Context": "Streaming"
            }],
            "SubtitleProfiles": [{"Format": "vtt", "Method": "External"}],
        }
    });
    let (session, source) = client.session(movie, &profile).await;
    assert_eq!(source["SupportsDirectPlay"], json!(true));
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("a session");
    let mut flight = play
        .opened
        .scripts
        .get(&SUBTITLE_INDEX)
        .expect("a subtitle read");
    let script = tokio::time::timeout(BACKGROUND_READ_WAIT, flight.wait())
        .await
        .expect("a finished read")
        .expect("a result")
        .expect("a script")
        .expect("a script read by index");
    assert!(!script.cues.is_empty());
    let srt = text(
        client
            .fetch(
                "GET",
                &format!("/Videos/{item}/{item}/Subtitles/{SUBTITLE_INDEX}/Stream.srt"),
                None,
            )
            .await,
    )
    .await;
    assert!(srt.contains("First line"), "{srt}");
}

fn file_probe(bytes: &'static [u8]) -> Probed {
    let demuxer = crabby_media::open(
        std::io::Cursor::new(bytes),
        Arc::new(AtomicBool::new(false)),
    )
    .expect("a probe");
    Probed {
        info: demuxer.info(),
        keyframes: demuxer.keyframes(),
        points: demuxer.seek_points(),
        cues: demuxer.cue_starts(),
        spans: None,
    }
}

fn remember_probe(client: &Client, bytes: &[u8], probed: &Probed) {
    let size = bytes.len() as u64;
    let key = Probes::key(&found(WORKING, WORKING_HASH), Wanted::Movie, size);
    let spans = Arc::new(crabby_pipeline::Spans::new(size));
    client
        .harness
        .play
        .probes
        .remember(&key, probed, &spans, false, web::now());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_subtitle_of_the_file_is_replaced_by_an_external_subtitle() {
    let (client, _, _) = external_client().await;
    client.harness.releases.dubbed.store(true, Ordering::SeqCst);
    let mut probed = file_probe(DUBBED);
    for stream in &mut probed.info.streams {
        if let crabby_media::Kind::Subtitle(subtitle) = &mut stream.kind {
            subtitle.reads = Some(crate::play::MAX_TEXT_READS + 1);
        }
    }
    remember_probe(&client, DUBBED, &probed);
    let (_, source) = client
        .session(ItemKey::Movie(ARRIVAL), &segment_profile("ts"))
        .await;
    assert!(external_stream(&source).is_some());
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(EXTERNAL_INDEX));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_by_index_never_reads_the_whole_file() {
    let blank = Arc::new(Clip {
        bytes: &BLANK,
        available: BLANK.len(),
        failure: Failure::Passing,
        fetches: Arc::new(AtomicUsize::new(0)),
    });
    let spans = Arc::new(crabby_pipeline::Spans::new(0));
    let kept = Mutex::new(crate::play::Kept::default());
    let runtime = tokio::runtime::Handle::current();
    let read = tokio::task::spawn_blocking(move || {
        let cancel = AtomicBool::new(false);
        let mut demuxer =
            crabby_media::open(std::io::Cursor::new(CLIP), Arc::new(AtomicBool::new(false)))
                .expect("a probe");
        crate::play::read_indexed(
            &mut demuxer,
            SUBTITLE_INDEX,
            (&blank, &spans, &kept),
            &runtime,
            &cancel,
        )
    })
    .await
    .expect("a finished read");
    assert!(matches!(read, Ok(None)), "{read:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subtitle_that_cannot_be_read_by_index_is_read_from_the_whole_file() {
    let client = Client::new().await;
    let (session, _) = client
        .session(ItemKey::Movie(ARRIVAL), &direct_profile())
        .await;
    let play = client
        .harness
        .play
        .session(&session, client.harness.user.id, web::now())
        .expect("a session");
    if let Some(mut running) = play.opened.scripts.get(&SUBTITLE_INDEX) {
        running.wait().await;
    }
    let mut unusable = play
        .opened
        .scripts
        .renew(SUBTITLE_INDEX, |_| false, async { Ok(None) });
    assert!(matches!(unusable.wait().await, Some(Ok(None))));
    let script = client
        .harness
        .play
        .script(&play.opened, SUBTITLE_INDEX)
        .await
        .expect("a script");
    assert!(!script.cues.is_empty());
}

#[test]
fn the_ends_of_the_intro_and_the_recap_are_kept_for_a_skip() {
    use crate::play::skip_targets;
    use crabby_media::{MediaSegment, SegmentType};
    use std::time::Duration;
    let segment = |kind, start, end| MediaSegment {
        kind,
        start: Duration::from_secs(start),
        end: Duration::from_secs(end),
    };
    let segments = [
        segment(SegmentType::Recap, 0, 60),
        segment(SegmentType::Intro, 90, 180),
        segment(SegmentType::Outro, 1300, 1440),
        segment(SegmentType::Intro, 1400, 1440),
    ];
    let runtime = Some(Duration::from_secs(1440));
    assert_eq!(
        skip_targets(&segments, runtime, Duration::ZERO),
        [Duration::from_secs(60), Duration::from_secs(180)]
    );
    let after_the_recap = Duration::from_secs(100);
    assert_eq!(
        skip_targets(&segments, runtime, after_the_recap),
        [Duration::from_secs(180)]
    );
    assert_eq!(skip_targets(&segments, None, Duration::ZERO).len(), 3);
}

#[test]
fn a_stored_range_reaches_past_the_position_by_the_wanted_seconds() {
    use crate::play::disk_range_for;
    use std::time::Duration;
    for (bytes_a_second, runtime_seconds) in [(1_000_000, 1440), (8_000_000, 7200)] {
        let size = bytes_a_second * runtime_seconds;
        let runtime = Some(Duration::from_secs(runtime_seconds));
        let keyframe_seconds = 1000;
        let keyframe_offset = keyframe_seconds * bytes_a_second;
        let points = [
            (Duration::ZERO, 0),
            (Duration::from_secs(keyframe_seconds), keyframe_offset),
        ];
        let position_seconds = keyframe_seconds + 22;
        let after = 20;
        let range = disk_range_for(
            size,
            runtime,
            &points,
            (Duration::from_secs(position_seconds), after),
        )
        .expect("a range");
        assert_eq!(range.start, keyframe_offset);
        assert!(range.end >= (position_seconds + after) * bytes_a_second);
    }
}

#[test]
fn a_resume_prefetch_starts_at_the_keyframe_before_the_position() {
    use crate::play::resume_range;
    use std::time::Duration;
    const MEBIBYTE: u64 = 1024 * 1024;
    let episode = 1_440_000_000;
    let runtime = Some(Duration::from_secs(1440));
    let points = [
        (Duration::ZERO, 0),
        (Duration::from_secs(600), 500_000_000),
        (Duration::from_secs(610), 510_000_000),
    ];
    assert_eq!(
        resume_range(episode, runtime, &points, Duration::from_secs(605)),
        Some(500_000_000..525_000_000)
    );
    assert_eq!(
        resume_range(episode, runtime, &points, Duration::from_secs(610)),
        Some(510_000_000..535_000_000)
    );
    let remux = 60_000_000_000;
    assert_eq!(
        resume_range(remux, runtime, &points, Duration::from_secs(605)),
        Some(500_000_000..500_000_000 + 32 * MEBIBYTE)
    );
    let small = 510_000_000 + MEBIBYTE;
    assert_eq!(
        resume_range(
            small,
            Some(Duration::from_secs(100_000)),
            &points,
            Duration::from_secs(620)
        ),
        Some(510_000_000..small)
    );
    assert_eq!(
        resume_range(episode, runtime, &points, Duration::from_secs(700)),
        None
    );
    assert_eq!(
        resume_range(episode, runtime, &points[..1], Duration::from_secs(605)),
        None
    );
    assert_eq!(
        resume_range(episode, None, &points, Duration::from_secs(605)),
        None
    );
    assert_eq!(
        resume_range(episode, runtime, &points[1..], Duration::from_secs(5)),
        None
    );
}

#[test]
fn the_resume_position_comes_from_the_user_data_of_the_item() {
    use crate::browse::resume_position;
    const TEN_MINUTES_TICKS: u64 = 6_000_000_000;
    let item = json!({ "UserData": { "PlaybackPositionTicks": TEN_MINUTES_TICKS } });
    assert_eq!(
        resume_position(&item),
        Some(std::time::Duration::from_secs(600))
    );
    let unwatched = json!({ "UserData": { "PlaybackPositionTicks": 0 } });
    assert_eq!(resume_position(&unwatched), None);
    assert_eq!(resume_position(&json!({})), None);
}
