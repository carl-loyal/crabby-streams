use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use crabby_config::segments::DURATION_TOLERANCE;
use crabby_media::{MediaSegment, SegmentType, chapter_segments, tidy};
use crabby_meta::{Error, ItemKey, Skip, Timestamp};
use serde_json::{Value, json};

use crate::app::{App, Backend, Viewer};
use crate::items::{self, TICKS_PER_SECOND};
use crate::play::{Opened, Releases};
use crate::web;

const TYPES_KEY: &str = "includesegmenttypes";
const SEGMENT_MARK: u128 = 0x5e9 << 116;
const MILLISECONDS_PER_SECOND: i64 = 1000;
const TICKS_PER_MILLISECOND: i64 = TICKS_PER_SECOND / MILLISECONDS_PER_SECOND;
pub(crate) const RULE_VERSION: u64 = 2;
const HEX: u32 = 16;
const LOOKUP_WAIT: Duration = Duration::from_secs(3);
const RECHECK_SECONDS: i64 = 7 * 24 * 60 * 60;
const TYPES: [SegmentType; 4] = [
    SegmentType::Intro,
    SegmentType::Recap,
    SegmentType::Outro,
    SegmentType::Preview,
];

type Params = HashMap<String, String>;
type Media<B> = <<B as Backend>::Releases as Releases>::Media;

