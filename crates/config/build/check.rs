use std::collections::BTreeSet;
use std::fmt::Display;
use std::net::SocketAddr;
use std::path::{Component, Path};

use url::{Host, Url};

use crate::schema::{Addon, Indexer, ProfileSet, Settings, SubtitleSource};
use crate::values::{AnimeAudio, Encoder, Language, Protocol, Quality, SigningAlgorithm};

const MAX_CODE_LIFETIME_SECONDS: u64 = 600;
const MAX_SOCKET_PATH_BYTES: usize = 107;
const MEDIA_SERVER_PRODUCT: &str = "Jellyfin-Server";
const INDEXER_MANAGER_PRODUCT: &str = "Prowlarr";
const SUBTITLE_MANAGER_PRODUCT: &str = "Bazarr";
const MAX_SUBTITLE_CONCURRENT_REQUESTS: u64 = 16;
const MAX_SUBTITLE_REQUESTS_PER_SECOND: u64 = 100;
const MAX_SUBTITLE_REQUESTS_PER_MINUTE: u64 = 6000;
const MAX_SUBTITLE_REQUESTS_PER_HOUR: u64 = 100_000;
const MAX_SUBTITLE_REQUESTS_PER_DAY: u64 = 100_000;
const MAX_PERCENT: u64 = 100;
const MAX_SEARCH_DEADLINE_MS: u64 = 120_000;
const MOVIE_GUIDE: &str = "radarr";
const SERIES_GUIDE: &str = "sonarr";
const PROFILE_DIRECTORY: &str = "quality-profiles";
const SCORE_SET_FIELD: &str = "trash_score_set";
const ANIME_SCORE_SET_PART: &str = "anime";
const GERMAN_SCORE_SET_PREFIX: &str = "german";
const MAX_ATTEMPTS_PER_MINUTE: u64 = 1000;
const MAX_NNTP_CONNECTIONS: u64 = 100;
const MEASURED_CDN_CONNECTIONS: u64 = 20;
const SOCKETS_PER_CDN_LANE: u64 = 2;
const CDN_CONNECTION_HEADROOM: u64 = 4;
const MAX_CDN_CONNECTIONS: u64 =
    (MEASURED_CDN_CONNECTIONS - CDN_CONNECTION_HEADROOM) / SOCKETS_PER_CDN_LANE;
const MAX_TORBOX_REQUESTS_PER_WINDOW: u64 = 300;
const TORBOX_RATE_WINDOW_SECONDS: std::ops::RangeInclusive<u64> = 61..=3600;
const MAX_TORBOX_CREATES_PER_HOUR: u64 = 60;
const MAX_TMDB_REQUESTS_PER_SECOND: u64 = 50;
const MAX_ADDON_PATH_SEGMENT: usize = 24;
const MAX_INDEXER_CONCURRENT_REQUESTS: u64 = 64;
const MAX_INDEXER_REQUESTS_PER_DAY: u64 = 100_000;
const MAX_AVAILABILITY_SCORE: u64 = 100_000;
const MAX_PICK_SCORE: u64 = 1_000_000;
const MAX_CACHE_ENTRIES: u64 = 1_000_000;
const MAX_IMAGE_DISK_MEGABYTES: u64 = 1024 * 1024;
const MAX_MEDIA_DISK_MEGABYTES: u64 = 1024 * 1024;
const MAX_LIBRARY_ITEMS: u64 = 100_000;
const MAX_REFRESH_HOURS: u64 = 24 * 30;
const MAX_BATCH: u64 = 1000;
const MAX_WAIT_SECONDS: u64 = 3 * 3600;
const MAX_IDLE_MINUTES: u64 = 7 * 24 * 60;
const MAX_TIMEOUT_MS: u64 = 300_000;
const MAX_WRITE_STALL_MS: u64 = 3_600_000;
const MAX_CONNECTIONS: u64 = 65_536;
const MAX_PLAYBACK_INFO_MS: u64 = 60_000;
const MAX_SEGMENT_TOLERANCE_MS: u64 = 5000;
const MAX_THEINTRODB_REQUESTS_PER_TEN_SECONDS: u64 = 30;
const MAX_THEINTRODB_AUTHENTICATED_REQUESTS_PER_TEN_SECONDS: u64 = 120;
const MAX_PROBE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PROBE_DURATION_MS: u64 = 60_000;
const MAX_READ_AHEAD_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_SEGMENT_SECONDS: u64 = 30;
const MAX_SEGMENTS_AHEAD: u64 = 32;
const MAX_TRANSCODES: u64 = 16;
const MAX_RENDER_AHEAD_SECONDS: u64 = 600;
const RENDER_NODE_PREFIX: &str = "/dev/dri/renderD";
const CHROME_PREFIX: &str = "Chrome";
const MAX_DNS_LABEL: usize = 63;
pub const TORBOX_DOMAIN: &str = "torbox.app";
const LOOPBACK_DOMAIN: &str = "localhost";
const MAX_DNS_NAME: usize = 253;
const SECRET_PARAMETERS: [&str; 8] = [
    "key",
    "apikey",
    "token",
    "secret",
    "password",
    "session_id",
    "access_token",
    "api_key",
];
const SECRET_PARAMETER_SUFFIXES: [&str; 3] = ["_key", "_token", "_secret"];

