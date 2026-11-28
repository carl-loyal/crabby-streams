use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::{Body, Bytes};
use axum::http::StatusCode;
use crabby_meta::ItemKey;
use crabby_pipeline::{Sink, Upstream};
use crabby_sources::{Found, Identity, InfoHash, Query, Taste, Title, Wanted};
use serde_json::{Value, json};

use super::catalog::{ANIME_SHOW, ARRIVAL, ARRIVAL_MINUTES, BRAVE, COASTLINE};
use super::{Harness, body_json, signed, web_header};
use crate::items::{TICKS_PER_SECOND, id};
use crate::play::Releases;

const CLIP: &[u8] = include_bytes!("../../../pipeline/tests/data/clip.mkv");
const CLIP_SECONDS: i64 = 30;
const CHUNK_BYTES: usize = 1024;
const BROKEN: &str = "Broken.Release.2016.1080p.WEB-DL-GRP";
const WORKING: &str = "Working.Release.2016.1080p.WEB-DL-GRP";
const BROKEN_HASH: &str = "1111111111111111111111111111111111111111";
const WORKING_HASH: &str = "2222222222222222222222222222222222222222";
const SESSION_DIGITS: usize = 32;
const EPISODE_MINUTES: u32 = 50;
const EMPTY_MOVIE: &str = "Brave Test";

pub struct Clip;

impl Upstream for Clip {
    fn size(&self) -> u64 {
        CLIP.len() as u64
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), crabby_pipeline::Error> {
        let data = Bytes::from_static(CLIP);
        let end = usize::try_from(end).unwrap_or(CLIP.len()).min(CLIP.len());
        while let Ok(at) = usize::try_from(sink.offset())
            && at < end
        {
            sink.push(data.slice(at..(at + CHUNK_BYTES).min(end)))
                .await?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Clips {
    searched: Mutex<Vec<(Query, Title)>>,
    opens: AtomicUsize,
}

impl Clips {
    fn searched(&self) -> Vec<(Query, Title)> {
        self.searched.lock().expect("the searches").clone()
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
    }
}

impl Releases for Clips {
    type Media = Clip;

    async fn find(&self, query: Query, title: Title, _: Taste, _: i64) -> Vec<Found> {
        let empty = query.title == EMPTY_MOVIE;
        self.searched
            .lock()
            .expect("the searches")
            .push((query, title));
        if empty {
            return Vec::new();
        }
        vec![found(BROKEN, BROKEN_HASH), found(WORKING, WORKING_HASH)]
    }

    async fn open(&self, found: &Found, _: Wanted, _: i64) -> Result<Clip, String> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        if found.title == BROKEN {
            return Err("a dead link".to_owned());
        }
        Ok(Clip)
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
        let path = format!("/Items/{}/PlaybackInfo?UserId=ignored", id(key));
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
    assert_eq!(
        source["RunTimeTicks"],
        json!(CLIP_SECONDS * TICKS_PER_SECOND)
    );
    assert!(source.get("TranscodingUrl").is_none());
    let video = &source["MediaStreams"][0];
    assert_eq!(video["Type"], json!("Video"));
    assert_eq!(video["Codec"], json!("h264"));
    assert_eq!(video["Width"], json!(32));
    assert_eq!(video["VideoRangeType"], json!("SDR"));
    assert_eq!(source["DefaultSubtitleStreamIndex"], json!(-1));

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
    assert!(client.harness.play.session(other).is_some());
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
    assert_eq!(value["MediaSources"][0]["Id"], json!(id(episode)));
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
