use std::fmt::{Debug, Display};
use std::net::SocketAddr;

use url::Url;

use crate::schema::{Addon, Indexer, ProfileSet, Settings, SubtitleSource};
use crate::values::{AnimeAudio, Encoder, Language, Protocol, Quality, SigningAlgorithm};

const INDENT: &str = "    ";
const DURATION: &str = "::std::time::Duration";
const BYTES_PER_MEGABYTE: u64 = 1024 * 1024;

#[derive(Default)]
struct Code {
    text: String,
    depth: usize,
}

impl Code {
    fn line(&mut self, line: &str) {
        self.text.push_str(&INDENT.repeat(self.depth));
        self.text.push_str(line);
        self.text.push('\n');
    }

    fn module(&mut self, name: &str, body: impl FnOnce(&mut Self)) {
        self.line(&format!("pub mod {name} {{"));
        self.depth += 1;
        body(self);
        self.depth -= 1;
        self.line("}");
    }

    fn constant(&mut self, name: &str, kind: &str, value: impl Display) {
        self.line(&format!("pub const {name}: {kind} = {value};"));
    }

    fn text(&mut self, name: &str, value: &str) {
        self.constant(name, "&str", format!("{value:?}"));
    }

    fn url(&mut self, name: &str, value: &str) {
        let url = Url::parse(value).expect("the check accepted the URL");
        self.text(name, url.as_str().trim_end_matches('/'));
    }

    fn texts(&mut self, name: &str, values: &[String]) {
        self.constant(name, "&[&str]", format!("&{values:?}"));
    }

    fn number(&mut self, name: &str, kind: &str, value: impl Into<u64>) {
        self.constant(name, kind, value.into());
    }

    fn flag(&mut self, name: &str, value: bool) {
        self.constant(name, "bool", value);
    }

    fn seconds(&mut self, name: &str, value: u64) {
        self.constant(name, DURATION, format!("{DURATION}::from_secs({value})"));
    }

    fn milliseconds(&mut self, name: &str, value: u64) {
        self.constant(name, DURATION, format!("{DURATION}::from_millis({value})"));
    }

    fn variants<T: Debug>(&mut self, name: &str, kind: &str, values: &[T]) {
        let list: Vec<String> = values
            .iter()
            .map(|value| format!("crate::{kind}::{value:?}"))
            .collect();
        self.constant(
            name,
            &format!("&[crate::{kind}]"),
            format!("&[{}]", list.join(", ")),
        );
    }

    fn variant<T: Debug>(&mut self, name: &str, kind: &str, value: T) {
        self.constant(
            name,
            &format!("crate::{kind}"),
            format!("crate::{kind}::{value:?}"),
        );
    }
}

fn parsed<T>(codes: &[String], from_code: fn(&str) -> Option<T>) -> Vec<T> {
    codes
        .iter()
        .map(|code| from_code(code).expect("the check accepted the value"))
        .collect()
}

fn single<T>(code: &str, from_code: fn(&str) -> Option<T>) -> T {
    from_code(code).expect("the check accepted the value")
}

fn socket_address(text: &str) -> String {
    let address: SocketAddr = text.parse().expect("the check accepted the address");
    let host = match address {
        SocketAddr::V4(address) => {
            let [a, b, c, d] = address.ip().octets();
            format!("::std::net::IpAddr::V4(::std::net::Ipv4Addr::new({a}, {b}, {c}, {d}))")
        }
        SocketAddr::V6(address) => {
            let segments = address.ip().segments().map(|segment| segment.to_string());
            format!(
                "::std::net::IpAddr::V6(::std::net::Ipv6Addr::new({}))",
                segments.join(", ")
            )
        }
    };
    format!("::std::net::SocketAddr::new({host}, {})", address.port())
}

fn listen(text: &str) -> String {
    if text.starts_with('/') {
        format!("crate::Listen::Unix({text:?})")
    } else {
        format!("crate::Listen::Tcp({})", socket_address(text))
    }
}