#[derive(Default)]
struct Problems(Vec<String>);

fn is_word(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|letter| letter.is_ascii_graphic())
}

fn is_number(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|digit| digit.is_ascii_digit())
}

fn is_dns_name(host: &str) -> bool {
    let label = |label: &str| {
        (1..=MAX_DNS_LABEL).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|letter| {
                letter.is_ascii_lowercase() || letter.is_ascii_digit() || letter == '-'
            })
    };
    host.len() <= MAX_DNS_NAME && host.split('.').count() >= 2 && host.split('.').all(label)
}

fn is_in_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn is_torbox_host(host: &str, domain: &str) -> bool {
    is_in_domain(host, TORBOX_DOMAIN) || is_in_domain(host, domain)
}

impl Problems {
    fn add(&mut self, key: &str, message: impl Display) {
        self.0.push(format!("{key}: {message}"));
    }

    fn require(&mut self, condition: bool, key: &str, message: impl Display) {
        if !condition {
            self.add(key, message);
        }
    }

    fn user_agent(&mut self, key: &str, value: &str, product: &str) {
        let visible = value
            .bytes()
            .all(|byte| byte == b' ' || byte.is_ascii_graphic());
        self.require(
            !value.is_empty() && visible && value.trim() == value,
            key,
            "must be visible ASCII text without spaces at the ends",
        );
        let version = value
            .strip_prefix(product)
            .and_then(|rest| rest.strip_prefix('/'))
            .map(|rest| rest.split_once(' ').map_or(rest, |(version, _)| version));
        let numbered = version.is_some_and(|version| {
            version
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        });
        self.require(
            numbered,
            key,
            "must start with the product name, a slash and a version of numbers and dots",
        );
    }

    fn bounded(&mut self, key: &str, value: impl Into<u64>, maximum: u64) {
        let value = value.into();
        self.require(
            (1..=maximum).contains(&value),
            key,
            format!("must be from 1 to {maximum}"),
        );
    }

    fn name(&mut self, key: &str, value: &str) {
        let valid = value.starts_with(|first: char| first.is_ascii_lowercase())
            && value.chars().all(|letter| {
                letter.is_ascii_lowercase() || letter.is_ascii_digit() || letter == '-'
            });
        self.require(
            valid,
            key,
            format!("{value:?} must have only a-z, 0-9 and '-' and start with a letter"),
        );
    }

    fn word(&mut self, key: &str, value: &str) {
        self.require(
            is_word(value),
            key,
            format!("{value:?} must be printable ASCII without spaces"),
        );
    }

    fn base_url(&mut self, key: &str, value: &str) -> Option<Url> {
        let url = match Url::parse(value) {
            Ok(url) => url,
            Err(error) => {
                self.add(key, format!("{value:?} is not a URL: {error}"));
                return None;
            }
        };
        self.require(
            matches!(url.scheme(), "http" | "https"),
            key,
            "must use http or https",
        );
        self.require(url.host().is_some(), key, "must have a host");
        self.require(
            url.username().is_empty() && url.password().is_none(),
            key,
            "must not contain credentials",
        );
        self.require(url.query().is_none(), key, "must not have a query");
        self.require(url.fragment().is_none(), key, "must not have a fragment");
        Some(url)
    }

    fn outbound_url(&mut self, key: &str, value: &str) -> Option<Url> {
        let url = self.base_url(key, value)?;
        self.require(url.scheme() == "https", key, "must use https");
        self.require(
            matches!(url.host(), Some(Host::Domain(domain)) if is_dns_name(domain)),
            key,
            "must have a full host name, not an address",
        );
        Some(url)
    }

    fn host_name(&mut self, key: &str, value: &str) {
        let valid = is_dns_name(value)
            && matches!(Host::parse(value), Ok(Host::Domain(domain)) if domain == value);
        self.require(
            valid,
            key,
            format!("{value:?} must be a lowercase host name, not an address"),
        );
    }

