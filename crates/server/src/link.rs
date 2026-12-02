use std::collections::HashMap;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use crabby_auth::{Client, Error, HelperSession, Sessions, Transport, clean_field, login_timeout};
use serde_json::{Value, json};

use crate::browser;
use crate::ids;
use crate::jellyfin::Shared;
use crate::listen::LimitedBody;
use crate::web::{self, escape, now, same_secret};

const PAGE: &str = include_str!("../helper/page.html");
const STYLE: &str = include_str!("../helper/style.css");
const TITLE: &str = "Link a device";
const SESSION_COOKIE: &str = "crabby_link_session";
const LOGIN_COOKIE: &str = "crabby_link_login";
const NEXT_COOKIE: &str = "crabby_link_next";
const WEB_TARGET: &str = "web";
const WEB_PAGE: &str = "/link/web";
const WEB_SCRIPT: &str = include_str!("../helper/web.js");
const WEB_CLIENT: &str = "Jellyfin Web";
const UNKNOWN_BROWSER: &str = "Web Browser";
const COOKIE_PATH: &str = "/link";
const HOME: &str = "/link";
const MAX_FORM: usize = 16 * 1024;
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; style-src 'self'; form-action 'self'; \
     frame-ancestors 'none'; base-uri 'none'";
const WEB_CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; \
     connect-src 'self'; style-src 'self'; form-action 'self'; frame-ancestors 'none'; \
     base-uri 'none'";
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";

const MESSAGES: [(&str, &str, bool); 6] = [
    ("revoked", "The device is revoked.", false),
    ("logged-out", "You are logged out.", false),
    ("login-failed", "The login failed. Try again.", true),
    (
        "unavailable",
        "The identity provider is not available. Try again later.",
        true,
    ),
    ("expired", "The page expired. Try again.", true),
    ("web-failed", "Jellyfin Web cannot log in. Try again.", true),
];

fn set_cookie(name: &str, value: &str, max_age: i64) -> HeaderValue {
    web::set_cookie(name, value, COOKIE_PATH, max_age)
}