fn indexers(indexers: &[Indexer]) -> String {
    let items: Vec<String> = indexers
        .iter()
        .map(|indexer| {
            format!(
                "crate::Indexer {{ name: {:?}, url: {:?}, api_key: {}, spoof: {}, \
                 happy_eyeballs: {}, limits: \
                 crate::IndexerLimits {{ concurrent_requests: {:?}, requests_per_day: {:?}, \
                 grabs_per_day: {:?} }} }}",
                indexer.name,
                indexer.url.trim_end_matches('/'),
                indexer.api_key,
                indexer.spoof,
                indexer.happy_eyeballs,
                indexer.concurrent_requests,
                indexer.requests_per_day,
                indexer.grabs_per_day
            )
        })
        .collect();
    format!("&[{}]", items.join(", "))
}

fn addons(addons: &[Addon]) -> String {
    let items: Vec<String> = addons
        .iter()
        .map(|addon| {
            format!(
                "crate::Addon {{ name: {:?}, url: {:?} }}",
                addon.name,
                addon.url.trim_end_matches('/')
            )
        })
        .collect();
    format!("&[{}]", items.join(", "))
}

fn subtitle_source(source: &SubtitleSource) -> String {
    format!(
        "crate::SubtitleSource {{ enabled: {}, url: {:?}, storage_url: {:?}, \
         limits: crate::SubtitleLimits {{ \
         concurrent_requests: {}, requests_per_second: {:?}, requests_per_minute: {:?}, \
         requests_per_hour: {:?}, requests_per_day: {:?}, downloads_per_day: {:?} }} }}",
        source.enabled,
        Url::parse(&source.url)
            .expect("the check accepted the URL")
            .as_str()
            .trim_end_matches('/'),
        source.storage_url.as_deref().map(|storage| {
            Url::parse(storage)
                .expect("the check accepted the URL")
                .as_str()
                .trim_end_matches('/')
                .to_owned()
        }),
        source.concurrent_requests,
        source.requests_per_second,
        source.requests_per_minute,
        source.requests_per_hour,
        source.requests_per_day,
        source.downloads_per_day
    )
}

fn profile_set(set: &ProfileSet) -> String {
    format!(
        "crate::ProfileSet {{ en_1080p: {:?}, en_2160p: {:?}, de_1080p: {:?}, de_2160p: {:?} }}",
        set.en_1080p, set.en_2160p, set.de_1080p, set.de_2160p
    )
}

