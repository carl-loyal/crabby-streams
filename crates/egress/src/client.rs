use std::fmt;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::Duration;

use bytes::Bytes;
use crabby_config::credentials::{IndexerKey, Secret};
use crabby_config::{Indexer, oidc, segments, timeouts, tls, tmdb, torbox, user_agents};
use futures_core::Stream;
use serde::Serialize;
use serde::de::DeserializeOwned;
use url::{Host, Url, form_urlencoded};
use wreq::header::{
    ACCEPT, ACCEPT_ENCODING, ACCEPT_LANGUAGE, AUTHORIZATION, CONNECTION, CONTENT_ENCODING,
    CONTENT_RANGE, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, IF_MODIFIED_SINCE,
    IF_NONE_MATCH, OrigHeaderMap, RANGE, USER_AGENT,
};
use wreq::http2::{Http2Options, PseudoId, PseudoOrder, SettingId, SettingsOrder};
use wreq::redirect::{Action, Attempt, Policy};
use wreq::tls::trust::CertStore;
use wreq::tls::{AlpnProtocol, ExtensionType, KeyShare, TlsOptions, TlsVersion};
use wreq::{Method, StatusCode};

include!(concat!(env!("OUT_DIR"), "/profile.rs"));

const ANONYMOUS_REDIRECTS: usize = 5;
const LANE_IDLE_CONNECTIONS: usize = 1;
const LANE_POOLED_HOSTS: usize = 1;
const LONGEST_KEPT_REFUSAL_BYTES: u64 = 64 * 1024;
const REFUSAL_BODY_WAIT: Duration = Duration::from_secs(2);
const SCHEME_PORT: u16 = 0;
const HAPPY_EYEBALLS_FALLBACK: Duration = Duration::from_millis(300);
const PROGRAM_USER_AGENT: &str = concat!("crabby-streams/", env!("CARGO_PKG_VERSION"));
const INDEXER_KEY_PARAMETER: &str = "apikey";
const HTTPS: &str = "https";
const HTTPS_PORT: u16 = 443;
const ROOT_PATH: &str = "/";
const JSON: &str = "application/json";
const PYTHON_ITEM_SEPARATOR: &[u8] = b", ";
const PYTHON_KEY_SEPARATOR: &[u8] = b": ";
const PYTHON_PRINTABLE: std::ops::RangeInclusive<char> = ' '..='~';
const UTF8_BYTES: usize = 4;
const UTF16_UNITS: usize = 2;
const FORM: &str = "application/x-www-form-urlencoded";
const IDENTITY: &str = "identity";
const DOTNET_CIPHERS: &str = concat!(
    "TLS_AES_256_GCM_SHA384:TLS_CHACHA20_POLY1305_SHA256:TLS_AES_128_GCM_SHA256:",
    "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384:TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256:",
    "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384:TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256:",
    "TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA384:TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA256:",
    "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA384:TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA256",
);
const DOTNET_GROUPS: &str = "X25519MLKEM768:X25519:P-256:P-384:P-521";
const OPENSSL_KEY_SHARES: &[KeyShare] = &[KeyShare::X25519_MLKEM768, KeyShare::X25519];
const OPENSSL_SIGNATURES: &str = concat!(
    "ecdsa_secp256r1_sha256:ecdsa_secp384r1_sha384:ecdsa_secp521r1_sha512:ed25519:",
    "rsa_pss_rsae_sha256:rsa_pss_rsae_sha384:rsa_pss_rsae_sha512:",
    "rsa_pkcs1_sha256:rsa_pkcs1_sha384:rsa_pkcs1_sha512",
);
const OPENSSL_EXTENSION_ORDER: &[ExtensionType] = &[
    ExtensionType::RENEGOTIATE,
    ExtensionType::SERVER_NAME,
    ExtensionType::EC_POINT_FORMATS,
    ExtensionType::SUPPORTED_GROUPS,
    ExtensionType::SESSION_TICKET,
    ExtensionType::STATUS_REQUEST,
    ExtensionType::APPLICATION_LAYER_PROTOCOL_NEGOTIATION,
    ExtensionType::EXTENDED_MASTER_SECRET,
    ExtensionType::SIGNATURE_ALGORITHMS,
    ExtensionType::SUPPORTED_VERSIONS,
    ExtensionType::PSK_KEY_EXCHANGE_MODES,
    ExtensionType::KEY_SHARE,
    ExtensionType::PRE_SHARED_KEY,
];
const DOTNET_STREAM_WINDOW: u32 = 65_535;
const DOTNET_CONNECTION_WINDOW: u32 = 64 * 1024 * 1024;
const DOTNET_HEADER_ORDER: [&str; 9] = [
    "Host",
    "User-Agent",
    "Accept",
    "Accept-Language",
    "Authorization",
    "Range",
    "Accept-Encoding",
    "Content-Type",
    "Content-Length",
];
const PYTHON_CIPHERS: &str = concat!(
    "TLS_AES_256_GCM_SHA384:TLS_CHACHA20_POLY1305_SHA256:TLS_AES_128_GCM_SHA256:",
    "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384:TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384:",
    "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256:TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256:",
    "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256:TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256:",
    "TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA384:TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA384:",
    "TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA256:TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA256:",
    "TLS_DHE_RSA_WITH_AES_256_GCM_SHA384:TLS_DHE_RSA_WITH_AES_128_GCM_SHA256:",
    "TLS_DHE_RSA_WITH_AES_256_CBC_SHA256:TLS_DHE_RSA_WITH_AES_128_CBC_SHA256",
);
const PYTHON_GROUPS: &str = "X25519MLKEM768:X25519:P-256:P-384:P-521:ffdhe2048:ffdhe3072";
const PYTHON_SESSION_HEADER_ORDER: [&str; 8] = [
    "Host",
    "User-Agent",
    "Accept-Encoding",
    "Accept",
    "Connection",
    "Authorization",
    "Content-Length",
    "Content-Type",
];
const PYTHON_REPLACED_HEADER_ORDER: [&str; 8] = [
    "Host",
    "Accept-Encoding",
    "User-Agent",
    "Api-Key",
    "Content-Type",
    "Authorization",
    "Accept",
    "Content-Length",
];
const PYTHON_TOKEN_LAST_HEADER_ORDER: [&str; 8] = [
    "Host",
    "Accept-Encoding",
    "User-Agent",
    "Api-Key",
    "Content-Type",
    "Accept",
    "Authorization",
    "Content-Length",
];
const PYTHON_DECODERS: &str = "gzip, deflate";
const ANY_MEDIA_TYPE: &str = "*/*";
const KEEP_ALIVE: &str = "keep-alive";
const PRODUCT_SEPARATOR: char = '/';
const ALL_DECODERS: &str = "gzip, deflate, br";
const GZIP_AND_BROTLI: &str = "gzip, br";
const ALLOWED_HEADERS: [HeaderName; 6] = [
    ACCEPT,
    ACCEPT_LANGUAGE,
    CONTENT_TYPE,
    IF_MODIFIED_SINCE,
    IF_NONE_MATCH,
    RANGE,
];

