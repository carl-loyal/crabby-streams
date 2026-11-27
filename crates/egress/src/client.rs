use std::fmt;

use crabby_config::credentials::{IndexerKey, Secret};
use crabby_config::{oidc, timeouts, tmdb, torbox};
use url::Url;
use wreq::redirect::Policy;
use wreq::{Method, RequestBuilder};

include!(concat!(env!("OUT_DIR"), "/profile.rs"));

const ANONYMOUS_REDIRECTS: usize = 5;
const INDEXER_KEY_PARAMETER: &str = "apikey";

#[derive(Debug)]
pub enum Error {
    InvalidUrl(String),
    InsecureScheme,
    Credentials,
    ForbiddenHost(String),
    Build(String),
    Transport(wreq::Error),
    Status(wreq::StatusCode),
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
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(reason) => write!(formatter, "the URL is not valid: {reason}"),
            Self::InsecureScheme => formatter.write_str("the URL does not use https"),
            Self::Credentials => formatter.write_str("the URL contains credentials"),
            Self::ForbiddenHost(host) => {
                write!(formatter, "the credential cannot go to the host {host}")
            }
            Self::Build(reason) => write!(formatter, "cannot make the HTTP client: {reason}"),
            Self::Transport(error) => write!(formatter, "the request failed: {error}"),
            Self::Status(status) => write!(formatter, "the server answered with {status}"),
        }
    }
}

impl std::error::Error for Error {}

fn builder() -> wreq::ClientBuilder {
    wreq::Client::builder()
        .emulation(PROFILE)
        .connect_timeout(timeouts::CONNECT)
        .read_timeout(timeouts::REQUEST)
        .referer(false)
        .no_proxy()
        .gzip(true)
        .deflate(true)
        .brotli(true)
        .zstd(true)
}

fn build(builder: wreq::ClientBuilder) -> Result<wreq::Client, Error> {
    builder
        .build()
        .map_err(|error| Error::Build(error.without_uri().to_string()))
}

pub async fn send(request: RequestBuilder) -> Result<wreq::Response, Error> {
    Ok(request.send().await?)
}

fn parse(url: &str) -> Result<Url, Error> {
    let url = Url::parse(url).map_err(|error| Error::InvalidUrl(error.to_string()))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::Credentials);
    }
    Ok(url)
}

#[derive(Clone)]
pub struct Anonymous {
    client: wreq::Client,
}

impl fmt::Debug for Anonymous {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Anonymous").finish_non_exhaustive()
    }
}

impl Anonymous {
    pub fn new() -> Result<Self, Error> {
        let client = build(builder().redirect(Policy::limited(ANONYMOUS_REDIRECTS)))?;
        Ok(Self { client })
    }

    pub fn request(&self, method: Method, url: &str) -> Result<RequestBuilder, Error> {
        let url = parse(url)?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Error::InsecureScheme);
        }
        Ok(self.client.request(method, url.as_str()))
    }

    pub fn get(&self, url: &str) -> Result<RequestBuilder, Error> {
        self.request(Method::GET, url)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Bearer,
    Query(&'static str),
    Basic(&'static str),
}

pub struct Credentialed {
    client: wreq::Client,
    hosts: Vec<String>,
    secret: Secret,
    placement: Placement,
    plain_http: bool,
}

impl fmt::Debug for Credentialed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Credentialed")
            .field("hosts", &self.hosts)
            .field("secret", &self.secret)
            .field("placement", &self.placement)
            .finish_non_exhaustive()
    }
}

impl Credentialed {
    fn new(hosts: Vec<String>, secret: Secret, placement: Placement) -> Result<Self, Error> {
        let client = build(builder().redirect(Policy::none()).https_only(true))?;
        Ok(Self {
            client,
            hosts,
            secret,
            placement,
            plain_http: false,
        })
    }

    pub fn torbox(api_key: Secret) -> Result<Self, Error> {
        let hosts = torbox::CREDENTIAL_HOSTS
            .iter()
            .map(|host| host.to_ascii_lowercase())
            .collect();
        Self::new(hosts, api_key, Placement::Bearer)
    }

    pub fn tmdb(read_token: Secret) -> Result<Self, Error> {
        Self::new(host_of(tmdb::API_URL)?, read_token, Placement::Bearer)
    }

    pub fn indexer(key: IndexerKey) -> Result<Self, Error> {
        Self::new(
            host_of(key.indexer.url)?,
            key.key,
            Placement::Query(INDEXER_KEY_PARAMETER),
        )
    }

    pub fn oidc(client_secret: Secret) -> Result<Self, Error> {
        Self::new(
            host_of(oidc::ISSUER)?,
            client_secret,
            Placement::Basic(oidc::CLIENT_ID),
        )
    }

    pub fn hosts(&self) -> &[String] {
        &self.hosts
    }

    pub fn request(&self, method: Method, url: &str) -> Result<RequestBuilder, Error> {
        let mut url = parse(url)?;
        let secure = url.scheme() == "https" || (self.plain_http && url.scheme() == "http");
        if !secure {
            return Err(Error::InsecureScheme);
        }
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        if !self.hosts.contains(&host) {
            return Err(Error::ForbiddenHost(host));
        }
        if let Placement::Query(parameter) = self.placement {
            url.query_pairs_mut()
                .append_pair(parameter, self.secret.expose());
        }
        let request = self.client.request(method, url.as_str());
        Ok(match self.placement {
            Placement::Bearer => request.bearer_auth(self.secret.expose()),
            Placement::Query(_) => request,
            Placement::Basic(username) => request.basic_auth(username, Some(self.secret.expose())),
        })
    }

    pub fn get(&self, url: &str) -> Result<RequestBuilder, Error> {
        self.request(Method::GET, url)
    }

    pub fn post(&self, url: &str) -> Result<RequestBuilder, Error> {
        self.request(Method::POST, url)
    }

    #[cfg(test)]
    pub(crate) fn for_plain_http_tests(
        hosts: &[&str],
        secret: Secret,
        placement: Placement,
    ) -> Result<Self, Error> {
        let client = build(builder().redirect(Policy::none()))?;
        Ok(Self {
            client,
            hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
            secret,
            placement,
            plain_http: true,
        })
    }
}

fn host_of(url: &str) -> Result<Vec<String>, Error> {
    let url = parse(url)?;
    let host = url
        .host_str()
        .ok_or_else(|| Error::InvalidUrl("the URL has no host".to_owned()))?;
    Ok(vec![host.to_ascii_lowercase()])
}
