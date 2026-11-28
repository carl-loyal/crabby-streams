use std::sync::Arc;

use axum::extract::{FromRef, FromRequestParts};
use axum::http::StatusCode;
use axum::http::request::Parts;
use crabby_auth::{Auth, Transport};
use crabby_store::{Store, User};
use tokio::sync::watch;

use crate::jellyfin::{self, Binding};

pub trait Backend: Send + Sync + 'static {
    type Transport: Transport + 'static;
}

pub struct App<B: Backend> {
    pub auth: Arc<Auth<B::Transport>>,
    pub stop: watch::Receiver<bool>,
}

impl<B: Backend> Clone for App<B> {
    fn clone(&self) -> Self {
        Self {
            auth: Arc::clone(&self.auth),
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
}

impl<B: Backend> FromRequestParts<App<B>> for Viewer {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, app: &App<B>) -> Result<Self, StatusCode> {
        jellyfin::authenticated(&app.auth, &parts.headers, &parts.uri, Binding::Device)
            .map(|(user, _)| Viewer { user })
            .ok_or(StatusCode::UNAUTHORIZED)
    }
}
