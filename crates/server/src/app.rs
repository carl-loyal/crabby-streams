use std::sync::Arc;

use axum::extract::{FromRef, FromRequestParts};
use axum::http::StatusCode;
use axum::http::request::Parts;
use crabby_auth::{Auth, Category, Preferences, Transport};
use crabby_config::Language;
use crabby_meta::{Meta, Source};
use crabby_store::{Store, User};
use tokio::sync::watch;

use crate::jellyfin::{self, Binding};

pub trait Backend: Send + Sync + 'static {
    type Transport: Transport + 'static;
    type Source: Source + 'static;
}

pub struct App<B: Backend> {
    pub auth: Arc<Auth<B::Transport>>,
    pub meta: Arc<Meta<B::Source>>,
    pub stop: watch::Receiver<bool>,
}

impl<B: Backend> Clone for App<B> {
    fn clone(&self) -> Self {
        Self {
            auth: Arc::clone(&self.auth),
            meta: Arc::clone(&self.meta),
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
}

impl Viewer {
    pub fn new(user: User) -> Self {
        let preferences = Preferences::from_json(&user.preferences);
        Self {
            language: preferences.language,
            anime: preferences.categories.contains(&Category::Anime),
            user,
        }
    }
}

impl<B: Backend> FromRequestParts<App<B>> for Viewer {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, app: &App<B>) -> Result<Self, StatusCode> {
        jellyfin::authenticated(&app.auth, &parts.headers, &parts.uri, Binding::Device)
            .map(|(user, _)| Viewer::new(user))
            .ok_or(StatusCode::UNAUTHORIZED)
    }
}
