use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crabby_config::credentials::Secret;
use crabby_config::torbox;
use crabby_egress::{Bytes, Method};
use crabby_store::{DownloadKind, Store};
use crabby_usenet::{Connect, Pool};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

use crate::date::rfc2822;
use crate::limits::{Limits, for_route};
use crate::links::Links;
use crate::model::{Sink, take};
use crate::multipart::Form;
use crate::nzb_keys::cache_keys;
use crate::pick::pick;
use crate::torznab::{id_phases, parse, text_requests};
use crate::*;

const HASH: &str = "c9e15763f722f23e98a29decdfae341b98d53056";
const HASH_BASE32: &str = "ZHQVOY7XELZD5GFCTXWN7LRUDOMNKMCW";
const NZB_LINK: &str = "https://indexer.example.org/api?t=get&id=abc";
const OTHER_HASH: &str = "0123456789abcdef0123456789abcdef01234567";
const NOW: i64 = 1_795_600_000;
const STORAGE_SECRET: &str = "a test storage key that is long enough for the store";
const SLOW: Duration = Duration::from_secs(3600);
const RECORD_POLLS: usize = 500;
const RECORD_POLL: Duration = Duration::from_millis(10);

type Handler = Box<dyn Fn(&Call) -> Reply + Send + Sync>;

struct Mock {
    handler: Handler,
    calls: Mutex<Vec<Call>>,
    slow: Vec<Route>,
}

impl Mock {
    fn new(handler: impl Fn(&Call) -> Reply + Send + Sync + 'static) -> Arc<Self> {
        Self::with_slow(handler, Vec::new())
    }

    fn with_slow(
        handler: impl Fn(&Call) -> Reply + Send + Sync + 'static,
        slow: Vec<Route>,
    ) -> Arc<Self> {
        Arc::new(Self {
            handler: Box::new(handler),
            calls: Mutex::new(Vec::new()),
            slow,
        })
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().expect("the calls").clone()
    }

    fn count(&self, suffix: &str) -> usize {
        self.calls()
            .iter()
            .filter(|call| call.url.ends_with(suffix))
            .count()
    }
}

impl Http for Mock {
    async fn send(&self, call: Call) -> Result<Reply, Error> {
        self.calls.lock().expect("the calls").push(call.clone());
        if self.slow.contains(&call.route) {
            tokio::time::sleep(SLOW).await;
        }
        Ok((self.handler)(&call))
    }
}

fn reply(status: u16, body: impl Into<String>) -> Reply {
    Reply {
        status,
        retry_after: None,
        remaining: None,
        body: Bytes::from(body.into()),
    }
}

fn data(value: Value) -> Reply {
    reply(
        200,
        json!({"success": true, "error": null, "detail": "", "data": value}).to_string(),
    )
}

fn parameter<'a>(call: &'a Call, name: &str) -> Option<&'a str> {
    call.query
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.as_str())
}

fn body_text(call: &Call) -> String {
    call.body
        .as_ref()
        .map(|body| String::from_utf8_lossy(&body.bytes).into_owned())
        .unwrap_or_default()
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "crabby-sources-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("a test directory");
        Self(path)
    }

    fn store(&self) -> Arc<Store> {
        Arc::new(
            Store::open(
                &self.0.join("state.sqlite"),
                &Secret::from(STORAGE_SECRET.to_owned()),
            )
            .expect("a store"),
        )
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn movie_query() -> Query {
    Query {
        wanted: Wanted::Movie,
        imdb: Some("tt0133093".to_owned()),
        tvdb: None,
        title: "The Matrix".to_owned(),
        year: Some(1999),
    }
}

fn episode() -> Wanted {
    Wanted::Episode {
        season: 1,
        episode: 2,
        absolute: None,
    }
}

fn episode_query() -> Query {
    Query {
        wanted: episode(),
        imdb: Some("tt0944947".to_owned()),
        tvdb: Some(121_361),
        title: "Game of Thrones".to_owned(),
        year: Some(2011),
    }
}

fn found(title: &str, identity: Identity) -> Found {
    Found {
        title: title.to_owned(),
        identity,
        size: 1000,
        seeders: None,
        peers: None,
        age_hours: None,
        file_index: None,
        filename: None,
        nzb: None,
        origins: vec!["test"],
        cached: false,
        preparing: false,
        immediate: false,
        format_score: 0,
    }
}

fn indexer() -> Endpoint {
    Endpoint {
        feed: Feed::Torznab,
        route: Route::Indexer(0),
        url: "https://indexer.example.org/api".to_owned(),
        origin: "indexer",
    }
}

fn hash() -> InfoHash {
    InfoHash::parse(HASH).expect("a hash")
}

#[test]
fn info_hashes_parse_from_hex_base32_and_magnets() {
    let hash = hash();
    assert_eq!(hash.hex(), HASH);
    assert_eq!(InfoHash::parse(HASH_BASE32), Some(hash));
    assert_eq!(
        InfoHash::parse(&HASH_BASE32.to_ascii_lowercase()),
        Some(hash)
    );
    assert_eq!(InfoHash::parse(&HASH.to_ascii_uppercase()), Some(hash));
    assert_eq!(
        InfoHash::from_magnet(&format!("magnet:?xt=urn:btih:{HASH_BASE32}&dn=x")),
        Some(hash)
    );
    assert_eq!(InfoHash::from_magnet(&hash.magnet()), Some(hash));
    assert!(InfoHash::parse("xyz").is_none());
    assert!(InfoHash::parse(&"g".repeat(40)).is_none());
    assert!(InfoHash::parse(&"1".repeat(32)).is_none());
}

#[test]
fn dates_follow_rfc_2822() {
    assert_eq!(
        rfc2822("Sat, 01 Jan 2000 00:00:00 +0100"),
        Some(946_681_200)
    );
    assert_eq!(
        rfc2822("Tue, 24 Nov 2026 12:30:00 -0230"),
        Some(1_795_532_400)
    );
    assert_eq!(rfc2822("01 Jan 2000 00:00:00 GMT"), Some(946_684_800));
    assert_eq!(rfc2822("01 Jan 00 00:00 GMT"), Some(946_684_800));
    assert!(rfc2822("not a date").is_none());
    assert!(rfc2822("Sat, 41 Jan 2000 00:00:00 +0000").is_none());
}

const TORZNAB_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel><title>feed</title>
<item>
  <title><![CDATA[The.Matrix.1999.1080p.BluRay.x264-GROUP]]></title>
  <pubDate>Tue, 24 Nov 2026 12:30:00 -0230</pubDate>
  <size>8000000000</size>
  <torznab:attr name="seeders" value="42"/>
  <torznab:attr name="peers" value="50" />
  <torznab:attr name="infohash" value="C9E15763F722F23E98A29DECDFAE341B98D53056"/>
</item>
<item>
  <title>The Matrix 1999 2160p &amp; HDR</title>
  <link>magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&amp;dn=matrix</link>
  <enclosure url="https://example.org/x.torrent" length="9000" type="application/x-bittorrent"/>
</item>
<item><title>No hash here</title><link>https://example.org/file.torrent</link></item>
</channel></rss>"#;

const NEWZNAB_FEED: &str = r#"<rss><channel>
<item>
  <title>The.Matrix.1999.1080p.WEB-DL</title>
  <guid>abc</guid>
  <enclosure url="https://indexer.example.org/api?t=get&amp;id=abc&amp;apikey=SECRETKEY" length="7000" type="application/x-nzb"/>
  <newznab:attr name="size" value="7100"/>
</item>
</channel></rss>"#;

#[test]
fn torznab_and_newznab_feeds_give_releases() {
    let torrents = parse(
        TORZNAB_FEED,
        Feed::Torznab,
        Route::TorBoxSearch,
        "torbox",
        NOW,
    )
    .expect("items");
    assert_eq!(torrents.len(), 2);
    assert_eq!(torrents[0].title, "The.Matrix.1999.1080p.BluRay.x264-GROUP");
    assert_eq!(torrents[0].identity, Identity::Torrent(hash()));
    assert_eq!(torrents[0].size, 8_000_000_000);
    assert_eq!(torrents[0].seeders, Some(42));
    assert_eq!(torrents[0].peers, Some(50));
    let age = torrents[0].age_hours.expect("an age");
    assert!((age - 67_600.0 / 3600.0).abs() < 1e-9, "{age}");
    assert_eq!(torrents[1].title, "The Matrix 1999 2160p & HDR");
    assert_eq!(
        torrents[1].identity,
        Identity::Torrent(InfoHash::parse(OTHER_HASH).expect("a hash"))
    );
    assert_eq!(torrents[1].size, 9000);
    let nzbs = parse(
        NEWZNAB_FEED,
        Feed::Newznab,
        Route::Indexer(1),
        "indexer",
        NOW,
    )
    .expect("items");
    assert_eq!(nzbs.len(), 1);
    assert_eq!(nzbs[0].identity, Identity::nzb(NZB_LINK));
    assert_eq!(nzbs[0].size, 7100);
    assert_eq!(
        nzbs[0].nzb,
        Some(NzbLink {
            route: Route::Indexer(1),
            url: NZB_LINK.to_owned()
        })
    );
    let shown = format!("{:?}", nzbs[0]);
    assert!(
        !shown.contains("SECRETKEY") && !shown.contains("id=abc"),
        "{shown}"
    );
    assert!(matches!(
        parse(
            r#"<error code="100" description="Incorrect user credentials"/>"#,
            Feed::Torznab,
            Route::Public,
            "x",
            NOW
        ),
        Err(Error::Api(_))
    ));
    assert!(
        parse(
            "<html>no feed</html>",
            Feed::Torznab,
            Route::Public,
            "x",
            NOW
        )
        .is_err()
    );
}

#[test]
fn queries_use_ids_then_text() {
    let movie = id_phases(&movie_query());
    assert_eq!(movie.len(), 1);
    assert_eq!(movie[0].len(), 1);
    assert!(movie[0][0].contains(&("t", "movie".to_owned())));
    assert!(movie[0][0].contains(&("imdbid", "0133093".to_owned())));
    let phases = id_phases(&episode_query());
    assert_eq!(phases.len(), 2);
    let series = &phases[0];
    assert_eq!(series.len(), 2);
    assert!(series[0].contains(&("ep", "2".to_owned())));
    assert!(series[1].contains(&("season", "1".to_owned())));
    assert!(!series[1].iter().any(|(name, _)| *name == "ep"));
    assert!(series[1].contains(&("tvdbid", "121361".to_owned())));
    let only = |phase: &[Vec<(&'static str, String)>], id: &str, other: &str| {
        phase.iter().all(|request| {
            request.iter().any(|(name, _)| *name == id)
                && request.iter().all(|(name, _)| *name != other)
        })
    };
    assert!(only(series, "tvdbid", "imdbid"));
    assert_eq!(phases[1].len(), 2);
    assert!(only(&phases[1], "imdbid", "tvdbid"));
    assert!(phases[1][0].contains(&("imdbid", "0944947".to_owned())));
    let imdb_only = id_phases(&Query {
        tvdb: None,
        ..episode_query()
    });
    assert_eq!(imdb_only.len(), 1);
    assert!(only(&imdb_only[0], "imdbid", "tvdbid"));
    let zero_tvdb = id_phases(&Query {
        tvdb: Some(0),
        ..episode_query()
    });
    assert_eq!(zero_tvdb.len(), 1);
    assert!(only(&zero_tvdb[0], "imdbid", "tvdbid"));
    let without_series_ids = Query {
        tvdb: None,
        imdb: None,
        ..episode_query()
    };
    assert!(id_phases(&without_series_ids).is_empty());
    let text = text_requests(&episode_query());
    assert!(text[0].contains(&("q", "Game of Thrones S01E02".to_owned())));
    assert!(text[1].contains(&("q", "Game of Thrones S01".to_owned())));
    let without_ids = Query {
        imdb: None,
        ..movie_query()
    };
    assert!(id_phases(&without_ids).is_empty());
    assert!(text_requests(&without_ids)[0].contains(&("q", "The Matrix 1999".to_owned())));
}

fn addon_answer() -> String {
    json!({"streams": [
        {
            "name": "Torrentio\n1080p",
            "title": "Game.of.Thrones.S01.1080p.BluRay-GROUP\nGame.of.Thrones.S01E02.1080p.mkv\n\u{1F464} 120 \u{1F4BE} 2.5 GB \u{2699}\u{FE0F} source",
            "infoHash": HASH,
            "fileIdx": 1,
            "url": "https://debrid.example.org/must-not-be-used",
            "behaviorHints": {"filename": "Game.of.Thrones.S01E02.1080p.mkv", "videoSize": 2_000_000_000u64}
        },
        {"title": "no hash"}
    ]})
    .to_string()
}

#[test]
fn addon_streams_give_metadata_only() {
    let base = "https://addon.example.org/";
    assert_eq!(
        stremio::url(base, &episode_query()).as_deref(),
        Some("https://addon.example.org/stream/series/tt0944947:1:2.json")
    );
    assert_eq!(
        stremio::url(base, &movie_query()).as_deref(),
        Some("https://addon.example.org/stream/movie/tt0133093.json")
    );
    let streams = stremio::parse(addon_answer().as_bytes(), "addon").expect("streams");
    assert_eq!(streams.len(), 1);
    let stream = &streams[0];
    assert_eq!(stream.title, "Game.of.Thrones.S01.1080p.BluRay-GROUP");
    assert_eq!(stream.seeders, Some(120));
    assert_eq!(stream.size, 2_684_354_560);
    assert_eq!(stream.file_index, Some(1));
    assert_eq!(
        stream.filename.as_deref(),
        Some("Game.of.Thrones.S01E02.1080p.mkv")
    );
    assert!(stream.nzb.is_none());
}

#[test]
fn duplicates_merge_by_hash_and_nzb_identity() {
    let mut first = found("A", Identity::Torrent(hash()));
    first.seeders = Some(3);
    let mut second = found("A again", Identity::Torrent(hash()));
    second.seeders = Some(9);
    second.origins = vec!["other"];
    second.filename = Some("a.mkv".to_owned());
    let nzb = |link: &str, size| Found {
        size,
        ..found("Show.S01E02.1080p.WEB", Identity::nzb(link))
    };
    let short = |link: &str| found("01", Identity::nzb(link));
    let merged = dedupe(vec![
        first,
        nzb("https://a.example.org/1", 1000),
        second,
        nzb("https://b.example.org/1", 1010),
        nzb("https://c.example.org/1", 5000),
        nzb("https://c.example.org/1", 5000),
        short("https://d.example.org/1"),
        short("https://e.example.org/1"),
    ]);
    assert_eq!(merged.len(), 5);
    assert_eq!(merged[0].title, "A");
    assert_eq!(merged[0].seeders, Some(9));
    assert_eq!(merged[0].origins, vec!["test", "other"]);
    assert_eq!(merged[0].filename.as_deref(), Some("a.mkv"));
    assert_eq!(merged[1].size, 1000);
    assert_eq!(merged[2].size, 5000);
    let huge = Found {
        size: u64::MAX,
        ..found("Show.S01E02.1080p.WEB", Identity::nzb("x"))
    };
    let tiny = Found {
        size: 1,
        ..found("Show.S01E02.1080p.WEB", Identity::nzb("y"))
    };
    assert_eq!(dedupe(vec![huge, tiny]).len(), 2);
    let kanji = found(
        "\u{9032}\u{6483}\u{306e}\u{5de8}\u{4eba} 01",
        Identity::nzb("p"),
    );
    let other = found("\u{9b3c}\u{6ec5}\u{306e}\u{5203} 01", Identity::nzb("q"));
    assert_eq!(dedupe(vec![kanji, other]).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_slow_source_does_not_block_the_others() {
    let mock = Mock::with_slow(
        |call| match call.route {
            Route::TorBoxSearch => reply(200, TORZNAB_FEED),
            Route::Public => reply(200, addon_answer()),
            _ => reply(404, ""),
        },
        vec![Route::Indexer(0)],
    );
    let list = vec![
        Source::Feed(Endpoint {
            feed: Feed::Torznab,
            route: Route::Indexer(0),
            url: "https://slow.example.org/api".to_owned(),
            origin: "slow",
        }),
        Source::Feed(Endpoint {
            feed: Feed::Torznab,
            route: Route::TorBoxSearch,
            url: "https://search.example.org/torznab/api".to_owned(),
            origin: "torbox",
        }),
        Source::Addon {
            url: "https://addon.example.org",
            origin: "addon",
        },
    ];
    let started = tokio::time::Instant::now();
    let report = search(&mock, list, &movie_query(), NOW).await;
    assert!(started.elapsed() <= crabby_config::sources::DEADLINE);
    assert_eq!(report.found.len(), 2);
    assert_eq!(
        report.found[0].origins.len(),
        2,
        "{:?}",
        report.found[0].origins
    );
    assert_eq!(report.failed, vec![("slow", Error::Timeout)]);
    assert!(!report.complete());
    assert!(
        mock.calls()
            .iter()
            .all(|call| !call.url.contains("must-not-be-used"))
    );
}

#[tokio::test]
async fn a_text_search_follows_an_empty_id_search() {
    let mock = Mock::new(|call| {
        if parameter(call, "q").is_some() {
            reply(200, TORZNAB_FEED)
        } else {
            reply(200, "<rss><channel></channel></rss>")
        }
    });
    let sink = Sink::default();
    torznab::search(&mock, &indexer(), &episode_query(), NOW, &sink)
        .await
        .expect("releases");
    assert_eq!(take(&sink).len(), 4);
    assert_eq!(mock.calls().len(), 6);
}

const EMPTY_FEED: &str = "<rss><channel></channel></rss>";
const MARGIN_SHARE: u32 = 20;

struct Timed {
    calls: Mutex<Vec<Call>>,
    tvdb: Duration,
    imdb: Duration,
    text: Duration,
    text_feed: &'static str,
}

impl Timed {
    fn new(tvdb: Duration, imdb: Duration, text: Duration, text_feed: &'static str) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            tvdb,
            imdb,
            text,
            text_feed,
        })
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().expect("the calls").clone()
    }
}

impl Http for Timed {
    async fn send(&self, call: Call) -> Result<Reply, Error> {
        self.calls.lock().expect("the calls").push(call.clone());
        let text = parameter(&call, "q").is_some();
        let delay = if text {
            self.text
        } else if parameter(&call, "imdbid").is_some() {
            self.imdb
        } else {
            self.tvdb
        };
        tokio::time::sleep(delay).await;
        Ok(reply(200, if text { self.text_feed } else { EMPTY_FEED }))
    }
}

fn id_budget() -> Duration {
    crabby_config::sources::SOURCE_TIMEOUT / 3
}

#[tokio::test(start_paused = true)]
async fn a_slow_indexer_skips_the_second_id_search() {
    let late = id_budget() + id_budget() / MARGIN_SHARE;
    let timed = Timed::new(late, late, late, TORZNAB_FEED);
    let sink = Sink::default();
    torznab::search(&timed, &indexer(), &episode_query(), NOW, &sink)
        .await
        .expect("releases");
    assert!(!take(&sink).is_empty());
    let calls = timed.calls();
    assert_eq!(calls.len(), 4);
    assert!(calls.iter().all(|call| parameter(call, "imdbid").is_none()));
    let exact = Timed::new(id_budget(), id_budget(), id_budget(), TORZNAB_FEED);
    torznab::search(&exact, &indexer(), &episode_query(), NOW, &sink)
        .await
        .expect("releases");
    assert_eq!(exact.calls().len(), 4);
}

#[tokio::test(start_paused = true)]
async fn a_slow_second_id_search_leaves_time_for_the_text_search() {
    let source_timeout = crabby_config::sources::SOURCE_TIMEOUT;
    let early = id_budget() - id_budget() / MARGIN_SHARE;
    let timed = Timed::new(early, source_timeout, early, TORZNAB_FEED);
    let sink = Sink::default();
    let started = tokio::time::Instant::now();
    torznab::search(&timed, &indexer(), &episode_query(), NOW, &sink)
        .await
        .expect("releases");
    assert!(started.elapsed() <= source_timeout);
    assert!(!take(&sink).is_empty());
    let calls = timed.calls();
    assert_eq!(calls.len(), 6);
    assert!(calls.iter().any(|call| parameter(call, "q").is_some()));
    let empty = Timed::new(early, source_timeout, early, EMPTY_FEED);
    assert_eq!(
        torznab::search(&empty, &indexer(), &episode_query(), NOW, &sink).await,
        Err(Error::Timeout)
    );
    assert_eq!(empty.calls().len(), 6);
}

#[tokio::test]
async fn a_limit_error_ends_the_search() {
    let limited = Mock::new(|_| reply(429, ""));
    let sink = Sink::default();
    assert_eq!(
        torznab::search(&limited, &indexer(), &episode_query(), NOW, &sink).await,
        Err(Error::Status(429))
    );
    assert_eq!(limited.calls().len(), 2);
    let quota = Mock::new(|_| {
        reply(
            200,
            r#"<error code="500" description="Request limit reached"/>"#,
        )
    });
    assert!(
        torznab::search(&quota, &indexer(), &episode_query(), NOW, &sink)
            .await
            .is_err()
    );
    assert_eq!(quota.calls().len(), 2);
    let parameter_error = Mock::new(|call| {
        if parameter(call, "q").is_some() {
            reply(200, TORZNAB_FEED)
        } else {
            reply(
                200,
                r#"<error code="201" description="Incorrect parameter"/>"#,
            )
        }
    });
    torznab::search(&parameter_error, &indexer(), &episode_query(), NOW, &sink)
        .await
        .expect("releases");
    assert_eq!(parameter_error.calls().len(), 6);
}

#[tokio::test]
async fn an_imdb_search_follows_an_empty_tvdb_search() {
    let mock = Mock::new(|call| {
        if parameter(call, "imdbid").is_some() {
            reply(200, TORZNAB_FEED)
        } else {
            reply(200, "<rss><channel></channel></rss>")
        }
    });
    let sink = Sink::default();
    torznab::search(&mock, &indexer(), &episode_query(), NOW, &sink)
        .await
        .expect("releases");
    assert!(!take(&sink).is_empty());
    let calls = mock.calls();
    assert_eq!(calls.len(), 4);
    assert!(calls.iter().all(|call| parameter(call, "q").is_none()));
}

#[test]
fn files_are_picked_for_the_wanted_item() {
    let files = vec![
        RemoteFile {
            id: 0,
            name: "Show.S01.1080p/Show.S01E01.1080p.mkv".to_owned(),
            size: 900,
        },
        RemoteFile {
            id: 1,
            name: "Show.S01.1080p/Show.S01E02.1080p.mkv".to_owned(),
            size: 800,
        },
        RemoteFile {
            id: 2,
            name: "Show.S01.1080p/Sample/show.s01e02.sample.mkv".to_owned(),
            size: 10,
        },
        RemoteFile {
            id: 3,
            name: "Show.S01.1080p/readme.nfo".to_owned(),
            size: 1,
        },
    ];
    assert_eq!(pick(&files, episode(), None).map(|file| file.id), Some(1));
    assert_eq!(
        pick(&files, Wanted::Movie, None).map(|file| file.id),
        Some(0)
    );
    assert_eq!(
        pick(&files, Wanted::Movie, Some("Show.S01E02.1080p.mkv")).map(|file| file.id),
        Some(1)
    );
    let missing = Wanted::Episode {
        season: 2,
        episode: 1,
        absolute: None,
    };
    assert!(pick(&files, missing, None).is_none());
    assert!(pick(&files[1..2], missing, None).is_none());
}

#[test]
fn multipart_forms_carry_text_and_files() {
    let body = Form::default()
        .text("magnet", "magnet:?xt=urn:btih:x")
        .file(
            "file",
            "a \"b\".nzb",
            "application/x-nzb",
            Bytes::from_static(b"<nzb/>"),
        )
        .finish();
    let boundary = body
        .content_type
        .strip_prefix("multipart/form-data; boundary=")
        .expect("a boundary");
    let text = String::from_utf8(body.bytes.to_vec()).expect("text");
    assert!(text.starts_with(&format!("--{boundary}\r\n")));
    assert!(text.ends_with(&format!("--{boundary}--\r\n")));
    assert!(text.contains("name=\"magnet\"\r\n\r\nmagnet:?xt=urn:btih:x\r\n"));
    assert!(
        text.contains(
            "filename=\"a__b_.nzb\"\r\nContent-Type: application/x-nzb\r\n\r\n<nzb/>\r\n"
        )
    );
}

#[tokio::test(start_paused = true)]
async fn torbox_checks_in_batches_and_waits_on_429() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&attempts);
    let mock = Mock::new(move |call| {
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            return Reply {
                status: 429,
                retry_after: Some(Duration::from_secs(2)),
                remaining: None,
                body: Bytes::from_static(b"{\"success\":false,\"error\":\"RATE_LIMIT_EXCEEDED\"}"),
            };
        }
        let body: Value =
            serde_json::from_slice(&call.body.as_ref().expect("a body").bytes).expect("JSON");
        let first = body["hashes"][0].as_str().expect("a hash").to_owned();
        data(
            json!([{"hash": first, "name": "x", "size": 1, "files": [{"name": "a.mkv", "size": 1}]}]),
        )
    });
    let client = TorBox::new(Arc::clone(&mock));
    let hashes: Vec<InfoHash> = (0..=torbox::CACHE_CHECK_BATCH)
        .map(|index| {
            let mut bytes = [0u8; 20];
            bytes[..8].copy_from_slice(&(index as u64).to_be_bytes());
            InfoHash(bytes)
        })
        .collect();
    let started = tokio::time::Instant::now();
    let cached = client.cached(&hashes).await.expect("cached hashes");
    assert!(started.elapsed() >= Duration::from_secs(2));
    assert_eq!(cached.len(), 2);
    assert_eq!(cached[&hashes[0]][0].name, "a.mkv");
    assert_eq!(mock.count("torrents/checkcached"), 3);
    for call in mock.calls() {
        assert_eq!(call.route, Route::TorBox);
        assert_eq!(parameter(&call, "format"), Some("list"));
    }
}

