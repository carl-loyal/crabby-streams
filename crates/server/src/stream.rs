use std::collections::HashMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use crabby_config::media;
use crabby_media::{Kind, Segments, TextFormat, master_playlist, media_playlist, variant};
use crabby_meta::ItemKey;
use crabby_pipeline::{Feed, Upstream};

use crate::app::{App, Backend, MediaViewer, Viewer};
use crate::external;
use crate::items;
use crate::play::{Opened, Play, Streaming};
use crate::playback;
use crate::web;

type Media<B> = <<B as Backend>::Releases as crate::play::Releases>::Media;
type Served<B> = (Arc<Opened<Media<B>>>, Streaming);

const SESSION_KEY: &str = "playsessionid";
const PLAYLIST_TYPE: &str = "application/vnd.apple.mpegurl";
const TS_TYPE: &str = "video/mp2t";
const MP4_TYPE: &str = "video/mp4";
const BINARY_TYPE: &str = "application/octet-stream";
const TEXT_CHARSET: &str = "; charset=utf-8";
const BYTES_UNIT: &str = "bytes";
const RANGE_PREFIX: &str = "bytes=";
const INIT_SEGMENT: i64 = -1;
const TS_EXTENSION: &str = "ts";
const MP4_EXTENSION: &str = "mp4";
const IMAGE_SUBTITLES: [&str; 3] = ["sup", "pgssub", "pgs"];
const FONT_TYPES: [&str; 14] = [
    "application/x-truetype-font",
    "application/x-font-ttf",
    "application/x-font-truetype",
    "application/x-font-otf",
    "application/x-font-opentype",
    "application/vnd.ms-opentype",
    "application/font-sfnt",
    "application/font-woff",
    "font/ttf",
    "font/otf",
    "font/sfnt",
    "font/woff",
    "font/woff2",
    "font/collection",
];
const NO_SNIFF: &str = "nosniff";
pub(crate) const TICKS_PER_MICROSECOND: u64 = 10;
const CONTAINER_TYPES: [(&str, &str); 7] = [
    ("mkv", "video/x-matroska"),
    ("matroska", "video/x-matroska"),
    ("webm", "video/webm"),
    ("mp4", MP4_TYPE),
    ("m4v", MP4_TYPE),
    ("ts", TS_TYPE),
    ("avi", "video/x-msvideo"),
];

type Params = HashMap<String, String>;

fn param<'a>(params: &'a Params, name: &str) -> Option<&'a str> {
    params.get(name).map(String::as_str)
}

fn playable(id: Option<&str>) -> Option<ItemKey> {
    items::key(id?).filter(|key| matches!(key, ItemKey::Movie(_) | ItemKey::Episode { .. }))
}

pub async fn visible<B: Backend>(app: &App<B>, viewer: &Viewer, key: ItemKey, now: i64) -> bool {
    let title = match key {
        ItemKey::Episode { show, .. } => ItemKey::Show(show),
        _ => key,
    };
    let shown = matches!(
        app.meta.summary(title, viewer.language, now).await,
        Ok(summary) if !summary.anime || viewer.anime
    );
    match key {
        ItemKey::Episode {
            show,
            season,
            episode,
        } if shown => app
            .meta
            .episode(show, season, episode, viewer.language, now)
            .await
            .is_ok(),
        _ => shown,
    }
}

fn own_session<B: Backend>(
    app: &App<B>,
    viewer: &Viewer,
    key: ItemKey,
    query: &HashMap<String, String>,
) -> Option<Arc<Play<Media<B>>>> {
    let id = query.get(SESSION_KEY)?;
    app.play
        .session_of(id, viewer.user.id, Some(key), web::now())
}

async fn resumed<B: Backend>(
    app: &App<B>,
    play: &Play<Media<B>>,
    now: i64,
) -> Result<Arc<Opened<Media<B>>>, StatusCode> {
    app.play.resume(play, now).await.map_err(|error| {
        eprintln!("{}: the item cannot be opened again: {error}", crate::NAME);
        StatusCode::NOT_FOUND
    })
}

