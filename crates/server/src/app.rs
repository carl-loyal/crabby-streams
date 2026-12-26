use std::sync::Arc;

use axum::extract::{FromRef, FromRequestParts};
use axum::http::StatusCode;
use axum::http::request::Parts;
use crabby_auth::{Auth, Category, Preferences, Transport};
use crabby_config::{AnimeAudio, Language};
use crabby_meta::{Meta, Source};
use crabby_sources::Taste;
use crabby_store::{Store, User};
use tokio::sync::watch;

use crate::external::External;
use crate::jellyfin::{self, Binding};
use crate::play::{Playback, Releases};
use crate::{ids, web};

pub trait Backend: Send + Sync + 'static {
    type Transport: Transport + 'static;
    type Source: Source + 'static;
    type Releases: Releases;
}

pub struct App<B: Backend> {
    pub auth: Arc<Auth<B::Transport>>,
    pub meta: Arc<Meta<B::Source>>,
    pub play: Arc<Playback<B::Releases>>,
    pub subtitles: Arc<External>,
    pub stop: watch::Receiver<bool>,
}

impl<B: Backend> Clone for App<B> {
    fn clone(&self) -> Self {
        Self {
            auth: Arc::clone(&self.auth),
            meta: Arc::clone(&self.meta),
            play: Arc::clone(&self.play),
            subtitles: Arc::clone(&self.subtitles),
            stop: self.stop.clone(),
        }
    }
}

impl<B: Backend> App<B> {
    pub fn store(&self) -> &Store {
        self.auth.store()
    }
}

impl<B: Backend> FromRef<App<B>> for Arc<Auth<B::Transport>> {
    fn from_ref(app: &App<B>) -> Self {
        Arc::clone(&app.auth)
    }
}

pub struct Viewer {
    pub user: User,
    pub language: Language,
    pub anime: bool,
    pub anime_audio: AnimeAudio,
    taste: Taste,
}

impl Viewer {
    pub fn new(user: User) -> Self {
        let preferences = Preferences::from_json(&user.preferences);
        Self {
            language: preferences.language,
            anime: preferences.categories.contains(&Category::Anime),
            anime_audio: preferences.anime_audio,
            taste: Taste {
                language: preferences.language,
                quality: preferences.quality,
                anime_audio: preferences.anime_audio,
            },
            user,
        }
    }
}

impl Viewer {
    pub fn taste(&self) -> Taste {
        self.taste
    }
}

const USER_PARAMETER: &str = "userid";

impl<B: Backend> FromRequestParts<App<B>> for Viewer {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, app: &App<B>) -> Result<Self, StatusCode> {
        viewer(parts, app, Binding::Device)
    }
}

pub struct MediaViewer(pub Viewer);

impl<B: Backend> FromRequestParts<App<B>> for MediaViewer {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, app: &App<B>) -> Result<Self, StatusCode> {
        viewer(parts, app, Binding::Token).map(Self)
    }
}

fn viewer<B: Backend>(parts: &Parts, app: &App<B>, binding: Binding) -> Result<Viewer, StatusCode> {
    let (user, _) = jellyfin::authenticated(&app.auth, &parts.headers, &parts.uri, binding)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let own = ids::user(&user);
    let other = web::repeated(&parts.uri)
        .remove(USER_PARAMETER)
        .unwrap_or_default()
        .iter()
        .any(|claimed| !claimed.is_empty() && !ids::same(claimed, &own));
    if other {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Viewer::new(user))
}