#[tokio::test]
async fn torbox_errors_map_to_reasons() {
    let mock = Mock::new(|call| {
        if call.url.ends_with("createtorrent") {
            reply(
                404,
                json!({"success": false, "error": "DOWNLOAD_NOT_CACHED", "detail": ""}).to_string(),
            )
        } else {
            reply(500, "<html>")
        }
    });
    let client = TorBox::new(Arc::clone(&mock));
    assert_eq!(
        client.create_torrent(hash(), true).await,
        Err(Error::NotCached)
    );
    assert_eq!(
        client.downloads(DownloadKind::Torrent).await,
        Err(Error::Status(500))
    );
    let body = body_text(&mock.calls()[0]);
    assert!(
        body.contains("name=\"add_only_if_cached\"\r\n\r\ntrue"),
        "{body}"
    );
    assert!(body.contains(&hash().magnet()), "{body}");
}

fn torrent_files() -> Value {
    json!([
        {"id": 10, "name": "Show.S01/Show.S01E01.mkv", "short_name": "Show.S01E01.mkv", "size": 100},
        {"id": 11, "name": "Show.S01/Show.S01E02.mkv", "short_name": "Show.S01E02.mkv", "size": 200}
    ])
}

fn account(ready_after: usize) -> impl Fn(&Call) -> Reply + Send + Sync + 'static {
    let polls = AtomicUsize::new(0);
    move |call| {
        let url = call.url.as_str();
        if url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            data(json!([]))
        } else if url.ends_with("torrents/createtorrent") {
            data(json!({"torrent_id": 77, "hash": HASH, "auth_id": "x"}))
        } else if url.ends_with("torrents/mylist") {
            let ready = polls.fetch_add(1, Ordering::SeqCst) >= ready_after;
            data(
                json!({"id": 77, "hash": HASH, "name": "Show.S01", "download_present": ready, "files": torrent_files()}),
            )
        } else if url.ends_with("torrents/requestdl") {
            data(json!(format!(
                "https://cdn.example.org/{}",
                parameter(call, "file_id").unwrap_or_default()
            )))
        } else if url.ends_with("torrents/controltorrent") {
            data(Value::Null)
        } else {
            reply(404, "")
        }
    }
}

#[tokio::test]
async fn a_finished_download_without_files_is_still_processing() {
    let directory = TestDirectory::new();
    let polls = AtomicUsize::new(0);
    let mock = Mock::new(move |call| {
        let url = call.url.as_str();
        if url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            data(json!([]))
        } else if url.ends_with("torrents/createtorrent") {
            data(json!({"torrent_id": 77, "hash": HASH, "auth_id": "x"}))
        } else if url.ends_with("torrents/mylist") && polls.fetch_add(1, Ordering::SeqCst) == 0 {
            data(
                json!({"id": 77, "hash": HASH, "download_state": "processing", "download_present": false, "download_finished": true, "files": []}),
            )
        } else if url.ends_with("torrents/mylist") {
            data(
                json!({"id": 77, "hash": HASH, "download_state": "completed", "download_present": true, "download_finished": true, "files": torrent_files()}),
            )
        } else if url.ends_with("torrents/requestdl") {
            data(json!("https://cdn.example.org/processed"))
        } else {
            reply(404, "")
        }
    });
    let resolver =
        Resolver::new(Arc::clone(&mock), directory.store()).with_poll(Duration::from_millis(1));
    let link = resolver
        .resolve(
            &found("Show.S01", Identity::Torrent(hash())),
            episode(),
            NOW,
            Patience::Long,
        )
        .await
        .expect("a link")
        .into_link()
        .expect("a link");
    assert_eq!(link.download, 77);
    assert_eq!(mock.count("torrents/mylist"), 3);
}

#[tokio::test]
async fn a_torrent_is_added_waited_for_and_linked() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let mock = Mock::new(account(2));
    let resolver =
        Resolver::new(Arc::clone(&mock), Arc::clone(&store)).with_poll(Duration::from_millis(5));
    let release = Found {
        cached: true,
        ..found("Show.S01.1080p", Identity::Torrent(hash()))
    };
    let link = resolver
        .resolve(&release, episode(), NOW, Patience::Long)
        .await
        .expect("a link")
        .into_link()
        .expect("a link");
    assert_eq!(link.url, "https://cdn.example.org/11");
    assert_eq!(link.size, 200);
    assert_eq!((link.kind, link.download), (DownloadKind::Torrent, 77));
    assert_eq!(mock.count("torrents/mylist"), 4);
    let requests: Vec<Call> = mock
        .calls()
        .into_iter()
        .filter(|call| call.url.ends_with("requestdl"))
        .collect();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].route, Route::TorBoxToken);
    assert_eq!(parameter(&requests[0], "torrent_id"), Some("77"));
    let again = resolver
        .resolve(&release, episode(), NOW + 60, Patience::Long)
        .await
        .expect("a link")
        .into_link()
        .expect("a link");
    assert_eq!(again, link);
    assert_eq!(mock.count("requestdl"), 1);
    let added = store
        .added_download(DownloadKind::Torrent, 77)
        .expect("read")
        .expect("an added download");
    assert_eq!(added.hash, HASH);
    assert_eq!(added.used_at, NOW + 60);
    let idle = NOW + 60 + i64::try_from(torbox::IDLE_REMOVAL.as_secs()).expect("seconds") + 1;
    assert_eq!(resolver.remove_idle(idle).await, Ok(1));
    let deletes: Vec<Call> = mock
        .calls()
        .into_iter()
        .filter(|call| call.url.ends_with("controltorrent"))
        .collect();
    assert_eq!(deletes.len(), 1);
    let body: Value = serde_json::from_str(&body_text(&deletes[0])).expect("JSON");
    assert_eq!(body, json!({"torrent_id": 77, "operation": "delete"}));
    assert!(
        store
            .added_download(DownloadKind::Torrent, 77)
            .expect("read")
            .is_none()
    );
    assert_eq!(resolver.remove_idle(idle).await, Ok(0));
}

#[tokio::test]
async fn a_link_is_reused_while_an_hour_and_a_half_of_its_three_hours_remain() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let mock = Mock::new(account(2));
    let resolver =
        Resolver::new(Arc::clone(&mock), Arc::clone(&store)).with_poll(Duration::from_millis(5));
    let release = Found {
        cached: true,
        ..found("Show.S01.1080p", Identity::Torrent(hash()))
    };
    let resolve = |now| {
        let resolver = &resolver;
        let release = &release;
        async move {
            resolver
                .resolve(release, episode(), now, Patience::Long)
                .await
                .expect("a link")
                .into_link()
                .expect("a link")
        }
    };
    let minute = 60;
    let lifetime = 180 * minute;
    let reused = 90 * minute;
    let link = resolve(NOW).await;
    assert_eq!(link.expires, NOW + lifetime);
    let late = resolve(NOW + reused - minute).await;
    assert_eq!(late, link);
    assert_eq!(mock.count("requestdl"), 1);
    let renewed = resolve(NOW + reused + minute).await;
    assert_eq!(mock.count("requestdl"), 2);
    assert_eq!(renewed.expires, NOW + reused + minute + lifetime);
}

#[tokio::test]
async fn an_owned_torrent_is_reused_and_kept() {
    let directory = TestDirectory::new();
    let mock = Mock::new(|call| {
        if call.url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            data(
                json!([{"id": 5, "hash": HASH.to_ascii_uppercase(), "download_finished": true, "files": torrent_files()}]),
            )
        } else if call.url.ends_with("torrents/mylist") {
            data(
                json!({"id": 5, "hash": HASH, "download_finished": true, "files": torrent_files()}),
            )
        } else if call.url.ends_with("requestdl") {
            data(json!("https://cdn.example.org/owned"))
        } else if call.url.ends_with("checkcached") {
            data(json!([]))
        } else {
            reply(404, "")
        }
    });
    let store = directory.store();
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    let mut releases = vec![
        found("Show", Identity::Torrent(hash())),
        found("N", Identity::nzb("N")),
    ];
    resolver.mark_cached(&mut releases).await.expect("marked");
    assert!(releases[0].cached);
    assert!(!releases[1].cached);
    let link = resolver
        .resolve(&releases[0], Wanted::Movie, NOW, Patience::Long)
        .await
        .expect("a link")
        .into_link()
        .expect("a link");
    assert_eq!(link.url, "https://cdn.example.org/owned");
    assert_eq!(mock.count("createtorrent"), 0);
    assert_eq!(mock.count("torrents/mylist"), 1);
    assert!(
        store
            .added_download(DownloadKind::Torrent, 5)
            .expect("read")
            .is_none()
    );
    assert_eq!(resolver.remove_idle(NOW * 2).await, Ok(0));
}

#[tokio::test]
async fn a_removed_download_is_not_found_in_the_known_list() {
    let directory = TestDirectory::new();
    let deleted = Arc::new(AtomicBool::new(false));
    let gone = Arc::clone(&deleted);
    let mock = Mock::new(move |call| {
        let removed = gone.load(Ordering::SeqCst);
        if call.url.ends_with("controltorrent") {
            gone.store(true, Ordering::SeqCst);
            data(Value::Null)
        } else if call.url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            if removed {
                data(json!([]))
            } else {
                data(
                    json!([{"id": 5, "hash": HASH, "download_finished": true, "files": torrent_files()}]),
                )
            }
        } else if call.url.ends_with("torrents/mylist") {
            let id = parameter(call, "id").unwrap_or_default();
            if id == "5" && removed {
                reply(404, "")
            } else {
                data(
                    json!({"id": id.parse::<i64>().unwrap_or_default(), "hash": HASH, "download_finished": true, "files": torrent_files()}),
                )
            }
        } else if call.url.ends_with("createtorrent") {
            data(json!({"torrent_id": 6, "hash": HASH}))
        } else if call.url.ends_with("requestdl") {
            data(json!("https://cdn.example.org/again"))
        } else if call.url.ends_with("checkcached") {
            data(json!([]))
        } else {
            reply(404, "")
        }
    });
    let store = directory.store();
    store
        .add_download(DownloadKind::Torrent, 5, HASH, 0)
        .await
        .expect("an added download");
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    let mut releases = vec![found("Show", Identity::Torrent(hash()))];
    resolver.mark_cached(&mut releases).await.expect("marked");
    assert_eq!(resolver.remove_idle(NOW).await, Ok(1));
    let link = resolver
        .resolve(&releases[0], Wanted::Movie, NOW, Patience::Long)
        .await
        .expect("a link")
        .into_link()
        .expect("a link");
    assert_eq!(link.url, "https://cdn.example.org/again");
    assert_eq!(mock.count("createtorrent"), 1);
}

