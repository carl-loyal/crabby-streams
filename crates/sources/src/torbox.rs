use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use crabby_config::torbox;
use crabby_egress::{Bytes, RateLimiter, acquire_all};
use crabby_store::DownloadKind;
use serde_json::{Value, json};

use crate::Error;
use crate::http::{Body, Call, Http, Route};
use crate::model::InfoHash;
use crate::multipart::Form;

const MAX_REPLY_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ATTEMPTS: usize = 3;
const RATE_WINDOW: Duration = Duration::from_secs(torbox::RATE_WINDOW_SECONDS);
const DEFAULT_RETRY_AFTER: Duration = RATE_WINDOW;
const EXHAUSTED: u32 = 0;
const SHORTEST_RETRY_WAIT: Duration = Duration::from_secs(1);
const RESET_SKEW: Duration = Duration::from_secs(2);
const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);
const TOO_MANY_REQUESTS: u16 = 429;
const NOT_FOUND: u16 = 404;
const SUCCESS: Range<u16> = 200..300;
const LONGEST_BLOCK: Duration = Duration::from_secs(3600);
const PAGE_SIZE: usize = 1000;
const FAILED_STATES: [&str; 2] = ["failed", "error"];
const MAX_PAGES: usize = 20;
const NOT_CACHED_CODE: &str = "DOWNLOAD_NOT_CACHED";
const DUPLICATE_CODE: &str = "DUPLICATE_ITEM";
const DO_NOT_SEED: &str = "3";
const NZB_TYPE: &str = "application/x-nzb";
const JSON_TYPE: &str = "application/json";
const CREATE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFile {
    pub id: i64,
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    pub id: i64,
    pub hash: String,
    pub name: String,
    pub ready: bool,
    pub failed: bool,
    pub files: Vec<RemoteFile>,
}

#[derive(Clone, Copy)]
enum Endpoint {
    CheckTorrents,
    CheckUsenet,
    ListTorrents,
    ListUsenet,
    CreateTorrent,
    CreateUsenet,
    LinkTorrent,
    LinkUsenet,
    ControlTorrent,
    ControlUsenet,
}

const ENDPOINTS: usize = 10;

impl Endpoint {
    const fn path(self) -> &'static str {
        match self {
            Self::CheckTorrents => "torrents/checkcached",
            Self::CheckUsenet => "usenet/checkcached",
            Self::ListTorrents => "torrents/mylist",
            Self::ListUsenet => "usenet/mylist",
            Self::CreateTorrent => "torrents/createtorrent",
            Self::CreateUsenet => "usenet/createusenetdownload",
            Self::LinkTorrent => "torrents/requestdl",
            Self::LinkUsenet => "usenet/requestdl",
            Self::ControlTorrent => "torrents/controltorrent",
            Self::ControlUsenet => "usenet/controlusenetdownload",
        }
    }

    const fn list(kind: DownloadKind) -> Self {
        match kind {
            DownloadKind::Torrent => Self::ListTorrents,
            DownloadKind::Usenet => Self::ListUsenet,
        }
    }

    const fn link(kind: DownloadKind) -> Self {
        match kind {
            DownloadKind::Torrent => Self::LinkTorrent,
            DownloadKind::Usenet => Self::LinkUsenet,
        }
    }

    const fn control(kind: DownloadKind) -> Self {
        match kind {
            DownloadKind::Torrent => Self::ControlTorrent,
            DownloadKind::Usenet => Self::ControlUsenet,
        }
    }

    fn url(self) -> String {
        format!("{}/{}", torbox::API_URL.trim_end_matches('/'), self.path())
    }
}

fn id_field(kind: DownloadKind) -> &'static str {
    match kind {
        DownloadKind::Torrent => "torrent_id",
        DownloadKind::Usenet => "usenet_id",
    }
}

