use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use crabby_auth::{Auth, DeviceToken, Transport, base64url};
use crabby_store::TokenHash;

use crate::web;

pub const COOKIE: &str = "crabby_web";
pub const LOGIN: &str = "/link/login?to=web";
const PURPOSE: &str = "web";
const LOGGED_OUT: &str = "out";
const PATH: &str = "/";
const LIFETIME_SECONDS: i64 = 400 * 24 * 60 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browser {
    Unknown,
    LoggedOut,
    Linked,
}

fn device_hash<T: Transport>(auth: &Auth<T>, value: &str) -> Option<TokenHash> {
    let sealed = base64url::decode(value)?;
    let opened = auth.store().unseal(PURPOSE, &sealed).ok()?;
    TokenHash::try_from(opened.as_slice()).ok()
}

pub fn state<T: Transport>(auth: &Auth<T>, headers: &HeaderMap) -> Browser {
    let Some(value) = web::cookie(headers, COOKIE) else {
        return Browser::Unknown;
    };
    if value == LOGGED_OUT {
        return Browser::LoggedOut;
    }
    let linked = device_hash(auth, value)
        .is_some_and(|hash| matches!(auth.store().device_by_token(&hash), Ok(Some(_))));
    if linked {
        Browser::Linked
    } else {
        Browser::Unknown
    }
}

pub fn gate<T: Transport>(auth: &Auth<T>, headers: &HeaderMap) -> Option<Response> {
    if state(auth, headers) != Browser::Unknown {
        return None;
    }
    let mut response = (StatusCode::SEE_OTHER, [(header::LOCATION, LOGIN)]).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Some(response)
}

pub fn linked<T: Transport>(auth: &Auth<T>, token: &DeviceToken) -> Option<HeaderValue> {
    let sealed = auth.store().seal(PURPOSE, &token.hash()).ok()?;
    Some(web::set_cookie(
        COOKIE,
        &base64url::encode(&sealed),
        PATH,
        LIFETIME_SECONDS,
    ))
}

pub fn known(headers: &HeaderMap) -> bool {
    web::cookie(headers, COOKIE).is_some()
}

pub fn logged_out() -> HeaderValue {
    web::set_cookie(COOKIE, LOGGED_OUT, PATH, LIFETIME_SECONDS)
}