#[tokio::test(start_paused = true)]
async fn an_old_download_list_is_read_again() {
    let directory = TestDirectory::new();
    let mock = Mock::new(|call| {
        if call.url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            data(
                json!([{"id": 5, "hash": HASH, "download_finished": true, "files": torrent_files()}]),
            )
        } else if call.url.ends_with("torrents/mylist") {
            data(
                json!({"id": 5, "hash": HASH, "download_finished": true, "files": torrent_files()}),
            )
        } else if call.url.ends_with("requestdl") {
            data(json!("https://cdn.example.org/owned"))
        } else if call.url.ends_with("checkcached") {
            data(json!([]))
        } else {
            reply(404, "")
        }
    });
    let resolver = Resolver::new(Arc::clone(&mock), directory.store());
    let mut releases = vec![found("Show", Identity::Torrent(hash()))];
    resolver.mark_cached(&mut releases).await.expect("marked");
    tokio::time::advance(Duration::from_secs(31)).await;
    resolver
        .resolve(&releases[0], Wanted::Movie, NOW, Patience::Long)
        .await
        .expect("a link");
    assert_eq!(mock.count("torrents/mylist"), 2);
}

#[tokio::test]
async fn a_failed_torrent_of_the_user_is_not_removed() {
    let directory = TestDirectory::new();
    let mock = Mock::new(|call| {
        if call.url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            data(json!([{"id": 5, "hash": HASH, "download_state": "error", "files": []}]))
        } else if call.url.ends_with("torrents/mylist") {
            data(json!({"id": 5, "hash": HASH, "download_state": "error", "files": []}))
        } else if call.url.ends_with("checkcached") {
            data(json!([]))
        } else {
            reply(404, "")
        }
    });
    let resolver =
        Resolver::new(Arc::clone(&mock), directory.store()).with_poll(Duration::from_millis(5));
    let release = found("Show", Identity::Torrent(hash()));
    assert_eq!(
        resolver
            .resolve(&release, Wanted::Movie, NOW, Patience::Long)
            .await
            .expect_err("a failed torrent"),
        Error::Failed
    );
    assert_eq!(mock.count("controltorrent"), 0);
}

#[tokio::test]
async fn a_failed_download_is_removed_and_reported() {
    let directory = TestDirectory::new();
    let mock = Mock::new(|call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, "<nzb>segments</nzb>")
        } else if url.ends_with("usenet/createusenetdownload") {
            data(json!({"usenetdownload_id": 9, "hash": "h", "auth_id": "x"}))
        } else if url.ends_with("usenet/mylist") {
            data(json!({
                "id": 9,
                "hash": "h",
                "download_state": "failed (Aborted, cannot be completed)",
                "download_present": false,
                "download_finished": true,
                "files": []
            }))
        } else if url.ends_with("usenet/controlusenetdownload") {
            data(Value::Null)
        } else {
            reply(404, "")
        }
    });
    let store = directory.store();
    let resolver =
        Resolver::new(Arc::clone(&mock), Arc::clone(&store)).with_poll(Duration::from_millis(5));
    let release = Found {
        nzb: Some(NzbLink {
            route: Route::Indexer(0),
            url: NZB_LINK.to_owned(),
        }),
        ..found("The.Matrix.1999.1080p.WEB-DL", Identity::nzb(NZB_LINK))
    };
    assert_eq!(
        resolver
            .resolve(&release, Wanted::Movie, NOW, Patience::Long)
            .await
            .expect_err("a failed download"),
        Error::Failed
    );
    let calls = mock.calls();
    assert!(
        calls
            .iter()
            .any(|call| call.url.ends_with("usenet/controlusenetdownload"))
    );
    assert!(!calls.iter().any(|call| call.url.ends_with("requestdl")));
    assert!(
        store
            .download_by_hash(DownloadKind::Usenet, &Identity::nzb(NZB_LINK).text())
            .expect("read")
            .is_none()
    );
}

#[tokio::test]
async fn an_nzb_goes_through_the_indexer_and_is_uploaded() {
    let directory = TestDirectory::new();
    let mock = Mock::new(|call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, "<nzb>segments</nzb>")
        } else if url.ends_with("usenet/createusenetdownload") {
            data(json!({"usenetdownload_id": 9, "hash": "h", "auth_id": "x"}))
        } else if url.ends_with("usenet/mylist") {
            data(
                json!({"id": 9, "hash": "h", "download_present": true, "files": [{"id": 1, "name": "movie.mkv", "size": 5}]}),
            )
        } else if url.ends_with("usenet/requestdl") {
            data(json!("https://cdn.example.org/usenet"))
        } else {
            reply(404, "")
        }
    });
    let store = directory.store();
    let resolver =
        Resolver::new(Arc::clone(&mock), Arc::clone(&store)).with_poll(Duration::from_millis(5));
    let release = Found {
        nzb: Some(NzbLink {
            route: Route::Indexer(0),
            url: NZB_LINK.to_owned(),
        }),
        ..found("The.Matrix.1999.1080p.WEB-DL", Identity::nzb(NZB_LINK))
    };
    let link = resolver
        .resolve(&release, Wanted::Movie, NOW, Patience::Long)
        .await
        .expect("a link")
        .into_link()
        .expect("a link");
    assert_eq!(link.url, "https://cdn.example.org/usenet");
    let calls = mock.calls();
    assert_eq!(calls[0].route, Route::Indexer(0));
    assert!(calls[0].grab);
    assert!(calls[1..].iter().all(|call| !call.grab));
    let upload = calls
        .iter()
        .find(|call| call.url.ends_with("createusenetdownload"))
        .expect("an upload");
    assert_eq!(upload.route, Route::TorBox);
    let body = body_text(upload);
    assert!(body.contains("<nzb>segments</nzb>"), "{body}");
    assert!(!body.contains("indexer.example.org"), "{body}");
    let requests: Vec<&Call> = calls
        .iter()
        .filter(|call| call.url.ends_with("requestdl"))
        .collect();
    assert_eq!(parameter(requests[0], "usenet_id"), Some("9"));
    let stored = store
        .download_by_hash(DownloadKind::Usenet, &Identity::nzb(NZB_LINK).text())
        .expect("read")
        .map(|download| download.remote_id);
    assert_eq!(stored, Some(9));
    let other = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    other
        .resolve(&release, Wanted::Movie, NOW + 1, Patience::Long)
        .await
        .expect("a link")
        .into_link()
        .expect("a link");
    assert_eq!(mock.count("createusenetdownload"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_download_that_never_finishes_times_out() {
    let directory = TestDirectory::new();
    let mock = Mock::new(account(usize::MAX));
    let resolver =
        Resolver::new(Arc::clone(&mock), directory.store()).with_poll(Duration::from_secs(30));
    let release = Found {
        cached: true,
        ..found("Show", Identity::Torrent(hash()))
    };
    assert_eq!(
        resolver
            .resolve(&release, episode(), NOW, Patience::Long)
            .await
            .map(Resolved::into_link),
        Err(Error::Timeout)
    );
}

#[test]
fn links_expire_and_are_bounded() {
    let links = Links::new(2);
    let link = |download| Link {
        url: "https://cdn.example.org/a".to_owned(),
        expires: NOW + 10,
        size: 1,
        name: "a".to_owned(),
        kind: DownloadKind::Torrent,
        download,
    };
    let key = |text: &str| (Identity::nzb(text), Wanted::Movie);
    links.insert(key("a"), link(1));
    links.insert(key("b"), link(2));
    links.insert(key("c"), link(3));
    assert_eq!(links.len(), 2);
    assert!(links.get(&key("a"), NOW).is_none());
    assert!(links.get(&key("c"), NOW).is_some());
    assert!(links.get(&key("c"), NOW + 10).is_none());
    links.forget(DownloadKind::Torrent, 2);
    assert!(links.get(&key("b"), NOW).is_none());
    links.insert(key("d"), link(4));
    links.remove(&key("d"));
    assert!(links.get(&key("d"), NOW).is_none());
}

#[test]
fn hostile_dates_and_feeds_do_not_panic() {
    assert_eq!(
        rfc2822("01 \u{418}\u{44e}\u{43d} 2020 00:00:00 +0000"),
        None
    );
    assert_eq!(rfc2822("01 Jan 9999999999999999 00:00:00 +0000"), None);
    assert_eq!(rfc2822("01 Jan 2000 99999999999999:00:00 +0000"), None);
    let feed = format!(
        "<rss><channel><item><title>A</title><torznab:attr name=\"infohash\" value=\"{HASH}\"/><pubDate>01 \u{418}\u{44e}\u{43d} 2020 00:00:00 +0000</pubDate><size>18446744073709551615</size></item></channel></rss>"
    );
    let items = parse(&feed, Feed::Torznab, Route::Indexer(0), "x", NOW).expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].age_hours, None);
}

#[test]
fn large_feeds_parse_in_linear_time() {
    const FEED_BYTES: usize = 2 * 1024 * 1024;
    const LIMIT: Duration = Duration::from_secs(20);
    let item = "<item><title>a</title></item>";
    let feed = format!(
        "<rss><channel>{}</channel></rss>",
        item.repeat(FEED_BYTES / item.len())
    );
    let started = std::time::Instant::now();
    assert!(parse(&feed, Feed::Torznab, Route::Indexer(0), "x", NOW).is_ok());
    let text = "&".repeat(FEED_BYTES);
    assert_eq!(crate::xml::decode(&text).len(), FEED_BYTES);
    assert!(started.elapsed() < LIMIT, "{:?}", started.elapsed());
}

#[test]
fn extras_are_found_by_directory_or_last_word() {
    let file = |id, name: &str| RemoteFile {
        id,
        name: name.to_owned(),
        size: 100 + u64::try_from(id).expect("an id"),
    };
    let show = vec![file(1, "Trailer.Park.Boys.S01E02.1080p.WEB.mkv")];
    assert_eq!(pick(&show, episode(), None).map(|file| file.id), Some(1));
    let extras = vec![file(1, "Extras.S01E02.720p.mkv")];
    assert_eq!(pick(&extras, episode(), None).map(|file| file.id), Some(1));
    let movie = vec![
        file(1, "Movie.2010/Extras/Making.Of.mkv"),
        file(2, "Movie.2010/Movie.2010.1080p-sample.mkv"),
        file(0, "Movie.2010/Movie.2010.1080p.mkv"),
    ];
    assert_eq!(
        pick(&movie, Wanted::Movie, None).map(|file| file.id),
        Some(0)
    );
    let wrong = vec![file(1, "Show.S01E05.1080p.WEB.mkv")];
    assert!(pick(&wrong, episode(), None).is_none());
    let unnamed = vec![file(1, "video.mkv")];
    assert_eq!(pick(&unnamed, episode(), None).map(|file| file.id), Some(1));
}

#[tokio::test(start_paused = true)]
async fn a_slow_request_keeps_the_results_of_the_other() {
    let mock = Mock::new(|call| {
        if parameter(call, "ep").is_some() {
            reply(200, TORZNAB_FEED)
        } else {
            reply(200, "<rss><channel></channel></rss>")
        }
    });
    let slow = Mock::with_slow(|_| reply(200, ""), vec![Route::Indexer(0)]);
    let both = Arc::new(Either { fast: mock, slow });
    let report = search(&both, vec![Source::Feed(indexer())], &episode_query(), NOW).await;
    assert_eq!(report.found.len(), 2);
    assert_eq!(report.failed, vec![("indexer", Error::Timeout)]);
}

struct Either {
    fast: Arc<Mock>,
    slow: Arc<Mock>,
}

