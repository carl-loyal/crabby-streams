use std::io::Read as _;
use std::sync::{LazyLock, OnceLock};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use crabby_auth::Transport;

use crate::browser;
use crate::jellyfin::Shared;

pub struct File {
    pub name: &'static str,
    pub kind: &'static str,
    pub gzip: bool,
    pub tag: &'static str,
    pub bytes: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/web.rs"));

const WEB_ROOT: &str = "web/";
const INDEX: &str = "index.html";
const GZIP: &str = "gzip";
const ANY_CODING: &str = "*";
const LONG_CACHE: &str = "public, max-age=31536000, immutable";
const REVALIDATE: &str = "no-cache";
const MIN_HASH_LETTERS: usize = 16;
const GZIP_TAG_SUFFIX: &str = "-gzip\"";
const WEAK_PREFIX: &str = "W/";

static DECODED: LazyLock<Vec<OnceLock<Option<Bytes>>>> =
    LazyLock::new(|| FILES.iter().map(|_| OnceLock::new()).collect());

pub fn find(name: &str) -> Option<&'static File> {
    FILES
        .binary_search_by(|file| file.name.cmp(name))
        .ok()
        .map(|index| &FILES[index])
}

fn quality<'a>(mut parameters: impl Iterator<Item = &'a str>) -> f32 {
    parameters
        .find_map(|parameter| parameter.strip_prefix("q="))
        .and_then(|quality| quality.parse::<f32>().ok())
        .unwrap_or(1.0)
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut gzip = None;
    let mut any = None;
    for coding in headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
    {
        let mut parts = coding.split(';').map(str::trim);
        let name = parts.next().unwrap_or_default();
        if name.eq_ignore_ascii_case(GZIP) {
            gzip = Some(quality(parts));
        } else if name == ANY_CODING {
            any = Some(quality(parts));
        }
    }
    gzip.or(any).is_some_and(|quality| quality > 0.0)
}

fn hashed(name: &str) -> bool {
    name.split('.').any(|part| {
        part.len() >= MIN_HASH_LETTERS && part.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn cache_control(name: &str) -> &'static str {
    if hashed(name) { LONG_CACHE } else { REVALIDATE }
}

fn decoded(file: &'static File) -> Option<Bytes> {
    let index = FILES
        .binary_search_by(|candidate| candidate.name.cmp(file.name))
        .ok()?;
    DECODED[index]
        .get_or_init(|| {
            let mut plain = Vec::new();
            flate2::read::GzDecoder::new(file.bytes)
                .read_to_end(&mut plain)
                .ok()?;
            Some(Bytes::from(plain))
        })
        .clone()
}

fn entity_tag(file: &File, gzip: bool) -> String {
    if gzip {
        format!("{}{GZIP_TAG_SUFFIX}", file.tag.trim_end_matches('"'))
    } else {
        file.tag.to_owned()
    }
}

pub fn matches(headers: &HeaderMap, tag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|candidate| {
            candidate == ANY_CODING || candidate.trim_start_matches(WEAK_PREFIX) == tag
        })
}

fn serve(file: &'static File, headers: &HeaderMap) -> Response {
    let gzip = file.gzip && accepts_gzip(headers);
    let tag = entity_tag(file, gzip);
    let mut response = if matches(headers, &tag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else if gzip {
        let mut response = file.bytes.into_response();
        response
            .headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static(GZIP));
        response
    } else if file.gzip {
        let Some(plain) = decoded(file) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        plain.into_response()
    } else {
        file.bytes.into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(file.kind));
    if let Ok(value) = HeaderValue::from_str(&tag) {
        headers.insert(header::ETAG, value);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control(file.name)),
    );
    headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    response
}

pub async fn root() -> Redirect {
    Redirect::to(WEB_ROOT)
}

fn page<T: Transport>(
    auth: &crabby_auth::Auth<T>,
    method: &Method,
    name: &str,
    headers: &HeaderMap,
) -> Response {
    if name == INDEX
        && method == Method::GET
        && let Some(login) = browser::gate(auth, headers)
    {
        return login;
    }
    find(name).map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |file| serve(file, headers),
    )
}

pub async fn index<T: Transport>(
    State(auth): Shared<T>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    page(&auth, &method, INDEX, &headers)
}

pub async fn file<T: Transport>(
    State(auth): Shared<T>,
    method: Method,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let name = if name.is_empty() { INDEX } else { &name };
    page(&auth, &method, name, &headers)
}