fn limiter(capacity: u32, period: Duration) -> RateLimiter {
    RateLimiter::new(NonZeroU32::new(capacity).unwrap_or(NonZeroU32::MIN), period)
}

fn pause(general: &RateLimiter, extra: Option<&RateLimiter>, wait: Duration) {
    match extra {
        Some(extra) => {
            extra.block_for(wait.min(LONGEST_BLOCK));
            general.block_for(wait.min(MAX_RETRY_WAIT));
        }
        None => general.block_for(wait.min(LONGEST_BLOCK)),
    }
}

fn spent(general: &RateLimiter, extra: Option<&RateLimiter>, wait: Duration) {
    let wait = wait.max(SHORTEST_RETRY_WAIT);
    if wait <= RATE_WINDOW + RESET_SKEW {
        general.block_for(wait);
    } else if let Some(extra) = extra {
        extra.block_for(wait.min(LONGEST_BLOCK));
    }
}

fn text(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn integer(value: &Value, name: &str) -> Option<i64> {
    value.get(name).and_then(Value::as_i64)
}

fn flag(value: &Value, name: &str) -> bool {
    value.get(name).and_then(Value::as_bool).unwrap_or(false)
}

fn file(value: &Value) -> Option<RemoteFile> {
    let name = value
        .get("name")
        .or_else(|| value.get("short_name"))
        .and_then(Value::as_str)?;
    Some(RemoteFile {
        id: integer(value, "id")?,
        name: name.to_owned(),
        size: value.get("size").and_then(Value::as_u64).unwrap_or(0),
    })
}

fn download(value: &Value) -> Option<Download> {
    let state = text(value, "download_state").to_ascii_lowercase();
    let failed = FAILED_STATES.iter().any(|prefix| state.starts_with(prefix));
    let files: Vec<RemoteFile> = value
        .get("files")
        .and_then(Value::as_array)
        .map(|files| files.iter().filter_map(file).collect())
        .unwrap_or_default();
    let complete = flag(value, "download_present") || flag(value, "download_finished");
    Some(Download {
        id: integer(value, "id")?,
        hash: text(value, "hash").to_ascii_lowercase(),
        name: text(value, "name"),
        ready: !failed && complete && !files.is_empty(),
        failed,
        files,
    })
}

fn envelope(status: u16, body: &[u8]) -> Result<Value, Error> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return Err(if SUCCESS.contains(&status) {
            Error::Malformed("the TorBox answer is not JSON")
        } else {
            Error::Status(status)
        });
    };
    if value.get("success").and_then(Value::as_bool) == Some(true) {
        return Ok(value
            .get_mut("data")
            .map(Value::take)
            .unwrap_or(Value::Null));
    }
    match value.get("error").and_then(Value::as_str) {
        Some(NOT_CACHED_CODE) => Err(Error::NotCached),
        Some(code) => Err(Error::Api(code.to_owned())),
        None => Err(Error::Status(status)),
    }
}

pub struct TorBox<H> {
    http: Arc<H>,
    endpoints: [RateLimiter; ENDPOINTS],
    uncached: RateLimiter,
    usenet: RateLimiter,
}

impl<H: Http> TorBox<H> {
    pub fn new(http: Arc<H>) -> Self {
        const HOUR: Duration = Duration::from_secs(3600);
        Self {
            http,
            endpoints: std::array::from_fn(|_| limiter(torbox::REQUESTS_PER_WINDOW, RATE_WINDOW)),
            uncached: limiter(torbox::UNCACHED_CREATES_PER_HOUR, HOUR),
            usenet: limiter(torbox::UNCACHED_CREATES_PER_HOUR, HOUR),
        }
    }

