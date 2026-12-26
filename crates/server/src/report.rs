use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use crabby_config::{AnimeAudio, Language};
use crabby_meta::ItemKey;
use crabby_sources::Taste;
use crabby_store::WatchState;
use serde_json::{Map, Value};

use crate::app::{App, Backend, Viewer};
use crate::items::{self, TICKS_PER_SECOND};
use crate::play::{Keep, Opened, Play, Releases};
use crate::web;

type Media<B> = <<B as Backend>::Releases as Releases>::Media;

const MAX_BODY: usize = 256 * 1024;
const PERCENT: i64 = 100;
const PLAYED_PERCENT: i64 = 90;
const RESUME_PERCENT: i64 = 5;
const PRELOAD_PERCENT: i64 = 85;
const PRELOAD_REMAINING: Duration = Duration::from_secs(5 * 60);
const SESSION_KEY: &str = "playsessionid";
const LATE_REPORT_SECONDS: i64 = 10;
const SECONDS_PER_MINUTE: i64 = 60;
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
        .map_err(|error| crate::listen::body_status(&error))?;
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

fn late(previous: Option<&WatchState>, moment: Moment, now: i64) -> bool {
    moment != Moment::Start
        && previous.is_some_and(|state| {
            state.played
                && state.position_ticks == 0
                && state.last_played.is_some_and(|played| {
                    (0..LATE_REPORT_SECONDS).contains(&now.saturating_sub(played))
                })
        })
}

#[derive(Clone, Copy)]
struct Runtimes {
    file: Option<i64>,
    listed: Option<i64>,
}

impl Runtimes {
    fn best(self) -> Option<i64> {
        self.file.or(self.listed)
    }
}

fn positive(runtime: Option<i64>) -> Option<i64> {
    runtime.filter(|runtime| *runtime > 0)
}

fn next_state(
    previous: Option<WatchState>,
    position: Option<i64>,
    runtimes: Runtimes,
    moment: Moment,
    now: i64,
) -> WatchState {
    let previous = previous.unwrap_or_default();
    let runtime_ticks = positive(runtimes.file).or(positive(previous.runtime_ticks));
    let runtime = runtime_ticks.or(positive(runtimes.listed));
    let finished = match position {
        Some(position) => runtime.is_some_and(|runtime| share(position, runtime, PLAYED_PERCENT)),
        None => true,
    };
    let position = position.unwrap_or(0);
    let early = runtime.is_some_and(|runtime| !share(position, runtime, RESUME_PERCENT));
    if moment == Moment::Stop && finished {
        return WatchState {
            position_ticks: 0,
            played: true,
            play_count: previous.play_count.saturating_add(1),
            last_played: Some(now),
            runtime_ticks,
        };
    }
    WatchState {
        position_ticks: if early { 0 } else { position },
        played: previous.played,
        play_count: previous.play_count,
        last_played: Some(now),
        runtime_ticks,
    }
}

fn near_end(position: i64, runtime: i64) -> bool {
    share(position, runtime, PRELOAD_PERCENT)
        || runtime.saturating_sub(position) <= ticks(PRELOAD_REMAINING)
}

