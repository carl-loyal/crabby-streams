use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use crabby_meta::ItemKey;
use crabby_store::WatchState;
use serde_json::Value;

use crate::app::{App, Backend, Viewer};
use crate::items;
use crate::listen::LimitedBody;
use crate::web;

const MAX_BODY: usize = 16 * 1024;
const MAX_MARKED_ITEMS: usize = 2000;

fn markable(id: &str) -> Option<ItemKey> {
    items::key(id).filter(|key| {
        matches!(
            key,
            ItemKey::Movie(_)
                | ItemKey::Show(_)
                | ItemKey::Season { .. }
                | ItemKey::Episode { .. }
                | ItemKey::Person(_)
        )
    })
}

fn unavailable(error: &impl std::fmt::Display) -> Response {
    eprintln!("{}: the user data cannot be stored: {error}", crate::NAME);
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

fn answer<B: Backend>(app: &App<B>, viewer: &Viewer, key: ItemKey) -> Response {
    let id = items::id(key);
    let store = app.store();
    let state = store.watch_state(viewer.user.id, &id).ok().flatten();
    let favourite = store.is_favourite(viewer.user.id, &id).unwrap_or(false);
    Json(items::user_data(key, state, favourite, None)).into_response()
}

async fn descendants<B: Backend>(
    app: &App<B>,
    viewer: &Viewer,
    key: ItemKey,
    now: i64,
) -> Option<Vec<ItemKey>> {
    let (show, only) = match key {
        ItemKey::Show(show) => (show, None),
        ItemKey::Season { show, season } => (show, Some(season)),
        _ => return Some(Vec::new()),
    };
    let details = app
        .meta
        .details(ItemKey::Show(show), viewer.language, now)
        .await
        .ok()?;
    let numbers: Vec<u16> = details
        .seasons
        .iter()
        .map(|season| season.number)
        .filter(|number| only.map_or(*number > 0, |wanted| wanted == *number))
        .collect();
    if only.is_some() && numbers.is_empty() {
        return None;
    }
    let seasons = crabby_meta::join::all(
        numbers
            .iter()
            .map(|number| app.meta.season(show, *number, viewer.language, now))
            .collect(),
    )
    .await;
    let today = crabby_meta::date(now);
    let mut found = Vec::new();
    for (number, season) in numbers.iter().zip(seasons) {
        if only.is_none() {
            found.push(ItemKey::Season {
                show,
                season: *number,
            });
        }
        if let Ok(season) = season {
            found.extend(
                season
                    .episodes
                    .iter()
                    .filter(|episode| episode.date.as_deref().is_some_and(|date| *date <= *today))
                    .map(crabby_meta::Episode::key),
            );
        }
    }
    found.truncate(MAX_MARKED_ITEMS);
    Some(found)
}

fn played_state(previous: Option<WatchState>, played: bool, now: i64) -> Option<WatchState> {
    match (previous, played) {
        (previous, true) => Some(WatchState {
            position_ticks: 0,
            played: true,
            play_count: previous
                .map_or(0, |state| state.play_count)
                .saturating_add(1),
            last_played: Some(now),
            runtime_ticks: previous.and_then(|state| state.runtime_ticks),
        }),
        (Some(previous), false) => Some(WatchState {
            position_ticks: 0,
            played: false,
            play_count: 0,
            last_played: previous.last_played,
            runtime_ticks: previous.runtime_ticks,
        }),
        (None, false) => None,
    }
}

async fn set_played<B: Backend>(app: &App<B>, viewer: &Viewer, id: &str, played: bool) -> Response {
    let Some(key) = markable(id).filter(|key| !matches!(key, ItemKey::Person(_))) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let now = web::now();
    let Some(mut targets) = descendants(app, viewer, key, now).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    targets.push(key);
    let store = app.store();
    let stored = {
        let _serial = app.play.report_lock();
        targets.into_iter().try_for_each(|target| {
            let id = items::id(target);
            let previous = store.watch_state(viewer.user.id, &id)?;
            played_state(previous, played, now).map_or(Ok(()), |state| {
                store.set_watch_state(viewer.user.id, &id, state)
            })
        })
    };
    if let Err(error) = stored {
        return unavailable(&error);
    }
    answer(app, viewer, key)
}

pub async fn played<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
) -> Response {
    set_played(&app, &viewer, &id, true).await
}

pub async fn unplayed<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
) -> Response {
    set_played(&app, &viewer, &id, false).await
}

async fn set_favourite<B: Backend>(
    app: &App<B>,
    viewer: &Viewer,
    id: &str,
    favourite: bool,
) -> Response {
    let Some(key) = markable(id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match app
        .store()
        .set_favourite(viewer.user.id, &items::id(key), favourite, web::now())
        .await
    {
        Ok(()) => answer(app, viewer, key),
        Err(error) => unavailable(&error),
    }
}

pub async fn favourite<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
) -> Response {
    set_favourite(&app, &viewer, &id, true).await
}

pub async fn unfavourite<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
) -> Response {
    set_favourite(&app, &viewer, &id, false).await
}

pub async fn get<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
) -> Response {
    match markable(&id) {
        Some(key) => answer(&app, &viewer, key),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn set<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
    LimitedBody(body): LimitedBody<MAX_BODY>,
) -> Response {
    let Some(key) = markable(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(Value::Object(update)) = serde_json::from_slice(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let item = items::id(key);
    let store = app.store();
    let now = web::now();
    if let Some(favourite) = update.get("IsFavorite").and_then(Value::as_bool)
        && let Err(error) = store
            .set_favourite(viewer.user.id, &item, favourite, now)
            .await
    {
        return unavailable(&error);
    }
    let serial = app.play.report_lock();
    let previous = match store.watch_state(viewer.user.id, &item) {
        Ok(previous) => previous,
        Err(error) => return unavailable(&error),
    };
    let mut state = previous.unwrap_or_default();
    let mut changed = false;
    if let Some(played) = update.get("Played").and_then(Value::as_bool) {
        state.played = played;
        changed = true;
    }
    if let Some(position) = update.get("PlaybackPositionTicks").and_then(Value::as_i64) {
        state.position_ticks = position.max(0);
        changed = true;
    }
    if let Some(count) = update
        .get("PlayCount")
        .and_then(Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
    {
        state.play_count = count;
        changed = true;
    }
    if changed {
        state.last_played = Some(now);
        if let Err(error) = store.set_watch_state(viewer.user.id, &item, state) {
            return unavailable(&error);
        }
    }
    drop(serial);
    answer(&app, &viewer, key)
}
