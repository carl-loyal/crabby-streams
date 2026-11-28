use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use crabby_meta::{ImageKind, ItemKey, content_type};

use crate::app::{App, Backend, Viewer};
use crate::jellyfin::{self, Binding};
use crate::{items, web};

const TAGGED_CACHE: &str = "public, max-age=31536000, immutable";
const UNTAGGED_CACHE: &str = "private, max-age=86400";
const IMAGE_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; sandbox";
const NO_SNIFF: &str = "nosniff";
const PORTRAIT_WIDTH: u32 = 2;
const PORTRAIT_HEIGHT: u32 = 3;
const WIDE_WIDTH: u32 = 16;
const WIDE_HEIGHT: u32 = 9;
const LOGO_WIDTH: u32 = 4;
const LOGO_HEIGHT: u32 = 1;
const ONLY_INDEX: u32 = 0;
const REPORT_INTERVAL_SECONDS: i64 = 60;
const PNG_SIGNATURE: &[u8] = b"\x89PNG";
const JPEG_SIGNATURE: &[u8] = &[0xFF, 0xD8, 0xFF];
const SVG_TYPE: &str = "image/svg+xml";
const PNG_TYPE: &str = "image/png";
const JPEG_TYPE: &str = "image/jpeg";
const SVG_START: u8 = b'<';

static LAST_REPORT: AtomicI64 = AtomicI64::new(i64::MIN);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Primary,
    Backdrop,
    Logo,
}

const SLOTS: [(&str, Slot); 5] = [
    ("primary", Slot::Primary),
    ("backdrop", Slot::Backdrop),
    ("art", Slot::Backdrop),
    ("thumb", Slot::Backdrop),
    ("logo", Slot::Logo),
];

fn slot(name: &str) -> Option<Slot> {
    SLOTS
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|(_, slot)| *slot)
}

fn served_type(bytes: &[u8], declared: &str) -> Option<&'static str> {
    if bytes.starts_with(PNG_SIGNATURE) {
        return Some(PNG_TYPE);
    }
    if bytes.starts_with(JPEG_SIGNATURE) {
        return Some(JPEG_TYPE);
    }
    let text = bytes.trim_ascii_start();
    (declared == SVG_TYPE && text.first() == Some(&SVG_START)).then_some(SVG_TYPE)
}

fn report(error: &impl std::fmt::Display, now: i64) {
    let last = LAST_REPORT.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= REPORT_INTERVAL_SECONDS
        && LAST_REPORT
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        eprintln!("{}: an image cannot be loaded: {error}", crate::NAME);
    }
}

fn kind(key: ItemKey, slot: Slot) -> Option<ImageKind> {
    match (slot, key) {
        (Slot::Logo, ItemKey::Movie(_) | ItemKey::Show(_)) => Some(ImageKind::Logo),
        (Slot::Backdrop, ItemKey::Movie(_) | ItemKey::Show(_)) => Some(ImageKind::Backdrop),
        (Slot::Primary, ItemKey::Movie(_) | ItemKey::Show(_) | ItemKey::Season { .. }) => {
            Some(ImageKind::Poster)
        }
        (Slot::Primary | Slot::Backdrop, ItemKey::Episode { .. }) => Some(ImageKind::Still),
        (Slot::Primary, ItemKey::Person(_)) => Some(ImageKind::Profile),
        _ => None,
    }
}

const fn ratio(kind: ImageKind) -> (u32, u32) {
    match kind {
        ImageKind::Poster | ImageKind::Profile => (PORTRAIT_WIDTH, PORTRAIT_HEIGHT),
        ImageKind::Backdrop | ImageKind::Still => (WIDE_WIDTH, WIDE_HEIGHT),
        ImageKind::Logo => (LOGO_WIDTH, LOGO_HEIGHT),
    }
}

fn width(kind: ImageKind, query: &HashMap<String, String>) -> Option<u32> {
    let number = |name: &str| -> Option<u32> {
        query
            .get(name)?
            .split('.')
            .next()?
            .parse()
            .ok()
            .filter(|value| *value > 0)
    };
    let (across, down) = ratio(kind);
    let across_from = |height: u32| height.saturating_mul(across).div_ceil(down);
    let fill = [number("fillwidth"), number("fillheight").map(across_from)];
    if let Some(width) = fill.into_iter().flatten().max() {
        return Some(width);
    }
    let bound = [
        number("width").or_else(|| number("maxwidth")),
        number("height")
            .or_else(|| number("maxheight"))
            .map(across_from),
    ];
    bound.into_iter().flatten().min()
}