async fn opened<B: Backend>(
    app: &App<B>,
    viewer: &Viewer,
    key: ItemKey,
    uri: &Uri,
) -> Result<Served<B>, StatusCode> {
    let now = web::now();
    let query = web::query(uri);
    if let Some(play) = own_session(app, viewer, key, &query) {
        let opened = if play.opened.expired() {
            resumed(app, &play, now).await?
        } else {
            Arc::clone(&play.opened)
        };
        return Ok((opened, play.streaming()));
    }
    if let Some(play) = app.play.latest(viewer.user.id, key) {
        if play.opened.fresh(now) {
            app.play.used(&play, now);
            return Ok((Arc::clone(&play.opened), play.streaming()));
        }
        match resumed(app, &play, now).await {
            Ok(opened) => return Ok((opened, play.streaming())),
            Err(_) if play.is_lost() && play.stale(now) => {}
            Err(status) => return Err(status),
        }
    }
    if !visible(app, viewer, key, now).await {
        return Err(StatusCode::NOT_FOUND);
    }
    app.play
        .open(&app.meta, key, viewer.taste(), now)
        .await
        .map_err(|error| {
            eprintln!("{}: the item cannot be opened: {error}", crate::NAME);
            StatusCode::NOT_FOUND
        })
}

struct Held<S> {
    feed: S,
    _streaming: Streaming,
}

impl<S: futures_core::Stream + Unpin> futures_core::Stream for Held<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.feed).poll_next(context)
    }
}

async fn session<B: Backend>(
    app: &App<B>,
    viewer: &Viewer,
    key: ItemKey,
    uri: &Uri,
) -> Result<Arc<Play<Media<B>>>, StatusCode> {
    own_session(app, viewer, key, &web::query(uri)).ok_or(StatusCode::NOT_FOUND)
}

enum Wanted {
    Whole,
    Part(u64, u64),
    Unsatisfiable,
}

fn wanted_range(headers: &HeaderMap, size: u64) -> Wanted {
    let Some(text) = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .and_then(|value| {
            value
                .get(..RANGE_PREFIX.len())
                .filter(|unit| unit.eq_ignore_ascii_case(RANGE_PREFIX))
                .and_then(|_| value.get(RANGE_PREFIX.len()..))
        })
    else {
        return Wanted::Whole;
    };
    if text.contains(',') {
        return Wanted::Whole;
    }
    let Some((first, last)) = text.split_once('-') else {
        return Wanted::Whole;
    };
    let (first, last) = (first.trim(), last.trim());
    let parsed = |value: &str| value.parse::<u64>().ok();
    match (first.is_empty(), last.is_empty()) {
        (true, false) => match parsed(last) {
            Some(0) => Wanted::Unsatisfiable,
            Some(length) if size > 0 => Wanted::Part(size - length.min(size), size),
            Some(_) => Wanted::Unsatisfiable,
            None => Wanted::Whole,
        },
        (false, _) => {
            let Some(start) = parsed(first) else {
                return Wanted::Whole;
            };
            let end = if last.is_empty() {
                size
            } else {
                match parsed(last) {
                    Some(last) if last >= start => last.saturating_add(1).min(size),
                    _ => return Wanted::Whole,
                }
            };
            if start < size {
                Wanted::Part(start, end)
            } else {
                Wanted::Unsatisfiable
            }
        }
        (true, true) => Wanted::Whole,
    }
}

fn container_type(info: &crabby_media::MediaInfo) -> &'static str {
    let names = crabby_media::container_names(&info.format);
    names
        .iter()
        .find_map(|name| {
            CONTAINER_TYPES
                .iter()
                .find(|(container, _)| container == name)
                .map(|(_, kind)| *kind)
        })
        .unwrap_or(BINARY_TYPE)
}