fn milliseconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn whole(duration: Duration) -> Duration {
    Duration::from_millis(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
}

fn rounded(segments: Vec<MediaSegment>) -> Vec<MediaSegment> {
    segments
        .into_iter()
        .map(|segment| MediaSegment {
            start: whole(segment.start),
            end: whole(segment.end),
            ..segment
        })
        .collect()
}

struct Stored {
    duration: Option<Duration>,
    segments: Vec<MediaSegment>,
    checked: Option<i64>,
}

fn encode(
    duration: Option<Duration>,
    segments: &[MediaSegment],
    checked: Option<i64>,
) -> Arc<[u8]> {
    let list: Vec<Value> = segments
        .iter()
        .map(|segment| {
            json!([
                segment.kind.name(),
                milliseconds(segment.start),
                milliseconds(segment.end)
            ])
        })
        .collect();
    let value = json!({
        "Rule": RULE_VERSION,
        "Duration": duration.map(milliseconds),
        "Segments": list,
        "Checked": checked,
    });
    Arc::from(value.to_string().into_bytes())
}

fn kind(name: &str) -> Option<SegmentType> {
    TYPES
        .into_iter()
        .find(|kind| kind.name().eq_ignore_ascii_case(name))
}

fn decode(data: &[u8]) -> Option<Stored> {
    let value: Value = serde_json::from_slice(data).ok()?;
    if value["Rule"].as_u64() != Some(RULE_VERSION) {
        return None;
    }
    let duration = value["Duration"].as_u64().map(Duration::from_millis);
    let segments = value["Segments"]
        .as_array()?
        .iter()
        .filter_map(|entry| {
            Some(MediaSegment {
                kind: kind(entry.get(0)?.as_str()?)?,
                start: Duration::from_millis(entry.get(1)?.as_u64()?),
                end: Duration::from_millis(entry.get(2)?.as_u64()?),
            })
        })
        .collect();
    Some(Stored {
        duration,
        segments,
        checked: value["Checked"].as_i64(),
    })
}

fn close(first: Option<Duration>, second: Option<Duration>) -> bool {
    matches!((first, second), (Some(first), Some(second)) if first.abs_diff(second) <= DURATION_TOLERANCE)
}

fn segment(mark: Timestamp) -> MediaSegment {
    MediaSegment {
        kind: match mark.kind {
            Skip::Intro => SegmentType::Intro,
            Skip::Recap => SegmentType::Recap,
            Skip::Credits => SegmentType::Outro,
            Skip::Preview => SegmentType::Preview,
        },
        start: mark.start,
        end: mark.end,
    }
}

fn stored<B: Backend>(app: &App<B>, id: &str) -> Option<Stored> {
    match app.store().segments(id) {
        Ok(data) => data.as_deref().and_then(decode),
        Err(error) => {
            eprintln!("{}: the segments cannot be read: {error}", crate::NAME);
            None
        }
    }
}

fn store<B: Backend>(app: &App<B>, id: &str, data: Arc<[u8]>) {
    if let Err(error) = app.store().put_segments(id, data, web::now()) {
        eprintln!("{}: the segments cannot be stored: {error}", crate::NAME);
    }
}

async fn looked_up<B: Backend>(
    app: &App<B>,
    key: ItemKey,
    duration: Duration,
    now: i64,
) -> Option<Vec<MediaSegment>> {
    let app = app.clone();
    let lookup = tokio::spawn(async move {
        match app.meta.skips(key, duration, now).await {
            Ok(marks) => {
                let segments = rounded(tidy(marks.into_iter().map(segment).collect(), duration));
                let id = items::id(key);
                let chapters = stored(&app, &id).is_some_and(|stored| {
                    stored.checked.is_none() && close(stored.duration, Some(duration))
                });
                if !chapters {
                    store(
                        &app,
                        &id,
                        encode(Some(whole(duration)), &segments, Some(now)),
                    );
                }
                Some(segments)
            }
            Err(Error::Pending) => stored(&app, &items::id(key))
                .filter(|stored| close(stored.duration, Some(duration)))
                .map(|stored| tidy(stored.segments, duration)),
            Err(Error::RecentlyFailed | Error::Paused) => None,
            Err(error) => {
                eprintln!(
                    "{}: the segment lookup at TheIntroDB failed: {error}",
                    crate::NAME
                );
                None
            }
        }
    });
    tokio::time::timeout(LOOKUP_WAIT, lookup)
        .await
        .ok()?
        .ok()
        .flatten()
}

pub async fn warm<B: Backend>(app: &App<B>, opened: &Opened<Media<B>>) -> Vec<MediaSegment> {
    found_for(app, opened.key, Some(opened)).await
}

async fn found<B: Backend>(app: &App<B>, viewer: &Viewer, key: ItemKey) -> Vec<MediaSegment> {
    let live = app.play.latest(viewer.user.id, key);
    let ended = live.as_ref().map(|play| play.ended());
    let from = live
        .as_ref()
        .and_then(|play| play.starts.iter().max().copied())
        .unwrap_or_default();
    let opened = live
        .map(|play| Arc::clone(&play.opened))
        .or_else(|| app.play.known(key, viewer.taste()));
    let segments = found_for(app, key, opened.as_deref()).await;
    if let Some(opened) = opened {
        let play = Arc::clone(&app.play);
        let targets = segments.clone();
        drop(tokio::spawn(async move {
            let kept = play.keep_title(&opened, (from, false), &targets);
            match ended {
                Some(ended) => {
                    tokio::select! {
                        () = kept => {}
                        () = ended.stopped() => {}
                    }
                }
                None => kept.await,
            }
        }));
    }
    segments
}

async fn found_for<B: Backend>(
    app: &App<B>,
    key: ItemKey,
    opened: Option<&Opened<Media<B>>>,
) -> Vec<MediaSegment> {
    let duration = opened
        .as_ref()
        .and_then(|opened| opened.info.duration)
        .map(whole);
    let id = items::id(key);
    let kept = stored(app, &id);
    if let Some(opened) = &opened {
        let segments = rounded(chapter_segments(&opened.info.chapters, duration));
        if !segments.is_empty() {
            let unchanged = kept.as_ref().is_some_and(|stored| {
                stored.checked.is_none()
                    && stored.duration == duration
                    && stored.segments == segments
            });
            if !unchanged {
                store(app, &id, encode(duration, &segments, None));
            }
            return segments;
        }
    }
    let now = web::now();
    let kept = kept.filter(|stored| close(stored.duration, duration));
    let current = kept.as_ref().is_some_and(|stored| {
        stored
            .checked
            .is_none_or(|checked| now.saturating_sub(checked) < RECHECK_SECONDS)
    });
    if !current
        && let Some(duration) = duration
        && let Some(segments) = looked_up(app, key, duration, now).await
    {
        return segments;
    }
    match (kept, duration) {
        (Some(stored), Some(duration)) => tidy(stored.segments, duration),
        _ => Vec::new(),
    }
}

fn wanted(uri: &Uri) -> Option<Vec<SegmentType>> {
    let asked = web::repeated(uri).remove(TYPES_KEY)?;
    Some(
        asked
            .iter()
            .flat_map(|value| value.split(','))
            .filter_map(|name| kind(name.trim()))
            .collect(),
    )
}

fn segment_id(item: &str, index: usize) -> String {
    let base = u128::from_str_radix(item, HEX).unwrap_or_default();
    let index = u128::try_from(index).unwrap_or_default();
    format!("{:032x}", base ^ SEGMENT_MARK ^ index)
}

pub async fn media_segments<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(params): Path<Params>,
    uri: Uri,
) -> Response {
    let Some(key) = params
        .get("s2")
        .and_then(|id| items::key(id))
        .filter(|key| matches!(key, ItemKey::Movie(_) | ItemKey::Episode { .. }))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !crate::stream::visible(&app, &viewer, key, web::now()).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let item = items::id(key);
    let wanted = wanted(&uri);
    let list: Vec<Value> = found(&app, &viewer, key)
        .await
        .into_iter()
        .enumerate()
        .filter(|(_, segment)| {
            wanted
                .as_ref()
                .is_none_or(|wanted| wanted.contains(&segment.kind))
        })
        .map(|(index, segment)| {
            json!({
                "Id": segment_id(&item, index),
                "ItemId": item,
                "Type": segment.kind.name(),
                "StartTicks": milliseconds(segment.start).saturating_mul(TICKS_PER_MILLISECOND),
                "EndTicks": milliseconds(segment.end).saturating_mul(TICKS_PER_MILLISECOND),
            })
        })
        .collect();
    let count = list.len();
    Json(json!({"Items": list, "TotalRecordCount": count, "StartIndex": 0})).into_response()
}
