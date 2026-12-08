use serde::Deserialize;

use crate::values::SigningAlgorithm;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Settings {
    pub listen: String,
    pub public_url: String,
    pub server_name: String,
    pub max_connections: u32,
    pub render_node: String,
    pub http_emulation: String,
    pub user_agents: UserAgents,
    pub oidc: Oidc,
    pub quick_connect: QuickConnect,
    pub tmdb: Tmdb,
    pub anime: Anime,
    pub seadex: Seadex,
    pub library: Library,
    pub torbox: Torbox,
    pub usenet: Usenet,
    pub sources: Sources,
    pub trash: Trash,
    pub tls: Tls,
    pub segments: Segments,
    pub media: Media,
    pub cache: Cache,
    pub timeouts: Timeouts,
    pub subtitles: Subtitles,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct UserAgents {
    pub media_server: String,
    pub indexer_manager: String,
    pub subtitle_manager: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Oidc {
    pub issuer: String,
    pub client_id: String,
    pub scopes: Vec<String>,
    #[serde(default = "signing_algorithms")]
    pub signing_algorithms: Vec<String>,
    pub refresh_interval_seconds: u64,
    pub login_timeout_seconds: u64,
    pub claims: Claims,
    pub precedence: Precedence,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Claims {
    pub language: String,
    pub quality: String,
    pub categories: String,
    pub anime_audio: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Precedence {
    pub language: Vec<String>,
    pub quality: Vec<String>,
    pub anime_audio: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct QuickConnect {
    pub code_lifetime_seconds: u64,
    pub attempts_per_minute: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Tmdb {
    pub api_url: String,
    pub image_url: String,
    pub requests_per_second: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Anime {
    pub mapping_url: String,
    pub mapping_refresh_hours: u64,
    pub genre: u32,
    pub original_languages: Vec<String>,
    pub keywords: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Seadex {
    pub api_url: String,
    pub refresh_hours: u64,
    pub best_score: u32,
    pub alternative_score: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Library {
    pub item_cap: u32,
    pub refresh_hours: u64,
    pub movies: Vec<String>,
    pub shows: Vec<String>,
    pub anime: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Torbox {
    pub domain: String,
    pub api_url: String,
    pub search_url: String,
    pub credential_hosts: Vec<String>,
    pub requests_per_window: u32,
    pub rate_window_seconds: u64,
    pub uncached_creates_per_hour: u32,
    pub uncached_wait_seconds: u64,
    pub idle_removal_minutes: u64,
    pub cache_check_batch: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Usenet {
    pub nntp_host: String,
    pub nntp_port: u16,
    pub connections: u32,
    pub direct_streaming: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Sources {
    pub deadline_ms: u64,
    pub source_timeout_ms: u64,
    pub include_torbox_search: bool,
    #[serde(default)]
    pub torznab: Vec<Indexer>,
    #[serde(default)]
    pub newznab: Vec<Indexer>,
    #[serde(default)]
    pub stremio: Vec<Addon>,
}

fn enabled() -> bool {
    true
}

fn signing_algorithms() -> Vec<String> {
    vec![SigningAlgorithm::Es256.code().to_owned()]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Indexer {
    pub name: String,
    pub url: String,
    pub api_key: bool,
    #[serde(default)]
    pub spoof: bool,
    #[serde(default = "enabled")]
    pub happy_eyeballs: bool,
    #[serde(default)]
    pub concurrent_requests: Option<u32>,
    #[serde(default)]
    pub requests_per_day: Option<u32>,
    #[serde(default)]
    pub grabs_per_day: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Addon {
    pub name: String,
    pub url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Trash {
    pub preferred_protocol: String,
    pub cached_score: u32,
    pub direct_score: u32,
    pub profiles: Profiles,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Profiles {
    pub movie: ProfileSet,
    pub series: ProfileSet,
    pub anime: ProfileSet,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileSet {
    #[serde(rename = "en-1080p")]
    pub en_1080p: String,
    #[serde(rename = "en-2160p")]
    pub en_2160p: String,
    #[serde(rename = "de-1080p")]
    pub de_1080p: String,
    #[serde(rename = "de-2160p")]
    pub de_2160p: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Tls {
    pub extra_roots: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Segments {
    pub theintrodb_url: String,
    pub duration_tolerance_ms: u64,
    pub requests_per_ten_seconds: u32,
    pub authenticated_requests_per_ten_seconds: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Media {
    pub encoder: String,
    pub probe_bytes: u64,
    pub probe_duration_ms: u64,
    pub read_ahead_bytes: u64,
    pub upstream_range_bytes: u64,
    pub cdn_connections: u32,
    pub segment_seconds: u32,
    pub segments_ahead: u32,
    pub transcodes: u32,
    pub subtitle_render_ahead_seconds: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Cache {
    pub metadata_entries: u32,
    pub ranking_items: u32,
    pub link_entries: u32,
    pub image_entries: u32,
    pub image_disk_megabytes: u32,
    pub media_disk_megabytes: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Timeouts {
    pub connect_ms: u64,
    pub request_ms: u64,
    pub playback_info_ms: u64,
    pub header_ms: u64,
    pub body_ms: u64,
    pub write_stall_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Subtitles {
    pub search_deadline_ms: u64,
    pub minimum_score_episode: u32,
    pub minimum_score_movie: u32,
    pub opensubtitles: SubtitleSource,
    pub subdl: SubtitleSource,
    pub subsource: SubtitleSource,
    pub gestdown: SubtitleSource,
    pub tsukihime: SubtitleSource,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct SubtitleSource {
    pub enabled: bool,
    pub url: String,
    #[serde(default)]
    pub storage_url: Option<String>,
    pub concurrent_requests: u32,
    #[serde(default)]
    pub requests_per_second: Option<u32>,
    #[serde(default)]
    pub requests_per_minute: Option<u32>,
    #[serde(default)]
    pub requests_per_hour: Option<u32>,
    #[serde(default)]
    pub requests_per_day: Option<u32>,
    #[serde(default)]
    pub downloads_per_day: Option<u32>,
}