fn protect(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

fn page(status: StatusCode, content: &str) -> Response {
    let body = PAGE.replace("{title}", TITLE).replace("{content}", content);
    let mut response = (status, [(header::CONTENT_TYPE, HTML)], body).into_response();
    protect(&mut response);
    response
}

fn redirect(location: &str) -> Response {
    let mut response = (
        StatusCode::SEE_OTHER,
        [(header::LOCATION, location.to_owned())],
    )
        .into_response();
    protect(&mut response);
    response
}

fn message(text: &str, error: bool) -> String {
    let class = if error { "message error" } else { "message" };
    format!("<p class=\"{class}\" role=\"status\">{}</p>", escape(text))
}

fn session(sessions: &Sessions, headers: &HeaderMap) -> Option<(String, HelperSession)> {
    let token = web::cookie(headers, SESSION_COOKIE)?;
    let session = sessions.get(token, now())?;
    Some((token.to_owned(), session))
}

fn form(body: &Bytes) -> HashMap<String, String> {
    web::pairs(std::str::from_utf8(body).unwrap_or_default())
}

fn checked(
    sessions: &Sessions,
    headers: &HeaderMap,
    fields: &HashMap<String, String>,
) -> Option<(String, HelperSession)> {
    let (token, session) = session(sessions, headers)?;
    let csrf = fields.get("csrf")?;
    same_secret(csrf, &session.csrf).then_some((token, session))
}

fn signed_out(notice: &str) -> String {
    format!(
        "<h1>{TITLE}</h1>{notice}<p>Log in to authorize a Quick Connect code and to manage \
         your devices.</p><p><a class=\"button\" href=\"/link/login\">Log in</a> <a class=\"button secondary\" \
         href=\"/web/\">Open Jellyfin Web</a></p>"
    )
}

fn signed_in<T: Transport>(
    auth: &crabby_auth::Auth<T>,
    session: &HelperSession,
    notice: &str,
) -> Result<String, Error> {
    let store = auth.store();
    let user = store.user(session.user)?.ok_or(Error::NotAuthorized)?;
    let csrf = escape(&session.csrf);
    let mut devices = String::new();
    for device in store.devices(user.id)? {
        devices.push_str(&format!(
            "<li><span><strong>{}</strong><br><span class=\"muted\">{} {}, last used \
             {}</span></span><form method=\"post\" action=\"/link/revoke\"><input \
             type=\"hidden\" name=\"csrf\" value=\"{csrf}\"><input type=\"hidden\" \
             name=\"device\" value=\"{}\"><button class=\"danger\">Revoke</button></form></li>",
            escape(&device.name),
            escape(&device.client),
            escape(&device.version),
            escape(&crabby_meta::date(device.last_seen)),
            escape(&device.device_id),
        ));
    }
    if devices.is_empty() {
        devices.push_str("<li class=\"muted\">No devices are linked.</li>");
    }
    Ok(format!(
        "<h1>{TITLE}</h1><p class=\"muted\">You are logged in as {}.</p>{notice}\
         <form method=\"post\" action=\"/link/authorize\"><input type=\"hidden\" \
         name=\"csrf\" value=\"{csrf}\"><label for=\"code\">Quick Connect code</label><input \
         id=\"code\" name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" \
         pattern=\"[0-9]{{6}}\" maxlength=\"6\" required autofocus> <button>Authorize</button>\
         </form><h2>Devices</h2><ul class=\"devices\">{devices}</ul><form method=\"post\" \
         action=\"/link/logout\"><input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <button class=\"secondary\">Log out</button></form>",
        escape(&user.name)
    ))
}

fn home_page<T: Transport>(
    auth: &crabby_auth::Auth<T>,
    session: Option<&HelperSession>,
    notice: &str,
) -> Response {
    match session.map(|session| signed_in(auth, session, notice)) {
        Some(Ok(content)) => page(StatusCode::OK, &content),
        Some(Err(error)) => {
            eprintln!("{}: {error}", crate::NAME);
            page(
                StatusCode::INTERNAL_SERVER_ERROR,
                &signed_out(&message("The server failed. Try again later.", true)),
            )
        }
        None => page(StatusCode::OK, &signed_out(notice)),
    }
}

pub async fn home<T: Transport>(State(auth): Shared<T>, headers: HeaderMap, uri: Uri) -> Response {
    let done = web::query(&uri).remove("done").unwrap_or_default();
    let notice = MESSAGES
        .iter()
        .find(|(key, _, _)| *key == done)
        .map(|(_, text, error)| message(text, *error))
        .unwrap_or_default();
    let session = session(auth.sessions(), &headers).map(|(_, session)| session);
    home_page(&auth, session.as_ref(), &notice)
}

pub async fn style() -> Response {
    let mut response = ([(header::CONTENT_TYPE, CSS)], STYLE).into_response();
    protect(&mut response);
    response
}

fn next_cookie(uri: &Uri) -> HeaderValue {
    let target = web::query(uri).remove("to").unwrap_or_default();
    if target == WEB_TARGET {
        set_cookie(NEXT_COOKIE, WEB_TARGET, login_timeout())
    } else {
        set_cookie(NEXT_COOKIE, "", 0)
    }
}

pub async fn login<T: Transport>(State(auth): Shared<T>, uri: Uri) -> Response {
    let next = next_cookie(&uri);
    let mut response = match auth.begin_login(now()).await {
        Ok(start) => {
            let mut response = redirect(&start.url);
            response.headers_mut().append(
                header::SET_COOKIE,
                set_cookie(LOGIN_COOKIE, &start.cookie, login_timeout()),
            );
            response
        }
        Err(error) => {
            eprintln!("{}: the login cannot start: {error}", crate::NAME);
            redirect("/link?done=unavailable")
        }
    };
    response.headers_mut().append(header::SET_COOKIE, next);
    response
}

pub async fn callback<T: Transport>(
    State(auth): Shared<T>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let mut parameters = web::query(&uri);
    let state = parameters.remove("state").unwrap_or_default();
    let code = parameters.remove("code").unwrap_or_default();
    let cookie = web::cookie(&headers, LOGIN_COOKIE).unwrap_or_default();
    let home = if web::cookie(&headers, NEXT_COOKIE) == Some(WEB_TARGET) {
        WEB_PAGE
    } else {
        HOME
    };
    let mut response = if state.is_empty() || code.is_empty() || cookie.is_empty() {
        redirect("/link?done=login-failed")
    } else {
        match auth.finish_login(cookie, &state, &code, now()).await {
            Ok(linked) => {
                for warning in &linked.warnings {
                    eprintln!("{}: user {}: {warning}", crate::NAME, linked.user.id.0);
                }
                let mut response = redirect(home);
                response.headers_mut().append(
                    header::SET_COOKIE,
                    set_cookie(
                        SESSION_COOKIE,
                        &linked.session,
                        Sessions::lifetime_seconds(),
                    ),
                );
                response
            }
            Err(Error::Expired | Error::UnknownLogin) => redirect("/link?done=expired"),
            Err(error @ (Error::Transport(_) | Error::Store(_) | Error::Random)) => {
                eprintln!("{}: the login failed: {error}", crate::NAME);
                redirect("/link?done=unavailable")
            }
            Err(error) => {
                eprintln!("{}: the login failed: {error}", crate::NAME);
                redirect("/link?done=login-failed")
            }
        }
    };
    let cleared = response.headers_mut();
    cleared.append(header::SET_COOKIE, set_cookie(LOGIN_COOKIE, "", 0));
    cleared.append(header::SET_COOKIE, set_cookie(NEXT_COOKIE, "", 0));
    response
}

pub async fn web_login<T: Transport>(State(auth): Shared<T>, headers: HeaderMap) -> Response {
    let Some((_, session)) = session(auth.sessions(), &headers) else {
        return redirect("/link?done=expired");
    };
    let content = format!(
        "<h1>Jellyfin Web</h1><div id=\"login\" data-csrf=\"{}\"><p class=\"message\" \
         role=\"status\">Jellyfin Web logs in now.</p></div><noscript><p class=\"message \
         error\">This page needs JavaScript.</p></noscript><script src=\"/link/web.js\">\
         </script>",
        escape(&session.csrf)
    );
    let mut response = page(StatusCode::OK, &content);
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(WEB_CONTENT_SECURITY_POLICY),
    );
    response
}

