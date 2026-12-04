use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

const HELPER_SEGMENT: &str = "link";
const ANY_ORIGIN: &str = "*";
const PREFLIGHT_CACHE_SECONDS: &str = "7200";
const PREFLIGHT_VARY: &str = "Access-Control-Request-Method, Access-Control-Request-Headers";

fn helper(path: &str) -> bool {
    path.split('/')
        .nth(1)
        .is_some_and(|segment| segment.eq_ignore_ascii_case(HELPER_SEGMENT))
}

fn preflight(request: &Request) -> bool {
    request.method() == Method::OPTIONS
        && request.headers().contains_key(header::ORIGIN)
        && request
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
}

fn any_origin(headers: &mut HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static(ANY_ORIGIN),
    );
}

fn allow(asked: &HeaderMap) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    let headers = response.headers_mut();
    any_origin(headers);
    let asked_and_allowed = [
        (
            header::ACCESS_CONTROL_REQUEST_METHOD,
            header::ACCESS_CONTROL_ALLOW_METHODS,
        ),
        (
            header::ACCESS_CONTROL_REQUEST_HEADERS,
            header::ACCESS_CONTROL_ALLOW_HEADERS,
        ),
    ];
    for (request, allowed) in asked_and_allowed {
        if let Some(value) = asked.get(request) {
            headers.insert(allowed, value.clone());
        }
    }
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static(PREFLIGHT_CACHE_SECONDS),
    );
    headers.insert(header::VARY, HeaderValue::from_static(PREFLIGHT_VARY));
    response
}

pub async fn cors(request: Request, next: Next) -> Response {
    if helper(request.uri().path()) {
        return next.run(request).await;
    }
    if preflight(&request) {
        return allow(request.headers());
    }
    let mut response = next.run(request).await;
    any_origin(response.headers_mut());
    response
}