fn header_value(text: &str) -> HeaderValue {
    HeaderValue::from_str(text).unwrap_or_else(|_| HeaderValue::from_static(BINARY_TYPE))
}

fn bytes(kind: &str, data: Bytes) -> Response {
    (
        [
            (header::CONTENT_TYPE, header_value(kind)),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static(NO_SNIFF),
            ),
        ],
        data,
    )
        .into_response()
}

fn passed_on(uri: &Uri) -> String {
    uri.query().unwrap_or_default().replace('"', "%22")
}

fn font_type(kind: &str) -> Option<&'static str> {
    let essence = kind.split(';').next().unwrap_or_default().trim();
    FONT_TYPES
        .iter()
        .find(|known| known.eq_ignore_ascii_case(essence))
        .copied()
}

pub async fn direct<B: Backend>(
    State(app): State<App<B>>,
    MediaViewer(viewer): MediaViewer,
    Path(params): Path<Params>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(key) = playable(param(&params, "s2")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (opened, streaming) = match opened(&app, &viewer, key, &uri).await {
        Ok(served) => served,
        Err(status) => return status.into_response(),
    };
    let size = opened.upstream.size();
    let (status, start, end) = match wanted_range(&headers, size) {
        Wanted::Whole => (StatusCode::OK, 0, size),
        Wanted::Part(start, end) => (StatusCode::PARTIAL_CONTENT, start, end),
        Wanted::Unsatisfiable => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("{BYTES_UNIT} */{size}"))],
            )
                .into_response();
        }
    };
    let body = if method == Method::HEAD || start == end {
        Body::empty()
    } else {
        let playback = Arc::clone(&app.play);
        let failed = Arc::clone(&opened);
        let feed = Feed::start(
            Arc::clone(&opened.upstream),
            Some(Arc::clone(&opened.spans)),
            start,
            end,
            media::READ_AHEAD_BYTES,
        )
        .on_failure(move |error| playback.note(&failed, error));
        Body::from_stream(Held {
            feed,
            _streaming: streaming,
        })
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let response_headers = response.headers_mut();
    response_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static(BYTES_UNIT));
    response_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(container_type(&opened.info)),
    );
    response_headers.insert(header::CONTENT_LENGTH, HeaderValue::from(end - start));
    if status == StatusCode::PARTIAL_CONTENT {
        response_headers.insert(
            header::CONTENT_RANGE,
            header_value(&format!(
                "{BYTES_UNIT} {start}-{}/{size}",
                end.saturating_sub(1)
            )),
        );
    }
    response
}

fn extension(segments: Segments) -> &'static str {
    match segments {
        Segments::Ts => TS_EXTENSION,
        Segments::Fmp4 => MP4_EXTENSION,
    }
}

fn segment_type(segments: Segments) -> &'static str {
    match segments {
        Segments::Ts => TS_TYPE,
        Segments::Fmp4 => MP4_TYPE,
    }
}