impl Http for Either {
    async fn send(&self, call: Call) -> Result<Reply, Error> {
        if parameter(&call, "ep").is_some() {
            self.fast.send(call).await
        } else {
            self.slow.send(call).await
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_huge_retry_after_gives_up_without_a_panic() {
    let mock = Mock::new(|_| Reply {
        status: 429,
        retry_after: Some(Duration::from_secs(u64::MAX)),
        remaining: None,
        body: Bytes::new(),
    });
    let client = TorBox::new(Arc::clone(&mock));
    assert_eq!(
        client.downloads(DownloadKind::Torrent).await,
        Err(Error::RateLimited)
    );
    assert_eq!(
        client.create_torrent(hash(), false).await,
        Err(Error::RateLimited)
    );
}

#[tokio::test(start_paused = true)]
async fn a_limited_torbox_endpoint_does_not_hold_back_the_others() {
    const LIMITED_FOR: Duration = Duration::from_secs(3600);
    const LINK: &str = "https://cdn.example/file";
    let mock = Mock::new(|call| {
        if call.url.ends_with("checkcached") {
            Reply {
                status: 429,
                retry_after: Some(LIMITED_FOR),
                remaining: None,
                body: Bytes::new(),
            }
        } else {
            data(json!(LINK))
        }
    });
    let client = TorBox::new(Arc::clone(&mock));
    assert_eq!(client.cached(&[hash()]).await, Err(Error::RateLimited));
    let started = tokio::time::Instant::now();
    assert_eq!(
        client.link(DownloadKind::Torrent, 1, 0).await,
        Ok(LINK.to_owned())
    );
    assert!(started.elapsed() < LIMITED_FOR);
    assert_eq!(mock.count("torrents/requestdl"), 1);
}

#[tokio::test(start_paused = true)]
async fn an_endpoint_with_no_requests_left_waits_for_its_reset() {
    const RESET_IN: Duration = Duration::from_secs(7);
    const LINK: &str = "https://cdn.example/file";
    let mock = Mock::new(|call| {
        if call.url.ends_with("checkcached") {
            Reply {
                status: 200,
                retry_after: Some(RESET_IN),
                remaining: Some(0),
                body: Bytes::from(
                    json!({"success": true, "error": null, "detail": "", "data": []}).to_string(),
                ),
            }
        } else {
            Reply {
                retry_after: Some(RESET_IN),
                remaining: Some(1),
                ..data(json!(LINK))
            }
        }
    });
    let client = TorBox::new(Arc::clone(&mock));
    let started = tokio::time::Instant::now();
    assert!(
        client
            .cached(&[hash()])
            .await
            .expect("an answer")
            .is_empty()
    );
    assert_eq!(started.elapsed(), Duration::ZERO);
    for _ in 0..2 {
        assert_eq!(
            client.link(DownloadKind::Torrent, 1, 0).await,
            Ok(LINK.to_owned())
        );
    }
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert!(
        client
            .cached(&[hash()])
            .await
            .expect("an answer")
            .is_empty()
    );
    assert_eq!(started.elapsed(), RESET_IN);
    assert_eq!(mock.count("checkcached"), 2);
}

#[tokio::test(start_paused = true)]
async fn an_hourly_limit_with_no_creates_left_holds_only_the_uncached_creates() {
    const HOURLY_RESET_IN: Duration = Duration::from_secs(1800);
    const CREATED: i64 = 5;
    let mock = Mock::new(|_| Reply {
        retry_after: Some(HOURLY_RESET_IN),
        remaining: Some(0),
        ..data(json!({"torrent_id": CREATED}))
    });
    let client = TorBox::new(Arc::clone(&mock));
    let started = tokio::time::Instant::now();
    assert_eq!(client.create_torrent(hash(), false).await, Ok(CREATED));
    assert_eq!(client.create_torrent(hash(), true).await, Ok(CREATED));
    assert_eq!(client.create_torrent(hash(), true).await, Ok(CREATED));
    assert_eq!(started.elapsed(), Duration::ZERO);
    let held =
        tokio::time::timeout(HOURLY_RESET_IN / 2, client.create_torrent(hash(), false)).await;
    assert!(held.is_err());
    assert_eq!(mock.count("createtorrent"), 3);
    assert_eq!(client.create_torrent(hash(), false).await, Ok(CREATED));
    assert_eq!(started.elapsed(), HOURLY_RESET_IN);
}

#[tokio::test(start_paused = true)]
async fn a_spent_window_or_a_429_waits_at_least_a_second_and_a_missing_retry_time_waits_the_window()
{
    const SHORTEST: Duration = Duration::from_secs(1);
    let answers = Arc::new(Mutex::new(vec![
        (200, None, None),
        (200, None, Some(0)),
        (200, Some(Duration::ZERO), Some(0)),
        (200, None, None),
        (429, Some(Duration::ZERO), None),
    ]));
    let mock = Mock::new(move |_| {
        let (status, retry_after, remaining) =
            answers.lock().expect("answers").pop().expect("an answer");
        Reply {
            status,
            retry_after,
            remaining,
            ..data(json!([]))
        }
    });
    let client = TorBox::new(Arc::clone(&mock));
    let started = tokio::time::Instant::now();
    assert!(
        client
            .cached(&[hash()])
            .await
            .expect("an answer")
            .is_empty()
    );
    assert_eq!(started.elapsed(), SHORTEST);
    assert!(
        client
            .cached(&[hash()])
            .await
            .expect("an answer")
            .is_empty()
    );
    assert_eq!(started.elapsed(), SHORTEST);
    assert!(
        client
            .cached(&[hash()])
            .await
            .expect("an answer")
            .is_empty()
    );
    assert_eq!(started.elapsed(), SHORTEST * 2);
    assert!(
        client
            .cached(&[hash()])
            .await
            .expect("an answer")
            .is_empty()
    );
    assert_eq!(
        started.elapsed(),
        SHORTEST * 2 + Duration::from_secs(torbox::RATE_WINDOW_SECONDS)
    );
    assert_eq!(mock.count("checkcached"), 5);
}

#[tokio::test(start_paused = true)]
async fn a_late_reset_holds_its_endpoint_and_a_far_one_holds_nothing_there() {
    const SKEWED: Duration = Duration::from_secs(torbox::RATE_WINDOW_SECONDS + 1);
    const FAR: Duration = Duration::from_secs(3 * torbox::RATE_WINDOW_SECONDS);
    let waits = Arc::new(Mutex::new(vec![None, Some(FAR), None, Some(SKEWED)]));
    let mock = Mock::new(move |_| {
        let wait = waits.lock().expect("waits").pop().expect("a wait");
        Reply {
            retry_after: wait,
            remaining: wait.map(|_| 0),
            ..data(json!([]))
        }
    });
    let client = TorBox::new(Arc::clone(&mock));
    let started = tokio::time::Instant::now();
    for _ in 0..2 {
        assert!(
            client
                .cached(&[hash()])
                .await
                .expect("an answer")
                .is_empty()
        );
    }
    assert_eq!(started.elapsed(), SKEWED);
    for _ in 0..2 {
        assert!(
            client
                .cached(&[hash()])
                .await
                .expect("an answer")
                .is_empty()
        );
    }
    assert_eq!(started.elapsed(), SKEWED);
    assert_eq!(mock.count("checkcached"), 4);
}

#[test]
fn the_remaining_requests_come_from_their_header() {
    use crabby_egress::header::{HeaderMap, HeaderValue};
    let mut headers = HeaderMap::new();
    assert_eq!(crate::http::remaining(&headers), None);
    headers.insert("X-RateLimit-Remaining", HeaderValue::from_static(" 0 "));
    assert_eq!(crate::http::remaining(&headers), Some(0));
    headers.insert("x-ratelimit-remaining", HeaderValue::from_static("299"));
    assert_eq!(crate::http::remaining(&headers), Some(299));
    headers.insert("x-ratelimit-remaining", HeaderValue::from_static("many"));
    assert_eq!(crate::http::remaining(&headers), None);
}

#[tokio::test(start_paused = true)]
async fn a_dropped_resolve_still_records_the_torrent_it_created() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let mock = Mock::with_slow(account(0), vec![Route::TorBox]);
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    let release = found("Show.S01", Identity::Torrent(hash()));
    let dropped = tokio::time::timeout(
        SLOW * 3 / 2,
        resolver.resolve(&release, episode(), NOW, Patience::Long),
    )
    .await;
    assert!(dropped.is_err());
    assert_eq!(mock.count("createtorrent"), 1);
    let recorded = || {
        store
            .download_by_hash(DownloadKind::Torrent, HASH)
            .expect("read")
            .is_some()
    };
    assert!(!recorded());
    tokio::time::sleep(SLOW).await;
    for _ in 0..RECORD_POLLS {
        if recorded() {
            break;
        }
        std::thread::sleep(RECORD_POLL);
    }
    assert!(recorded());
}

#[tokio::test]
async fn a_failed_delete_keeps_the_download() {
    let directory = TestDirectory::new();
    let store = directory.store();
    store
        .add_download(DownloadKind::Torrent, 77, HASH, NOW)
        .await
        .expect("added");
    let mock = Mock::new(|_| reply(503, "Service Unavailable"));
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    assert_eq!(resolver.remove_idle(NOW * 2).await, Err(Error::Status(503)));
    assert!(
        store
            .added_download(DownloadKind::Torrent, 77)
            .expect("read")
            .is_some()
    );
    let gone = Mock::new(|call| {
        if call.url.ends_with("controltorrent") {
            reply(
                500,
                json!({"success": false, "error": "UNKNOWN"}).to_string(),
            )
        } else {
            data(Value::Null)
        }
    });
    let resolver = Resolver::new(gone, Arc::clone(&store));
    assert_eq!(resolver.remove_idle(NOW * 2).await, Ok(1));
}

#[tokio::test]
async fn different_nzbs_with_similar_titles_have_their_own_downloads() {
    let directory = TestDirectory::new();
    let created = Arc::new(AtomicUsize::new(0));
    let next = Arc::clone(&created);
    let mock = Mock::new(move |call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, format!("<nzb>{url}</nzb>"))
        } else if url.ends_with("createusenetdownload") {
            let id = 10 + next.fetch_add(1, Ordering::SeqCst);
            data(json!({"usenetdownload_id": id}))
        } else if url.ends_with("usenet/mylist") {
            let id = parameter(call, "id").unwrap_or_default().to_owned();
            data(
                json!({"id": id.parse::<i64>().unwrap_or(0), "download_present": true, "files": [{"id": 1, "name": "a.mkv", "size": 5}]}),
            )
        } else if url.ends_with("usenet/requestdl") {
            data(json!(format!(
                "https://cdn.example.org/{}",
                parameter(call, "usenet_id").unwrap_or_default()
            )))
        } else {
            reply(404, "")
        }
    });
    let resolver =
        Resolver::new(Arc::clone(&mock), directory.store()).with_poll(Duration::from_millis(5));
    let release = |title: &str, id: &str| {
        let url = format!("https://indexer.example.org/api?t=get&id={id}");
        Found {
            nzb: Some(NzbLink {
                route: Route::Indexer(0),
                url: url.clone(),
            }),
            ..found(title, Identity::nzb(&url))
        }
    };
    let first = release("\u{9032}\u{6483}\u{306e}\u{5de8}\u{4eba} 01", "first");
    let second = release("\u{9b3c}\u{6ec5}\u{306e}\u{5203} 01", "second");
    let one = resolver
        .resolve(&first, Wanted::Movie, NOW, Patience::Long)
        .await
        .expect("a link")
        .into_link()
        .expect("a link");
    let two = resolver
        .resolve(&second, Wanted::Movie, NOW, Patience::Long)
        .await
        .expect("a link")
        .into_link()
        .expect("a link");
    assert_ne!(one.url, two.url);
    assert_eq!(created.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_queued_torrent_is_adopted_when_it_starts() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let running = Arc::clone(&started);
    let mock = Mock::new(move |call| {
        let url = call.url.as_str();
        let listed = running.load(Ordering::SeqCst);
        if url.ends_with("torrents/createtorrent") {
            data(json!({"queued_id": 5, "hash": HASH}))
        } else if url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            if listed {
                data(
                    json!([{"id": 88, "hash": HASH, "download_present": true, "files": torrent_files()}]),
                )
            } else {
                data(json!([]))
            }
        } else if url.ends_with("torrents/mylist") {
            data(
                json!({"id": 88, "hash": HASH, "download_present": true, "files": torrent_files()}),
            )
        } else if url.ends_with("requestdl") {
            data(json!("https://cdn.example.org/queued"))
        } else if url.ends_with("controltorrent") {
            data(Value::Null)
        } else {
            reply(404, "")
        }
    });
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    let release = found("Show.S01", Identity::Torrent(hash()));
    assert_eq!(
        resolver
            .resolve(&release, episode(), NOW, Patience::Long)
            .await
            .map(Resolved::into_link),
        Err(Error::Queued(5))
    );
    assert!(
        store
            .added_download(DownloadKind::Torrent, -5)
            .expect("read")
            .is_some()
    );
    started.store(true, Ordering::SeqCst);
    let link = resolver
        .resolve(&release, episode(), NOW + 10, Patience::Long)
        .await
        .expect("a link")
        .into_link()
        .expect("a link");
    assert_eq!(link.download, 88);
    assert!(
        store
            .added_download(DownloadKind::Torrent, -5)
            .expect("read")
            .is_none()
    );
    assert!(
        store
            .added_download(DownloadKind::Torrent, 88)
            .expect("read")
            .is_some()
    );
    store
        .add_download(DownloadKind::Torrent, -6, OTHER_HASH, NOW)
        .await
        .expect("added");
    let idle = NOW + 10 + i64::try_from(torbox::IDLE_REMOVAL.as_secs()).expect("seconds") + 1;
    assert_eq!(resolver.remove_idle(idle).await, Ok(2));
    assert_eq!(mock.count("controltorrent"), 1);
}

#[tokio::test]
async fn the_download_list_is_read_in_pages() {
    let mock = Mock::new(|call| {
        let offset: usize = parameter(call, "offset")
            .unwrap_or("0")
            .parse()
            .unwrap_or(0);
        let count = if offset == 0 { 1000 } else { 1 };
        let items: Vec<Value> = (0..count)
            .map(|index| json!({"id": offset + index, "hash": OTHER_HASH}))
            .collect();
        data(Value::Array(items))
    });
    let client = TorBox::new(Arc::clone(&mock));
    let downloads = client
        .downloads(DownloadKind::Torrent)
        .await
        .expect("downloads");
    assert_eq!(downloads.len(), 1001);
    assert_eq!(mock.count("torrents/mylist"), 2);
}

const NEWS_PIPE: usize = 1 << 16;
const YENC_LINE: usize = 128;
const YENC_OFFSET: u8 = 42;
const YENC_ESCAPE_OFFSET: u8 = 64;
const YENC_CRITICAL: [u8; 7] = [0x00, 0x0A, 0x0D, b'=', b'.', b'\t', b' '];
const CRC_POLYNOMIAL: u32 = 0xEDB8_8320;
const MOVIE_PART: usize = 600;
const MOVIE_SIZE: usize = 1000;

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ CRC_POLYNOMIAL
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn yenc_part(
    name: &str,
    data: &[u8],
    number: usize,
    parts: usize,
    total: usize,
    begin: usize,
) -> Vec<u8> {
    let mut body = format!(
        "=ybegin part={number} total={parts} line={YENC_LINE} size={total} name={name}\r\n=ypart begin={} end={}\r\n",
        begin + 1,
        begin + data.len()
    )
    .into_bytes();
    let mut column = 0;
    for byte in data {
        let encoded = byte.wrapping_add(YENC_OFFSET);
        if YENC_CRITICAL.contains(&encoded) {
            body.push(b'=');
            body.push(encoded.wrapping_add(YENC_ESCAPE_OFFSET));
            column += 2;
        } else {
            body.push(encoded);
            column += 1;
        }
        if column >= YENC_LINE {
            body.extend_from_slice(b"\r\n");
            column = 0;
        }
    }
    if column > 0 {
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(
        format!(
            "=yend size={} part={number} pcrc32={:08x}\r\n",
            data.len(),
            crc32(data)
        )
        .as_bytes(),
    );
    body
}

#[derive(Default)]
struct NewsMock {
    articles: Mutex<std::collections::HashMap<String, Vec<u8>>>,
}

impl NewsMock {
    async fn serve(self: Arc<Self>, stream: DuplexStream) {
        let (read, mut write) = tokio::io::split(stream);
        let mut lines = BufReader::new(read).lines();
        let _ = write.write_all(b"200 ready\r\n").await;
        while let Ok(Some(line)) = lines.next_line().await {
            let mut reply = Vec::new();
            let id = |command: &str| {
                line.strip_prefix(command)
                    .and_then(|rest| rest.strip_prefix('<'))
                    .and_then(|rest| rest.strip_suffix('>'))
                    .map(str::to_owned)
            };
            if let Some(id) = id("BODY ") {
                match self.articles.lock().expect("articles").get(&id) {
                    Some(body) => {
                        reply.extend_from_slice(format!("222 0 <{id}>\r\n").as_bytes());
                        reply.extend_from_slice(body);
                        reply.extend_from_slice(b".\r\n");
                    }
                    None => reply.extend_from_slice(b"430 no\r\n"),
                }
            } else if let Some(id) = id("STAT ") {
                if self.articles.lock().expect("articles").contains_key(&id) {
                    reply.extend_from_slice(format!("223 0 <{id}>\r\n").as_bytes());
                } else {
                    reply.extend_from_slice(b"430 no\r\n");
                }
            } else if line == "QUIT" {
                let _ = write.write_all(b"205 bye\r\n").await;
                return;
            } else {
                reply.extend_from_slice(b"500 what\r\n");
            }
            if write.write_all(&reply).await.is_err() {
                return;
            }
        }
    }
}

struct LocalNews(Arc<NewsMock>);

impl Connect for LocalNews {
    type Stream = DuplexStream;

    async fn connect(&self) -> std::io::Result<DuplexStream> {
        let (client, server) = duplex(NEWS_PIPE);
        tokio::spawn(Arc::clone(&self.0).serve(server));
        Ok(client)
    }
}

const MOVIE_NAME: &str = "Movie.2020.1080p.WEB-DL.mkv";

fn movie_bytes() -> Vec<u8> {
    (0..MOVIE_SIZE)
        .map(|index| u8::try_from(index * 7 % 256).expect("a byte"))
        .collect()
}

fn movie_nzb() -> String {
    format!(
        r#"<?xml version="1.0" encoding="iso-8859-1" ?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">
 <file poster="p" date="1" subject="{MOVIE_NAME} yEnc (1/2)">
  <groups><group>alt.binaries.test</group></groups>
  <segments>
   <segment bytes="900" number="2">part2@test</segment>
   <segment bytes="900" number="1">part1@test</segment>
  </segments>
 </file>
 <file poster="p" date="1" subject="Movie.2020.1080p.WEB-DL.nfo yEnc (1/1)">
  <segments><segment bytes="10" number="1">nfo@test</segment></segments>
 </file>
</nzb>"#
    )
}

fn news_with(parts: &[usize]) -> Arc<NewsMock> {
    let data = movie_bytes();
    let mock = NewsMock::default();
    let count = MOVIE_SIZE.div_ceil(MOVIE_PART);
    for &number in parts {
        let begin = (number - 1) * MOVIE_PART;
        let end = (begin + MOVIE_PART).min(MOVIE_SIZE);
        mock.articles.lock().expect("articles").insert(
            format!("part{number}@test"),
            yenc_part(
                MOVIE_NAME,
                &data[begin..end],
                number,
                count,
                MOVIE_SIZE,
                begin,
            ),
        );
    }
    Arc::new(mock)
}

fn usenet_mock(cached: Option<String>) -> Arc<Mock> {
    Mock::new(move |call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, movie_nzb())
        } else if url.ends_with("usenet/checkcached") {
            match &cached {
                Some(hash) => data(json!([{"hash": hash, "name": "x", "size": 1}])),
                None => data(json!([])),
            }
        } else if url.ends_with("usenet/createusenetdownload") {
            data(json!({"usenetdownload_id": 9, "hash": "h", "auth_id": "x"}))
        } else if url.ends_with("usenet/mylist") {
            data(
                json!({"id": 9, "hash": "h", "download_present": true, "files": [{"id": 1, "name": MOVIE_NAME, "size": 5}]}),
            )
        } else if url.ends_with("usenet/requestdl") {
            data(json!("https://cdn.example.org/usenet"))
        } else {
            reply(404, "")
        }
    })
}

fn movie_release() -> Found {
    Found {
        nzb: Some(NzbLink {
            route: Route::Indexer(0),
            url: NZB_LINK.to_owned(),
        }),
        ..found("Movie.2020.1080p.WEB-DL", Identity::nzb(NZB_LINK))
    }
}

fn md5_text(text: &str) -> String {
    let digest =
        btls::hash::hash(btls::hash::MessageDigest::md5(), text.as_bytes()).expect("a digest");
    crate::model::hex(&digest)
}

#[test]
fn the_cache_keys_of_an_nzb_are_its_md5_and_the_md5_of_first_message_ids() {
    let nzb = movie_nzb();
    let keys = cache_keys(nzb.as_bytes());
    assert!(keys.contains(&md5_text(&nzb)));
    assert!(keys.contains(&md5_text("part1@test")));
    assert!(!keys.contains(&md5_text("part2@test")));
    assert!(
        keys.iter()
            .all(|key| key.len() == 32 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
    );
    assert_eq!(cache_keys(b"not xml"), vec![md5_text("not xml")]);
}

#[tokio::test]
async fn touching_an_uncached_torrent_adds_it_without_waiting() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let mock = Mock::new(account(usize::MAX));
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    let cached = sized("Show.S01", HASH, 1, true);
    resolver.touch(&cached, NOW).await.expect("touched");
    assert!(mock.calls().is_empty());
    let uncached = sized("Show.S01", HASH, 1, false);
    resolver.touch(&uncached, NOW).await.expect("touched");
    assert_eq!(mock.count("torrents/createtorrent"), 1);
    assert_eq!(mock.count("torrents/requestdl"), 0);
    assert!(
        !mock
            .calls()
            .iter()
            .any(|call| body_text(call).contains("add_only_if_cached"))
    );
    assert!(
        store
            .added_download(DownloadKind::Torrent, 77)
            .expect("read")
            .is_some()
    );
}

#[tokio::test]
async fn touching_an_uncached_nzb_adds_it_once_without_waiting() {
    let directory = TestDirectory::new();
    let mock = usenet_mock(None);
    let resolver = Resolver::new(Arc::clone(&mock), directory.store());
    let release = movie_release();
    resolver.touch(&release, NOW).await.expect("touched");
    resolver.touch(&release, NOW).await.expect("touched");
    assert_eq!(mock.count("usenet/createusenetdownload"), 1);
    assert_eq!(mock.count("usenet/requestdl"), 0);
    let grabs = mock
        .calls()
        .iter()
        .filter(|call| call.url.starts_with("https://indexer.example.org/"))
        .count();
    assert_eq!(grabs, 1);
}