#[derive(Debug)]
pub enum Error {
    InvalidUrl(String),
    InsecureScheme,
    Credentials,
    SharedAuthorization,
    ForbiddenHost(String),
    ForbiddenHeader(HeaderName),
    Encode(String),
    Build(String),
    Transport(wreq::Error),
    Status(StatusCode),
    RateLimited(Duration),
    TooLarge(u64),
    Range,
    Truncated,
    Closed,
    Busy,
}

impl From<wreq::Error> for Error {
    fn from(error: wreq::Error) -> Self {
        Self::Transport(error.without_uri())
    }
}

impl Error {
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Transport(error) if error.is_timeout())
    }

    pub fn is_connect(&self) -> bool {
        matches!(self, Self::Transport(error) if error.is_connect())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(reason) => write!(formatter, "the URL is not valid: {reason}"),
            Self::InsecureScheme => formatter.write_str("the URL does not use https"),
            Self::Credentials => formatter.write_str("the URL contains credentials"),
            Self::SharedAuthorization => formatter.write_str(
                "the key uses the Authorization header and cannot go with a session token",
            ),
            Self::ForbiddenHost(host) => {
                write!(formatter, "the request cannot go to the host {host}")
            }
            Self::ForbiddenHeader(name) => {
                write!(formatter, "the request cannot set the header {name}")
            }
            Self::Encode(reason) => write!(formatter, "cannot encode the request body: {reason}"),
            Self::Build(reason) => write!(formatter, "cannot make the HTTP client: {reason}"),
            Self::Transport(error) => write!(formatter, "the request failed: {error}"),
            Self::TooLarge(limit) => {
                write!(formatter, "the response is larger than {limit} bytes")
            }
            Self::Status(status) => write!(formatter, "the server answered with {status}"),
            Self::Range => formatter.write_str("the server did not send the requested range"),
            Self::Truncated => formatter.write_str("the response ended before the requested range"),
            Self::Closed => formatter.write_str("the connection lanes are closed"),
            Self::Busy => formatter.write_str("no connection lane or request start is free now"),
            Self::RateLimited(wait) => write!(
                formatter,
                "the server limits the requests for {} seconds",
                wait.as_secs()
            ),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleHeaders {
    Session,
    Replaced,
    ProductOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Persona {
    Browser,
    MediaServer,
    MetadataLibrary,
    IndexerManager,
    SubtitleManager(SubtitleHeaders),
    Program,
}

impl Persona {
    pub fn indexer(indexer: &Indexer) -> Self {
        if indexer.spoof {
            Self::IndexerManager
        } else {
            Self::Program
        }
    }

    pub fn user_agent(self) -> Option<&'static str> {
        match self {
            Self::Browser | Self::MetadataLibrary => None,
            Self::MediaServer => Some(user_agents::MEDIA_SERVER),
            Self::IndexerManager => Some(user_agents::INDEXER_MANAGER),
            Self::SubtitleManager(SubtitleHeaders::ProductOnly) => user_agents::SUBTITLE_MANAGER
                .split(PRODUCT_SEPARATOR)
                .next(),
            Self::SubtitleManager(_) => Some(user_agents::SUBTITLE_MANAGER),
            Self::Program => Some(PROGRAM_USER_AGENT),
        }
    }

    fn multiplexed(self) -> bool {
        self == Self::IndexerManager
    }
}

fn dotnet_tls(multiplexed: bool) -> TlsOptions {
    let mut options = TlsOptions::builder()
        .cipher_list(DOTNET_CIPHERS)
        .preserve_tls13_cipher_list(true)
        .curves_list(DOTNET_GROUPS)
        .key_shares(OPENSSL_KEY_SHARES)
        .sigalgs_list(OPENSSL_SIGNATURES)
        .min_tls_version(TlsVersion::TLS_1_2)
        .max_tls_version(TlsVersion::TLS_1_3)
        .grease_enabled(false)
        .permute_extensions(false)
        .enable_ech_grease(false)
        .renegotiation(true)
        .enable_ocsp_stapling(true)
        .extension_permutation(OPENSSL_EXTENSION_ORDER)
        .alpn_protocols([AlpnProtocol::HTTP2, AlpnProtocol::HTTP1])
        .build();
    if !multiplexed {
        options.alpn_protocols = None;
    }
    options
}

fn dotnet_http2() -> Http2Options {
    Http2Options::builder()
        .enable_push(false)
        .initial_window_size(DOTNET_STREAM_WINDOW)
        .initial_connection_window_size(DOTNET_CONNECTION_WINDOW)
        .max_frame_size(None)
        .settings_order(
            SettingsOrder::builder()
                .extend([SettingId::EnablePush, SettingId::InitialWindowSize])
                .build(),
        )
        .headers_pseudo_order(
            PseudoOrder::builder()
                .extend([
                    PseudoId::Method,
                    PseudoId::Scheme,
                    PseudoId::Authority,
                    PseudoId::Path,
                ])
                .build(),
        )
        .build()
}

fn dotnet(persona: Persona) -> wreq::ClientBuilder {
    let multiplexed = persona.multiplexed();
    let mut headers = HeaderMap::new();
    if let Some(agent) = persona.user_agent() {
        headers.insert(USER_AGENT, HeaderValue::from_static(agent));
    }
    let encodings = if multiplexed {
        GZIP_AND_BROTLI
    } else {
        ALL_DECODERS
    };
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static(encodings));
    let mut order = OrigHeaderMap::new();
    for name in DOTNET_HEADER_ORDER {
        order.insert(name);
    }
    let builder = wreq::Client::builder()
        .tls_options(dotnet_tls(multiplexed))
        .default_headers(headers)
        .orig_headers(order)
        .gzip(true)
        .deflate(!multiplexed)
        .brotli(true)
        .zstd(false);
    if multiplexed {
        builder.http2_options(dotnet_http2())
    } else {
        builder
    }
}

