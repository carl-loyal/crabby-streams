use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use crate::app::{App, Backend, Viewer};
use crate::listen::LimitedBody;
use crate::routes::API_VERSION;
use crate::{ids, jellyfin, web};

const PRODUCT_NAME: &str = "Jellyfin Server";
const DEFAULT_CLIENT: &str = "emby";
const MAX_PREFERENCES: usize = 64 * 1024;
const MAX_PREFERENCE_NAME: usize = 128;
const NO_INSTALLATIONS: [Value; 0] = [];

fn public_info() -> Value {
    json!({
        "LocalAddress": crabby_config::PUBLIC_URL,
        "ServerName": crabby_config::SERVER_NAME,
        "Version": API_VERSION,
        "ProductName": PRODUCT_NAME,
        "Id": ids::server(),
        "StartupWizardCompleted": true,
    })
}

pub async fn info_public() -> Json<Value> {
    Json(public_info())
}

pub async fn info(_viewer: Viewer) -> Json<Value> {
    let mut info = public_info();
    if let Some(fields) = info.as_object_mut() {
        fields.extend([
            ("PackageName".to_owned(), json!(crate::NAME)),
            ("HasPendingRestart".to_owned(), json!(false)),
            ("IsShuttingDown".to_owned(), json!(false)),
            ("SupportsLibraryMonitor".to_owned(), json!(false)),
            ("WebSocketPortNumber".to_owned(), json!(0)),
            ("CompletedInstallations".to_owned(), json!(NO_INSTALLATIONS)),
            ("CanSelfRestart".to_owned(), json!(false)),
            ("CanLaunchWebBrowser".to_owned(), json!(false)),
            ("HasUpdateAvailable".to_owned(), json!(false)),
            ("CastReceiverApplications".to_owned(), json!([])),
        ]);
    }
    Json(info)
}

pub async fn ping() -> Json<&'static str> {
    Json(PRODUCT_NAME)
}

const BROWSER_DISCLAIMER: &str = "<form action=\"/link/login\" method=\"get\"><input \
     type=\"hidden\" name=\"to\" value=\"web\"><button type=\"submit\" class=\"raised \
     button-submit block emby-button\">Log in</button></form><style>.manualLoginForm, .btnManual, \
     .btnForgotPassword { display: none !important; }</style>";

pub async fn branding(headers: HeaderMap) -> Response {
    let disclaimer = if crate::browser::known(&headers) {
        BROWSER_DISCLAIMER.to_owned()
    } else {
        format!(
            "Sign in with Quick Connect. Then open {}/web in a browser, choose Quick Connect in \
             the user menu and enter the code.",
            crabby_config::PUBLIC_URL
        )
    };
    let mut response = Json(json!({
        "LoginDisclaimer": disclaimer,
        "CustomCss": "",
        "SplashscreenEnabled": false,
    }))
    .into_response();
    let answer = response.headers_mut();
    answer.insert(header::VARY, HeaderValue::from_static("cookie"));
    answer.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub async fn branding_css() -> Response {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], "").into_response()
}

pub async fn me(viewer: Viewer) -> Json<Value> {
    Json(jellyfin::user_dto(&viewer.user))
}

pub async fn user(viewer: Viewer, Path(id): Path<String>) -> Response {
    if ids::same(&id, &ids::user(&viewer.user)) {
        Json(jellyfin::user_dto(&viewer.user)).into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

fn default_preferences(id: &str, client: &str) -> Map<String, Value> {
    let value = json!({
        "Id": id,
        "SortBy": "SortName",
        "RememberIndexing": false,
        "PrimaryImageHeight": 250,
        "PrimaryImageWidth": 250,
        "CustomPrefs": {},
        "ScrollDirection": "Horizontal",
        "ShowBackdrop": true,
        "RememberSorting": false,
        "SortOrder": "Ascending",
        "ShowSidebar": false,
        "Client": client,
    });
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn client(uri: &Uri) -> String {
    web::query(uri)
        .remove("client")
        .filter(|client| !client.is_empty())
        .unwrap_or_else(|| DEFAULT_CLIENT.to_owned())
}

pub async fn display_preferences<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    let client = client(&uri);
    let mut preferences = default_preferences(&id, &client);
    match app
        .store()
        .display_preferences(viewer.user.id, &id, &client)
    {
        Ok(Some(stored)) => {
            if let Ok(Value::Object(stored)) = serde_json::from_str(&stored) {
                preferences.extend(stored);
            }
        }
        Ok(None) => {}
        Err(error) => {
            eprintln!(
                "{}: the display preferences cannot be read: {error}",
                crate::NAME
            );
        }
    }
    preferences.insert("Id".to_owned(), json!(id));
    preferences.insert("Client".to_owned(), json!(client));
    Json(Value::Object(preferences)).into_response()
}

pub async fn set_display_preferences<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
    uri: Uri,
    LimitedBody(body): LimitedBody<MAX_PREFERENCES>,
) -> Response {
    let client = client(&uri);
    if id.len() > MAX_PREFERENCE_NAME || client.len() > MAX_PREFERENCE_NAME {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(Value::Object(mut preferences)) = serde_json::from_slice(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    preferences.remove("Id");
    preferences.remove("Client");
    let data = Value::Object(preferences).to_string();
    match app
        .store()
        .set_display_preferences(viewer.user.id, &id, &client, &data)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => {
            eprintln!(
                "{}: the display preferences cannot be stored: {error}",
                crate::NAME
            );
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}