    async fn call(
        &self,
        endpoint: Endpoint,
        call: Call,
        extra: Option<&RateLimiter>,
    ) -> Result<Value, Error> {
        let general = &self.endpoints[endpoint as usize];
        for _ in 0..MAX_ATTEMPTS {
            match extra {
                Some(extra) => acquire_all(&[general, extra]).await,
                None => general.acquire().await,
            }
            let reply = self.http.send(call.clone()).await?;
            let wait = reply.retry_after.unwrap_or(DEFAULT_RETRY_AFTER);
            if reply.status == TOO_MANY_REQUESTS {
                let wait = wait.max(SHORTEST_RETRY_WAIT);
                pause(general, extra, wait);
                if wait > MAX_RETRY_WAIT {
                    return Err(Error::RateLimited);
                }
                continue;
            }
            if reply.remaining == Some(EXHAUSTED) {
                spent(general, extra, wait);
            }
            return envelope(reply.status, &reply.body);
        }
        Err(Error::RateLimited)
    }

    pub async fn cached(
        &self,
        hashes: &[InfoHash],
    ) -> Result<HashMap<InfoHash, Vec<RemoteFile>>, Error> {
        let mut found = HashMap::new();
        for batch in hashes.chunks(torbox::CACHE_CHECK_BATCH.max(1)) {
            let list: Vec<String> = batch.iter().map(InfoHash::hex).collect();
            let body = Body {
                bytes: Bytes::from(json!({ "hashes": list }).to_string()),
                content_type: JSON_TYPE.to_owned(),
            };
            let call = Call::post(
                Route::TorBox,
                Endpoint::CheckTorrents.url(),
                body,
                MAX_REPLY_BYTES,
            )
            .query("format", "list")
            .query("list_files", "true");
            let data = self.call(Endpoint::CheckTorrents, call, None).await?;
            let items: Vec<&Value> = match &data {
                Value::Array(items) => items.iter().collect(),
                Value::Object(map) => map.values().collect(),
                _ => Vec::new(),
            };
            for item in items {
                let Some(hash) = item
                    .get("hash")
                    .and_then(Value::as_str)
                    .and_then(InfoHash::parse)
                else {
                    continue;
                };
                let files = item
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|files| {
                        files
                            .iter()
                            .enumerate()
                            .filter_map(|(position, value)| {
                                Some(RemoteFile {
                                    id: i64::try_from(position).ok()?,
                                    name: value.get("name").and_then(Value::as_str)?.to_owned(),
                                    size: value.get("size").and_then(Value::as_u64).unwrap_or(0),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                found.insert(hash, files);
            }
        }
        Ok(found)
    }

    pub async fn downloads(&self, kind: DownloadKind) -> Result<Vec<Download>, Error> {
        let mut found = Vec::new();
        for page in 0..MAX_PAGES {
            let call = Call::get(Route::TorBox, Endpoint::list(kind).url(), MAX_REPLY_BYTES)
                .query("bypass_cache", "true")
                .query("offset", (page * PAGE_SIZE).to_string())
                .query("limit", PAGE_SIZE.to_string());
            let data = self.call(Endpoint::list(kind), call, None).await?;
            let items = data.as_array().map(Vec::as_slice).unwrap_or_default();
            found.extend(items.iter().filter_map(download));
            if items.len() < PAGE_SIZE {
                break;
            }
        }
        Ok(found)
    }

    pub async fn download(&self, kind: DownloadKind, id: i64) -> Result<Option<Download>, Error> {
        let call = Call::get(Route::TorBox, Endpoint::list(kind).url(), MAX_REPLY_BYTES)
            .query("bypass_cache", "true")
            .query("id", id.to_string());
        match self.call(Endpoint::list(kind), call, None).await {
            Ok(Value::Null) => Ok(None),
            Ok(data) => Ok(download(&data)),
            Err(Error::Status(NOT_FOUND)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn created(data: &Value, field: &str) -> Result<i64, Error> {
        integer(data, field).ok_or_else(|| match integer(data, "queued_id") {
            Some(queued) if queued > 0 => Error::Queued(queued),
            _ => Error::Malformed("the created download has no ID"),
        })
    }

    pub async fn create_torrent(&self, hash: InfoHash, cached: bool) -> Result<i64, Error> {
        let mut form = Form::default()
            .text("magnet", hash.magnet())
            .text("seed", DO_NOT_SEED)
            .text("allow_zip", "false");
        if cached {
            form = form.text("add_only_if_cached", "true");
        }
        let call = Call::post(
            Route::TorBox,
            Endpoint::CreateTorrent.url(),
            form.finish(),
            MAX_REPLY_BYTES,
        )
        .timeout(CREATE_TIMEOUT);
        let extra = (!cached).then_some(&self.uncached);
        let data = self.call(Endpoint::CreateTorrent, call, extra).await?;
        Self::created(&data, "torrent_id")
    }

    pub async fn usenet_cached(&self, hashes: &[String]) -> Result<HashSet<String>, Error> {
        let mut found = HashSet::new();
        for batch in hashes.chunks(torbox::CACHE_CHECK_BATCH.max(1)) {
            let body = Body {
                bytes: Bytes::from(json!({ "hashes": batch }).to_string()),
                content_type: JSON_TYPE.to_owned(),
            };
            let call = Call::post(
                Route::TorBox,
                Endpoint::CheckUsenet.url(),
                body,
                MAX_REPLY_BYTES,
            )
            .query("format", "list");
            let data = self.call(Endpoint::CheckUsenet, call, None).await?;
            let items: Vec<&Value> = match &data {
                Value::Array(items) => items.iter().collect(),
                Value::Object(map) => map.values().collect(),
                _ => Vec::new(),
            };
            found.extend(
                items
                    .into_iter()
                    .filter_map(|item| item.get("hash").and_then(Value::as_str))
                    .map(str::to_ascii_lowercase),
            );
        }
        Ok(found)
    }

    pub async fn create_usenet(&self, nzb: Bytes, name: &str, cached: bool) -> Result<i64, Error> {
        let mut form = Form::default()
            .file("file", &format!("{name}.nzb"), NZB_TYPE, nzb)
            .text("name", name);
        if cached {
            form = form.text("add_only_if_cached", "true");
        }
        let call = Call::post(
            Route::TorBox,
            Endpoint::CreateUsenet.url(),
            form.finish(),
            MAX_REPLY_BYTES,
        )
        .timeout(CREATE_TIMEOUT);
        let data = self
            .call(Endpoint::CreateUsenet, call, Some(&self.usenet))
            .await?;
        Self::created(&data, "usenetdownload_id")
    }

    pub async fn link(&self, kind: DownloadKind, id: i64, file: i64) -> Result<String, Error> {
        let call = Call::get(
            Route::TorBoxToken,
            Endpoint::link(kind).url(),
            MAX_REPLY_BYTES,
        )
        .query(id_field(kind), id.to_string())
        .query("file_id", file.to_string())
        .query("zip_link", "false")
        .query("redirect", "false");
        let data = self.call(Endpoint::link(kind), call, None).await?;
        data.as_str()
            .filter(|link| link.starts_with("https://"))
            .map(str::to_owned)
            .ok_or(Error::Malformed("the download link is not an https URL"))
    }

    pub async fn delete(&self, kind: DownloadKind, id: i64) -> Result<(), Error> {
        let mut body = serde_json::Map::new();
        body.insert(id_field(kind).to_owned(), json!(id));
        body.insert("operation".to_owned(), json!("delete"));
        let body = Body {
            bytes: Bytes::from(Value::Object(body).to_string()),
            content_type: JSON_TYPE.to_owned(),
        };
        let endpoint = Endpoint::control(kind);
        let call = Call::post(Route::TorBox, endpoint.url(), body, MAX_REPLY_BYTES);
        self.call(endpoint, call, None).await.map(|_| ())
    }

    pub fn is_duplicate(error: &Error) -> bool {
        matches!(error, Error::Api(code) if code == DUPLICATE_CODE)
    }
}