    fn permutation(&mut self, key: &str, values: &[String], known: &[&str]) {
        let given: BTreeSet<&str> = values.iter().map(String::as_str).collect();
        let expected: BTreeSet<&str> = known.iter().copied().collect();
        self.require(
            given == expected && values.len() == known.len(),
            key,
            format!("must list each of {known:?} once"),
        );
    }

    fn one_of(&mut self, key: &str, value: &str, known: &[&str]) {
        self.require(
            known.contains(&value),
            key,
            format!("must be one of {known:?}"),
        );
    }

    fn unique<'a>(&mut self, key: &str, values: impl Iterator<Item = &'a str>) {
        let mut seen = BTreeSet::new();
        for value in values {
            self.require(seen.insert(value), key, format!("{value:?} is given twice"));
        }
    }

    fn tmdb_path(&mut self, key: &str, value: &str) {
        let allowed = |letter: char| letter.is_ascii_alphanumeric() || "/_?=&.,|-".contains(letter);
        let (path, query) = value.split_once('?').unwrap_or((value, ""));
        let path_valid = !path.is_empty()
            && path
                .split('/')
                .all(|segment| !segment.is_empty() && segment != "." && segment != "..");
        let query_valid = query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .all(|pair| {
                let name = pair
                    .split_once('=')
                    .map_or(pair, |(name, _)| name)
                    .to_ascii_lowercase();
                !name.is_empty()
                    && !SECRET_PARAMETERS.contains(&name.as_str())
                    && !SECRET_PARAMETER_SUFFIXES
                        .iter()
                        .any(|suffix| name.ends_with(suffix))
            });
        self.require(
            value.chars().all(allowed) && path_valid && query_valid,
            key,
            format!("{value:?} must be a relative TMDB path without keys"),
        );
    }
}

pub fn check(settings: &Settings, guides: Option<&Path>) -> Vec<String> {
    let mut problems = Problems::default();
    check_server(&mut problems, settings);
    check_oidc(&mut problems, settings);
    check_metadata(&mut problems, settings);
    check_torbox(&mut problems, settings);
    check_sources(&mut problems, settings);
    check_trash(&mut problems, settings, guides);
    check_media(&mut problems, settings);
    check_subtitles(&mut problems, settings);
    problems.0
}

fn socket_path(listen: &str) -> bool {
    let mut components = Path::new(listen).components();
    listen.len() <= MAX_SOCKET_PATH_BYTES
        && !listen.ends_with('/')
        && listen.bytes().all(|byte| byte.is_ascii_graphic())
        && components.next() == Some(Component::RootDir)
        && components.next().is_some()
        && components.all(|component| matches!(component, Component::Normal(_)))
}

fn check_listen(problems: &mut Problems, listen: &str) {
    let valid = match listen.parse::<SocketAddr>() {
        Ok(SocketAddr::V4(address)) => address.port() != 0,
        Ok(SocketAddr::V6(address)) => {
            address.port() != 0 && address.scope_id() == 0 && address.flowinfo() == 0
        }
        Err(_) => socket_path(listen),
    };
    problems.require(
        valid,
        "listen",
        format!(
            "{listen:?} must be an address with a port that is not 0 and no IPv6 scope, \
             or the absolute path of a Unix socket with at most {MAX_SOCKET_PATH_BYTES} bytes"
        ),
    );
}