async fn known_runtime<B: Backend>(
    app: &App<B>,
    viewer: &Viewer,
    key: ItemKey,
    now: i64,
) -> Option<i64> {
    let minutes = match key {
        ItemKey::Episode {
            show,
            season,
            episode,
        } => {
            app.meta
                .episode(show, season, episode, viewer.language, now)
                .await
                .ok()?
                .runtime_minutes
        }
        _ => {
            app.meta
                .details(key, viewer.language, now)
                .await
                .ok()?
                .runtime_minutes
        }
    }?;
    Some(
        i64::from(minutes)
            .saturating_mul(SECONDS_PER_MINUTE)
            .saturating_mul(TICKS_PER_SECOND),
    )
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
    let play = match report.session.as_deref() {
        Some(id) => app
            .play
            .session_of(id, viewer.user.id, Some(report.key), now),
        None => app.play.latest(viewer.user.id, report.key).inspect(|play| {
            if !play.is_lost() {
                app.play.used(play, now);
            }
        }),
    };
    if play.is_none() && !crate::stream::visible(app, viewer, report.key, now).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let runtimes = match play.as_ref().and_then(|play| play.active().info.duration) {
        Some(duration) => Runtimes {
            file: Some(ticks(duration)),
            listed: None,
        },
        None => Runtimes {
            file: None,
            listed: known_runtime(app, viewer, report.key, now).await,
        },
    };
    let recorded = report.position.is_some() || moment == Moment::Stop;
    let stored = {
        let _serial = app.play.report_lock();
        let ended = report
            .session
            .as_deref()
            .is_some_and(|id| app.play.has_ended(id));
        if ended && moment != Moment::Stop {
            return StatusCode::NO_CONTENT.into_response();
        }
        let stored = if recorded && !report.failed {
            record(app, viewer, &report, runtimes, moment, now)
        } else {
            Ok(None)
        };
        if moment == Moment::Stop
            && let (Some(id), Some(_)) = (report.session.as_deref(), &play)
        {
            app.play.end(id, viewer.user.id);
        }
        stored
    };
    let state = match stored {
        Ok(state) => state,
        Err(error) => {
            eprintln!("{}: the watch state cannot be stored: {error}", crate::NAME);
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    if moment == Moment::Stop
        && let Some(state) = &state
    {
        warm_lists(app, viewer, report.key, state);
    }
    if moment != Moment::Stop
        && let (Some(play), Some(runtime), Some(position)) =
            (&play, runtimes.best(), report.position)
        && near_end(position, runtime)
        && let ItemKey::Episode {
            show,
            season,
            episode,
        } = report.key
        && play.claim_next_preload()
    {
        warm_next(
            app,
            Wish::of(viewer),
            (show, season, episode),
            Some(Arc::clone(play)),
        );
    }
    if moment == Moment::Stop && report.failed {
        eprintln!(
            "{}: the client reports a failed playback of {}",
            crate::NAME,
            items::id(report.key)
        );
    }
    StatusCode::NO_CONTENT.into_response()
}

fn record<B: Backend>(
    app: &App<B>,
    viewer: &Viewer,
    report: &Report,
    runtimes: Runtimes,
    moment: Moment,
    now: i64,
) -> Result<Option<WatchState>, crabby_store::Error> {
    let id = items::id(report.key);
    let store = app.store();
    let previous = store.watch_state(viewer.user.id, &id)?;
    if late(previous.as_ref(), moment, now) {
        return Ok(None);
    }
    let state = next_state(previous, report.position, runtimes, moment, now);
    store.set_watch_state(viewer.user.id, &id, state)?;
    Ok(Some(state))
}

#[derive(Clone, Copy)]
struct Wish {
    taste: Taste,
    language: Language,
    anime_audio: AnimeAudio,
}

impl Wish {
    fn of(viewer: &Viewer) -> Self {
        Self {
            taste: viewer.taste(),
            language: viewer.language,
            anime_audio: viewer.anime_audio,
        }
    }
}

async fn extras<B: Backend>(
    app: &App<B>,
    wish: Wish,
    opened: &Arc<Opened<Media<B>>>,
    position: Duration,
) {
    let segments = crate::marks::warm(app, opened).await;
    let subtitle = async {
        if !app.subtitles.has_sources() {
            return;
        }
        if crate::playback::wants_external(opened, wish.language, wish.anime_audio) {
            drop(
                app.subtitles
                    .script(&app.meta, opened, wish.language, web::now())
                    .await,
            );
        } else {
            app.subtitles
                .survey(&app.meta, opened, wish.language, web::now())
                .await;
        }
    };
    tokio::join!(
        subtitle,
        app.play.keep_title(opened, (position, true), &segments)
    );
}

fn warmed<B: Backend>(app: &App<B>, wish: Wish, key: ItemKey, position: Duration) -> bool {
    let Some(task) = app
        .play
        .preload(&app.meta, key, wish.taste, Keep::Disk(position))
    else {
        return false;
    };
    let app = app.clone();
    tokio::spawn(async move {
        if let Ok(opened) = task.await {
            extras(&app, wish, &opened, position).await;
        }
    });
    true
}

fn warm_next<B: Backend>(
    app: &App<B>,
    wish: Wish,
    (show, season, episode): (u32, u16, u16),
    play: Option<Arc<Play<Media<B>>>>,
) {
    let app = app.clone();
    let now = web::now();
    tokio::spawn(async move {
        let next = app
            .meta
            .following(show, season, episode, wish.language, now)
            .await;
        let refused = next.is_some_and(|next| !warmed(&app, wish, next.key(), Duration::ZERO));
        if refused && let Some(play) = play {
            play.return_next_preload();
        }
    });
}

fn warm_lists<B: Backend>(app: &App<B>, viewer: &Viewer, key: ItemKey, state: &WatchState) {
    let wish = Wish::of(viewer);
    if state.position_ticks > 0 {
        let position = Duration::from_secs(
            u64::try_from(state.position_ticks / TICKS_PER_SECOND).unwrap_or_default(),
        );
        warmed(app, wish, key, position);
        return;
    }
    if let ItemKey::Episode {
        show,
        season,
        episode,
    } = key
        && state.played
    {
        warm_next(app, wish, (show, season, episode), None);
    }
}

pub async fn stop_encoding<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    uri: Uri,
) -> Response {
    if let Some(id) = web::query(&uri).get(SESSION_KEY) {
        app.play.free(id, viewer.user.id);
    }
    StatusCode::NO_CONTENT.into_response()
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