fn python_tls() -> TlsOptions {
    TlsOptions::builder()
        .cipher_list(PYTHON_CIPHERS)
        .preserve_tls13_cipher_list(true)
        .curves_list(PYTHON_GROUPS)
        .key_shares(OPENSSL_KEY_SHARES)
        .sigalgs_list(OPENSSL_SIGNATURES)
        .min_tls_version(TlsVersion::TLS_1_2)
        .max_tls_version(TlsVersion::TLS_1_3)
        .grease_enabled(false)
        .permute_extensions(false)
        .enable_ech_grease(false)
        .renegotiation(true)
        .session_ticket(false)
        .enable_ocsp_stapling(false)
        .extension_permutation(OPENSSL_EXTENSION_ORDER)
        .alpn_protocols([AlpnProtocol::HTTP1])
        .build()
}

fn header_order(names: &[&'static str]) -> OrigHeaderMap {
    let mut order = OrigHeaderMap::new();
    for name in names {
        order.insert(*name);
    }
    order
}

fn python(headers: SubtitleHeaders) -> wreq::ClientBuilder {
    let mut defaults = HeaderMap::new();
    if let Some(agent) = Persona::SubtitleManager(headers).user_agent() {
        defaults.insert(USER_AGENT, HeaderValue::from_static(agent));
    }
    let session = headers != SubtitleHeaders::Replaced;
    let order_names = if session {
        defaults.insert(ACCEPT_ENCODING, HeaderValue::from_static(PYTHON_DECODERS));
        defaults.insert(ACCEPT, HeaderValue::from_static(ANY_MEDIA_TYPE));
        defaults.insert(CONNECTION, HeaderValue::from_static(KEEP_ALIVE));
        PYTHON_SESSION_HEADER_ORDER
    } else {
        defaults.insert(ACCEPT_ENCODING, HeaderValue::from_static(IDENTITY));
        PYTHON_REPLACED_HEADER_ORDER
    };
    wreq::Client::builder()
        .tls_options(python_tls())
        .default_headers(defaults)
        .orig_headers(header_order(&order_names))
        .http1_only()
        .gzip(session)
        .deflate(session)
        .brotli(false)
        .zstd(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressOrder {
    Race,
    Sequential,
}

impl AddressOrder {
    pub fn indexer(indexer: &Indexer) -> Self {
        if indexer.happy_eyeballs {
            Self::Race
        } else {
            Self::Sequential
        }
    }

    fn fallback_delay(self) -> Option<Duration> {
        match self {
            Self::Race => Some(HAPPY_EYEBALLS_FALLBACK),
            Self::Sequential => None,
        }
    }
}

fn connecting(persona: Persona, order: AddressOrder) -> wreq::ClientBuilder {
    builder(persona).tcp_happy_eyeballs_timeout(order.fallback_delay())
}

fn indexer_builder(indexer: &Indexer) -> wreq::ClientBuilder {
    connecting(Persona::indexer(indexer), AddressOrder::indexer(indexer))
}

pub(crate) fn version_four_first(addresses: impl Iterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut addresses: Vec<SocketAddr> = addresses.collect();
    addresses.sort_by_key(SocketAddr::is_ipv6);
    addresses
}

struct SystemNames;

impl wreq::dns::Resolve for SystemNames {
    fn resolve(&self, name: wreq::dns::Name) -> wreq::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let found = crate::names::lookup(&host, SCHEME_PORT).await?;
            let addresses: wreq::dns::Addrs = Box::new(found.into_iter());
            Ok(addresses)
        })
    }
}