pub async fn master<B: Backend>(
    State(app): State<App<B>>,
    MediaViewer(viewer): MediaViewer,
    Path(params): Path<Params>,
    uri: Uri,
) -> Response {
    let Some(key) = playable(param(&params, "s2")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let play = match session(&app, &viewer, key, &uri).await {
        Ok(play) => play,
        Err(status) => return status.into_response(),
    };
    let Some(output) = &play.decision.output else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(found) = variant(&play.opened.info, output).filter(|_| !play.starts.is_empty()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let query = passed_on(&uri);
    let text = master_playlist(&found, &format!("main.m3u8?{query}"));
    bytes(PLAYLIST_TYPE, Bytes::from(text))
}

pub async fn main_playlist<B: Backend>(
    State(app): State<App<B>>,
    MediaViewer(viewer): MediaViewer,
    Path(params): Path<Params>,
    uri: Uri,
) -> Response {
    let Some(key) = playable(param(&params, "s2")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let play = match session(&app, &viewer, key, &uri).await {
        Ok(play) => play,
        Err(status) => return status.into_response(),
    };
    let (Some(output), Some(duration)) = (&play.decision.output, play.opened.info.duration) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if play.starts.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let query = passed_on(&uri);
    let kind = extension(output.segments);
    let text = media_playlist(
        &play.starts,
        duration,
        output.segments,
        &format!("hls1/main/{INIT_SEGMENT}.{MP4_EXTENSION}?{query}"),
        |index| format!("hls1/main/{index}.{kind}?{query}"),
    );
    bytes(PLAYLIST_TYPE, Bytes::from(text))
}

pub async fn segment<B: Backend>(
    State(app): State<App<B>>,
    MediaViewer(viewer): MediaViewer,
    Path(params): Path<Params>,
    uri: Uri,
) -> Response {
    let Some(key) = playable(param(&params, "s2")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some((index, kind)) = param(&params, "s5").and_then(|name| name.split_once('.')) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(index) = index.parse::<i64>() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let play = match session(&app, &viewer, key, &uri).await {
        Ok(play) => play,
        Err(status) => return status.into_response(),
    };
    let Some(output) = &play.decision.output else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let segments = output.segments;
    let found = if index == INIT_SEGMENT {
        if segments != Segments::Fmp4 || !kind.eq_ignore_ascii_case(MP4_EXTENSION) {
            return StatusCode::NOT_FOUND.into_response();
        }
        app.play.init(&play).await
    } else {
        let Ok(index) = usize::try_from(index) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if !kind.eq_ignore_ascii_case(extension(segments)) {
            return StatusCode::NOT_FOUND.into_response();
        }
        app.play.segment(&play, index).await
    };
    match found {
        Ok(Some(data)) => bytes(segment_type(segments), data),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            eprintln!("{}: a segment failed: {error}", crate::NAME);
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn same_source(params: &Params, key: ItemKey) -> bool {
    param(params, "s3")
        .and_then(items::key)
        .is_some_and(|source| source == key)
}

pub async fn subtitle<B: Backend>(
    State(app): State<App<B>>,
    MediaViewer(viewer): MediaViewer,
    Path(params): Path<Params>,
    uri: Uri,
) -> Response {
    let Some(key) = playable(param(&params, "s2")).filter(|key| same_source(&params, *key)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (ticks, format) = match param(&params, "s7") {
        Some(format) => (
            param(&params, "s6").and_then(|ticks| ticks.parse::<u64>().ok()),
            format,
        ),
        None => (Some(0), param(&params, "s6").unwrap_or_default()),
    };
    let (Some(ticks), Some(index)) = (
        ticks,
        param(&params, "s5").and_then(|index| index.parse::<usize>().ok()),
    ) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (opened, _streaming) = match opened(&app, &viewer, key, &uri).await {
        Ok(served) => served,
        Err(status) => return status.into_response(),
    };
    if index == external::index(&opened.info) {
        let Some(text_format) = TextFormat::from_name(format) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        return match app
            .subtitles
            .script(&app.meta, &opened, viewer.language, web::now())
            .await
        {
            Ok(script) => {
                let shift = Duration::from_micros(ticks / TICKS_PER_MICROSECOND);
                let data = crabby_media::render(&script, text_format, shift);
                bytes(&format!("{}{TEXT_CHARSET}", text_format.mime_type()), data)
            }
            Err(error) => {
                eprintln!("{}: an external subtitle failed: {error}", crate::NAME);
                match playback::embedded_fallback(&opened, &viewer) {
                    Some(fallback) => embedded(&app, &opened, fallback, format, ticks).await,
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }
        };
    }
    embedded(&app, &opened, index, format, ticks).await
}

async fn embedded<B: Backend>(
    app: &App<B>,
    opened: &Arc<Opened<Media<B>>>,
    index: usize,
    format: &str,
    ticks: u64,
) -> Response {
    let Some(text) = opened
        .info
        .streams
        .iter()
        .find_map(|stream| match &stream.kind {
            Kind::Subtitle(subtitle) if stream.index == index => Some(subtitle.text),
            _ => None,
        })
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if IMAGE_SUBTITLES
        .iter()
        .any(|name| format.eq_ignore_ascii_case(name))
    {
        if text {
            return StatusCode::NOT_FOUND.into_response();
        }
        return match app.play.image_subtitle(opened, index).await {
            Ok(data) => bytes(BINARY_TYPE, data),
            Err(error) => {
                eprintln!("{}: an image subtitle failed: {error}", crate::NAME);
                StatusCode::NOT_FOUND.into_response()
            }
        };
    }
    let Some(format) = TextFormat::from_name(format).filter(|_| text) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match app.play.script(opened, index).await {
        Ok(script) => {
            let shift = Duration::from_micros(ticks / TICKS_PER_MICROSECOND);
            let data = crabby_media::render(&script, format, shift);
            bytes(&format!("{}{TEXT_CHARSET}", format.mime_type()), data)
        }
        Err(error) => {
            eprintln!("{}: a subtitle failed: {error}", crate::NAME);
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

pub async fn attachment<B: Backend>(
    State(app): State<App<B>>,
    MediaViewer(viewer): MediaViewer,
    Path(params): Path<Params>,
    uri: Uri,
) -> Response {
    let Some(key) = playable(param(&params, "s2")).filter(|key| same_source(&params, *key)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(index) = param(&params, "s5").and_then(|index| index.parse::<usize>().ok()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (opened, _streaming) = match opened(&app, &viewer, key, &uri).await {
        Ok(served) => served,
        Err(status) => return status.into_response(),
    };
    let Some(kind) = opened
        .info
        .streams
        .iter()
        .find_map(|stream| match &stream.kind {
            Kind::Attachment(attachment) if stream.index == index => Some(
                attachment
                    .mime_type
                    .as_deref()
                    .and_then(font_type)
                    .unwrap_or(BINARY_TYPE)
                    .to_owned(),
            ),
            _ => None,
        })
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match app.play.attachment(&opened, index).await {
        Ok(Some(data)) => bytes(&kind, data),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            eprintln!("{}: an attachment failed: {error}", crate::NAME);
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

const BITRATE_TEST_DEFAULT_BYTES: usize = 102_400;
const BITRATE_TEST_MAX_BYTES: usize = 100_000_000;
const SIZE_PARAMETER: &str = "size";
const ZERO_BLOCK_BYTES: usize = 64 * 1024;
const OCTET_STREAM: &str = "application/octet-stream";

static ZERO_BLOCK: [u8; ZERO_BLOCK_BYTES] = [0; ZERO_BLOCK_BYTES];

struct Zeros {
    left: usize,
}

impl futures_core::Stream for Zeros {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.left == 0 {
            return Poll::Ready(None);
        }
        let length = self.left.min(ZERO_BLOCK_BYTES);
        self.left -= length;
        Poll::Ready(Some(Ok(Bytes::from_static(&ZERO_BLOCK).slice(..length))))
    }
}

pub async fn bitrate_test(_viewer: Viewer, uri: Uri) -> Response {
    let size = match web::query(&uri).remove(SIZE_PARAMETER) {
        None => BITRATE_TEST_DEFAULT_BYTES,
        Some(text) => match text.parse::<usize>() {
            Ok(size) if (1..=BITRATE_TEST_MAX_BYTES).contains(&size) => size,
            _ => return StatusCode::BAD_REQUEST.into_response(),
        },
    };
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(OCTET_STREAM)),
            (header::CONTENT_LENGTH, HeaderValue::from(size)),
        ],
        Body::from_stream(Zeros { left: size }),
    )
        .into_response()
}