#[tokio::test]
async fn a_refused_touch_is_not_tried_again_soon() {
    let directory = TestDirectory::new();
    let mock = Mock::new(|call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, movie_nzb())
        } else if url.ends_with("usenet/checkcached") {
            data(json!([]))
        } else if url.ends_with("usenet/createusenetdownload") {
            data(json!({"queued_id": 3}))
        } else {
            reply(404, "")
        }
    });
    let resolver = Resolver::new(Arc::clone(&mock), directory.store());
    let release = movie_release();
    let grabs = || {
        mock.calls()
            .iter()
            .filter(|call| call.url.starts_with("https://indexer.example.org/"))
            .count()
    };
    assert_eq!(resolver.touch(&release, NOW).await, Err(Error::Queued(3)));
    assert_eq!(resolver.touch(&release, NOW + 60).await, Ok(()));
    assert_eq!(grabs(), 1);
    let later = NOW + crate::resolve::TOUCH_RETRY_SECONDS;
    assert_eq!(resolver.touch(&release, later).await, Err(Error::Queued(3)));
    assert_eq!(grabs(), 2);
}

#[tokio::test]
async fn idle_removal_keeps_an_unfinished_download_for_a_day() {
    let directory = TestDirectory::new();
    let mock = Mock::new(account(usize::MAX));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store());
    let uncached = sized("Show.S01", HASH, 1, false);
    resolver.touch(&uncached, NOW).await.expect("touched");
    let idle = NOW + i64::try_from(torbox::IDLE_REMOVAL.as_secs()).expect("seconds") + 1;
    assert_eq!(resolver.remove_idle(idle).await, Ok(0));
    assert_eq!(mock.count("controltorrent"), 0);
    let late = NOW + crate::resolve::UNFINISHED_HOLD_SECONDS;
    assert_eq!(resolver.remove_idle(late).await, Ok(1));
    assert_eq!(mock.count("controltorrent"), 1);
}

#[tokio::test]
async fn a_stored_nzb_download_is_used_when_the_grab_fails() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let lists = AtomicUsize::new(0);
    let mock = Mock::new(move |call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(404, "")
        } else if url.ends_with("usenet/mylist") {
            let ready = lists.fetch_add(1, Ordering::SeqCst) > 0;
            data(
                json!({"id": 9, "hash": "h", "download_present": ready, "files": [{"id": 1, "name": MOVIE_NAME, "size": 5}]}),
            )
        } else if url.ends_with("usenet/requestdl") {
            data(json!("https://cdn.example.org/usenet"))
        } else {
            reply(404, "")
        }
    });
    let release = movie_release();
    store
        .add_download(DownloadKind::Usenet, 9, &release.identity.text(), NOW)
        .await
        .expect("added");
    let pool = Arc::new(Pool::new(LocalNews(news_with(&[1, 2])), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), store)
        .with_poll(Duration::from_millis(1))
        .with_direct(pool);
    let link = resolver
        .resolve(&release, Wanted::Movie, NOW, Patience::Brief)
        .await
        .expect("a source")
        .into_link()
        .expect("a link");
    assert_eq!(link.download, 9);
    assert_eq!(mock.count("usenet/createusenetdownload"), 0);
}

#[tokio::test]
async fn idle_removal_adopts_the_id_of_an_unfinished_queued_download() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let mock = Mock::new(|call| {
        let url = call.url.as_str();
        if url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            data(json!([{"id": 88, "hash": HASH, "download_present": false, "files": []}]))
        } else if url.ends_with("torrents/mylist") {
            data(json!({"id": 88, "hash": HASH, "download_present": false, "files": []}))
        } else {
            reply(404, "")
        }
    });
    store
        .add_download(DownloadKind::Torrent, -5, HASH, NOW)
        .await
        .expect("added");
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    let idle = NOW + i64::try_from(torbox::IDLE_REMOVAL.as_secs()).expect("seconds") + 1;
    assert_eq!(resolver.remove_idle(idle).await, Ok(0));
    assert!(
        store
            .added_download(DownloadKind::Torrent, -5)
            .expect("read")
            .is_none()
    );
    let adopted = store
        .added_download(DownloadKind::Torrent, 88)
        .expect("read")
        .expect("the adopted download");
    assert_eq!(adopted.used_at, NOW);
}

#[tokio::test]
async fn idle_removal_reads_the_download_list_again_for_a_queued_download() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let lists = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&lists);
    let mock = Mock::new(move |call| {
        let url = call.url.as_str();
        if url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                data(json!([]))
            } else {
                data(json!([{"id": 88, "hash": HASH, "download_present": false, "files": []}]))
            }
        } else if url.ends_with("torrents/mylist") {
            data(json!({"id": 88, "hash": HASH, "download_present": false, "files": []}))
        } else if url.ends_with("checkcached") {
            data(json!([]))
        } else {
            reply(404, "")
        }
    });
    store
        .add_download(DownloadKind::Torrent, -5, HASH, NOW)
        .await
        .expect("added");
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    let mut releases = vec![found("Show", Identity::Torrent(hash()))];
    resolver.mark_cached(&mut releases).await.expect("marked");
    let idle = NOW + i64::try_from(torbox::IDLE_REMOVAL.as_secs()).expect("seconds") + 1;
    assert_eq!(resolver.remove_idle(idle).await, Ok(0));
    assert!(
        store
            .added_download(DownloadKind::Torrent, 88)
            .expect("read")
            .is_some()
    );
    assert_eq!(lists.load(Ordering::SeqCst), 2);
}

#[test]
fn a_download_list_asked_before_a_removal_is_not_kept() {
    let kind = DownloadKind::Torrent;
    let empty: Arc<[Download]> = Arc::from(Vec::new());
    let mut listings = crate::resolve::Listings::default();
    let asked = tokio::time::Instant::now();
    listings.forget(kind);
    listings.keep(kind, asked, &empty);
    assert!(!listings.known.contains_key(&kind));
    let later = tokio::time::Instant::now() + Duration::from_millis(1);
    listings.keep(kind, later, &empty);
    listings.keep(kind, later - Duration::from_micros(1), &empty);
    assert_eq!(
        listings.known.get(&kind).map(|listing| listing.asked),
        Some(later)
    );
    let slow = tokio::time::Instant::now() - Duration::from_secs(60);
    listings.forget(DownloadKind::Usenet);
    listings.keep(DownloadKind::Usenet, slow, &empty);
    assert!(!listings.known.contains_key(&DownloadKind::Usenet));
    let mut fresh = crate::resolve::Listings::default();
    fresh.keep(DownloadKind::Usenet, slow, &empty);
    assert!(
        fresh
            .known
            .get(&DownloadKind::Usenet)
            .is_some_and(|listing| listing.at.elapsed() < Duration::from_secs(1))
    );
}

#[tokio::test]
async fn a_failed_link_request_keeps_the_download_list() {
    let directory = TestDirectory::new();
    let mock = Mock::new(|call| {
        let url = call.url.as_str();
        if url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            data(
                json!([{"id": 5, "hash": HASH, "download_finished": true, "files": torrent_files()}]),
            )
        } else if url.ends_with("requestdl") {
            reply(502, "")
        } else {
            reply(404, "")
        }
    });
    let resolver = Resolver::new(Arc::clone(&mock), directory.store());
    let release = found("Show", Identity::Torrent(hash()));
    for _ in 0..2 {
        assert!(
            resolver
                .resolve(&release, Wanted::Movie, NOW, Patience::Long)
                .await
                .is_err()
        );
    }
    assert_eq!(mock.count("torrents/mylist"), 1);
}

#[tokio::test]
async fn a_refused_link_reads_the_download_list_again() {
    let directory = TestDirectory::new();
    let mock = Mock::new(|call| {
        let url = call.url.as_str();
        if url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            data(
                json!([{"id": 5, "hash": HASH, "download_finished": true, "files": torrent_files()}]),
            )
        } else if url.ends_with("requestdl") {
            reply(
                200,
                r#"{"success": false, "error": "ITEM_NOT_FOUND", "data": null}"#,
            )
        } else if url.ends_with("checkcached") {
            data(json!([]))
        } else {
            reply(404, "")
        }
    });
    let resolver = Resolver::new(Arc::clone(&mock), directory.store());
    let release = found("Show", Identity::Torrent(hash()));
    for _ in 0..2 {
        assert_eq!(
            resolver
                .resolve(&release, Wanted::Movie, NOW, Patience::Long)
                .await
                .expect_err("a refused link"),
            Error::Api("ITEM_NOT_FOUND".to_owned())
        );
    }
    assert_eq!(mock.count("torrents/mylist"), 2);
}

#[tokio::test]
async fn an_unready_stored_nzb_download_is_streamed_directly() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let mock = Mock::new(|call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, movie_nzb())
        } else if url.ends_with("usenet/checkcached") {
            data(json!([]))
        } else if url.ends_with("usenet/mylist") {
            data(json!({"id": 9, "hash": "h", "download_present": false, "files": []}))
        } else {
            reply(404, "")
        }
    });
    let release = movie_release();
    store
        .add_download(DownloadKind::Usenet, 9, &release.identity.text(), NOW)
        .await
        .expect("added");
    let pool = Arc::new(Pool::new(LocalNews(news_with(&[1, 2])), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), store).with_direct(pool);
    let resolved = resolver
        .resolve(&release, Wanted::Movie, NOW, Patience::Brief)
        .await
        .expect("a source");
    assert!(matches!(resolved, Resolved::Direct(_)));
    assert_eq!(mock.count("usenet/createusenetdownload"), 0);
}

#[tokio::test]
async fn a_grabbed_nzb_gets_its_cache_status_from_its_message_ids() {
    let directory = TestDirectory::new();
    let cached_now = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cached_now);
    let message_key = md5_text("part1@test");
    let mock = Mock::new(move |call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, movie_nzb())
        } else if url.ends_with("usenet/checkcached") {
            if flag.load(Ordering::SeqCst) && body_text(call).contains(&message_key) {
                data(json!([{"hash": message_key.to_ascii_uppercase(), "name": "x", "size": 1}]))
            } else {
                data(json!([]))
            }
        } else {
            reply(404, "")
        }
    });
    let pool = Arc::new(Pool::new(LocalNews(news_with(&[1, 2])), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store()).with_direct(pool);
    let mut releases = vec![movie_release()];
    resolver.mark_cached(&mut releases).await.expect("marked");
    assert!(!releases[0].cached);
    assert_eq!(mock.count("usenet/checkcached"), 0);
    let resolved = resolver
        .resolve(&releases[0], Wanted::Movie, NOW, Patience::Brief)
        .await
        .expect("a source");
    assert!(matches!(resolved, Resolved::Direct(_)));
    assert_eq!(mock.count("usenet/checkcached"), 1);
    resolver.mark_cached(&mut releases).await.expect("marked");
    assert!(!releases[0].cached);
    cached_now.store(true, Ordering::SeqCst);
    resolver.mark_cached(&mut releases).await.expect("marked");
    assert!(releases[0].cached);
    assert_eq!(mock.count("usenet/checkcached"), 3);
    let grabs = mock
        .calls()
        .iter()
        .filter(|call| call.url.starts_with("https://indexer.example.org/"))
        .count();
    assert_eq!(grabs, 1);
}

#[tokio::test]
async fn a_ready_usenet_download_of_the_account_marks_its_release_cached() {
    let directory = TestDirectory::new();
    let mock = Mock::new(|call| {
        if call.url.ends_with("usenet/mylist") && parameter(call, "id").is_none() {
            data(json!([
                {"id": 9, "hash": "h", "download_present": true, "files": [{"id": 1, "name": MOVIE_NAME, "size": 5}]},
                {"id": 10, "hash": "g", "download_present": false, "files": []}
            ]))
        } else {
            reply(404, "")
        }
    });
    let store = directory.store();
    let ready = movie_release();
    let waiting = Found {
        identity: Identity::nzb("https://indexer.example.org/waiting"),
        ..movie_release()
    };
    let other = Found {
        identity: Identity::nzb("https://indexer.example.org/other"),
        ..movie_release()
    };
    for (release, id) in [(&ready, 9), (&waiting, 10)] {
        store
            .add_download(DownloadKind::Usenet, id, &release.identity.text(), NOW)
            .await
            .expect("stored");
    }
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    let mut releases = vec![ready, waiting, other];
    resolver.mark_cached(&mut releases).await.expect("marked");
    let marks: Vec<bool> = releases.iter().map(|release| release.cached).collect();
    assert_eq!(marks, [true, false, false]);
    let preparing: Vec<bool> = releases.iter().map(|release| release.preparing).collect();
    assert_eq!(preparing, [false, true, false]);
    assert_eq!(mock.count("usenet/mylist"), 1);
    assert_eq!(mock.count("checkcached"), 0);
}

#[test]
fn nzb_files_give_ordered_segments() {
    let files = parse_nzb(&movie_nzb()).expect("files");
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].name(), MOVIE_NAME);
    let numbers: Vec<u32> = files[0]
        .segments
        .iter()
        .map(|segment| segment.number)
        .collect();
    assert_eq!(numbers, vec![1, 2]);
    assert_eq!(files[0].segments[0].id, "part1@test");
    assert_eq!(files[0].segments[0].bytes, 900);
    assert_eq!(
        parse_nzb("<nzb><file subject=\"x\"><segments></segments></file></nzb>"),
        Err(Error::Malformed("the NZB has no files"))
    );
    assert_eq!(
        parse_nzb("not xml"),
        Err(Error::Malformed("the NZB has no files"))
    );
}

#[tokio::test]
async fn an_uncached_nzb_streams_from_the_news_server() {
    let directory = TestDirectory::new();
    let mock = usenet_mock(None);
    let pool = Arc::new(Pool::new(LocalNews(news_with(&[1, 2])), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store()).with_direct(pool);
    let resolved = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Brief)
        .await
        .expect("a source");
    let Resolved::Direct(direct) = resolved else {
        panic!("expected a direct source, got {resolved:?}");
    };
    assert_eq!(direct.name(), MOVIE_NAME);
    assert_eq!(direct.size(), 1000);
    let data = movie_bytes();
    let mut read = Vec::new();
    while read.len() < MOVIE_SIZE {
        let offset = u64::try_from(read.len()).expect("an offset");
        let chunk = direct.read(offset, MOVIE_SIZE).await.expect("bytes");
        assert!(!chunk.is_empty());
        read.extend_from_slice(&chunk);
    }
    assert_eq!(read, data);
    let middle = direct.read(650, 100).await.expect("bytes");
    assert_eq!(&middle[..], &data[650..650 + middle.len()]);
    assert_eq!(mock.count("createusenetdownload"), 0);
    assert_eq!(mock.count("usenet/checkcached"), 1);
}

fn repairable_nzb() -> String {
    let recovery = String::from(
        " <file poster=\"p\" date=\"1\" subject=\"&quot;Movie.2020.vol00+01.par2&quot; yEnc (1/1)\">\n  <segments><segment bytes=\"10\" number=\"1\">par2@test</segment></segments>\n </file>\n</nzb>",
    );
    movie_nzb().replace("</nzb>", &recovery)
}

fn repair_mock() -> Arc<Mock> {
    let nzb = repairable_nzb();
    Mock::new(move |call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, nzb.clone())
        } else if url.ends_with("usenet/checkcached") {
            data(json!([]))
        } else if url.ends_with("usenet/createusenetdownload") {
            data(json!({"usenetdownload_id": 9, "hash": "h", "auth_id": "x"}))
        } else if url.ends_with("usenet/mylist") {
            data(
                json!({"id": 9, "hash": "h", "download_state": "downloading", "download_present": false, "files": []}),
            )
        } else {
            reply(404, "")
        }
    })
}

fn news_with_recovery(present: bool) -> Arc<NewsMock> {
    let news = news_with(&[1]);
    if present {
        news.articles
            .lock()
            .expect("articles")
            .insert("par2@test".to_owned(), b"recovery".to_vec());
    }
    news
}

#[tokio::test]
async fn missing_articles_with_recovery_data_are_added_for_repair_and_skipped() {
    let directory = TestDirectory::new();
    let mock = repair_mock();
    let pool = Arc::new(Pool::new(LocalNews(news_with_recovery(true)), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store()).with_direct(pool);
    let result = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Brief)
        .await
        .map(Resolved::into_link);
    assert_eq!(result, Err(Error::Repairing));
    assert_eq!(mock.count("usenet/createusenetdownload"), 1);
    assert_eq!(mock.count("usenet/mylist"), 0);
    let again = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW + 60, Patience::Brief)
        .await
        .map(Resolved::into_link);
    assert_eq!(again, Err(Error::Repairing));
    assert_eq!(mock.count("usenet/createusenetdownload"), 1);
}

#[tokio::test]
async fn missing_articles_with_lost_recovery_data_refuse_the_release() {
    let directory = TestDirectory::new();
    let mock = repair_mock();
    let pool = Arc::new(Pool::new(LocalNews(news_with_recovery(false)), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store()).with_direct(pool);
    let result = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Long)
        .await
        .map(Resolved::into_link);
    assert_eq!(result, Err(Error::Incomplete(1)));
    assert_eq!(mock.count("usenet/createusenetdownload"), 0);
}

#[tokio::test]
async fn missing_articles_refuse_the_direct_route() {
    let directory = TestDirectory::new();
    let mock = usenet_mock(None);
    let pool = Arc::new(Pool::new(LocalNews(news_with(&[1])), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store()).with_direct(pool);
    let result = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Long)
        .await
        .map(Resolved::into_link);
    assert_eq!(result, Err(Error::Incomplete(1)));
    assert_eq!(mock.count("createusenetdownload"), 0);
}

#[tokio::test]
async fn a_failed_direct_route_falls_back_to_torbox() {
    let directory = TestDirectory::new();
    let mock = usenet_mock(None);
    let news = news_with(&[2]);
    news.articles
        .lock()
        .expect("articles")
        .insert("part1@test".to_owned(), b"not yEnc\r\n".to_vec());
    let pool = Arc::new(Pool::new(LocalNews(news), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store())
        .with_poll(Duration::from_millis(5))
        .with_direct(pool);
    let link = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Long)
        .await
        .expect("a source")
        .into_link()
        .expect("a link");
    assert_eq!(link.url, "https://cdn.example.org/usenet");
    assert_eq!(mock.count("createusenetdownload"), 1);
}