struct VersionFourFirst;

impl wreq::dns::Resolve for VersionFourFirst {
    fn resolve(&self, name: wreq::dns::Name) -> wreq::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let found = crate::names::lookup(&host, SCHEME_PORT).await?;
            let addresses: wreq::dns::Addrs =
                Box::new(version_four_first(found.into_iter()).into_iter());
            Ok(addresses)
        })
    }
}

fn lane_builder(persona: Persona) -> wreq::ClientBuilder {
    builder(persona)
        .redirect(Policy::custom(follow_public_https))
        .pool_max_idle_per_host(LANE_IDLE_CONNECTIONS)
        .pool_max_size(LANE_POOLED_HOSTS)
        .tcp_happy_eyeballs_timeout(None)
        .dns_resolver(VersionFourFirst)
}

fn builder(persona: Persona) -> wreq::ClientBuilder {
    let builder = match persona {
        Persona::Browser => {
            let emulation = wreq_util::Emulation::builder()
                .profile(PROFILE)
                .headers(true)
                .http2(true)
                .build();
            wreq::Client::builder()
                .emulation(emulation)
                .gzip(true)
                .deflate(true)
                .brotli(true)
                .zstd(true)
        }
        Persona::MediaServer | Persona::MetadataLibrary | Persona::IndexerManager => {
            dotnet(persona)
        }
        Persona::SubtitleManager(headers) => python(headers),
        Persona::Program => wreq::Client::builder()
            .user_agent(PROGRAM_USER_AGENT)
            .gzip(true)
            .deflate(true)
            .brotli(true)
            .zstd(true),
    };
    builder
        .connect_timeout(timeouts::CONNECT)
        .read_timeout(timeouts::REQUEST)
        .referer(false)
        .no_proxy()
        .dns_resolver(SystemNames)
}

static ROOTS: LazyLock<Option<Result<CertStore, String>>> = LazyLock::new(|| {
    (!tls::EXTRA_ROOTS.is_empty()).then(|| {
        CertStore::builder()
            .add_der_certs(
                webpki_root_certs::TLS_SERVER_ROOT_CERTS
                    .iter()
                    .map(AsRef::as_ref),
            )
            .add_pem_certs(tls::EXTRA_ROOTS.iter().map(|root| root.as_bytes()))
            .build()
            .map_err(|error| error.to_string())
    })
});

pub(crate) fn roots() -> Result<(), Error> {
    match &*ROOTS {
        Some(Err(error)) => Err(Error::Build(error.clone())),
        _ => Ok(()),
    }
}

fn build(builder: wreq::ClientBuilder) -> Result<wreq::Client, Error> {
    let builder = match &*ROOTS {
        Some(Ok(store)) => builder.tls_cert_store(store.clone()),
        Some(Err(error)) => return Err(Error::Build(error.clone())),
        None => builder,
    };
    builder
        .build()
        .map_err(|error| Error::Build(error.without_uri().to_string()))
}

pub(crate) fn parse(url: &str) -> Result<Url, Error> {
    let url = Url::parse(url).map_err(|error| Error::InvalidUrl(error.to_string()))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::Credentials);
    }
    Ok(url)
}

fn is_public_name<S: AsRef<str>>(host: Option<Host<S>>) -> bool {
    matches!(host, Some(Host::Domain(domain)) if {
        let domain = domain.as_ref();
        domain.contains('.')
            && !domain.ends_with('.')
            && (torbox::LOCAL_DOMAIN || !crate::names::is_loopback_name(domain))
    })
}

fn follow_public_https(attempt: Attempt<'_>) -> Action {
    let uri = &attempt.uri;
    let public = uri.scheme_str() == Some(HTTPS)
        && Host::parse(uri.host().unwrap_or_default()).is_ok_and(|host| is_public_name(Some(host)));
    if attempt.previous.len() >= ANONYMOUS_REDIRECTS || !public {
        attempt.stop()
    } else {
        attempt.follow()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Bearer,
    Query(&'static str),
    Basic(&'static str),
    Header(&'static str),
}

#[derive(Clone, Copy)]
struct Credential<'a> {
    secret: &'a Secret,
    placement: Placement,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Origin {
    scheme: String,
    host: String,
    port: u16,
    path_prefix: String,
}

impl Origin {
    fn of_base(base: &str) -> Result<Self, Error> {
        let url = parse(base)?;
        let host = url
            .host_str()
            .ok_or_else(|| Error::InvalidUrl("the URL has no host".to_owned()))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| Error::InvalidUrl("the URL has no port".to_owned()))?;
        let path = url.path();
        let directory = path.rfind('/').map_or(ROOT_PATH, |end| &path[..=end]);
        Ok(Self {
            scheme: url.scheme().to_owned(),
            host: host.to_owned(),
            port,
            path_prefix: directory.to_owned(),
        })
    }

    fn of_host(host: &str) -> Self {
        Self {
            scheme: HTTPS.to_owned(),
            host: host.to_owned(),
            port: HTTPS_PORT,
            path_prefix: ROOT_PATH.to_owned(),
        }
    }

    fn allows(&self, url: &Url) -> bool {
        url.scheme() == self.scheme
            && url.host_str() == Some(self.host.as_str())
            && url.port_or_known_default() == Some(self.port)
            && url.path().starts_with(&self.path_prefix)
    }
}

#[must_use]
pub struct Request<'a> {
    client: &'a wreq::Client,
    method: Method,
    url: Url,
    credential: Option<Credential<'a>>,
    session: Option<&'a Secret>,
    token_last: bool,
    headers: HeaderMap,
    body: Option<Bytes>,
    timeout: Option<Duration>,
    identity: bool,
}

impl fmt::Debug for Request<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Request")
            .field("method", &self.method)
            .field("host", &self.url.host_str())
            .finish_non_exhaustive()
    }
}