pub fn emit(settings: &Settings, roots: &[String]) -> String {
    let mut code = Code::default();
    code.constant("LISTEN", "crate::Listen", listen(&settings.listen));
    code.url("PUBLIC_URL", &settings.public_url);
    code.text("SERVER_NAME", &settings.server_name);
    code.number("MAX_CONNECTIONS", "usize", settings.max_connections);
    code.text("RENDER_NODE", &settings.render_node);
    code.text("HTTP_EMULATION", &settings.http_emulation);
    code.module("user_agents", |code| {
        code.text("MEDIA_SERVER", &settings.user_agents.media_server);
        code.text("INDEXER_MANAGER", &settings.user_agents.indexer_manager);
        code.text("SUBTITLE_MANAGER", &settings.user_agents.subtitle_manager);
    });

    let oidc = &settings.oidc;
    code.module("oidc", |code| {
        code.text("ISSUER", &oidc.issuer);
        code.text("CLIENT_ID", &oidc.client_id);
        code.texts("SCOPES", &oidc.scopes);
        code.variants(
            "SIGNING_ALGORITHMS",
            "SigningAlgorithm",
            &parsed(&oidc.signing_algorithms, SigningAlgorithm::from_code),
        );
        code.seconds("REFRESH_INTERVAL", oidc.refresh_interval_seconds);
        code.seconds("LOGIN_TIMEOUT", oidc.login_timeout_seconds);
        code.module("claims", |code| {
            code.text("LANGUAGE", &oidc.claims.language);
            code.text("QUALITY", &oidc.claims.quality);
            code.text("CATEGORIES", &oidc.claims.categories);
            code.text("ANIME_AUDIO", &oidc.claims.anime_audio);
        });
        code.module("precedence", |code| {
            let precedence = &oidc.precedence;
            code.variants(
                "LANGUAGE",
                "Language",
                &parsed(&precedence.language, Language::from_code),
            );
            code.variants(
                "QUALITY",
                "Quality",
                &parsed(&precedence.quality, Quality::from_code),
            );
            code.variants(
                "ANIME_AUDIO",
                "AnimeAudio",
                &parsed(&precedence.anime_audio, AnimeAudio::from_code),
            );
        });
    });

    let quick_connect = &settings.quick_connect;
    code.module("quick_connect", |code| {
        code.seconds("CODE_LIFETIME", quick_connect.code_lifetime_seconds);
        code.number(
            "ATTEMPTS_PER_MINUTE",
            "u32",
            quick_connect.attempts_per_minute,
        );
    });

    let tmdb = &settings.tmdb;
    code.module("tmdb", |code| {
        code.url("API_URL", &tmdb.api_url);
        code.url("IMAGE_URL", &tmdb.image_url);
        code.number("REQUESTS_PER_SECOND", "u32", tmdb.requests_per_second);
    });

    let anime = &settings.anime;
    code.module("anime", |code| {
        code.url("MAPPING_URL", &anime.mapping_url);
        code.seconds(
            "MAPPING_REFRESH",
            anime.mapping_refresh_hours.saturating_mul(3600),
        );
        code.number("GENRE", "u32", anime.genre);
        code.texts("ORIGINAL_LANGUAGES", &anime.original_languages);
        code.constant("KEYWORDS", "&[u32]", format!("&{:?}", anime.keywords));
    });

    let seadex = &settings.seadex;
    code.module("seadex", |code| {
        code.url("API_URL", &seadex.api_url);
        code.seconds("REFRESH", seadex.refresh_hours.saturating_mul(3600));
        code.number("BEST_SCORE", "i32", seadex.best_score);
        code.number("ALTERNATIVE_SCORE", "i32", seadex.alternative_score);
    });

    let library = &settings.library;
    code.module("library", |code| {
        code.number("ITEM_CAP", "usize", library.item_cap);
        code.seconds("REFRESH", library.refresh_hours.saturating_mul(3600));
        code.texts("MOVIES", &library.movies);
        code.texts("SHOWS", &library.shows);
        code.texts("ANIME", &library.anime);
    });

    let torbox = &settings.torbox;
    code.module("torbox", |code| {
        code.url("API_URL", &torbox.api_url);
        code.url("SEARCH_URL", &torbox.search_url);
        code.texts("CREDENTIAL_HOSTS", &torbox.credential_hosts);
        code.flag("LOCAL_DOMAIN", torbox.domain != crate::check::TORBOX_DOMAIN);
        code.number("REQUESTS_PER_WINDOW", "u32", torbox.requests_per_window);
        code.number("RATE_WINDOW_SECONDS", "u64", torbox.rate_window_seconds);
        code.number(
            "UNCACHED_CREATES_PER_HOUR",
            "u32",
            torbox.uncached_creates_per_hour,
        );
        code.seconds("UNCACHED_WAIT", torbox.uncached_wait_seconds);
        code.seconds(
            "IDLE_REMOVAL",
            torbox.idle_removal_minutes.saturating_mul(60),
        );
        code.number("CACHE_CHECK_BATCH", "usize", torbox.cache_check_batch);
    });

    let usenet = &settings.usenet;
    code.module("usenet", |code| {
        code.text("NNTP_HOST", &usenet.nntp_host);
        code.number("NNTP_PORT", "u16", usenet.nntp_port);
        code.number("CONNECTIONS", "usize", usenet.connections);
        code.flag("DIRECT_STREAMING", usenet.direct_streaming);
    });

    let sources = &settings.sources;
    code.module("sources", |code| {
        code.milliseconds("DEADLINE", sources.deadline_ms);
        code.milliseconds("SOURCE_TIMEOUT", sources.source_timeout_ms);
        code.flag("INCLUDE_TORBOX_SEARCH", sources.include_torbox_search);
        code.constant("TORZNAB", "&[crate::Indexer]", indexers(&sources.torznab));
        code.constant("NEWZNAB", "&[crate::Indexer]", indexers(&sources.newznab));
        code.constant("STREMIO", "&[crate::Addon]", addons(&sources.stremio));
    });

    let trash = &settings.trash;
    code.module("trash", |code| {
        code.variant(
            "PREFERRED_PROTOCOL",
            "Protocol",
            single(&trash.preferred_protocol, Protocol::from_code),
        );
        code.number("CACHED_SCORE", "i32", trash.cached_score);
        code.number("DIRECT_SCORE", "i32", trash.direct_score);
        code.module("profiles", |code| {
            code.constant(
                "MOVIE",
                "crate::ProfileSet",
                profile_set(&trash.profiles.movie),
            );
            code.constant(
                "SERIES",
                "crate::ProfileSet",
                profile_set(&trash.profiles.series),
            );
            code.constant(
                "ANIME",
                "crate::ProfileSet",
                profile_set(&trash.profiles.anime),
            );
        });
    });

    code.module("tls", |code| {
        code.texts("EXTRA_ROOTS", roots);
    });

    let segments = &settings.segments;
    code.module("segments", |code| {
        code.url("THEINTRODB_URL", &segments.theintrodb_url);
        code.milliseconds("DURATION_TOLERANCE", segments.duration_tolerance_ms);
        code.number(
            "REQUESTS_PER_TEN_SECONDS",
            "u32",
            segments.requests_per_ten_seconds,
        );
        code.number(
            "AUTHENTICATED_REQUESTS_PER_TEN_SECONDS",
            "u32",
            segments.authenticated_requests_per_ten_seconds,
        );
    });

    let media = &settings.media;
    code.module("media", |code| {
        code.variant(
            "ENCODER",
            "Encoder",
            single(&media.encoder, Encoder::from_code),
        );
        code.number("PROBE_BYTES", "u64", media.probe_bytes);
        code.milliseconds("PROBE_DURATION", media.probe_duration_ms);
        code.number("READ_AHEAD_BYTES", "u64", media.read_ahead_bytes);
        code.number("UPSTREAM_RANGE_BYTES", "u64", media.upstream_range_bytes);
        code.number("CDN_CONNECTIONS", "usize", media.cdn_connections);
        code.number("SEGMENT_SECONDS", "u32", media.segment_seconds);
        code.number("SEGMENTS_AHEAD", "usize", media.segments_ahead);
        code.number("TRANSCODES", "usize", media.transcodes);
        code.seconds(
            "SUBTITLE_RENDER_AHEAD",
            media.subtitle_render_ahead_seconds.into(),
        );
    });

    let cache = &settings.cache;
    code.module("cache", |code| {
        code.number("METADATA_ENTRIES", "usize", cache.metadata_entries);
        code.number("RANKING_ITEMS", "usize", cache.ranking_items);
        code.number("LINK_ENTRIES", "usize", cache.link_entries);
        code.number("IMAGE_ENTRIES", "usize", cache.image_entries);
        code.number(
            "IMAGE_DISK_BYTES",
            "u64",
            u64::from(cache.image_disk_megabytes) * BYTES_PER_MEGABYTE,
        );
        code.number(
            "MEDIA_DISK_BYTES",
            "u64",
            u64::from(cache.media_disk_megabytes) * BYTES_PER_MEGABYTE,
        );
    });

    let timeouts = &settings.timeouts;
    code.module("timeouts", |code| {
        code.milliseconds("CONNECT", timeouts.connect_ms);
        code.milliseconds("REQUEST", timeouts.request_ms);
        code.milliseconds("PLAYBACK_INFO", timeouts.playback_info_ms);
        code.milliseconds("HEADER", timeouts.header_ms);
        code.milliseconds("BODY", timeouts.body_ms);
        code.milliseconds("WRITE_STALL", timeouts.write_stall_ms);
    });

    let subtitles = &settings.subtitles;
    code.module("subtitles", |code| {
        code.milliseconds("SEARCH_DEADLINE", subtitles.search_deadline_ms);
        code.number(
            "MINIMUM_SCORE_EPISODE",
            "u32",
            subtitles.minimum_score_episode,
        );
        code.number("MINIMUM_SCORE_MOVIE", "u32", subtitles.minimum_score_movie);
        for (name, source) in [
            ("OPENSUBTITLES", &subtitles.opensubtitles),
            ("SUBDL", &subtitles.subdl),
            ("SUBSOURCE", &subtitles.subsource),
            ("GESTDOWN", &subtitles.gestdown),
            ("TSUKIHIME", &subtitles.tsukihime),
        ] {
            code.constant(name, "crate::SubtitleSource", subtitle_source(source));
        }
    });

    code.text
}