#[tokio::test]
async fn a_cached_nzb_uses_the_torbox_download() {
    let directory = TestDirectory::new();
    let digest = btls::hash::hash(btls::hash::MessageDigest::md5(), movie_nzb().as_bytes())
        .expect("a digest");
    let mock = usenet_mock(Some(crate::model::hex(&digest).to_ascii_uppercase()));
    let pool = Arc::new(Pool::new(LocalNews(news_with(&[1, 2])), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store())
        .with_poll(Duration::from_millis(5))
        .with_direct(pool);
    let link = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Long)
        .await
        .expect("a source")
        .into_link()
        .expect("a link");
    assert_eq!(link.url, "https://cdn.example.org/usenet");
    let calls = mock.calls();
    let upload = calls
        .iter()
        .find(|call| call.url.ends_with("createusenetdownload"))
        .expect("an upload");
    assert!(body_text(upload).contains("add_only_if_cached"));
    assert!(upload.timeout.is_some());
}

fn grabs(mock: &Mock) -> usize {
    mock.calls()
        .iter()
        .filter(|call| call.url.starts_with("https://indexer.example.org/"))
        .count()
}

#[tokio::test]
async fn a_brief_resolve_does_not_wait_for_an_uncached_torrent() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let created = AtomicBool::new(false);
    let polls = AtomicUsize::new(0);
    let mock = Mock::new(move |call| {
        let url = call.url.as_str();
        if url.ends_with("torrents/mylist") && parameter(call, "id").is_none() {
            if created.load(Ordering::SeqCst) {
                data(json!([{"id": 77, "hash": HASH, "download_present": false, "files": []}]))
            } else {
                data(json!([]))
            }
        } else if url.ends_with("torrents/createtorrent") {
            created.store(true, Ordering::SeqCst);
            data(json!({"torrent_id": 77, "hash": HASH, "auth_id": "x"}))
        } else if url.ends_with("torrents/mylist") {
            let ready = polls.fetch_add(1, Ordering::SeqCst) > 0;
            data(
                json!({"id": 77, "hash": HASH, "download_present": ready, "files": torrent_files()}),
            )
        } else if url.ends_with("torrents/requestdl") {
            data(json!("https://cdn.example.org/torrent"))
        } else {
            reply(404, "")
        }
    });
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store));
    let release = sized("Show.S01", HASH, 1, false);
    let first = resolver
        .resolve(&release, episode(), NOW, Patience::Brief)
        .await
        .map(Resolved::into_link);
    assert_eq!(first, Err(Error::Preparing));
    assert_eq!(mock.count("torrents/createtorrent"), 1);
    assert_eq!(mock.count("torrents/requestdl"), 0);
    assert!(
        store
            .added_download(DownloadKind::Torrent, 77)
            .expect("read")
            .is_some()
    );
    let link = resolver
        .resolve(&release, episode(), NOW + 1, Patience::Brief)
        .await
        .expect("a source")
        .into_link()
        .expect("a link");
    assert_eq!(link.download, 77);
    assert_eq!(mock.count("torrents/createtorrent"), 1);
}

fn unready_usenet_mock(finished: Arc<AtomicBool>, nzb: String) -> Arc<Mock> {
    Mock::new(move |call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, nzb.clone())
        } else if url.ends_with("usenet/checkcached") {
            data(json!([]))
        } else if url.ends_with("usenet/createusenetdownload") {
            data(json!({"usenetdownload_id": 9, "hash": "h", "auth_id": "x"}))
        } else if url.ends_with("usenet/mylist") && finished.load(Ordering::SeqCst) {
            data(
                json!({"id": 9, "hash": "h", "download_state": "completed", "download_present": true, "files": [{"id": 1, "name": MOVIE_NAME, "size": 5}]}),
            )
        } else if url.ends_with("usenet/mylist") {
            data(
                json!({"id": 9, "hash": "h", "download_state": "repairing", "download_present": false, "files": []}),
            )
        } else if url.ends_with("usenet/requestdl") {
            data(json!("https://cdn.example.org/usenet"))
        } else {
            reply(404, "")
        }
    })
}

fn unreadable_news() -> Arc<NewsMock> {
    let news = news_with(&[2]);
    news.articles
        .lock()
        .expect("articles")
        .insert("part1@test".to_owned(), b"not yEnc\r\n".to_vec());
    news
}

#[tokio::test]
async fn a_brief_resolve_leaves_a_release_that_cannot_stream_to_torbox() {
    let directory = TestDirectory::new();
    let finished = Arc::new(AtomicBool::new(false));
    let mock = unready_usenet_mock(Arc::clone(&finished), movie_nzb());
    let pool = Arc::new(Pool::new(LocalNews(unreadable_news()), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store())
        .with_poll(Duration::from_millis(5))
        .with_direct(pool);
    let release = movie_release();
    for now in [NOW, NOW + 60] {
        let result = resolver
            .resolve(&release, Wanted::Movie, now, Patience::Brief)
            .await
            .map(Resolved::into_link);
        assert_eq!(result, Err(Error::Preparing));
    }
    assert_eq!(mock.count("usenet/createusenetdownload"), 1);
    assert_eq!(mock.count("usenet/requestdl"), 0);
    assert_eq!(grabs(&mock), 2);
    let waiting = {
        let finished = Arc::clone(&finished);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            finished.store(true, Ordering::SeqCst);
        })
    };
    let link = resolver
        .resolve(&release, Wanted::Movie, NOW + 120, Patience::Long)
        .await
        .expect("a source")
        .into_link()
        .expect("a link");
    waiting.await.expect("the task");
    assert_eq!(link.download, 9);
    assert_eq!(mock.count("usenet/createusenetdownload"), 1);
    assert_eq!(grabs(&mock), 2);
}

#[tokio::test]
async fn a_long_resolve_waits_for_the_repair() {
    let directory = TestDirectory::new();
    let finished = Arc::new(AtomicBool::new(false));
    let mock = unready_usenet_mock(Arc::clone(&finished), repairable_nzb());
    let pool = Arc::new(Pool::new(LocalNews(news_with_recovery(true)), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store())
        .with_poll(Duration::from_millis(5))
        .with_direct(pool);
    let release = movie_release();
    let brief = resolver
        .resolve(&release, Wanted::Movie, NOW, Patience::Brief)
        .await
        .map(Resolved::into_link);
    assert_eq!(brief, Err(Error::Repairing));
    let waiting = {
        let finished = Arc::clone(&finished);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            finished.store(true, Ordering::SeqCst);
        })
    };
    let link = resolver
        .resolve(&release, Wanted::Movie, NOW + 60, Patience::Long)
        .await
        .expect("a source")
        .into_link()
        .expect("a link");
    waiting.await.expect("the task");
    assert_eq!(link.download, 9);
    assert!(mock.count("usenet/mylist") > 2);
    assert_eq!(mock.count("usenet/createusenetdownload"), 1);
    assert_eq!(grabs(&mock), 1);
}

#[tokio::test]
async fn a_long_resolve_adds_a_damaged_release_and_waits_for_it() {
    let directory = TestDirectory::new();
    let finished = Arc::new(AtomicBool::new(true));
    let mock = unready_usenet_mock(finished, repairable_nzb());
    let pool = Arc::new(Pool::new(LocalNews(news_with_recovery(true)), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), directory.store())
        .with_poll(Duration::from_millis(5))
        .with_direct(pool);
    let link = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Long)
        .await
        .expect("a source")
        .into_link()
        .expect("a link");
    assert_eq!(link.download, 9);
    assert_eq!(mock.count("usenet/createusenetdownload"), 1);
}

#[tokio::test]
async fn a_stored_usenet_download_that_failed_is_removed_and_refused() {
    let directory = TestDirectory::new();
    let store = directory.store();
    let nzb = repairable_nzb();
    let mock = Mock::new(move |call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, nzb.clone())
        } else if url.ends_with("usenet/checkcached") {
            data(json!([]))
        } else if url.ends_with("usenet/mylist") {
            data(
                json!({"id": 9, "hash": "h", "download_state": "failed (encrypted)", "download_present": false, "files": []}),
            )
        } else if url.ends_with("usenet/controlusenetdownload") {
            data(Value::Null)
        } else {
            reply(404, "")
        }
    });
    let release = movie_release();
    store
        .add_download(DownloadKind::Usenet, 9, &release.identity.text(), NOW)
        .await
        .expect("added");
    let pool = Arc::new(Pool::new(LocalNews(news_with_recovery(true)), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store)).with_direct(pool);
    let result = resolver
        .resolve(&release, Wanted::Movie, NOW, Patience::Brief)
        .await
        .map(Resolved::into_link);
    assert_eq!(result, Err(Error::Failed));
    assert_eq!(mock.count("usenet/controlusenetdownload"), 1);
    assert_eq!(grabs(&mock), 1);
    assert!(
        store
            .added_download(DownloadKind::Usenet, 9)
            .expect("read")
            .is_none()
    );
}

const FAILED_DOWNLOAD: i64 = 7;

fn failed_download() -> Reply {
    data(
        json!({"id": FAILED_DOWNLOAD, "hash": "h", "download_state": "failed (aborted)", "download_present": false, "files": []}),
    )
}

async fn store_with_failed_download(directory: &TestDirectory) -> Arc<Store> {
    let store = directory.store();
    store
        .add_download(
            DownloadKind::Usenet,
            FAILED_DOWNLOAD,
            &movie_release().identity.text(),
            NOW,
        )
        .await
        .expect("added");
    store
}

fn keeps_failed_download(mock: &Mock, store: &Store) -> bool {
    mock.count("usenet/controlusenetdownload") == 0
        && store
            .added_download(DownloadKind::Usenet, FAILED_DOWNLOAD)
            .expect("read")
            .is_some()
}

#[tokio::test]
async fn a_release_streams_directly_when_only_its_torbox_download_failed() {
    for patience in [Patience::Brief, Patience::Long] {
        let directory = TestDirectory::new();
        let store = store_with_failed_download(&directory).await;
        let mock = Mock::new(|call| {
            let url = call.url.as_str();
            if url.starts_with("https://indexer.example.org/") {
                reply(200, movie_nzb())
            } else if url.ends_with("usenet/checkcached") {
                data(json!([]))
            } else if url.ends_with("usenet/mylist") {
                failed_download()
            } else {
                reply(404, "")
            }
        });
        let pool = Arc::new(Pool::new(LocalNews(news_with(&[1, 2])), None, 2));
        let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store)).with_direct(pool);
        let resolved = resolver
            .resolve(&movie_release(), Wanted::Movie, NOW, patience)
            .await
            .expect("a source");
        assert!(matches!(resolved, Resolved::Direct(_)));
        assert!(keeps_failed_download(&mock, &store));
    }
}

#[tokio::test]
async fn a_failed_torbox_download_is_replaced_when_torbox_has_the_release_cached() {
    let directory = TestDirectory::new();
    let store = store_with_failed_download(&directory).await;
    let cached = md5_text(&movie_nzb()).to_ascii_uppercase();
    let mock = Mock::new(move |call| {
        let url = call.url.as_str();
        let failed = FAILED_DOWNLOAD.to_string();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, movie_nzb())
        } else if url.ends_with("usenet/checkcached") {
            data(json!([{"hash": cached, "name": "x", "size": 1}]))
        } else if url.ends_with("usenet/controlusenetdownload") {
            data(Value::Null)
        } else if url.ends_with("usenet/createusenetdownload") {
            data(json!({"usenetdownload_id": 9, "hash": "h", "auth_id": "x"}))
        } else if url.ends_with("usenet/mylist") && parameter(call, "id") == Some(failed.as_str()) {
            failed_download()
        } else if url.ends_with("usenet/mylist") {
            data(
                json!({"id": 9, "hash": "h", "download_present": true, "files": [{"id": 1, "name": MOVIE_NAME, "size": 5}]}),
            )
        } else if url.ends_with("usenet/requestdl") {
            data(json!("https://cdn.example.org/usenet"))
        } else {
            reply(404, "")
        }
    });
    let pool = Arc::new(Pool::new(LocalNews(news_with(&[1, 2])), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store))
        .with_poll(Duration::from_millis(5))
        .with_direct(pool);
    let link = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Brief)
        .await
        .expect("a source")
        .into_link()
        .expect("a link");
    assert_eq!(link.url, "https://cdn.example.org/usenet");
    assert_eq!(mock.count("usenet/controlusenetdownload"), 1);
    assert_eq!(mock.count("usenet/createusenetdownload"), 1);
    assert!(
        store
            .added_download(DownloadKind::Usenet, FAILED_DOWNLOAD)
            .expect("read")
            .is_none()
    );
    assert!(
        store
            .added_download(DownloadKind::Usenet, 9)
            .expect("read")
            .is_some()
    );
}

#[tokio::test]
async fn an_indexer_error_does_not_end_a_release_whose_torbox_download_failed() {
    let directory = TestDirectory::new();
    let store = store_with_failed_download(&directory).await;
    let mock = Mock::new(|call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(503, "")
        } else if url.ends_with("usenet/mylist") {
            failed_download()
        } else {
            reply(404, "")
        }
    });
    let pool = Arc::new(Pool::new(LocalNews(news_with(&[1, 2])), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store)).with_direct(pool);
    let result = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Brief)
        .await
        .map(Resolved::into_link);
    assert_eq!(result, Err(Error::Status(503)));
    assert!(keeps_failed_download(&mock, &store));
}

#[tokio::test]
async fn a_failed_torbox_download_ends_a_release_that_can_never_stream() {
    let directory = TestDirectory::new();
    let store = store_with_failed_download(&directory).await;
    let second_segment = "   <segment bytes=\"900\" number=\"2\">part2@test</segment>\n";
    let nzb = movie_nzb().replace(second_segment, "");
    assert_ne!(nzb, movie_nzb());
    let mock = Mock::new(move |call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, nzb.clone())
        } else if url.ends_with("usenet/checkcached") {
            data(json!([]))
        } else if url.ends_with("usenet/mylist") {
            failed_download()
        } else if url.ends_with("usenet/controlusenetdownload") {
            data(Value::Null)
        } else {
            reply(404, "")
        }
    });
    let pool = Arc::new(Pool::new(LocalNews(news_with(&[1, 2])), None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store)).with_direct(pool);
    let result = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Brief)
        .await
        .map(Resolved::into_link);
    assert_eq!(result, Err(Error::Failed));
    assert_eq!(mock.count("usenet/controlusenetdownload"), 1);
    assert_eq!(mock.count("usenet/createusenetdownload"), 0);
    assert!(
        store
            .added_download(DownloadKind::Usenet, FAILED_DOWNLOAD)
            .expect("read")
            .is_none()
    );
}

struct NoNews;

impl Connect for NoNews {
    type Stream = DuplexStream;

    async fn connect(&self) -> std::io::Result<DuplexStream> {
        Err(std::io::ErrorKind::ConnectionRefused.into())
    }
}

#[tokio::test]
async fn a_news_server_error_does_not_end_a_release_whose_torbox_download_failed() {
    let directory = TestDirectory::new();
    let store = store_with_failed_download(&directory).await;
    let mock = Mock::new(|call| {
        let url = call.url.as_str();
        if url.starts_with("https://indexer.example.org/") {
            reply(200, movie_nzb())
        } else if url.ends_with("usenet/checkcached") {
            data(json!([]))
        } else if url.ends_with("usenet/mylist") {
            failed_download()
        } else {
            reply(404, "")
        }
    });
    let pool = Arc::new(Pool::new(NoNews, None, 2));
    let resolver = Resolver::new(Arc::clone(&mock), Arc::clone(&store)).with_direct(pool);
    let result = resolver
        .resolve(&movie_release(), Wanted::Movie, NOW, Patience::Brief)
        .await
        .map(Resolved::into_link);
    assert!(matches!(result, Err(Error::Usenet(_))));
    assert!(keeps_failed_download(&mock, &store));
}

#[tokio::test]
async fn an_unfinished_torrent_of_the_account_is_marked_as_preparing() {
    let directory = TestDirectory::new();
    let mock = Mock::new(|call| {
        let url = call.url.as_str();
        if url.ends_with("torrents/mylist") {
            data(json!([
                {"id": 1, "hash": HASH, "download_state": "downloading", "download_present": false, "files": []},
                {"id": 2, "hash": OTHER_HASH, "download_present": true, "files": torrent_files()},
                {"id": 5, "hash": OTHER_HASH, "download_state": "downloading", "download_present": false, "files": []},
                {"id": 3, "hash": THIRD_HASH, "download_state": "failed", "download_present": false, "files": []},
                {"id": 4, "hash": FOURTH_HASH, "download_state": "downloading", "download_present": false, "files": []}
            ]))
        } else if url.ends_with("torrents/checkcached") {
            data(json!([{"hash": FOURTH_HASH, "files": []}]))
        } else {
            reply(404, "")
        }
    });
    let resolver = Resolver::new(Arc::clone(&mock), directory.store());
    let mut releases: Vec<Found> = [HASH, OTHER_HASH, THIRD_HASH, FOURTH_HASH, FIFTH_HASH]
        .iter()
        .map(|hash| sized("Show.S01", hash, 1, false))
        .collect();
    resolver.mark_cached(&mut releases).await.expect("marked");
    let cached: Vec<bool> = releases.iter().map(|release| release.cached).collect();
    assert_eq!(cached, [false, true, false, true, false]);
    let preparing: Vec<bool> = releases.iter().map(|release| release.preparing).collect();
    assert_eq!(preparing, [true, false, false, false, false]);
}

const GIGABYTE: u64 = 1024 * 1024 * 1024;
const MOVIE_MINUTES: u32 = 120;
const EPISODE_MINUTES: u32 = 45;
const ANIME_MINUTES: u32 = 24;
const THIRD_HASH: &str = "1111111111111111111111111111111111111111";
const FOURTH_HASH: &str = "2222222222222222222222222222222222222222";
const FIFTH_HASH: &str = "3333333333333333333333333333333333333333";

fn sized(title: &str, hash: &str, size: u64, cached: bool) -> Found {
    let mut item = found(
        title,
        Identity::Torrent(InfoHash::parse(hash).expect("a hash")),
    );
    item.size = size;
    item.cached = cached;
    item
}

