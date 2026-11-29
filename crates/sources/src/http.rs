use std::future::Future;
use std::time::{Duration, SystemTime};

use crabby_config::credentials::{IndexerKey, Secret};
use crabby_config::sources;
use crabby_egress::header::HeaderValue;
use crabby_egress::{Anonymous, Bytes, Credentialed, Method, Persona, retry_after};

use crate::Error;
use crate::limits::Limits;

const TOKEN_PARAMETER: &str = "token";
const SEARCH_KEY_PARAMETER: &str = "apikey";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    TorBox,
    TorBoxToken,
    TorBoxSearch,
    Indexer(usize),
    Public,
}

#[derive(Clone, Debug)]
pub struct Body {
    pub bytes: Bytes,
    pub content_type: String,
}

#[derive(Clone, Debug)]
pub struct Call {
    pub route: Route,
    pub method: Method,
    pub url: String,
    pub query: Vec<(&'static str, String)>,
    pub body: Option<Body>,
    pub limit: u64,
    pub timeout: Option<Duration>,
    pub grab: bool,
}

impl Call {
    pub fn get(route: Route, url: String, limit: u64) -> Self {
        Self {
            route,
            method: Method::GET,
            url,
            query: Vec::new(),
            body: None,
            limit,
            timeout: None,
            grab: false,
        }
    }

    pub fn post(route: Route, url: String, body: Body, limit: u64) -> Self {
        Self {
            route,
            method: Method::POST,
            url,
            query: Vec::new(),
            body: Some(body),
            limit,
            timeout: None,
            grab: false,
        }
    }

    pub fn query(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.query.push((name, value.into()));
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn grab(mut self) -> Self {
        self.grab = true;
        self
    }
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub status: u16,
    pub retry_after: Option<Duration>,
    pub body: Bytes,
}

pub trait Http: Send + Sync + 'static {
    fn send(&self, call: Call) -> impl Future<Output = Result<Reply, Error>> + Send;
}

fn transport(error: crabby_egress::Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else {
        Error::Transport(error.to_string())
    }
}

pub struct Live {
    torbox: Credentialed,
    indexers: Vec<Option<Credentialed>>,
    limits: Vec<Limits>,
    keyless: Anonymous,
    anonymous: Anonymous,
}

impl Live {
    pub fn new(torbox_key: Secret, mut indexer_keys: Vec<IndexerKey>) -> Result<Self, Error> {
        let mut indexers = Vec::new();
        let mut limits = Vec::new();
        for indexer in sources::TORZNAB.iter().chain(sources::NEWZNAB) {
            limits.push(Limits::new(indexer.limits));
            let client = match indexer_keys.iter().position(|key| key.indexer == *indexer) {
                Some(position) => Some(
                    Credentialed::indexer(indexer_keys.swap_remove(position)).map_err(transport)?,
                ),
                None => None,
            };
            indexers.push(client);
        }
        Ok(Self {
            torbox: Credentialed::torbox(torbox_key).map_err(transport)?,
            indexers,
            limits,
            keyless: Anonymous::new(Persona::IndexerManager).map_err(transport)?,
            anonymous: Anonymous::new(Persona::Browser).map_err(transport)?,
        })
    }
}

impl Http for Live {
    async fn send(&self, call: Call) -> Result<Reply, Error> {
        let limits = match call.route {
            Route::Indexer(position) => self.limits.get(position),
            _ => None,
        };
        let _permit = match limits {
            Some(limits) => limits.admit(call.grab).await?,
            None => None,
        };
        let method = call.method;
        let url = call.url.as_str();
        let request = match call.route {
            Route::TorBox => self.torbox.request(method, url),
            Route::TorBoxToken => self.torbox.with_key_in_query(method, url, TOKEN_PARAMETER),
            Route::TorBoxSearch => self
                .torbox
                .with_key_in_query(method, url, SEARCH_KEY_PARAMETER),
            Route::Indexer(position) => match self.indexers.get(position) {
                Some(Some(client)) => client.request(method, url),
                Some(None) => self.keyless.request(method, url),
                None => return Err(Error::Malformed("the indexer is not known")),
            },
            Route::Public => self.anonymous.request(method, url),
        };
        let mut request = request.map_err(transport)?;
        for (name, value) in &call.query {
            request = request.query(name, value);
        }
        if let Some(body) = call.body {
            let content_type = HeaderValue::from_str(&body.content_type)
                .map_err(|_| Error::Malformed("the content type"))?;
            request = request.body(body.bytes, content_type);
        }
        if let Some(timeout) = call.timeout {
            request = request.timeout(timeout);
        }
        let response = request.send().await.map_err(transport)?;
        let status = response.status().as_u16();
        let retry_after = retry_after(response.headers(), SystemTime::now());
        let body = response
            .bytes_limited(call.limit)
            .await
            .map_err(transport)?;
        Ok(Reply {
            status,
            retry_after,
            body,
        })
    }
}