fn check_server(problems: &mut Problems, settings: &Settings) {
    check_listen(problems, &settings.listen);
    if let Some(url) = problems.base_url("public-url", &settings.public_url) {
        problems.require(url.path() == "/", "public-url", "must not have a path");
    }
    let name = &settings.server_name;
    problems.require(
        !name.trim().is_empty()
            && name.trim() == name
            && name
                .chars()
                .all(|letter| letter == ' ' || letter.is_ascii_graphic()),
        "server-name",
        "must be printable ASCII without spaces at the ends",
    );
    problems.require(
        settings
            .render_node
            .strip_prefix(RENDER_NODE_PREFIX)
            .is_some_and(is_number),
        "render-node",
        format!("must be {RENDER_NODE_PREFIX} and a number"),
    );
    problems.require(
        settings
            .http_emulation
            .strip_prefix(CHROME_PREFIX)
            .is_some_and(is_number),
        "http-emulation",
        "must be a Chrome profile of wreq-util, for example Chrome149",
    );

    problems.user_agent(
        "user-agents.media-server",
        &settings.user_agents.media_server,
        MEDIA_SERVER_PRODUCT,
    );
    problems.user_agent(
        "user-agents.indexer-manager",
        &settings.user_agents.indexer_manager,
        INDEXER_MANAGER_PRODUCT,
    );
    problems.user_agent(
        "user-agents.subtitle-manager",
        &settings.user_agents.subtitle_manager,
        SUBTITLE_MANAGER_PRODUCT,
    );

    problems.bounded("max-connections", settings.max_connections, MAX_CONNECTIONS);

    let timeouts = &settings.timeouts;
    problems.bounded("timeouts.header-ms", timeouts.header_ms, MAX_TIMEOUT_MS);
    problems.bounded("timeouts.body-ms", timeouts.body_ms, MAX_TIMEOUT_MS);
    problems.bounded(
        "timeouts.write-stall-ms",
        timeouts.write_stall_ms,
        MAX_WRITE_STALL_MS,
    );
    problems.bounded("timeouts.connect-ms", timeouts.connect_ms, MAX_TIMEOUT_MS);
    problems.bounded("timeouts.request-ms", timeouts.request_ms, MAX_TIMEOUT_MS);
    problems.bounded(
        "timeouts.playback-info-ms",
        timeouts.playback_info_ms,
        MAX_PLAYBACK_INFO_MS,
    );
    problems.require(
        timeouts.connect_ms <= timeouts.request_ms,
        "timeouts.connect-ms",
        "must not be greater than timeouts.request-ms",
    );

    let cache = &settings.cache;
    problems.bounded(
        "cache.metadata-entries",
        cache.metadata_entries,
        MAX_CACHE_ENTRIES,
    );
    problems.bounded(
        "cache.ranking-items",
        cache.ranking_items,
        MAX_CACHE_ENTRIES,
    );
    problems.bounded("cache.link-entries", cache.link_entries, MAX_CACHE_ENTRIES);
    problems.bounded(
        "cache.image-entries",
        cache.image_entries,
        MAX_CACHE_ENTRIES,
    );
    problems.bounded(
        "cache.image-disk-megabytes",
        cache.image_disk_megabytes,
        MAX_IMAGE_DISK_MEGABYTES,
    );
    problems.bounded(
        "cache.media-disk-megabytes",
        cache.media_disk_megabytes,
        MAX_MEDIA_DISK_MEGABYTES,
    );
}

fn check_oidc(problems: &mut Problems, settings: &Settings) {
    let oidc = &settings.oidc;
    problems.outbound_url("oidc.issuer", &oidc.issuer);
    problems.word("oidc.client-id", &oidc.client_id);
    for scope in &oidc.scopes {
        problems.word("oidc.scopes", scope);
    }
    problems.unique("oidc.scopes", oidc.scopes.iter().map(String::as_str));
    problems.require(
        oidc.scopes.iter().any(|scope| scope == "openid"),
        "oidc.scopes",
        "must contain openid",
    );
    problems.require(
        !oidc.signing_algorithms.is_empty(),
        "oidc.signing-algorithms",
        "must not be empty",
    );
    for algorithm in &oidc.signing_algorithms {
        problems.one_of(
            "oidc.signing-algorithms",
            algorithm,
            SigningAlgorithm::CODES,
        );
    }
    problems.unique(
        "oidc.signing-algorithms",
        oidc.signing_algorithms.iter().map(String::as_str),
    );
    problems.bounded(
        "oidc.refresh-interval-seconds",
        oidc.refresh_interval_seconds,
        MAX_WAIT_SECONDS,
    );
    problems.bounded(
        "oidc.login-timeout-seconds",
        oidc.login_timeout_seconds,
        MAX_WAIT_SECONDS,
    );

    let claims = [
        &oidc.claims.language,
        &oidc.claims.quality,
        &oidc.claims.categories,
        &oidc.claims.anime_audio,
    ];
    for claim in claims {
        problems.word("oidc.claims", claim);
    }
    problems.unique("oidc.claims", claims.iter().map(|claim| claim.as_str()));

    problems.permutation(
        "oidc.precedence.language",
        &oidc.precedence.language,
        Language::CODES,
    );
    problems.permutation(
        "oidc.precedence.quality",
        &oidc.precedence.quality,
        Quality::CODES,
    );
    problems.permutation(
        "oidc.precedence.anime-audio",
        &oidc.precedence.anime_audio,
        AnimeAudio::CODES,
    );

    let quick_connect = &settings.quick_connect;
    problems.bounded(
        "quick-connect.code-lifetime-seconds",
        quick_connect.code_lifetime_seconds,
        MAX_CODE_LIFETIME_SECONDS,
    );
    problems.bounded(
        "quick-connect.attempts-per-minute",
        quick_connect.attempts_per_minute,
        MAX_ATTEMPTS_PER_MINUTE,
    );
}