impl<'a> Request<'a> {
    fn new(
        client: &'a wreq::Client,
        method: Method,
        url: Url,
        credential: Option<Credential<'a>>,
    ) -> Self {
        Self {
            client,
            method,
            url,
            credential,
            session: None,
            token_last: false,
            headers: HeaderMap::new(),
            body: None,
            timeout: None,
            identity: false,
        }
    }

    pub fn query(mut self, name: &str, value: &str) -> Self {
        self.url.query_pairs_mut().append_pair(name, value);
        self
    }

    pub fn header(mut self, name: HeaderName, value: HeaderValue) -> Result<Self, Error> {
        if !ALLOWED_HEADERS.contains(&name) {
            return Err(Error::ForbiddenHeader(name));
        }
        self.headers.insert(name, value);
        Ok(self)
    }

    pub fn json<T: Serialize + ?Sized>(self, value: &T) -> Result<Self, Error> {
        let body = serde_json::to_vec(value).map_err(|error| Error::Encode(error.to_string()))?;
        Ok(self.body(Bytes::from(body), HeaderValue::from_static(JSON)))
    }

    pub fn python_json<T: Serialize + ?Sized>(self, value: &T) -> Result<Self, Error> {
        let mut body = Vec::new();
        let mut serializer = serde_json::Serializer::with_formatter(&mut body, PythonFormatter);
        value
            .serialize(&mut serializer)
            .map_err(|error| Error::Encode(error.to_string()))?;
        Ok(self.body(Bytes::from(body), HeaderValue::from_static(JSON)))
    }

    pub fn form(self, pairs: &[(&str, &str)]) -> Self {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        self.body(Bytes::from(body), HeaderValue::from_static(FORM))
    }

    pub fn body(mut self, body: Bytes, content_type: HeaderValue) -> Self {
        self.headers.insert(CONTENT_TYPE, content_type);
        self.body = Some(body);
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub async fn send(self) -> Result<Response, Error> {
        let mut url = self.url;
        if let Some(Credential {
            secret,
            placement: Placement::Query(parameter),
        }) = self.credential
        {
            let mut placed = false;
            let kept: Vec<(String, Option<String>)> = url
                .query_pairs()
                .filter_map(|(name, value)| {
                    if name != parameter {
                        return Some((name.into_owned(), Some(value.into_owned())));
                    }
                    if placed {
                        return None;
                    }
                    placed = true;
                    Some((name.into_owned(), None))
                })
                .collect();
            let mut query = url.query_pairs_mut();
            query.clear();
            for (name, value) in &kept {
                query.append_pair(name, value.as_deref().unwrap_or(secret.expose()));
            }
            if !placed {
                query.append_pair(parameter, secret.expose());
            }
            drop(query);
        }
        let mut request = self
            .client
            .request(self.method, url.as_str())
            .headers(self.headers);
        request = match self.credential {
            Some(Credential {
                secret,
                placement: Placement::Bearer,
            }) => request.bearer_auth(secret.expose()),
            Some(Credential {
                secret,
                placement: Placement::Basic(username),
            }) => request.basic_auth(username, Some(secret.expose())),
            Some(Credential {
                secret,
                placement: Placement::Header(name),
            }) => {
                let mut value = HeaderValue::from_str(secret.expose()).map_err(|_| {
                    Error::Encode("the credential is not a header value".to_owned())
                })?;
                value.set_sensitive(true);
                request.header(name, value)
            }
            Some(Credential {
                placement: Placement::Query(_),
                ..
            })
            | None => request,
        };
        if let Some(token) = self.session {
            request = request.bearer_auth(token.expose());
        }
        if self.token_last {
            request = request.orig_headers(header_order(&PYTHON_TOKEN_LAST_HEADER_ORDER));
        }
        if let Some(body) = self.body {
            request = request.body(body);
        }
        if let Some(timeout) = self.timeout {
            request = request.timeout(timeout).read_timeout(timeout);
        }
        if self.identity {
            request = request.gzip(false).brotli(false).deflate(false).zstd(false);
        }
        Ok(Response(request.send().await?))
    }
}

pub struct Response(wreq::Response);

impl fmt::Debug for Response {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Response")
            .field("status", &self.0.status())
            .finish_non_exhaustive()
    }
}

impl Response {
    pub fn status(&self) -> StatusCode {
        self.0.status()
    }

    pub fn headers(&self) -> &HeaderMap {
        self.0.headers()
    }

    pub fn content_length(&self) -> Option<u64> {
        self.0.content_length()
    }

