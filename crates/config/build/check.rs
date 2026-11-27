use std::collections::BTreeSet;
use std::fmt::Display;
use std::net::SocketAddr;

use url::{Host, Url};

use crate::schema::{Addon, Indexer, ProfileSet, Settings};
use crate::values::{AnimeAudio, Encoder, Language, Protocol, Quality};

const MAX_CODE_LIFETIME_SECONDS: u64 = 600;
const MAX_NNTP_CONNECTIONS: u32 = 100;
const MAX_ADDON_PATH_SEGMENT: usize = 48;
const RENDER_NODE_DIRECTORY: &str = "/dev/dri/";
const CHROME_PREFIX: &str = "Chrome";

#[derive(Default)]
struct Problems(Vec<String>);

impl Problems {
    fn add(&mut self, key: &str, message: impl Display) {
        self.0.push(format!("{key}: {message}"));
    }

    fn require(&mut self, condition: bool, key: &str, message: impl Display) {
        if !condition {
            self.add(key, message);
        }
    }

    fn positive(&mut self, key: &str, value: u64) {
        self.require(value > 0, key, "must be greater than zero");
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

    fn host_name(&mut self, key: &str, value: &str) {
        let valid = !value.contains([':', '/']) && Host::parse(value).is_ok();
        self.require(valid, key, format!("{value:?} is not a host name"));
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

    fn unique_names<'a>(&mut self, key: &str, names: impl Iterator<Item = &'a str>) {
        let mut seen = BTreeSet::new();
        for name in names {
            self.require(
                seen.insert(name),
                key,
                format!("the name {name:?} is used twice"),
            );
        }
    }

    fn tmdb_path(&mut self, key: &str, value: &str) {
        let allowed = |letter: char| letter.is_ascii_alphanumeric() || "/_?=&.,|-".contains(letter);
        let valid = !value.is_empty()
            && !value.starts_with('/')
            && !value.contains("//")
            && value.chars().all(allowed);
        self.require(valid, key, format!("{value:?} is not a relative TMDB path"));
    }
}

pub fn check(settings: &Settings) -> Vec<String> {
    let mut problems = Problems::default();
    check_server(&mut problems, settings);
    check_oidc(&mut problems, settings);
    check_metadata(&mut problems, settings);
    check_torbox(&mut problems, settings);
    check_sources(&mut problems, settings);
    check_trash(&mut problems, settings);
    check_media(&mut problems, settings);
    problems.0
}

fn check_server(problems: &mut Problems, settings: &Settings) {
    problems.require(
        settings.listen.parse::<SocketAddr>().is_ok(),
        "listen",
        format!("{:?} is not an address with a port", settings.listen),
    );
    if let Some(url) = problems.base_url("public-url", &settings.public_url) {
        problems.require(url.path() == "/", "public-url", "must not have a path");
    }
    problems.require(
        !settings.server_name.trim().is_empty(),
        "server-name",
        "must not be empty",
    );
    problems.require(
        settings.render_node.starts_with(RENDER_NODE_DIRECTORY)
            && settings.render_node.len() > RENDER_NODE_DIRECTORY.len(),
        "render-node",
        format!("must be a device in {RENDER_NODE_DIRECTORY}"),
    );
    let version = settings.http_emulation.strip_prefix(CHROME_PREFIX);
    problems.require(
        version.is_some_and(|number| {
            !number.is_empty() && number.chars().all(|digit| digit.is_ascii_digit())
        }),
        "http-emulation",
        "must be a Chrome profile, for example Chrome149",
    );
    let timeouts = &settings.timeouts;
    problems.positive("timeouts.connect-ms", timeouts.connect_ms);
    problems.positive("timeouts.request-ms", timeouts.request_ms);
    problems.positive("timeouts.playback-info-ms", timeouts.playback_info_ms);
    let cache = &settings.cache;
    problems.positive("cache.metadata-entries", cache.metadata_entries.into());
    problems.positive("cache.ranking-items", cache.ranking_items.into());
    problems.positive("cache.link-entries", cache.link_entries.into());
    problems.positive("cache.image-entries", cache.image_entries.into());
}

fn check_oidc(problems: &mut Problems, settings: &Settings) {
    let oidc = &settings.oidc;
    if let Some(url) = problems.base_url("oidc.issuer", &oidc.issuer) {
        problems.require(url.scheme() == "https", "oidc.issuer", "must use https");
    }
    problems.require(
        !oidc.client_id.is_empty(),
        "oidc.client-id",
        "must not be empty",
    );
    problems.require(
        oidc.scopes.iter().any(|scope| scope == "openid"),
        "oidc.scopes",
        "must contain openid",
    );
    problems.positive(
        "oidc.refresh-interval-seconds",
        oidc.refresh_interval_seconds,
    );
    problems.positive("oidc.login-timeout-seconds", oidc.login_timeout_seconds);

    let claims = [
        &oidc.claims.language,
        &oidc.claims.quality,
        &oidc.claims.categories,
        &oidc.claims.anime_audio,
    ];
    problems.require(
        claims.iter().all(|claim| !claim.is_empty()),
        "oidc.claims",
        "a claim name must not be empty",
    );
    problems.unique_names("oidc.claims", claims.iter().map(|claim| claim.as_str()));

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
    problems.require(
        (1..=MAX_CODE_LIFETIME_SECONDS).contains(&quick_connect.code_lifetime_seconds),
        "quick-connect.code-lifetime-seconds",
        format!("must be from 1 to {MAX_CODE_LIFETIME_SECONDS}"),
    );
    problems.positive(
        "quick-connect.attempts-per-minute",
        quick_connect.attempts_per_minute.into(),
    );
}

fn check_metadata(problems: &mut Problems, settings: &Settings) {
    let tmdb = &settings.tmdb;
    problems.base_url("tmdb.api-url", &tmdb.api_url);
    problems.base_url("tmdb.image-url", &tmdb.image_url);
    problems.positive("tmdb.requests-per-second", tmdb.requests_per_second.into());

    let anime = &settings.anime;
    problems.base_url("anime.mapping-url", &anime.mapping_url);
    problems.positive("anime.mapping-refresh-hours", anime.mapping_refresh_hours);
    problems.require(
        anime.original_languages.iter().all(|language| {
            language.len() == 2 && language.chars().all(|letter| letter.is_ascii_lowercase())
        }),
        "anime.original-languages",
        "must contain ISO 639-1 codes",
    );

    let library = &settings.library;
    problems.positive("library.item-cap", library.item_cap.into());
    problems.positive("library.refresh-hours", library.refresh_hours);
    for (key, paths) in [
        ("library.movies", &library.movies),
        ("library.shows", &library.shows),
        ("library.anime", &library.anime),
    ] {
        problems.require(!paths.is_empty(), key, "must not be empty");
        for path in paths {
            problems.tmdb_path(key, path);
        }
    }

    let segments = &settings.segments;
    problems.base_url("segments.skipme-url", &segments.skipme_url);
    problems.positive(
        "segments.requests-per-minute",
        segments.requests_per_minute.into(),
    );
    problems.positive("segments.batch-size", segments.batch_size.into());
}

fn check_torbox(problems: &mut Problems, settings: &Settings) {
    let torbox = &settings.torbox;
    for host in &torbox.credential_hosts {
        problems.host_name("torbox.credential-hosts", host);
    }
    let credential_host = |host: &str| torbox.credential_hosts.iter().any(|known| known == host);
    for (key, value) in [
        ("torbox.api-url", &torbox.api_url),
        ("torbox.search-url", &torbox.search_url),
    ] {
        if let Some(url) = problems.base_url(key, value) {
            problems.require(url.scheme() == "https", key, "must use https");
            let host = url.host_str().unwrap_or_default();
            problems.require(
                credential_host(host),
                key,
                format!("the host {host:?} must be in torbox.credential-hosts"),
            );
        }
    }
    problems.positive(
        "torbox.requests-per-minute",
        torbox.requests_per_minute.into(),
    );
    problems.positive(
        "torbox.uncached-creates-per-hour",
        torbox.uncached_creates_per_hour.into(),
    );
    problems.positive("torbox.uncached-wait-seconds", torbox.uncached_wait_seconds);
    problems.positive("torbox.idle-removal-minutes", torbox.idle_removal_minutes);
    problems.positive("torbox.cache-check-batch", torbox.cache_check_batch.into());

    let usenet = &settings.usenet;
    problems.host_name("usenet.nntp-host", &usenet.nntp_host);
    problems.require(
        credential_host(&usenet.nntp_host),
        "usenet.nntp-host",
        "must be in torbox.credential-hosts",
    );
    problems.positive("usenet.nntp-port", usenet.nntp_port.into());
    problems.require(
        (1..=MAX_NNTP_CONNECTIONS).contains(&usenet.connections),
        "usenet.connections",
        format!("must be from 1 to {MAX_NNTP_CONNECTIONS}"),
    );
}

fn check_sources(problems: &mut Problems, settings: &Settings) {
    let sources = &settings.sources;
    problems.positive("sources.source-timeout-ms", sources.source_timeout_ms);
    problems.require(
        sources.deadline_ms >= sources.source_timeout_ms,
        "sources.deadline-ms",
        "must not be less than sources.source-timeout-ms",
    );
    for (key, indexers) in [
        ("sources.torznab", &sources.torznab),
        ("sources.newznab", &sources.newznab),
    ] {
        for indexer in indexers {
            check_indexer(problems, key, indexer);
        }
    }
    for addon in &sources.stremio {
        check_addon(problems, addon);
    }
    let names = sources
        .torznab
        .iter()
        .chain(&sources.newznab)
        .map(|indexer| indexer.name.as_str())
        .chain(sources.stremio.iter().map(|addon| addon.name.as_str()));
    problems.unique_names("sources", names);
}

fn check_indexer(problems: &mut Problems, key: &str, indexer: &Indexer) {
    problems.name(key, &indexer.name);
    problems.base_url(key, &indexer.url);
}

fn check_addon(problems: &mut Problems, addon: &Addon) {
    let key = "sources.stremio";
    problems.name(key, &addon.name);
    if let Some(url) = problems.base_url(key, &addon.url) {
        let anonymous = !url.path().contains('=')
            && url.path_segments().is_some_and(|mut segments| {
                segments.all(|segment| segment.len() <= MAX_ADDON_PATH_SEGMENT)
            });
        problems.require(
            anonymous,
            key,
            format!(
                "{:?} must be the anonymous addon URL without a configuration",
                addon.url
            ),
        );
    }
}

fn check_trash(problems: &mut Problems, settings: &Settings) {
    let trash = &settings.trash;
    problems.one_of(
        "trash.preferred-protocol",
        &trash.preferred_protocol,
        Protocol::CODES,
    );
    for (key, set) in [
        ("trash.profiles.movie", &trash.profiles.movie),
        ("trash.profiles.series", &trash.profiles.series),
        ("trash.profiles.anime", &trash.profiles.anime),
    ] {
        check_profile_set(problems, key, set);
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
    problems.positive("media.probe-bytes", media.probe_bytes);
    problems.positive("media.probe-duration-ms", media.probe_duration_ms);
    problems.positive("media.read-ahead-bytes", media.read_ahead_bytes);
    problems.positive("media.upstream-range-bytes", media.upstream_range_bytes);
    problems.require(
        media.upstream_range_bytes <= media.read_ahead_bytes,
        "media.upstream-range-bytes",
        "must not be greater than media.read-ahead-bytes",
    );
    problems.positive("media.segment-seconds", media.segment_seconds.into());
    problems.positive("media.segments-ahead", media.segments_ahead.into());
    problems.positive("media.transcodes", media.transcodes.into());
    problems.positive(
        "media.subtitle-render-ahead-seconds",
        media.subtitle_render_ahead_seconds.into(),
    );
}