fn check_metadata(problems: &mut Problems, settings: &Settings) {
    let tmdb = &settings.tmdb;
    problems.outbound_url("tmdb.api-url", &tmdb.api_url);
    problems.outbound_url("tmdb.image-url", &tmdb.image_url);
    problems.bounded(
        "tmdb.requests-per-second",
        tmdb.requests_per_second,
        MAX_TMDB_REQUESTS_PER_SECOND,
    );

    let anime = &settings.anime;
    problems.outbound_url("anime.mapping-url", &anime.mapping_url);
    problems.bounded(
        "anime.mapping-refresh-hours",
        anime.mapping_refresh_hours,
        MAX_REFRESH_HOURS,
    );
    problems.require(anime.genre > 0, "anime.genre", "must be a TMDB genre ID");
    problems.require(
        !anime.original_languages.is_empty() || !anime.keywords.is_empty(),
        "anime",
        "the rule needs original languages or keywords",
    );
    problems.require(
        anime.original_languages.iter().all(|language| {
            language.len() == 2 && language.chars().all(|letter| letter.is_ascii_lowercase())
        }),
        "anime.original-languages",
        "must contain ISO 639-1 codes",
    );
    problems.require(
        anime.keywords.iter().all(|keyword| *keyword > 0),
        "anime.keywords",
        "must contain TMDB keyword IDs",
    );

    let seadex = &settings.seadex;
    problems.outbound_url("seadex.api-url", &seadex.api_url);
    problems.bounded(
        "seadex.refresh-hours",
        seadex.refresh_hours,
        MAX_REFRESH_HOURS,
    );
    problems.bounded("seadex.best-score", seadex.best_score, MAX_PICK_SCORE);
    problems.bounded(
        "seadex.alternative-score",
        seadex.alternative_score,
        MAX_PICK_SCORE,
    );
    problems.require(
        seadex.alternative_score <= seadex.best_score,
        "seadex.alternative-score",
        "must not be more than seadex.best-score",
    );

    let library = &settings.library;
    problems.bounded("library.item-cap", library.item_cap, MAX_LIBRARY_ITEMS);
    problems.bounded(
        "library.refresh-hours",
        library.refresh_hours,
        MAX_REFRESH_HOURS,
    );
    for (key, paths) in [
        ("library.movies", &library.movies),
        ("library.shows", &library.shows),
        ("library.anime", &library.anime),
    ] {
        problems.require(!paths.is_empty(), key, "must not be empty");
        for path in paths {
            problems.tmdb_path(key, path);
        }
        problems.unique(key, paths.iter().map(String::as_str));
    }

    let segments = &settings.segments;
    problems.outbound_url("segments.theintrodb-url", &segments.theintrodb_url);
    problems.bounded(
        "segments.duration-tolerance-ms",
        segments.duration_tolerance_ms,
        MAX_SEGMENT_TOLERANCE_MS,
    );
    problems.bounded(
        "segments.requests-per-ten-seconds",
        segments.requests_per_ten_seconds,
        MAX_THEINTRODB_REQUESTS_PER_TEN_SECONDS,
    );
    problems.bounded(
        "segments.authenticated-requests-per-ten-seconds",
        segments.authenticated_requests_per_ten_seconds,
        MAX_THEINTRODB_AUTHENTICATED_REQUESTS_PER_TEN_SECONDS,
    );
}