    pub fn success(self) -> Result<Self, Error> {
        let status = self.status();
        if status.is_success() {
            Ok(self)
        } else {
            Err(Error::Status(status))
        }
    }

    pub async fn bytes(self) -> Result<Bytes, Error> {
        Ok(self.0.bytes().await?)
    }

    pub async fn json<T: DeserializeOwned>(self) -> Result<T, Error> {
        Ok(self.0.json().await?)
    }

    pub async fn bytes_limited(self, limit: u64) -> Result<Bytes, Error> {
        if self.content_length().is_some_and(|length| length > limit) {
            return Err(Error::TooLarge(limit));
        }
        let mut stream = std::pin::pin!(self.0.bytes_stream());
        let mut body = Vec::new();
        while let Some(chunk) =
            std::future::poll_fn(|context| stream.as_mut().poll_next(context)).await
        {
            let chunk = chunk?;
            if (body.len() + chunk.len()) as u64 > limit {
                return Err(Error::TooLarge(limit));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Bytes::from(body))
    }
}

type Chunks = Pin<Box<dyn Stream<Item = Result<Bytes, wreq::Error>> + Send>>;

pub struct Body {
    chunks: Chunks,
    remaining: u64,
}

impl fmt::Debug for Body {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Body")
            .field("remaining", &self.remaining)
            .finish_non_exhaustive()
    }
}

impl Body {
    pub fn remaining(&self) -> u64 {
        self.remaining
    }

    pub async fn next(&mut self) -> Option<Result<Bytes, Error>> {
        if self.remaining == 0 {
            return None;
        }
        let chunks = &mut self.chunks;
        let Some(chunk) = std::future::poll_fn(|context| chunks.as_mut().poll_next(context)).await
        else {
            return Some(Err(Error::Truncated));
        };
        Some(chunk.map_err(Error::from).map(|mut chunk| {
            if chunk.len() as u64 > self.remaining {
                chunk.truncate(usize::try_from(self.remaining).unwrap_or(usize::MAX));
            }
            self.remaining -= chunk.len() as u64;
            chunk
        }))
    }
}

const UNKNOWN_SIZE: &str = "*";

fn content_range_matches(headers: &HeaderMap, start: u64, last: u64, size: u64) -> bool {
    let expected = format!("bytes {start}-{last}/");
    headers
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix(&expected))
        .is_some_and(|total| total == UNKNOWN_SIZE || total.parse() == Ok(size))
}

fn encoded(headers: &HeaderMap) -> bool {
    headers.get_all(CONTENT_ENCODING).iter().any(|value| {
        value
            .to_str()
            .map_or(true, |value| !value.trim().eq_ignore_ascii_case(IDENTITY))
    })
}

#[derive(Clone)]
pub struct Anonymous {
    client: wreq::Client,
    public_only: bool,
}

impl fmt::Debug for Anonymous {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Anonymous").finish_non_exhaustive()
    }
}

impl Anonymous {
    pub fn new(persona: Persona) -> Result<Self, Error> {
        let client = build(
            builder(persona)
                .https_only(true)
                .redirect(Policy::custom(follow_public_https)),
        )?;
        Ok(Self {
            client,
            public_only: true,
        })
    }

    pub(crate) fn lane(persona: Persona) -> Result<Self, Error> {
        let client = build(lane_builder(persona).https_only(true))?;
        Ok(Self {
            client,
            public_only: true,
        })
    }

    #[cfg(test)]
    pub(crate) fn lane_for_plain_http_tests(persona: Persona) -> Result<Self, Error> {
        let client = build(lane_builder(persona))?;
        Ok(Self {
            client,
            public_only: false,
        })
    }

    pub fn indexer(indexer: &Indexer) -> Result<Self, Error> {
        let client = build(
            indexer_builder(indexer)
                .https_only(true)
                .redirect(Policy::custom(follow_public_https)),
        )?;
        Ok(Self {
            client,
            public_only: true,
        })
    }

