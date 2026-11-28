use std::io::Read as _;

use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};

pub struct File {
    pub name: &'static str,
    pub kind: &'static str,
    pub gzip: bool,
    pub tag: &'static str,
    pub bytes: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/web.rs"));

const WEB_ROOT: &str = "/web/";
const INDEX: &str = "index.html";
const GZIP: &str = "gzip";
const LONG_CACHE: &str = "public, max-age=31536000, immutable";
const REVALIDATE: &str = "no-cache";
const LONG_CACHE_MARKERS: [&str; 2] = [".chunk.", ".woff"];

pub fn find(name: &str) -> Option<&'static File> {
    FILES
        .binary_search_by(|file| file.name.cmp(name))
        .ok()
        .map(|index| &FILES[index])
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|coding| {
            let mut parts = coding.split(';').map(str::trim);
            let name = parts.next().unwrap_or_default();
            let refused = parts.any(|parameter| {
                parameter
                    .strip_prefix("q=")
                    .and_then(|quality| quality.parse::<f32>().ok())
                    .is_some_and(|quality| quality <= 0.0)
            });
            (name.eq_ignore_ascii_case(GZIP) || name == "*") && !refused
        })
}

fn cache_control(name: &str) -> &'static str {
    if LONG_CACHE_MARKERS
        .iter()
        .any(|marker| name.contains(marker))
    {
        LONG_CACHE
    } else {
        REVALIDATE
    }
}

fn serve(file: &'static File, headers: &HeaderMap) -> Response {
    let matched = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|tag| tag.trim() == file.tag));
    let mut response = if matched {
        StatusCode::NOT_MODIFIED.into_response()
    } else if file.gzip && accepts_gzip(headers) {
        let mut response = file.bytes.into_response();
        response
            .headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static(GZIP));
        response
    } else if file.gzip {
        let mut plain = Vec::new();
        if flate2::read::GzDecoder::new(file.bytes)
            .read_to_end(&mut plain)
            .is_err()
        {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        plain.into_response()
    } else {
        file.bytes.into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(file.kind));
    headers.insert(header::ETAG, HeaderValue::from_static(file.tag));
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

pub async fn index(headers: HeaderMap) -> Response {
    find(INDEX).map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |file| serve(file, &headers),
    )
}

pub async fn file(Path(name): Path<String>, headers: HeaderMap) -> Response {
    let name = if name.is_empty() { INDEX } else { &name };
    find(name).map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |file| serve(file, &headers),
    )
}