fn check_torbox(problems: &mut Problems, settings: &Settings) {
    let torbox = &settings.torbox;
    let domain = torbox.domain.as_str();
    problems.host_name("torbox.domain", domain);
    problems.require(
        domain == TORBOX_DOMAIN
            || (domain != LOOPBACK_DOMAIN && is_in_domain(domain, LOOPBACK_DOMAIN)),
        "torbox.domain",
        format!("must be {TORBOX_DOMAIN} or a subdomain of {LOOPBACK_DOMAIN}"),
    );
    problems.require(
        !torbox.credential_hosts.is_empty(),
        "torbox.credential-hosts",
        "must not be empty",
    );
    for host in &torbox.credential_hosts {
        problems.host_name("torbox.credential-hosts", host);
        problems.require(
            is_in_domain(host, domain),
            "torbox.credential-hosts",
            format!("{host:?} must be {domain} or a subdomain of it"),
        );
    }
    problems.unique(
        "torbox.credential-hosts",
        torbox.credential_hosts.iter().map(String::as_str),
    );
    let credential_host = |host: &str| torbox.credential_hosts.iter().any(|known| known == host);
    for (key, value) in [
        ("torbox.api-url", &torbox.api_url),
        ("torbox.search-url", &torbox.search_url),
    ] {
        if let Some(url) = problems.outbound_url(key, value) {
            let host = url.host_str().unwrap_or_default();
            problems.require(
                credential_host(host),
                key,
                format!("the host {host:?} must be in torbox.credential-hosts"),
            );
        }
    }
    let host_of = |value: &str| {
        Url::parse(value)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
    };
    if let (Some(api), Some(search)) = (host_of(&torbox.api_url), host_of(&torbox.search_url)) {
        problems.require(
            api != search,
            "torbox.search-url",
            "must have a host other than the host of torbox.api-url",
        );
    }
    problems.bounded(
        "torbox.requests-per-window",
        torbox.requests_per_window,
        MAX_TORBOX_REQUESTS_PER_WINDOW,
    );
    problems.require(
        TORBOX_RATE_WINDOW_SECONDS.contains(&torbox.rate_window_seconds),
        "torbox.rate-window-seconds",
        format!(
            "must be from {} to {}",
            TORBOX_RATE_WINDOW_SECONDS.start(),
            TORBOX_RATE_WINDOW_SECONDS.end()
        ),
    );
    problems.bounded(
        "torbox.uncached-creates-per-hour",
        torbox.uncached_creates_per_hour,
        MAX_TORBOX_CREATES_PER_HOUR,
    );
    problems.bounded(
        "torbox.uncached-wait-seconds",
        torbox.uncached_wait_seconds,
        MAX_WAIT_SECONDS,
    );
    problems.bounded(
        "torbox.idle-removal-minutes",
        torbox.idle_removal_minutes,
        MAX_IDLE_MINUTES,
    );
    problems.bounded(
        "torbox.cache-check-batch",
        torbox.cache_check_batch,
        MAX_BATCH,
    );

    let usenet = &settings.usenet;
    problems.host_name("usenet.nntp-host", &usenet.nntp_host);
    problems.require(
        credential_host(&usenet.nntp_host),
        "usenet.nntp-host",
        "must be in torbox.credential-hosts",
    );
    problems.bounded("usenet.nntp-port", usenet.nntp_port, u16::MAX.into());
    problems.bounded(
        "usenet.connections",
        usenet.connections,
        MAX_NNTP_CONNECTIONS,
    );
}

fn check_sources(problems: &mut Problems, settings: &Settings) {
    let sources = &settings.sources;
    problems.bounded(
        "sources.source-timeout-ms",
        sources.source_timeout_ms,
        MAX_TIMEOUT_MS,
    );
    problems.bounded("sources.deadline-ms", sources.deadline_ms, MAX_TIMEOUT_MS);
    problems.require(
        sources.deadline_ms >= sources.source_timeout_ms,
        "sources.deadline-ms",
        "must not be less than sources.source-timeout-ms",
    );
    let credential_hosts = &settings.torbox.credential_hosts;
    for (key, indexers) in [
        ("sources.torznab", &sources.torznab),
        ("sources.newznab", &sources.newznab),
    ] {
        for indexer in indexers {
            check_indexer(problems, key, indexer, credential_hosts);
        }
    }
    for addon in &sources.stremio {
        check_addon(problems, addon, &settings.torbox.domain);
    }
    let names = sources
        .torznab
        .iter()
        .chain(&sources.newznab)
        .map(|indexer| indexer.name.as_str())
        .chain(sources.stremio.iter().map(|addon| addon.name.as_str()));
    problems.unique("sources", names);
}

fn check_indexer(
    problems: &mut Problems,
    key: &str,
    indexer: &Indexer,
    credential_hosts: &[String],
) {
    problems.name(key, &indexer.name);
    for (name, value, maximum) in [
        (
            "concurrent-requests",
            indexer.concurrent_requests,
            MAX_INDEXER_CONCURRENT_REQUESTS,
        ),
        (
            "requests-per-day",
            indexer.requests_per_day,
            MAX_INDEXER_REQUESTS_PER_DAY,
        ),
        (
            "grabs-per-day",
            indexer.grabs_per_day,
            MAX_INDEXER_REQUESTS_PER_DAY,
        ),
    ] {
        if let Some(value) = value {
            problems.bounded(&format!("{key}.{name}"), value, maximum);
        }
    }
    if let Some(url) = problems.outbound_url(key, &indexer.url) {
        let host = url.host_str().unwrap_or_default();
        problems.require(
            !credential_hosts.iter().any(|known| known == host),
            key,
            format!("{host:?} is a TorBox host. Use sources.include-torbox-search"),
        );
    }
}