    pub fn request(&self, method: Method, url: &str) -> Result<Request<'_>, Error> {
        let url = parse(url)?;
        if self.public_only {
            if url.scheme() != HTTPS {
                return Err(Error::InsecureScheme);
            }
            if !is_public_name(url.host()) {
                return Err(Error::ForbiddenHost(
                    url.host_str().unwrap_or_default().to_owned(),
                ));
            }
        } else if !matches!(url.scheme(), "http" | "https") {
            return Err(Error::InsecureScheme);
        }
        Ok(Request::new(&self.client, method, url, None))
    }

    pub fn get(&self, url: &str) -> Result<Request<'_>, Error> {
        self.request(Method::GET, url)
    }

    pub async fn range(&self, url: &str, start: u64, end: u64, size: u64) -> Result<Body, Error> {
        let last = end
            .checked_sub(1)
            .filter(|&last| last >= start && end <= size)
            .ok_or(Error::Range)?;
        let mut request = self.get(url)?;
        request.identity = true;
        let range = HeaderValue::try_from(format!("bytes={start}-{last}"))
            .map_err(|error| Error::Encode(error.to_string()))?;
        request.headers.insert(RANGE, range);
        request
            .headers
            .insert(ACCEPT_ENCODING, HeaderValue::from_static(IDENTITY));
        let response = request.send().await?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            let wait =
                crate::limiter::retry_after(response.headers(), std::time::SystemTime::now())
                    .unwrap_or(crate::limiter::BACKOFF_WITHOUT_RETRY_AFTER)
                    .max(crate::limiter::SHORTEST_RETRY_WAIT);
            let refusal = response.bytes_limited(LONGEST_KEPT_REFUSAL_BYTES);
            let _ = tokio::time::timeout(REFUSAL_BODY_WAIT, refusal).await;
            return Err(Error::RateLimited(wait));
        }
        if response.status() != StatusCode::PARTIAL_CONTENT {
            return Err(Error::Status(response.status()));
        }
        if !content_range_matches(response.headers(), start, last, size)
            || encoded(response.headers())
        {
            return Err(Error::Range);
        }
        Ok(Body {
            chunks: Box::pin(response.0.bytes_stream()),
            remaining: end - start,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_prior_knowledge_tests(persona: Persona) -> Result<Self, Error> {
        let client = build(builder(persona).http2_only())?;
        Ok(Self {
            client,
            public_only: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_plain_http_tests(persona: Persona) -> Result<Self, Error> {
        let client = build(builder(persona).redirect(Policy::custom(follow_public_https)))?;
        Ok(Self {
            client,
            public_only: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_indexer_tests(
        indexer: &Indexer,
        name: &'static str,
        addresses: &[std::net::SocketAddr],
    ) -> Result<Self, Error> {
        let client = build(
            indexer_builder(indexer)
                .resolve_to_addrs(name, addresses.iter().copied())
                .redirect(Policy::none()),
        )?;
        Ok(Self {
            client,
            public_only: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_named_tests(
        persona: Persona,
        name: &'static str,
        address: std::net::SocketAddr,
    ) -> Result<Self, Error> {
        let client = build(
            builder(persona)
                .resolve(name, address)
                .redirect(Policy::none()),
        )?;
        Ok(Self {
            client,
            public_only: false,
        })
    }
}

struct PythonFormatter;

impl serde_json::ser::Formatter for PythonFormatter {
    fn begin_array_value<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> std::io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(PYTHON_ITEM_SEPARATOR)
        }
    }

    fn begin_object_key<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> std::io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(PYTHON_ITEM_SEPARATOR)
        }
    }

    fn begin_object_value<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
    ) -> std::io::Result<()> {
        writer.write_all(PYTHON_KEY_SEPARATOR)
    }

    fn write_string_fragment<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> std::io::Result<()> {
        let mut units = [0_u16; UTF16_UNITS];
        for letter in fragment.chars() {
            if PYTHON_PRINTABLE.contains(&letter) {
                writer.write_all(letter.encode_utf8(&mut [0; UTF8_BYTES]).as_bytes())?;
            } else {
                for unit in letter.encode_utf16(&mut units) {
                    write!(writer, "\\u{unit:04x}")?;
                }
            }
        }
        Ok(())
    }
}

pub struct Credentialed {
    clients: Vec<(Persona, wreq::Client)>,
    origins: Vec<(Origin, Persona)>,
    order: AddressOrder,
    secret: Secret,
    placement: Placement,
}

impl fmt::Debug for Credentialed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Credentialed")
            .field("origins", &self.origins)
            .field("order", &self.order)
            .field("secret", &self.secret)
            .field("placement", &self.placement)
            .finish_non_exhaustive()
    }
}

impl Credentialed {
    fn new(
        origins: Vec<(Origin, Persona)>,
        secret: Secret,
        placement: Placement,
        order: AddressOrder,
    ) -> Result<Self, Error> {
        if origins.iter().any(|(origin, _)| origin.scheme != HTTPS) {
            return Err(Error::InsecureScheme);
        }
        let mut clients: Vec<(Persona, wreq::Client)> = Vec::new();
        for &(_, persona) in &origins {
            if clients.iter().all(|(known, _)| *known != persona) {
                let client = build(
                    connecting(persona, order)
                        .redirect(Policy::none())
                        .https_only(true)
                        .timeout(timeouts::REQUEST),
                )?;
                clients.push((persona, client));
            }
        }
        Ok(Self {
            clients,
            origins,
            order,
            secret,
            placement,
        })
    }

    pub fn torbox(api_key: Secret) -> Result<Self, Error> {
        let search = Origin::of_base(torbox::SEARCH_URL)?.host;
        let origins = torbox::CREDENTIAL_HOSTS
            .iter()
            .map(|host| {
                let persona = if *host == search {
                    Persona::IndexerManager
                } else {
                    Persona::Browser
                };
                (Origin::of_host(host), persona)
            })
            .collect();
        Self::new(origins, api_key, Placement::Bearer, AddressOrder::Race)
    }

    pub fn tmdb(read_token: Secret) -> Result<Self, Error> {
        Self::new(
            vec![(Origin::of_base(tmdb::API_URL)?, Persona::MetadataLibrary)],
            read_token,
            Placement::Bearer,
            AddressOrder::Race,
        )
    }

    pub fn segments(api_key: Secret) -> Result<Self, Error> {
        Self::new(
            vec![(
                Origin::of_base(segments::THEINTRODB_URL)?,
                Persona::MediaServer,
            )],
            api_key,
            Placement::Bearer,
            AddressOrder::Race,
        )
    }

    pub fn indexer(key: IndexerKey) -> Result<Self, Error> {
        Self::new(
            vec![(
                Origin::of_base(key.indexer.url)?,
                Persona::indexer(&key.indexer),
            )],
            key.key,
            Placement::Query(INDEXER_KEY_PARAMETER),
            AddressOrder::indexer(&key.indexer),
        )
    }

    pub fn subtitles(
        bases: &[&str],
        secret: Secret,
        placement: Placement,
        headers: SubtitleHeaders,
    ) -> Result<Self, Error> {
        let persona = Persona::SubtitleManager(headers);
        let origins = bases
            .iter()
            .map(|base| Ok((Origin::of_base(base)?, persona)))
            .collect::<Result<Vec<_>, Error>>()?;
        Self::new(origins, secret, placement, AddressOrder::Sequential)
    }

    pub fn oidc(client_secret: Secret) -> Result<Self, Error> {
        let mut origin = Origin::of_base(oidc::ISSUER)?;
        ROOT_PATH.clone_into(&mut origin.path_prefix);
        Self::new(
            vec![(origin, Persona::MediaServer)],
            client_secret,
            Placement::Basic(oidc::CLIENT_ID),
            AddressOrder::Race,
        )
    }

    fn persona_for(&self, url: &Url) -> Option<Persona> {
        self.origins
            .iter()
            .find(|(origin, _)| origin.allows(url))
            .map(|&(_, persona)| persona)
    }

    fn checked(&self, url: &str) -> Result<(Url, &wreq::Client), Error> {
        let url = parse(url)?;
        if !self
            .origins
            .iter()
            .any(|(origin, _)| origin.scheme == url.scheme())
        {
            return Err(Error::InsecureScheme);
        }
        let client = self.persona_for(&url).and_then(|persona| {
            self.clients
                .iter()
                .find(|(known, _)| *known == persona)
                .map(|(_, client)| client)
        });
        match client {
            Some(client) => Ok((url, client)),
            None => Err(Error::ForbiddenHost(
                url.host_str().unwrap_or_default().to_owned(),
            )),
        }
    }

    #[cfg(test)]
    pub(crate) fn persona(&self, url: &str) -> Option<Persona> {
        self.persona_for(&parse(url).ok()?)
    }

    #[cfg(test)]
    pub(crate) fn address_order(&self) -> AddressOrder {
        self.order
    }

    pub fn request(&self, method: Method, url: &str) -> Result<Request<'_>, Error> {
        let (url, client) = self.checked(url)?;
        let credential = Credential {
            secret: &self.secret,
            placement: self.placement,
        };
        Ok(Request::new(client, method, url, Some(credential)))
    }

    pub fn public(&self, method: Method, url: &str) -> Result<Request<'_>, Error> {
        let (url, client) = self.checked(url)?;
        Ok(Request::new(client, method, url, None))
    }

    pub fn with_bearer<'a>(
        &'a self,
        method: Method,
        url: &str,
        token: &'a Secret,
    ) -> Result<Request<'a>, Error> {
        let (url, client) = self.checked(url)?;
        let credential = Credential {
            secret: token,
            placement: Placement::Bearer,
        };
        Ok(Request::new(client, method, url, Some(credential)))
    }

    pub fn with_session<'a>(
        &'a self,
        method: Method,
        url: &str,
        token: &'a Secret,
    ) -> Result<Request<'a>, Error> {
        self.with_token_placed(method, url, token, false)
    }

    pub fn with_token<'a>(
        &'a self,
        method: Method,
        url: &str,
        token: &'a Secret,
    ) -> Result<Request<'a>, Error> {
        self.with_token_placed(method, url, token, true)
    }

    fn with_token_placed<'a>(
        &'a self,
        method: Method,
        url: &str,
        token: &'a Secret,
        token_last: bool,
    ) -> Result<Request<'a>, Error> {
        let authorization = match self.placement {
            Placement::Bearer | Placement::Basic(_) => true,
            Placement::Header(name) => name.eq_ignore_ascii_case(AUTHORIZATION.as_str()),
            Placement::Query(_) => false,
        };
        if authorization {
            return Err(Error::SharedAuthorization);
        }
        let mut request = self.request(method, url)?;
        request.session = Some(token);
        request.token_last = token_last;
        Ok(request)
    }

    pub fn with_key_in_query(
        &self,
        method: Method,
        url: &str,
        parameter: &'static str,
    ) -> Result<Request<'_>, Error> {
        let (url, client) = self.checked(url)?;
        let credential = Credential {
            secret: &self.secret,
            placement: Placement::Query(parameter),
        };
        Ok(Request::new(client, method, url, Some(credential)))
    }

    pub fn get(&self, url: &str) -> Result<Request<'_>, Error> {
        self.request(Method::GET, url)
    }

    pub fn post(&self, url: &str) -> Result<Request<'_>, Error> {
        self.request(Method::POST, url)
    }

    #[cfg(test)]
    pub(crate) fn for_plain_http_tests(
        bases: &[&str],
        secret: Secret,
        placement: Placement,
    ) -> Result<Self, Error> {
        Self::for_plain_http_persona_tests(bases, secret, placement, Persona::Browser)
    }

    #[cfg(test)]
    pub(crate) fn for_plain_http_persona_tests(
        bases: &[&str],
        secret: Secret,
        placement: Placement,
        persona: Persona,
    ) -> Result<Self, Error> {
        let client = build(builder(persona).redirect(Policy::none()))?;
        let origins = bases
            .iter()
            .map(|base| Origin::of_base(base).map(|origin| (origin, persona)))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            clients: vec![(persona, client)],
            origins,
            order: AddressOrder::Race,
            secret,
            placement,
        })
    }
}