fn english() -> Taste {
    Taste {
        language: crabby_config::Language::En,
        quality: crabby_config::Quality::P1080,
        anime_audio: crabby_config::AnimeAudio::Sub,
    }
}

fn titles(ranked: &[Found]) -> Vec<&str> {
    ranked.iter().map(|item| item.title.as_str()).collect()
}

#[test]
fn releases_are_ranked_with_the_profile_of_the_user() {
    let title = Title {
        wanted: Wanted::Movie,
        names: Vec::new(),
        year: None,
        air_date: None,
        original_language: crabby_parse::Language::from_iso("en"),
        runtime_minutes: MOVIE_MINUTES,
        anime: false,
        anilist: None,
    };
    let profile = profile(&title, english()).expect("a profile");
    assert_eq!(profile.slug(), "hd-bluray-web");
    let ranked = order(
        vec![
            sized(
                "Example.Movie.2011.720p.HDTV.x264-GRP",
                HASH,
                4 * GIGABYTE,
                false,
            ),
            sized(
                "Example.Movie.2011.1080p.BluRay.x264-GRP",
                OTHER_HASH,
                10 * GIGABYTE,
                false,
            ),
            sized(
                "Example.Movie.2011.1080p.WEB-DL.DDP5.1.H.264-GRP",
                THIRD_HASH,
                6 * GIGABYTE,
                true,
            ),
            sized("not a release name", FOURTH_HASH, GIGABYTE, true),
        ],
        &title,
        &profile,
        false,
        &[],
    );
    assert_eq!(
        titles(&ranked),
        [
            "Example.Movie.2011.1080p.BluRay.x264-GRP",
            "Example.Movie.2011.1080p.WEB-DL.DDP5.1.H.264-GRP",
        ]
    );
}

#[test]
fn availability_adds_to_the_score_within_one_quality() {
    let title = Title {
        wanted: Wanted::Movie,
        names: Vec::new(),
        year: Some(2011),
        air_date: None,
        original_language: crabby_parse::Language::from_iso("en"),
        runtime_minutes: MOVIE_MINUTES,
        anime: false,
        anilist: None,
    };
    let profile = profile(&title, english()).expect("a profile");
    let plain = "Example.Movie.2011.1080p.BluRay.x264-GRP";
    let cached = "Example.Movie.2011.1080p.BluRay.x264-OTHER";
    let usenet = "Example.Movie.2011.1080p.BluRay.x264-NEWS";
    let releases = || {
        let mut nzb = found(usenet, Identity::nzb("https://indexer.example.org/n"));
        nzb.size = 10 * GIGABYTE;
        vec![
            sized(plain, HASH, 10 * GIGABYTE, false),
            nzb,
            sized(cached, OTHER_HASH, 10 * GIGABYTE, true),
        ]
    };
    const { assert!(crabby_config::trash::CACHED_SCORE > 0) };
    const { assert!(crabby_config::trash::DIRECT_SCORE > 0) };
    let without_direct = order(releases(), &title, &profile, false, &[]);
    assert_eq!(titles(&without_direct)[0], cached);
    assert_eq!(titles(&without_direct)[1], plain);
    let with_direct = order(releases(), &title, &profile, true, &[]);
    assert_eq!(titles(&with_direct), [cached, usenet, plain]);
    let immediate: Vec<bool> = with_direct.iter().map(|item| item.immediate).collect();
    assert_eq!(immediate, [true, true, false]);
    let immediate: Vec<bool> = without_direct.iter().map(|item| item.immediate).collect();
    assert_eq!(immediate, [true, false, false]);
    assert!(with_direct.iter().all(|item| item.format_score >= 0));
    let mut prepared = releases();
    prepared[1].preparing = true;
    let prepared = order(prepared, &title, &profile, true, &[]);
    assert_eq!(titles(&prepared), [cached, usenet, plain]);
    let immediate: Vec<bool> = prepared.iter().map(|item| item.immediate).collect();
    assert_eq!(immediate, [true, false, false]);
}

#[test]
fn episode_releases_must_cover_the_wanted_episode() {
    let title = Title {
        wanted: Wanted::Episode {
            season: 1,
            episode: 2,
            absolute: None,
        },
        names: Vec::new(),
        year: None,
        air_date: None,
        original_language: crabby_parse::Language::from_iso("EN"),
        runtime_minutes: EPISODE_MINUTES,
        anime: false,
        anilist: None,
    };
    let profile = profile(&title, english()).expect("a profile");
    let pack = 20 * GIGABYTE;
    let ranked = order(
        vec![
            sized(
                "Example.Show.S01E02.1080p.WEB-DL.DDP5.1.H.264-GRP",
                HASH,
                2 * GIGABYTE,
                false,
            ),
            sized(
                "Example.Show.S01.1080p.WEB-DL.DDP5.1.H.264-GRP",
                OTHER_HASH,
                pack,
                false,
            ),
            sized(
                "Example.Show.S01E03.1080p.WEB-DL.DDP5.1.H.264-GRP",
                THIRD_HASH,
                2 * GIGABYTE,
                false,
            ),
            sized(
                "Example.Show.S02E02.1080p.WEB-DL.DDP5.1.H.264-GRP",
                FOURTH_HASH,
                2 * GIGABYTE,
                false,
            ),
        ],
        &title,
        &profile,
        false,
        &[],
    );
    let mut names = titles(&ranked);
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "Example.Show.S01.1080p.WEB-DL.DDP5.1.H.264-GRP",
            "Example.Show.S01E02.1080p.WEB-DL.DDP5.1.H.264-GRP",
        ]
    );
}

#[test]
fn iso_codes_give_parser_languages() {
    use crabby_parse::Language;
    assert_eq!(Language::from_iso("de"), Some(Language::German));
    assert_eq!(Language::from_iso("ja"), Some(Language::Japanese));
    assert_eq!(Language::from_iso("nb"), Some(Language::Norwegian));
    assert_eq!(Language::from_iso("xx"), None);
}

#[test]
fn anime_titles_use_an_anime_profile() {
    let title = Title {
        wanted: Wanted::Episode {
            season: 1,
            episode: 1,
            absolute: Some(1),
        },
        names: Vec::new(),
        year: None,
        air_date: None,
        original_language: crabby_parse::Language::from_iso("ja"),
        runtime_minutes: ANIME_MINUTES,
        anime: true,
        anilist: None,
    };
    let profile = profile(&title, english()).expect("a profile");
    assert_eq!(profile.slug(), "anime-remux-1080p");
}

fn show(season: u16, episode: u16, absolute: Option<u16>, anime: bool) -> Title {
    Title {
        wanted: Wanted::Episode {
            season,
            episode,
            absolute,
        },
        names: vec!["Example Show".to_owned()],
        year: None,
        air_date: None,
        original_language: crabby_parse::Language::from_iso("en"),
        runtime_minutes: EPISODE_MINUTES,
        anime,
        anilist: None,
    }
}

fn covered(name: &str, title: &Title) -> bool {
    let parsed = crabby_parse::parse_episode_title(name).expect("a parsed name");
    crate::select::covers(&parsed, title)
}

#[test]
fn extras_specials_and_relative_seasons_do_not_cover_an_episode() {
    assert!(!covered(
        "The.Series.S03.Extras.02.720p",
        &show(3, 2, None, false)
    ));
    assert!(!covered(
        "Series Title S01E11.5 [SP]",
        &show(1, 11, None, false)
    ));
    assert!(!covered(
        "[DeadFish] Another Anime Show - 01 - OVA",
        &show(1, 1, Some(1), true)
    ));
    let relative = "[SubsPlease] Example Anime S2 - 03 (1080p) [ABCD1234].mkv";
    assert!(!covered(relative, &show(1, 3, Some(3), true)));
    assert!(covered(relative, &show(2, 3, Some(15), true)));
    assert!(covered(
        "[SubsPlease] Example Anime - 15 (1080p) [ABCD1234].mkv",
        &show(2, 3, Some(15), true)
    ));
}

#[test]
fn daily_releases_match_the_air_date() {
    let name = "Example.Show.2024.03.05.Guest.1080p.WEB-DL.DDP5.1.H.264-GRP";
    let mut title = show(2024, 45, None, false);
    assert!(!covered(name, &title));
    title.air_date = Some(crabby_parse::Date {
        year: 2024,
        month: 3,
        day: 5,
    });
    assert!(covered(name, &title));
}

#[test]
fn other_titles_are_dropped_and_the_order_maps_back() {
    let wanted = show(2, 2, None, false);
    let profile = profile(&wanted, english()).expect("a profile");
    let pack = 20 * GIGABYTE;
    let ranked = order(
        vec![
            sized("not a release name", FIFTH_HASH, GIGABYTE, true),
            sized(
                "Other.Show.S02E02.1080p.WEB-DL.DDP5.1.H.264-GRP",
                FOURTH_HASH,
                2 * GIGABYTE,
                true,
            ),
            sized(
                "Example.Show.S01-S03.1080p.WEB-DL.DDP5.1.H.264-GRP",
                HASH,
                pack,
                false,
            ),
            sized(
                "Example.Show.S02.1080p.WEB-DL.DDP5.1.H.264-GRP",
                OTHER_HASH,
                pack,
                false,
            ),
            sized(
                "Example.Show.S02E02.1080p.WEB-DL.DDP5.1.H.264-GRP",
                THIRD_HASH,
                2 * GIGABYTE,
                true,
            ),
        ],
        &wanted,
        &profile,
        false,
        &[],
    );
    assert_eq!(
        titles(&ranked),
        [
            "Example.Show.S02E02.1080p.WEB-DL.DDP5.1.H.264-GRP",
            "Example.Show.S02.1080p.WEB-DL.DDP5.1.H.264-GRP",
            "Example.Show.S01-S03.1080p.WEB-DL.DDP5.1.H.264-GRP",
        ]
    );
}

#[test]
fn movies_must_match_the_title_and_the_year() {
    let title = Title {
        wanted: Wanted::Movie,
        names: vec!["Alien".to_owned()],
        year: Some(1979),
        air_date: None,
        original_language: crabby_parse::Language::from_iso("en"),
        runtime_minutes: MOVIE_MINUTES,
        anime: false,
        anilist: None,
    };
    let profile = profile(&title, english()).expect("a profile");
    let ranked = order(
        vec![
            sized(
                "Aliens.1986.1080p.BluRay.x264-GRP",
                HASH,
                10 * GIGABYTE,
                true,
            ),
            sized(
                "Alien.Romulus.2024.1080p.WEB-DL.DDP5.1.H.264-GRP",
                OTHER_HASH,
                6 * GIGABYTE,
                true,
            ),
            sized(
                "Alien.2024.1080p.BluRay.x264-GRP",
                THIRD_HASH,
                10 * GIGABYTE,
                true,
            ),
            sized(
                "The.Alien.1979.1080p.BluRay.x264-GRP",
                FOURTH_HASH,
                10 * GIGABYTE,
                false,
            ),
        ],
        &title,
        &profile,
        false,
        &[],
    );
    assert_eq!(titles(&ranked), ["The.Alien.1979.1080p.BluRay.x264-GRP"]);
}

#[tokio::test]
async fn an_addon_gets_one_plain_public_request() {
    let mock = Mock::new(|_| reply(200, addon_answer()));
    let list = vec![Source::Addon {
        url: "https://addon.example.org",
        origin: "addon",
    }];
    let report = search(&mock, list, &episode_query(), NOW).await;
    assert_eq!(report.found.len(), 1);
    assert!(report.complete());
    let calls = mock.calls();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.route, Route::Public);
    assert_eq!(call.method, Method::GET);
    assert_eq!(
        call.url,
        "https://addon.example.org/stream/series/tt0944947:1:2.json"
    );
    assert!(call.query.is_empty());
    assert!(call.body.is_none());
}

const DAY: Duration = Duration::from_secs(86_400);
const SHORT_WAIT: Duration = Duration::from_millis(10);
const MANY_REQUESTS: usize = 1000;

fn limits(concurrent: Option<u32>, requests: Option<u32>, grabs: Option<u32>) -> Limits {
    Limits::new(crabby_config::IndexerLimits {
        concurrent_requests: concurrent,
        requests_per_day: requests,
        grabs_per_day: grabs,
    })
}

#[tokio::test(start_paused = true)]
async fn an_indexer_limit_holds_requests_at_the_concurrency() {
    let limits = limits(Some(1), Some(2), None);
    let first = limits.admit(false).await.expect("a first request");
    assert!(
        tokio::time::timeout(SHORT_WAIT, limits.admit(false))
            .await
            .is_err()
    );
    drop(first);
    drop(limits.admit(false).await.expect("a second request"));
    assert_eq!(limits.admit(false).await.err(), Some(Error::Quota));
}

#[tokio::test(start_paused = true)]
async fn an_indexer_quota_counts_grabs_as_requests_and_renews_after_a_day() {
    let limits = limits(None, Some(2), Some(1));
    drop(limits.admit(true).await.expect("a grab"));
    assert_eq!(limits.admit(true).await.err(), Some(Error::Quota));
    drop(limits.admit(false).await.expect("a search"));
    assert_eq!(limits.admit(false).await.err(), Some(Error::Quota));
    tokio::time::advance(DAY).await;
    drop(limits.admit(true).await.expect("a grab on the next day"));
}

#[test]
fn only_an_indexer_route_has_the_limits_of_its_indexer() {
    let configured = [limits(Some(1), None, None)];
    assert!(for_route(&configured, Route::Indexer(0)).is_some());
    assert!(for_route(&configured, Route::Indexer(1)).is_none());
    for route in [
        Route::TorBox,
        Route::TorBoxToken,
        Route::TorBoxSearch,
        Route::Public,
    ] {
        assert!(for_route(&configured, route).is_none());
    }
}

#[tokio::test]
async fn an_indexer_without_limits_admits_every_request() {
    let limits = limits(None, None, None);
    for _ in 0..MANY_REQUESTS {
        assert_eq!(
            limits.admit(true).await.map(|permit| permit.is_none()),
            Ok(true)
        );
    }
}

#[tokio::test]
async fn a_used_indexer_quota_ends_the_search() {
    let refused = Arc::new(Refusing(AtomicUsize::new(0)));
    let sink = Sink::default();
    assert_eq!(
        torznab::search(&refused, &indexer(), &episode_query(), NOW, &sink).await,
        Err(Error::Quota)
    );
    assert_eq!(refused.0.load(Ordering::SeqCst), 2);
}

struct Refusing(AtomicUsize);

impl Http for Refusing {
    async fn send(&self, _call: Call) -> Result<Reply, Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(Error::Quota)
    }
}

const SEADEX_ANILIST: u32 = 21;
const SEADEX_OTHER_ANILIST: u32 = 22;
const SEADEX_FIRST_FILLER: u32 = 1000;
const SEADEX_PAGE_ENTRIES: usize = 500;
const SEADEX_EPISODE_BYTES: u64 = 1_000_000_000;

fn seadex_torrent(hash: &str, group: &str, best: bool, tags: &[&str]) -> Value {
    json!({
        "infoHash": hash,
        "isBest": best,
        "dualAudio": !best,
        "releaseGroup": group,
        "tags": tags,
        "files": [
            {"name": format!("[{group}] Show - 01 (BD 1080p).mkv"), "length": SEADEX_EPISODE_BYTES},
            {"name": format!("[{group}] Show - 02 (BD 1080p).mkv"), "length": SEADEX_EPISODE_BYTES},
        ],
    })
}

fn seadex_entry(anilist: u32, torrents: Vec<Value>) -> Value {
    json!({"alID": anilist, "expand": {"trs": torrents}})
}

fn seadex_page(entries: Vec<Value>) -> String {
    json!({
        "page": 1,
        "perPage": SEADEX_PAGE_ENTRIES,
        "totalItems": -1,
        "totalPages": -1,
        "items": entries,
    })
    .to_string()
}

fn seadex_entries() -> Vec<Value> {
    vec![
        seadex_entry(
            SEADEX_ANILIST,
            vec![
                seadex_torrent(HASH, "Best", true, &[]),
                seadex_torrent("<redacted>", "Private", true, &[]),
                seadex_torrent(OTHER_HASH, "Broken", false, &["Broken"]),
                seadex_torrent(OTHER_HASH, "Alternative", false, &["VFR"]),
            ],
        ),
        seadex_entry(
            SEADEX_OTHER_ANILIST,
            vec![seadex_torrent("<redacted>", "Only", true, &["Broken"])],
        ),
    ]
}

fn seadex_index() -> seadex::Index {
    let page = seadex_page(seadex_entries());
    seadex::Index::parse(format!("[{page}]").as_bytes()).expect("an index")
}

#[test]
fn seadex_keeps_each_release_that_is_not_broken() {
    let index = seadex_index();
    assert_eq!(index.len(), 1);
    assert_eq!(index.torrents(), 3);
    let torrents = index.get(SEADEX_ANILIST).expect("the entry");
    let groups: Vec<&str> = torrents.iter().map(|torrent| &*torrent.group).collect();
    assert_eq!(groups, ["Best", "Private", "Alternative"]);
    assert_eq!(torrents[0].hash, InfoHash::parse(HASH));
    assert!(torrents[0].best && !torrents[0].dual_audio);
    assert_eq!(torrents[1].hash, None);
    assert!(!torrents[2].best && torrents[2].dual_audio);
    assert_eq!(torrents[0].size(), 2 * SEADEX_EPISODE_BYTES);
    assert!(index.get(SEADEX_OTHER_ANILIST).is_none());
}