pub async fn web_script() -> Response {
    let mut response = ([(header::CONTENT_TYPE, JAVASCRIPT)], WEB_SCRIPT).into_response();
    protect(&mut response);
    response
}

fn refused(status: StatusCode) -> Response {
    let mut response = status.into_response();
    protect(&mut response);
    response
}

fn web_client(fields: &Value) -> Option<Client> {
    let text = |name: &str| {
        fields
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let device_id = clean_field(&text("deviceId"));
    let device_name = clean_field(&text("deviceName"));
    if device_id.is_empty() {
        return None;
    }
    Some(Client {
        app_name: WEB_CLIENT.to_owned(),
        app_version: String::new(),
        device_id,
        device_name: if device_name.is_empty() {
            UNKNOWN_BROWSER.to_owned()
        } else {
            device_name
        },
    })
}

pub async fn web_token<T: Transport>(
    State(auth): Shared<T>,
    headers: HeaderMap,
    LimitedBody(body): LimitedBody<MAX_FORM>,
) -> Response {
    let fields: Value = serde_json::from_slice(&body).unwrap_or_default();
    let Some((token, session)) = session(auth.sessions(), &headers) else {
        return refused(StatusCode::FORBIDDEN);
    };
    let csrf = fields
        .get("csrf")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !same_secret(csrf, &session.csrf) {
        return refused(StatusCode::FORBIDDEN);
    }
    let Some(client) = web_client(&fields) else {
        return refused(StatusCode::BAD_REQUEST);
    };
    auth.sessions().remove(&token);
    let user = match auth.store().user(session.user) {
        Ok(Some(user)) => user,
        Ok(None) => return refused(StatusCode::FORBIDDEN),
        Err(error) => {
            eprintln!("{}: {error}", crate::NAME);
            return refused(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let issued = match auth.issue(user.id, &client, now()).await {
        Ok(issued) => issued,
        Err(error) => {
            eprintln!("{}: Jellyfin Web cannot log in: {error}", crate::NAME);
            return refused(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let Some(linked) = browser::linked(&auth, &issued) else {
        eprintln!("{}: the web login cookie cannot be sealed", crate::NAME);
        if let Err(error) = auth.store().revoke_device(user.id, &client.device_id).await {
            eprintln!("{}: {error}", crate::NAME);
        }
        return refused(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let mut response = Json(json!({
        "ServerId": ids::server(),
        "UserId": ids::user(&user),
        "AccessToken": issued.expose(),
    }))
    .into_response();
    protect(&mut response);
    let cookies = response.headers_mut();
    cookies.append(header::SET_COOKIE, set_cookie(SESSION_COOKIE, "", 0));
    cookies.append(header::SET_COOKIE, linked);
    response
}

pub async fn authorize<T: Transport>(
    State(auth): Shared<T>,
    headers: HeaderMap,
    LimitedBody(body): LimitedBody<MAX_FORM>,
) -> Response {
    let fields = form(&body);
    let Some((_, session)) = checked(auth.sessions(), &headers, &fields) else {
        return redirect("/link?done=expired");
    };
    let code = fields.get("code").map(String::as_str).unwrap_or_default();
    let (status, notice) = match auth.authorize(session.user, code, now()) {
        Ok(client) => (
            StatusCode::OK,
            message(
                &format!(
                    "The device {} ({}) is authorized. It logs in now.",
                    client.device_name, client.app_name
                ),
                false,
            ),
        ),
        Err(Error::TooManyAttempts) => (
            StatusCode::TOO_MANY_REQUESTS,
            message("Too many attempts. Wait one minute and try again.", true),
        ),
        Err(_) => (
            StatusCode::BAD_REQUEST,
            message("The code is not valid or it expired.", true),
        ),
    };
    let mut response = home_page(&auth, Some(&session), &notice);
    *response.status_mut() = status;
    response
}

pub async fn revoke<T: Transport>(
    State(auth): Shared<T>,
    headers: HeaderMap,
    LimitedBody(body): LimitedBody<MAX_FORM>,
) -> Response {
    let fields = form(&body);
    let Some((_, session)) = checked(auth.sessions(), &headers, &fields) else {
        return redirect("/link?done=expired");
    };
    let device = fields.get("device").map(String::as_str).unwrap_or_default();
    match auth.store().revoke_device(session.user, device).await {
        Ok(()) | Err(crabby_store::Error::NotFound) => redirect("/link?done=revoked"),
        Err(error) => {
            eprintln!("{}: {error}", crate::NAME);
            redirect("/link?done=unavailable")
        }
    }
}

pub async fn logout<T: Transport>(
    State(auth): Shared<T>,
    headers: HeaderMap,
    LimitedBody(body): LimitedBody<MAX_FORM>,
) -> Response {
    let fields = form(&body);
    if let Some((token, _)) = checked(auth.sessions(), &headers, &fields) {
        auth.sessions().remove(&token);
    }
    let mut response = redirect("/link?done=logged-out");
    response
        .headers_mut()
        .append(header::SET_COOKIE, set_cookie(SESSION_COOKIE, "", 0));
    response
}