fn check_addon(problems: &mut Problems, addon: &Addon, domain: &str) {
    let key = "sources.stremio";
    problems.name(key, &addon.name);
    let Some(url) = problems.outbound_url(key, &addon.url) else {
        return;
    };
    let host = url.host_str().unwrap_or_default();
    problems.require(
        !is_torbox_host(host, domain),
        key,
        format!("{host:?} is a TorBox host and cannot be an anonymous addon"),
    );
    let plain_segment = |segment: &str| {
        segment.len() <= MAX_ADDON_PATH_SEGMENT
            && segment.chars().all(|letter| {
                letter.is_ascii_lowercase() || letter.is_ascii_digit() || "._-".contains(letter)
            })
    };
    let anonymous = url
        .path_segments()
        .is_some_and(|mut segments| segments.all(plain_segment));
    problems.require(
        anonymous,
        key,
        format!(
            "{:?} must be the anonymous addon URL without a configuration",
            addon.url
        ),
    );
}

fn check_trash(problems: &mut Problems, settings: &Settings, guides: Option<&Path>) {
    let trash = &settings.trash;
    problems.one_of(
        "trash.preferred-protocol",
        &trash.preferred_protocol,
        Protocol::CODES,
    );
    for (key, value) in [
        ("trash.cached-score", trash.cached_score),
        ("trash.direct-score", trash.direct_score),
    ] {
        problems.require(
            u64::from(value) <= MAX_AVAILABILITY_SCORE,
            key,
            format!("must be from 0 to {MAX_AVAILABILITY_SCORE}"),
        );
    }
    for (key, set, flavors, anime) in [
        (
            "trash.profiles.movie",
            &trash.profiles.movie,
            &[MOVIE_GUIDE][..],
            false,
        ),
        (
            "trash.profiles.series",
            &trash.profiles.series,
            &[SERIES_GUIDE][..],
            false,
        ),
        (
            "trash.profiles.anime",
            &trash.profiles.anime,
            &[MOVIE_GUIDE, SERIES_GUIDE][..],
            true,
        ),
    ] {
        check_profile_set(problems, key, set);
        if let Some(guides) = guides {
            check_profile_files(problems, key, set, guides, flavors, anime);
        }
    }
    if guides.is_none() {
        problems.add(
            "trash.profiles",
            "CRABBY_TRASH_GUIDES must give the TRaSH Guides data",
        );
    }
}

struct ProfileKind {
    anime: bool,
    german: bool,
}

fn profile_kind(path: &Path) -> Option<ProfileKind> {
    let text = std::fs::read_to_string(path).ok()?;
    let profile: serde_json::Value = serde_json::from_str(&text).ok()?;
    let score_set = profile
        .get(SCORE_SET_FIELD)
        .and_then(serde_json::Value::as_str);
    Some(ProfileKind {
        anime: score_set.is_some_and(|set| set.contains(ANIME_SCORE_SET_PART)),
        german: score_set.is_some_and(|set| set.starts_with(GERMAN_SCORE_SET_PREFIX)),
    })
}

fn check_profile_files(
    problems: &mut Problems,
    key: &str,
    set: &ProfileSet,
    guides: &Path,
    flavors: &[&str],
    anime: bool,
) {
    for (profile, german) in [
        (&set.en_1080p, false),
        (&set.en_2160p, false),
        (&set.de_1080p, true),
        (&set.de_2160p, true),
    ] {
        for flavor in flavors {
            let path = guides
                .join(flavor)
                .join(PROFILE_DIRECTORY)
                .join(format!("{profile}.json"));
            let Some(kind) = profile_kind(&path) else {
                problems.add(
                    key,
                    format!("{profile:?} is not a {flavor} profile of the TRaSH Guides"),
                );
                continue;
            };
            if kind.anime != anime {
                let rule = if anime { "must" } else { "must not" };
                problems.add(key, format!("{profile:?} {rule} be an anime profile"));
            }
            if kind.german != german {
                let rule = if german { "must" } else { "must not" };
                problems.add(key, format!("{profile:?} {rule} be a German profile"));
            }
        }
    }
}

fn check_profile_set(problems: &mut Problems, key: &str, set: &ProfileSet) {
    for profile in [&set.en_1080p, &set.en_2160p, &set.de_1080p, &set.de_2160p] {
        problems.name(key, profile);
    }
}

