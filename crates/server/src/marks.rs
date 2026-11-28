use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use crabby_media::{MediaSegment, SegmentType, chapter_segments};
use crabby_meta::ItemKey;
use serde_json::{Value, json};

use crate::app::{App, Backend, Viewer};
use crate::items::{self, TICKS_PER_SECOND};
use crate::web;

const TYPES_KEY: &str = "includesegmenttypes";
const SEGMENT_MARK: u128 = 0x5e9 << 116;
const MILLISECONDS_PER_SECOND: i64 = 1000;
const TICKS_PER_MILLISECOND: i64 = TICKS_PER_SECOND / MILLISECONDS_PER_SECOND;
const DURATION_TOLERANCE: Duration = Duration::from_secs(5);
const HEX: u32 = 16;
const TYPES: [SegmentType; 4] = [
    SegmentType::Intro,
    SegmentType::Recap,
    SegmentType::Outro,
    SegmentType::Preview,
];

type Params = HashMap<String, String>;

fn milliseconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn encode(duration: Option<Duration>, segments: &[MediaSegment]) -> Arc<[u8]> {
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
    let value = json!({"Duration": duration.map(milliseconds), "Segments": list});
    Arc::from(value.to_string().into_bytes())
}

fn kind(name: &str) -> Option<SegmentType> {
    TYPES
        .into_iter()
        .find(|kind| kind.name().eq_ignore_ascii_case(name))
}

fn decode(data: &[u8]) -> Option<(Option<Duration>, Vec<MediaSegment>)> {
    let value: Value = serde_json::from_slice(data).ok()?;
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
    Some((duration, segments))
}

fn close(first: Option<Duration>, second: Option<Duration>) -> bool {
    match (first, second) {
        (Some(first), Some(second)) => first.abs_diff(second) <= DURATION_TOLERANCE,
        _ => true,
    }
}

async fn found<B: Backend>(app: &App<B>, viewer: &Viewer, key: ItemKey) -> Vec<MediaSegment> {
    let opened = app
        .play
        .latest(viewer.user.id, key)
        .map(|play| Arc::clone(&play.opened))
        .or_else(|| app.play.known(key, viewer.taste()));
    let duration = opened.as_ref().and_then(|opened| opened.info.duration);
    let id = items::id(key);
    let store = app.store();
    if let Some(opened) = &opened {
        let segments = chapter_segments(&opened.info.chapters, duration);
        if !segments.is_empty() {
            let data = encode(duration, &segments);
            if let Err(error) = store.put_segments(&id, data, web::now()) {
                eprintln!("{}: the segments cannot be stored: {error}", crate::NAME);
            }
            return segments;
        }
    }
    match store.segments(&id) {
        Ok(Some(data)) => match decode(&data) {
            Some((stored, segments)) if close(stored, duration) => segments,
            _ => Vec::new(),
        },
        Ok(None) => Vec::new(),
        Err(error) => {
            eprintln!("{}: the segments cannot be read: {error}", crate::NAME);
            Vec::new()
        }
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
        .filter(|segment| {
            wanted
                .as_ref()
                .is_none_or(|wanted| wanted.contains(&segment.kind))
        })
        .enumerate()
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