#[tokio::test]
async fn seadex_reads_pages_until_a_page_is_not_full() {
    let fillers = u32::try_from(SEADEX_PAGE_ENTRIES).expect("a count");
    let mut full: Vec<Value> = (SEADEX_FIRST_FILLER..SEADEX_FIRST_FILLER + fillers)
        .map(|anilist| seadex_entry(anilist, vec![seadex_torrent(HASH, "Group", true, &[])]))
        .collect();
    full[0] = seadex_entries().remove(0);
    let first = seadex_page(full);
    let second = seadex_page(vec![seadex_entries().remove(1)]);
    let mock = Mock::new(move |call| {
        assert_eq!(call.route, Route::Public);
        assert!(
            call.url.ends_with("/collections/entries/records"),
            "{}",
            call.url
        );
        assert_eq!(parameter(call, "expand"), Some("trs"));
        match parameter(call, "page") {
            Some("1") => reply(200, first.clone()),
            Some("2") => reply(200, second.clone()),
            other => panic!("an unexpected page {other:?}"),
        }
    });
    let picks = seadex::SeaDex::default();
    let fetched = picks.refresh(mock.as_ref()).await.expect("the data");
    assert_eq!(mock.calls().len(), 2);
    assert_eq!(fetched.entries, SEADEX_PAGE_ENTRIES);
    let saved = seadex::Index::parse(&fetched.bytes).expect("the saved data");
    assert_eq!(saved.len(), fetched.entries);
    assert_eq!(saved.torrents(), fetched.torrents);
    assert_eq!(
        picks
            .torrents(SEADEX_ANILIST)
            .map(|torrents| torrents.len()),
        Some(3)
    );
}

#[tokio::test]
async fn a_failed_seadex_refresh_keeps_the_known_data() {
    let picks = seadex::SeaDex::default();
    picks.replace(seadex_index());
    for (status, body, error) in [
        (503, String::new(), Error::Status(503)),
        (429, String::new(), Error::RateLimited),
        (
            200,
            "not json".to_owned(),
            Error::Malformed("the SeaDex page is not valid JSON"),
        ),
        (
            200,
            seadex_page(Vec::new()),
            Error::Malformed("SeaDex has no entries"),
        ),
    ] {
        let mock = Mock::new(move |_| reply(status, body.clone()));
        assert_eq!(picks.refresh(mock.as_ref()).await.map(|_| ()), Err(error));
        assert!(picks.torrents(SEADEX_ANILIST).is_some());
    }
}

const COUR_EPISODES: u16 = 12;
const SECOND_COUR_EPISODE: u16 = 2;
const SECOND_COUR_TMDB_EPISODE: u16 = COUR_EPISODES + SECOND_COUR_EPISODE;
const SEADEX_FILE_BYTES: u64 = GIGABYTE;
const REMUX_BYTES: u64 = 4 * GIGABYTE;
const PICKED_FILE: &str = "[Picked] Example Anime - 02 (BD 1080p HEVC FLAC) [ABCD1234].mkv";
const PICKED_OTHER_FILE: &str = "[Picked] Example Anime - 03 (BD 1080p HEVC FLAC) [ABCD1234].mkv";

fn seadex_files(group: &str, numbers: std::ops::RangeInclusive<u16>) -> Vec<seadex::File> {
    numbers
        .map(|number| seadex::File {
            name: format!(
                "Example Anime/[{group}] Example Anime - {number:02} (BD 1080p HEVC FLAC) [ABCD1234].mkv"
            ),
            size: SEADEX_FILE_BYTES,
        })
        .chain(std::iter::once(seadex::File {
            name: format!("Example Anime/Extras/[{group}] Example Anime - NCOP.mkv"),
            size: SEADEX_FILE_BYTES,
        }))
        .collect()
}

fn pick_torrent(
    hash: Option<&str>,
    group: &str,
    best: bool,
    files: Vec<seadex::File>,
) -> seadex::Torrent {
    seadex::Torrent::new(
        hash.and_then(InfoHash::parse),
        group,
        (best, false),
        files.iter().map(seadex::File::file_ref),
    )
}

fn second_cour() -> Title {
    Title {
        wanted: Wanted::Episode {
            season: 1,
            episode: SECOND_COUR_TMDB_EPISODE,
            absolute: Some(SECOND_COUR_TMDB_EPISODE),
        },
        names: Vec::new(),
        year: None,
        air_date: None,
        original_language: crabby_parse::Language::from_iso("ja"),
        runtime_minutes: ANIME_MINUTES,
        anime: true,
        anilist: Some(AniList {
            id: SEADEX_ANILIST,
            episode: Some(SECOND_COUR_EPISODE),
        }),
    }
}

fn injected(torrents: &[seadex::Torrent], title: &Title) -> Vec<String> {
    crate::seadex::candidates(
        torrents,
        &crate::seadex::Chosen::new(torrents, title.wanted, title.anilist),
    )
    .into_iter()
    .map(|item| item.title)
    .collect()
}

#[test]
fn a_seadex_pick_gives_the_file_of_the_cour_episode() {
    let title = second_cour();
    let cour = pick_torrent(
        Some(HASH),
        "Picked",
        true,
        seadex_files("Picked", 1..=COUR_EPISODES),
    );
    assert_eq!(injected(std::slice::from_ref(&cour), &title), [PICKED_FILE]);
    let both = pick_torrent(
        Some(OTHER_HASH),
        "Batch",
        true,
        seadex_files("Batch", 1..=2 * COUR_EPISODES),
    );
    assert!(injected(&[both], &title).is_empty());
    let first_of_second_cour = Title {
        wanted: Wanted::Episode {
            season: 2,
            episode: 1,
            absolute: Some(COUR_EPISODES + 1),
        },
        anilist: Some(AniList {
            id: SEADEX_ANILIST,
            episode: Some(1),
        }),
        ..second_cour()
    };
    let longer = pick_torrent(
        Some(HASH),
        "Longer",
        true,
        seadex_files("Longer", 1..=COUR_EPISODES + 1),
    );
    assert!(injected(&[longer], &first_of_second_cour).is_empty());
    let split = Title {
        wanted: Wanted::Episode {
            season: 2,
            episode: SECOND_COUR_EPISODE,
            absolute: Some(SECOND_COUR_TMDB_EPISODE),
        },
        ..second_cour()
    };
    let whole_show = pick_torrent(
        Some(OTHER_HASH),
        "Whole",
        true,
        (1..=2 * COUR_EPISODES)
            .map(|number| seadex::File {
                name: format!("[Whole] Example Anime S01E{number:02} (BD 1080p).mkv"),
                size: SEADEX_FILE_BYTES,
            })
            .collect(),
    );
    assert!(injected(&[whole_show], &split).is_empty());
    let per_cour = pick_torrent(
        Some(HASH),
        "Picked",
        true,
        seadex_files("Picked", 1..=COUR_EPISODES),
    );
    assert_eq!(injected(&[per_cour], &split), [PICKED_FILE]);
    let seasons = pick_torrent(
        Some(OTHER_HASH),
        "Seasons",
        true,
        vec![
            seadex::File {
                name: "[Seasons] Example Anime S01E02 (BD 1080p).mkv".to_owned(),
                size: SEADEX_FILE_BYTES,
            },
            seadex::File {
                name: "[Seasons] Example Anime S02E02 (BD 1080p).mkv".to_owned(),
                size: SEADEX_FILE_BYTES,
            },
        ],
    );
    assert!(injected(&[seasons], &title).is_empty());
    let hidden = pick_torrent(
        None,
        "Hidden",
        true,
        seadex_files("Hidden", 1..=COUR_EPISODES),
    );
    assert!(injected(&[hidden], &title).is_empty());
    let without_cour = Title {
        anilist: None,
        ..second_cour()
    };
    assert!(injected(std::slice::from_ref(&cour), &without_cour).is_empty());
    let movie = Title {
        wanted: Wanted::Movie,
        ..second_cour()
    };
    let feature = pick_torrent(
        Some(HASH),
        "Picked",
        true,
        vec![
            seadex::File {
                name: "[Picked] Example Anime Movie (BD 1080p).mkv".to_owned(),
                size: REMUX_BYTES,
            },
            seadex::File {
                name: "[Picked] Example Anime Movie - NCED (BD 1080p).mkv".to_owned(),
                size: SEADEX_FILE_BYTES,
            },
        ],
    );
    assert_eq!(
        injected(&[feature], &movie),
        ["[Picked] Example Anime Movie (BD 1080p).mkv"]
    );
    let films = pick_torrent(
        Some(HASH),
        "Films",
        true,
        ["First", "Second"]
            .into_iter()
            .map(|name| seadex::File {
                name: format!("[Films] Example Anime Movie {name} (BD 1080p).mkv"),
                size: REMUX_BYTES,
            })
            .collect(),
    );
    assert!(injected(&[films], &movie).is_empty());
}

fn remux() -> Found {
    sized(
        "Example.Anime.S01E14.1080p.BluRay.REMUX.AVC.FLAC-BMF",
        THIRD_HASH,
        REMUX_BYTES,
        true,
    )
}

#[test]
fn a_fitting_seadex_pick_is_ranked_before_a_remux() {
    let title = second_cour();
    let profile = profile(&title, english()).expect("a profile");
    let torrents = [pick_torrent(
        Some(HASH),
        "Picked",
        true,
        seadex_files("Picked", 1..=COUR_EPISODES),
    )];
    let mut found = crate::seadex::candidates(
        &torrents,
        &crate::seadex::Chosen::new(&torrents, title.wanted, title.anilist),
    );
    found.push(remux());
    let ranked = order(found.clone(), &title, &profile, false, &torrents);
    assert_eq!(
        titles(&ranked),
        [
            PICKED_FILE,
            "Example.Anime.S01E14.1080p.BluRay.REMUX.AVC.FLAC-BMF"
        ]
    );
    assert!(ranked[0].format_score >= crabby_config::seadex::BEST_SCORE);
    assert_eq!(ranked[0].origins, [crate::seadex::ORIGIN]);
    assert_eq!(ranked[0].filename.as_deref(), Some(PICKED_FILE));
    let unpicked = order(found, &title, &profile, false, &[]);
    assert_eq!(
        titles(&unpicked),
        ["Example.Anime.S01E14.1080p.BluRay.REMUX.AVC.FLAC-BMF"]
    );

    let dub = dub_profile(&title);
    let ranked = order(
        crate::seadex::candidates(
            &torrents,
            &crate::seadex::Chosen::new(&torrents, title.wanted, title.anilist),
        )
        .into_iter()
        .chain(std::iter::once(remux()))
        .collect(),
        &title,
        &dub,
        false,
        &torrents,
    );
    assert_eq!(
        titles(&ranked)[0],
        "Example.Anime.S01E14.1080p.BluRay.REMUX.AVC.FLAC-BMF"
    );
}

fn dub_profile(title: &Title) -> crabby_trash::Profile {
    profile(
        title,
        Taste {
            anime_audio: crabby_config::AnimeAudio::Dub,
            ..english()
        },
    )
    .expect("a profile")
}

const SEASON_BYTES: u64 = 12 * GIGABYTE;
const BATCH_TITLE: &str = "[Picked] Example Anime S2 (BD 1080p HEVC FLAC)";

#[test]
fn an_indexer_copy_of_a_seadex_pick_keeps_the_episode_file() {
    let title = second_cour();
    let profile = profile(&title, english()).expect("a profile");
    let torrents = [pick_torrent(
        Some(HASH),
        "Picked",
        true,
        seadex_files("Picked", 1..=COUR_EPISODES),
    )];
    let listed = sized(BATCH_TITLE, HASH, SEASON_BYTES, true);
    let injected = crate::seadex::absorb(
        crate::seadex::candidates(
            &torrents,
            &crate::seadex::Chosen::new(&torrents, title.wanted, title.anilist),
        ),
        std::slice::from_ref(&listed),
    );
    let merged = crate::search::dedupe(injected.into_iter().chain([listed, remux()]).collect());
    let ranked = order(merged, &title, &profile, false, &torrents);
    assert_eq!(ranked[0].title, BATCH_TITLE);
    assert_eq!(ranked[0].size, SEADEX_FILE_BYTES);
    assert_eq!(ranked[0].filename.as_deref(), Some(PICKED_FILE));
    assert!(ranked[0].cached);
    assert!(ranked[0].format_score >= crabby_config::seadex::BEST_SCORE);

    let mut other_file = sized(BATCH_TITLE, HASH, SEASON_BYTES, true);
    other_file.filename = Some("[Picked] Example Anime - 03 (BD 1080p).mkv".to_owned());
    let mut other_index = sized(BATCH_TITLE, HASH, SEASON_BYTES, true);
    other_index.file_index = Some(3);
    for listed in [other_file, other_index] {
        let injected = crate::seadex::absorb(
            crate::seadex::candidates(
                &torrents,
                &crate::seadex::Chosen::new(&torrents, title.wanted, title.anilist),
            ),
            &[listed],
        );
        assert!(injected.is_empty());
    }
}

#[test]
fn a_seadex_lookup_keeps_the_file_choice_for_each_item() {
    let title = second_cour();
    let torrents = [
        pick_torrent(
            Some(HASH),
            "Other",
            false,
            seadex_files("Other", 1..=COUR_EPISODES),
        ),
        pick_torrent(
            Some(HASH),
            "Picked",
            true,
            seadex_files("Picked", 1..=COUR_EPISODES),
        ),
    ];
    let chosen = crate::seadex::Chosen::new(&torrents, title.wanted, title.anilist);
    let lookup = crate::seadex::Lookup::new(&torrents, &chosen);
    let mut chosen = sized(BATCH_TITLE, HASH, SEASON_BYTES, true);
    chosen.filename = Some(PICKED_FILE.to_owned());
    let mut other_file = chosen.clone();
    other_file.filename = Some(PICKED_OTHER_FILE.to_owned());
    let mut no_file = chosen.clone();
    no_file.filename = None;
    let unknown = sized(BATCH_TITLE, OTHER_HASH, SEASON_BYTES, true);
    let results: Vec<Option<(String, bool)>> = [&chosen, &other_file, &no_file, &chosen, &unknown]
        .into_iter()
        .map(|item| {
            lookup
                .by_hash(item)
                .map(|(torrent, holds)| (torrent.group.to_string(), holds))
        })
        .collect();
    let picked = |holds| Some(("Picked".to_owned(), holds));
    assert_eq!(
        results,
        [
            picked(true),
            picked(false),
            picked(false),
            picked(true),
            None
        ]
    );
    let whole = torrents[1].size();
    let by_size = lookup.by_release(Some("picked"), whole);
    assert_eq!(by_size.map(|torrent| &*torrent.group), Some("Picked"));
    assert!(lookup.by_release(Some("Picked"), whole + 1).is_none());
    assert!(lookup.by_release(Some("Picked"), 0).is_none());
    assert!(lookup.by_release(None, whole).is_none());
}

#[test]
fn no_file_choice_gives_no_seadex_candidate_and_no_known_file() {
    let title = second_cour();
    let torrents = [pick_torrent(
        Some(HASH),
        "Picked",
        true,
        seadex_files("Picked", 1..=COUR_EPISODES),
    )];
    let chosen = crate::seadex::Chosen::default();
    assert!(crate::seadex::candidates(&torrents, &chosen).is_empty());
    let lookup = crate::seadex::Lookup::new(&torrents, &chosen);
    let mut item = sized(BATCH_TITLE, HASH, SEASON_BYTES, true);
    item.filename = Some(PICKED_FILE.to_owned());
    let found = lookup
        .by_hash(&item)
        .map(|(torrent, holds)| (&*torrent.group, holds));
    assert_eq!(found, Some(("Picked", false)));
    let complete = crate::seadex::Chosen::new(&torrents, title.wanted, title.anilist);
    let offered = crate::seadex::candidates(&torrents, &complete);
    let names: Vec<&str> = offered.iter().map(|item| item.title.as_str()).collect();
    assert_eq!(names, [PICKED_FILE]);
}

#[test]
fn a_hidden_seadex_pick_matches_by_group_and_size() {
    let title = second_cour();
    let profile = profile(&title, english()).expect("a profile");
    let single = vec![seadex::File {
        name: "[Hidden] Example Anime - 02 (BD 1080p).mkv".to_owned(),
        size: SEADEX_FILE_BYTES,
    }];
    let torrents = [pick_torrent(None, "Hidden", false, single)];
    let release = "[Hidden] Example Anime - 14 (BD 1080p HEVC FLAC)";
    let same = sized(release, FOURTH_HASH, SEADEX_FILE_BYTES, true);
    let other_size = sized(release, FIFTH_HASH, SEADEX_FILE_BYTES + 1, true);
    let ranked = order(
        vec![remux(), other_size, same],
        &title,
        &profile,
        false,
        &torrents,
    );
    let hashes: Vec<String> = ranked.iter().map(|item| item.identity.text()).collect();
    assert_eq!(hashes, [FOURTH_HASH, THIRD_HASH]);
    assert!(ranked[0].format_score >= crabby_config::seadex::ALTERNATIVE_SCORE);
    assert!(ranked[1].format_score < crabby_config::seadex::ALTERNATIVE_SCORE);
}

#[test]
fn seadex_keeps_each_file_name_and_size_of_a_torrent() {
    let torrent = json!({
        "infoHash": HASH,
        "isBest": true,
        "releaseGroup": " Packed ",
        "tags": [],
        "files": [
            {"name": "[Packed] Show - 01.mkv", "length": 1},
            {"name": "", "length": 5},
            {"name": "[Packed] Show \"Special\" - 02.mkv", "length": 2},
            {"name": "[Packed] Show - 03.mkv", "length": 3},
        ],
    });
    let page = seadex_page(vec![seadex_entry(SEADEX_ANILIST, vec![torrent])]);
    let index = seadex::Index::parse(format!("[{page}]").as_bytes()).expect("an index");
    let torrents = index.get(SEADEX_ANILIST).expect("the entry");
    let files: Vec<(&str, u64)> = torrents[0]
        .files()
        .map(|file| (file.name, file.size))
        .collect();
    assert_eq!(
        files,
        [
            ("[Packed] Show - 01.mkv", 1),
            ("[Packed] Show \"Special\" - 02.mkv", 2),
            ("[Packed] Show - 03.mkv", 3),
        ]
    );
    assert_eq!(torrents[0].file(3), None);
    assert_eq!(&*torrents[0].group, "Packed");
    assert_eq!(torrents[0].size(), 6);
}