fn check_media(problems: &mut Problems, settings: &Settings) {
    let media = &settings.media;
    problems.one_of("media.encoder", &media.encoder, Encoder::CODES);
    problems.bounded("media.probe-bytes", media.probe_bytes, MAX_PROBE_BYTES);
    problems.bounded(
        "media.probe-duration-ms",
        media.probe_duration_ms,
        MAX_PROBE_DURATION_MS,
    );
    problems.bounded(
        "media.read-ahead-bytes",
        media.read_ahead_bytes,
        MAX_READ_AHEAD_BYTES,
    );
    problems.bounded(
        "media.upstream-range-bytes",
        media.upstream_range_bytes,
        MAX_READ_AHEAD_BYTES,
    );
    problems.require(
        media.upstream_range_bytes <= media.read_ahead_bytes,
        "media.upstream-range-bytes",
        "must not be greater than media.read-ahead-bytes",
    );
    problems.bounded(
        "media.cdn-connections",
        media.cdn_connections,
        MAX_CDN_CONNECTIONS,
    );
    problems.require(
        media
            .upstream_range_bytes
            .saturating_mul(u64::from(media.cdn_connections))
            <= media.read_ahead_bytes,
        "media.cdn-connections",
        "times media.upstream-range-bytes must not be greater than media.read-ahead-bytes",
    );
    problems.bounded(
        "media.segment-seconds",
        media.segment_seconds,
        MAX_SEGMENT_SECONDS,
    );
    problems.bounded(
        "media.segments-ahead",
        media.segments_ahead,
        MAX_SEGMENTS_AHEAD,
    );
    problems.bounded("media.transcodes", media.transcodes, MAX_TRANSCODES);
    problems.bounded(
        "media.subtitle-render-ahead-seconds",
        media.subtitle_render_ahead_seconds,
        MAX_RENDER_AHEAD_SECONDS,
    );
}

fn check_subtitles(problems: &mut Problems, settings: &Settings) {
    let domain = settings.torbox.domain.as_str();
    let subtitles = &settings.subtitles;
    problems.bounded(
        "subtitles.search-deadline-ms",
        subtitles.search_deadline_ms,
        MAX_SEARCH_DEADLINE_MS,
    );
    for (key, value) in [
        (
            "subtitles.minimum-score-episode",
            subtitles.minimum_score_episode,
        ),
        (
            "subtitles.minimum-score-movie",
            subtitles.minimum_score_movie,
        ),
    ] {
        problems.require(
            u64::from(value) <= MAX_PERCENT,
            key,
            format!("must be from 0 to {MAX_PERCENT}"),
        );
    }
    for (name, source) in [
        ("opensubtitles", &subtitles.opensubtitles),
        ("subdl", &subtitles.subdl),
        ("subsource", &subtitles.subsource),
        ("gestdown", &subtitles.gestdown),
    ] {
        let key = format!("subtitles.{name}");
        check_subtitle_source(problems, &key, source, domain);
        problems.require(
            source.storage_url.is_none(),
            &format!("{key}.storage-url"),
            "is only for tsukihime",
        );
    }
    check_subtitle_source(
        problems,
        "subtitles.tsukihime",
        &subtitles.tsukihime,
        domain,
    );
    match &subtitles.tsukihime.storage_url {
        Some(storage) => {
            check_subtitle_host(problems, "subtitles.tsukihime.storage-url", storage, domain);
        }
        None => problems.add("subtitles.tsukihime.storage-url", "is missing"),
    }
}

fn check_subtitle_host(problems: &mut Problems, key: &str, value: &str, domain: &str) {
    if let Some(url) = problems.outbound_url(key, value) {
        let host = url.host_str().unwrap_or_default();
        problems.require(
            !is_torbox_host(host, domain),
            key,
            format!("{host:?} is a TorBox host"),
        );
    }
}

fn check_subtitle_source(
    problems: &mut Problems,
    key: &str,
    source: &SubtitleSource,
    domain: &str,
) {
    check_subtitle_host(problems, &format!("{key}.url"), &source.url, domain);
    problems.bounded(
        &format!("{key}.concurrent-requests"),
        source.concurrent_requests,
        MAX_SUBTITLE_CONCURRENT_REQUESTS,
    );
    for (name, value, maximum) in [
        (
            "requests-per-second",
            source.requests_per_second,
            MAX_SUBTITLE_REQUESTS_PER_SECOND,
        ),
        (
            "requests-per-minute",
            source.requests_per_minute,
            MAX_SUBTITLE_REQUESTS_PER_MINUTE,
        ),
        (
            "requests-per-hour",
            source.requests_per_hour,
            MAX_SUBTITLE_REQUESTS_PER_HOUR,
        ),
        (
            "requests-per-day",
            source.requests_per_day,
            MAX_SUBTITLE_REQUESTS_PER_DAY,
        ),
        (
            "downloads-per-day",
            source.downloads_per_day,
            MAX_SUBTITLE_REQUESTS_PER_DAY,
        ),
    ] {
        if let Some(value) = value {
            problems.bounded(&format!("{key}.{name}"), value, maximum);
        }
    }
    problems.require(
        source.requests_per_second.is_some() || source.requests_per_minute.is_some(),
        key,
        "needs requests-per-second or requests-per-minute",
    );
}
