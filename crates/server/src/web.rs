use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderValue, Uri};
use crabby_auth::Authorization;
pub use crabby_meta::iso8601;

const AUTHORIZATION_HEADERS: [&str; 2] = ["authorization", "x-emby-authorization"];
const TOKEN_HEADERS: [&str; 2] = ["x-emby-token", "x-mediabrowser-token"];
const TOKEN_PARAMETERS: [&str; 2] = ["api_key", "apikey"];
const SECURE_SCHEME: &str = "https://";

fn secure() -> bool {
    crabby_config::PUBLIC_URL.starts_with(SECURE_SCHEME)
}

pub fn set_cookie(name: &str, value: &str, path: &str, max_age: i64) -> HeaderValue {
    let secure = if secure() { "; Secure" } else { "" };
    let text =
        format!("{name}={value}; Path={path}; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}");
    HeaderValue::from_str(&text).unwrap_or_else(|_| HeaderValue::from_static(""))
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

pub fn pairs(text: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(text.as_bytes())
        .map(|(key, value)| (key.to_ascii_lowercase(), value.into_owned()))
        .collect()
}

pub fn query(uri: &Uri) -> HashMap<String, String> {
    pairs(uri.query().unwrap_or_default())
}

pub fn repeated(uri: &Uri) -> HashMap<String, Vec<String>> {
    let mut found: HashMap<String, Vec<String>> = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        found
            .entry(key.to_ascii_lowercase())
            .or_default()
            .push(value.into_owned());
    }
    found
}

pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

pub fn authorization(headers: &HeaderMap) -> Authorization {
    AUTHORIZATION_HEADERS
        .iter()
        .filter_map(|name| headers.get(*name)?.to_str().ok())
        .find_map(Authorization::parse)
        .unwrap_or_default()
}

pub fn token(headers: &HeaderMap, uri: &Uri) -> (Authorization, Option<String>) {
    let mut authorization = authorization(headers);
    let token = authorization
        .token
        .take()
        .or_else(|| {
            TOKEN_HEADERS
                .iter()
                .filter_map(|name| headers.get(*name)?.to_str().ok())
                .map(str::trim)
                .find(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            let mut parameters = query(uri);
            TOKEN_PARAMETERS
                .iter()
                .find_map(|name| parameters.remove(*name))
                .filter(|value| !value.is_empty())
        });
    (authorization, token)
}

pub fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for letter in text.chars() {
        match letter {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(letter),
        }
    }
    escaped
}

pub fn same_secret(left: &str, right: &str) -> bool {
    left.len() == right.len() && btls::memcmp::eq(left.as_bytes(), right.as_bytes())
}
