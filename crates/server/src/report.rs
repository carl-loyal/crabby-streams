use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use crabby_meta::ItemKey;
use crabby_store::WatchState;
use serde_json::{Map, Value};

use crate::app::{App, Backend, Viewer};
use crate::items::{self, TICKS_PER_SECOND};
use crate::web;

const MAX_BODY: usize = 256 * 1024;
const PERCENT: i64 = 100;
const PLAYED_PERCENT: i64 = 90;
const RESUME_PERCENT: i64 = 5;
const PRELOAD_PERCENT: i64 = 85;
const PRELOAD_REMAINING: Duration = Duration::from_secs(5 * 60);
const SESSION_KEY: &str = "playsessionid";
const MICROSECONDS_PER_SECOND: i64 = 1_000_000;
const TICKS_PER_MICROSECOND: i64 = TICKS_PER_SECOND / MICROSECONDS_PER_SECOND;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Moment {
    Start,
    Progress,
    Stop,
}

struct Report {
    key: ItemKey,
    position: Option<i64>,
    session: Option<String>,
    failed: bool,
}

fn field<'a>(body: &'a Value, name: &str) -> Option<&'a Value> {
    body.as_object()?
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
        .filter(|value| !value.is_null())
}

fn text<'a>(body: &'a Value, name: &str) -> Option<&'a str> {
    field(body, name)?.as_str()
}

fn report(body: &Value) -> Option<Report> {
    let key = items::key(text(body, "ItemId")?)
        .filter(|key| matches!(key, ItemKey::Movie(_) | ItemKey::Episode { .. }))?;
    let position = field(body, "PositionTicks")
        .and_then(Value::as_i64)
        .map(|ticks| ticks.max(0));
    Some(Report {
        key,
        position,
        session: text(body, "PlaySessionId").map(str::to_owned),
        failed: field(body, "Failed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

async fn read(body: Body) -> Result<Value, StatusCode> {
    let bytes = axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    if bytes.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)
}

fn ticks(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros())
        .unwrap_or(i64::MAX)
        .saturating_mul(TICKS_PER_MICROSECOND)
}

fn share(position: i64, runtime: i64, percent: i64) -> bool {
    i128::from(position) * i128::from(PERCENT) >= i128::from(runtime) * i128::from(percent)
}

fn next_state(
    previous: Option<WatchState>,
    position: i64,
    runtime: Option<i64>,
    moment: Moment,
    now: i64,
) -> WatchState {
    let previous = previous.unwrap_or(WatchState {
        position_ticks: 0,
        played: false,
        play_count: 0,
        last_played: None,
    });
    let runtime = runtime.filter(|runtime| *runtime > 0);
    let finished = runtime.is_some_and(|runtime| share(position, runtime, PLAYED_PERCENT));
    let early = runtime.is_some_and(|runtime| !share(position, runtime, RESUME_PERCENT));
    if moment == Moment::Stop && finished {
        return WatchState {
            position_ticks: 0,
            played: true,
            play_count: previous.play_count.saturating_add(1),
            last_played: Some(now),
        };
    }
    WatchState {
        position_ticks: if early { 0 } else { position },
        played: previous.played,
        play_count: previous.play_count,
        last_played: Some(now),
    }
}

fn near_end(position: i64, runtime: i64) -> bool {
    share(position, runtime, PRELOAD_PERCENT)
        || runtime.saturating_sub(position) <= ticks(PRELOAD_REMAINING)
}

async fn note<B: Backend>(app: &App<B>, viewer: &Viewer, body: Body, moment: Moment) -> Response {
    let body = match read(body).await {
        Ok(body) => body,
        Err(status) => return status.into_response(),
    };
    let Some(report) = report(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let now = web::now();
    if !crate::stream::visible(app, viewer, report.key, now).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let play = report
        .session
        .as_deref()
        .and_then(|id| app.play.session(id, viewer.user.id, now))
        .filter(|play| play.opened.key == report.key);
    let runtime = play
        .as_ref()
        .and_then(|play| play.opened.info.duration)
        .map(ticks);
    if let Some(position) = report.position {
        let id = items::id(report.key);
        let store = app.store();
        let previous = store.watch_state(viewer.user.id, &id).ok().flatten();
        let state = next_state(previous, position, runtime, moment, now);
        if let Err(error) = store.set_watch_state(viewer.user.id, &id, state) {
            eprintln!("{}: the watch state cannot be stored: {error}", crate::NAME);
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        if moment != Moment::Stop
            && let (Some(play), Some(runtime)) = (&play, runtime)
            && near_end(position, runtime)
            && let ItemKey::Episode {
                show,
                season,
                episode,
            } = report.key
            && play.claim_next_preload()
        {
            preload_next(app, viewer, show, season, episode, now);
        }
    }
    if moment == Moment::Stop {
        if report.failed {
            eprintln!(
                "{}: the client reports a failed playback of {}",
                crate::NAME,
                items::id(report.key)
            );
            if let Some(play) = &play {
                app.play.fail(&play.active());
            }
        }
        if let Some(id) = report.session.as_deref() {
            app.play.end(id, viewer.user.id);
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

fn preload_next<B: Backend>(
    app: &App<B>,
    viewer: &Viewer,
    show: u32,
    season: u16,
    episode: u16,
    now: i64,
) {
    let meta = std::sync::Arc::clone(&app.meta);
    let play = std::sync::Arc::clone(&app.play);
    let language = viewer.language;
    let taste = viewer.taste();
    tokio::spawn(async move {
        if let Some(next) = meta.following(show, season, episode, language, now).await {
            play.preload(&meta, next.key(), taste);
        }
    });
}

pub async fn started<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    body: Body,
) -> Response {
    note(&app, &viewer, body, Moment::Start).await
}

pub async fn progress<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    body: Body,
) -> Response {
    note(&app, &viewer, body, Moment::Progress).await
}

pub async fn stopped<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    body: Body,
) -> Response {
    note(&app, &viewer, body, Moment::Stop).await
}

pub async fn ping<B: Backend>(State(app): State<App<B>>, viewer: Viewer, uri: Uri) -> Response {
    if let Some(id) = web::query(&uri).get(SESSION_KEY) {
        app.play.session(id, viewer.user.id, web::now());
    }
    StatusCode::NO_CONTENT.into_response()
}