async fn lookup<B: Backend>(
    app: &App<B>,
    viewer: &Viewer,
    key: ItemKey,
    slot: Slot,
) -> Option<String> {
    let meta = &app.meta;
    let language = viewer.language;
    let now = web::now();
    if let Some(title) = key.show().map(ItemKey::Show).or(match key {
        ItemKey::Movie(_) => Some(key),
        _ => None,
    }) && meta
        .summary(title, language, now)
        .await
        .ok()
        .is_none_or(|summary| summary.anime && !viewer.anime)
    {
        return None;
    }
    match key {
        ItemKey::Movie(_) | ItemKey::Show(_) => {
            let details = meta.details(key, language, now).await.ok()?;
            let images = &details.summary.images;
            match slot {
                Slot::Primary => images.poster.clone(),
                Slot::Backdrop => images.backdrop.clone(),
                Slot::Logo => images.logo.clone(),
            }
        }
        ItemKey::Season { show, season } => meta
            .details(ItemKey::Show(show), language, now)
            .await
            .ok()?
            .seasons
            .iter()
            .find(|candidate| candidate.number == season)?
            .poster
            .clone(),
        ItemKey::Episode {
            show,
            season,
            episode,
        } => {
            meta.episode(show, season, episode, language, now)
                .await
                .ok()?
                .still
        }
        ItemKey::Person(id) => meta.person(id, language, now).await.ok()?.profile.clone(),
        _ => None,
    }
}

fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

struct Wanted {
    item: String,
    slot: String,
    index: Option<String>,
    tag: Option<String>,
    max_width: Option<String>,
    max_height: Option<String>,
}

async fn image<B: Backend>(
    app: &App<B>,
    wanted: Wanted,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response {
    let (Some(key), Some(slot)) = (items::key(&wanted.item), slot(&wanted.slot)) else {
        return not_found();
    };
    let Some(kind) = kind(key, slot) else {
        return not_found();
    };
    if wanted
        .index
        .as_deref()
        .is_some_and(|index| index.parse::<u32>() != Ok(ONLY_INDEX))
    {
        return not_found();
    }
    let mut query = web::query(uri);
    for (name, value) in [
        ("maxwidth", wanted.max_width),
        ("maxheight", wanted.max_height),
    ] {
        if let Some(value) = value {
            query.entry(name.to_owned()).or_insert(value);
        }
    }
    let tag = wanted
        .tag
        .or_else(|| query.get("tag").cloned())
        .filter(|tag| content_type(tag).is_some());
    let tagged = tag.is_some();
    let file = match tag {
        Some(tag) => tag,
        None => {
            let Some((user, _)) = jellyfin::authenticated(&app.auth, headers, uri, Binding::Token)
            else {
                return not_found();
            };
            let viewer = Viewer::new(user);
            let Some(path) = lookup(app, &viewer, key, slot).await else {
                return not_found();
            };
            items::tag(&path)
        }
    };
    let Some(declared) = content_type(&file) else {
        return not_found();
    };
    let etag = format!("\"{file}\"");
    let mut response = if crate::webui::matches(headers, &etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let now = web::now();
        match app
            .meta
            .image(kind, &file, width(kind, &query), !tagged, now)
            .await
        {
            Ok(Some(bytes)) => {
                let Some(served) = served_type(&bytes, declared) else {
                    return not_found();
                };
                let mut response = bytes.into_response();
                response
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static(served));
                response
            }
            Ok(None) => return not_found(),
            Err(error) => {
                report(&error, now);
                return not_found();
            }
        }
    };
    let response_headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&etag) {
        response_headers.insert(header::ETAG, value);
    }
    response_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if tagged { TAGGED_CACHE } else { UNTAGGED_CACHE }),
    );
    response_headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(IMAGE_POLICY),
    );
    response_headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static(NO_SNIFF),
    );
    response
}

pub async fn primary<B: Backend>(
    State(app): State<App<B>>,
    Path((item, slot)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let wanted = Wanted {
        item,
        slot,
        index: None,
        tag: None,
        max_width: None,
        max_height: None,
    };
    image(&app, wanted, &uri, &headers).await
}

pub async fn indexed<B: Backend>(
    State(app): State<App<B>>,
    Path((item, slot, index)): Path<(String, String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let wanted = Wanted {
        item,
        slot,
        index: Some(index),
        tag: None,
        max_width: None,
        max_height: None,
    };
    image(&app, wanted, &uri, &headers).await
}

type LongPath = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
);

pub async fn long<B: Backend>(
    State(app): State<App<B>>,
    Path((item, slot, index, tag, _, max_width, max_height, _, _)): Path<LongPath>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let wanted = Wanted {
        item,
        slot,
        index: Some(index),
        tag: Some(tag),
        max_width: Some(max_width),
        max_height: Some(max_height),
    };
    image(&app, wanted, &uri, &headers).await
}
