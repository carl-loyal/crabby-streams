use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use crabby_auth::{Auth, Client, Error, Reply, Transport};
use crabby_config::credentials::Secret;
use crabby_meta::Meta;
use crabby_store::{Store, User};
use serde_json::{Value, json};
use tokio::sync::watch;
use tower::ServiceExt;

use super::{
    Backoff, FIRST_METADATA_RETRY, FIRST_UNREACHABLE_RETRY, Refresh, UNREACHABLE_RETRIES,
    UNREACHABLE_RETRY_LIMIT, router, seconds_until, web,
};
use crate::app::{App, Backend};
use crate::external::External;
use crate::play::Playback;
use crabby_subtitles::{Service, Thresholds};

mod browse;
mod catalog;
mod images;
mod media_cache;
mod playback;
mod shape;

use catalog::Catalog;
use playback::Clips;

const STORAGE_SECRET: &str = "0123456789abcdef0123456789abcdef-server-test";
const BODY_LIMIT: usize = 1 << 20;
const HEAD_START: std::time::Duration = std::time::Duration::from_millis(300);
pub const CLIENT_HEADER: &str = r#"MediaBrowser Client="Jellyfin Android", Device="Pixel <b>8</b>", DeviceId="phone-1", Version="2.6.3""#;

static DIRECTORY_COUNTER: AtomicU64 = AtomicU64::new(0);

struct Offline;

impl Transport for Offline {
    async fn get(&self, _: &str, _: Option<&Secret>) -> Result<Reply, Error> {
        Err(Error::Transport("offline".into()))
    }

    async fn post_form(&self, _: &str, _: &[(&str, &str)]) -> Result<Reply, Error> {
        Err(Error::Transport("offline".into()))
    }
}

struct Test;

impl Backend for Test {
    type Transport = Offline;
    type Source = Catalog;
    type Releases = Clips;
}

struct Harness {
    directory: PathBuf,
    auth: Arc<Auth<Offline>>,
    meta: Arc<Meta<Catalog>>,
    releases: Arc<Clips>,
    segments_down: Arc<AtomicBool>,
    segment_calls: Arc<AtomicUsize>,
    play: Arc<Playback<Clips>>,
    store: Arc<crabby_store::Store>,
    subtitles: Arc<External>,
    user: User,
    session: String,
    csrf: String,
    stop: watch::Sender<bool>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

impl Harness {
    async fn new() -> Self {
        let number = DIRECTORY_COUNTER.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("crabby-server-{}-{number}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("a test directory");
        let store = Arc::new(
            Store::open(
                &directory.join("state.sqlite"),
                &Secret::from(STORAGE_SECRET.to_owned()),
            )
            .expect("open the store"),
        );
        let user = store
            .upsert_user("subject-1", "Alice <i>", "{}", web::now())
            .await
            .expect("a user");
        store
            .set_refresh_token(
                user.id,
                Some(&Secret::from("refresh-1".to_owned())),
                web::now(),
            )
            .await
            .expect("a refresh token");
        let auth = Arc::new(Auth::new(
            Arc::clone(&store),
            Offline,
            Secret::from("offline-client-secret".to_owned()),
        ));
        let session = auth
            .sessions()
            .create(user.id, web::now())
            .expect("a session");
        let csrf = auth
            .sessions()
            .get(&session, web::now())
            .expect("the session")
            .csrf;
        let segments_down = Arc::new(AtomicBool::new(false));
        let segment_calls = Arc::new(AtomicUsize::new(0));
        let meta = Arc::new(Meta::new(Catalog {
            segments_down: Arc::clone(&segments_down),
            segment_calls: Arc::clone(&segment_calls),
        }));
        meta.refresh_libraries(web::now())
            .await
            .expect("the test libraries");
        let releases = Arc::new(Clips::default());
        Self {
            directory,
            auth,
            meta,
            play: Arc::new(
                Playback::new(Arc::clone(&releases), Arc::clone(&store))
                    .with_head_start(HEAD_START),
            ),
            store,
            subtitles: Arc::new(External::new(Service::new(
                Vec::new(),
                Thresholds::from_settings(),
            ))),
            releases,
            segments_down,
            segment_calls,
            user,
            session,
            csrf,
            stop: watch::channel(false).0,
        }
    }

    fn app(&self) -> App<Test> {
        App {
            auth: Arc::clone(&self.auth),
            meta: Arc::clone(&self.meta),
            play: Arc::clone(&self.play),
            subtitles: Arc::clone(&self.subtitles),
            stop: self.stop.subscribe(),
        }
    }

    async fn send(&self, request: Request<Body>) -> Response {
        router(self.app())
            .oneshot(request)
            .await
            .expect("a response")
    }

    async fn token(&self, device_id: &str) -> String {
        let client = Client {
            app_name: "Jellyfin Web".to_owned(),
            app_version: "12.4.0".to_owned(),
            device_id: device_id.to_owned(),
            device_name: "Firefox".to_owned(),
        };
        let status = self.auth.initiate(client, web::now()).expect("a code");
        self.auth
            .authorize(self.user.id, &status.code, web::now())
            .expect("authorized");
        let authenticated = self
            .auth
            .authenticate(&status.secret, web::now())
            .await
            .expect("a token");
        authenticated.token.expose().to_owned()
    }

    fn cookie(&self) -> String {
        format!("crabby_link_session={}", self.session)
    }

    async fn web_login(&self, device_id: &str) -> Response {
        let fields = json!({
            "csrf": self.csrf,
            "deviceId": device_id,
            "deviceName": "Firefox",
        });
        self.send(
            Request::post("/link/web/token")
                .header(header::COOKIE, self.cookie())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(fields.to_string()))
                .expect("a request"),
        )
        .await
    }

    async fn web_cookie(&self, device_id: &str) -> String {
        let response = self.web_login(device_id).await;
        assert_eq!(response.status(), StatusCode::OK);
        web_cookie(&response).expect("a web cookie")
    }

    async fn link_form(&self, path: &str, fields: &str) -> Response {
        self.send(
            Request::post(path)
                .header(header::COOKIE, self.cookie())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(fields.to_owned()))
                .expect("a request"),
        )
        .await
    }
}

fn set_cookies(response: &Response) -> Vec<String> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_owned)
        .collect()
}

fn web_cookie(response: &Response) -> Option<String> {
    set_cookies(response)
        .into_iter()
        .find(|cookie| cookie.starts_with("crabby_web="))
        .and_then(|cookie| cookie.split(';').next().map(str::to_owned))
}

fn with_cookie(path: &str, cookie: &str) -> Request<Body> {
    Request::get(path)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .expect("a request")
}

async fn text(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), BODY_LIMIT)
        .await
        .expect("a body");
    String::from_utf8(bytes.to_vec()).expect("text")
}

async fn body_json(response: Response) -> Value {
    serde_json::from_str(&text(response).await).expect("JSON")
}

fn get(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).expect("a request")
}

#[tokio::test]
async fn the_health_endpoint_checks_the_store() {
    let harness = Harness::new().await;
    let response = harness.send(get("/health")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(response).await, "Healthy");
}

#[tokio::test]
async fn the_public_endpoints_answer() {
    let harness = Harness::new().await;
    let response = harness.send(get("/QuickConnect/Enabled")).await;
    assert_eq!(body_json(response).await, json!(true));
    let response = harness.send(get("/Users/Public")).await;
    assert_eq!(body_json(response).await, json!([]));
    let response = harness
        .send(
            Request::post("/Users/AuthenticateByName")
                .body(Body::from(r#"{"Username":"a","Pw":"b"}"#))
                .expect("a request"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let message = text(response).await;
    assert!(message.contains("Quick Connect"), "{message}");
    assert!(message.contains("/web"), "{message}");
    let users = harness
        .send(signed(
            "GET",
            "/Users",
            &web_header(&harness.token("web-1").await, "web-1"),
            Body::empty(),
        ))
        .await;
    assert_eq!(users.status(), StatusCode::OK);
    assert!(body_json(users).await.is_array());
    let removed = harness
        .send(
            Request::post("/link/authorize")
                .header(header::COOKIE, harness.cookie())
                .body(Body::from(format!("csrf={}&code=123456", harness.csrf)))
                .expect("a request"),
        )
        .await;
    assert_eq!(removed.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn quick_connect_links_a_device_through_jellyfin_web() {
    let harness = Harness::new().await;
    let response = harness
        .send(
            Request::post("/QuickConnect/Initiate")
                .header("x-emby-authorization", CLIENT_HEADER)
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let started = body_json(response).await;
    let secret = started["Secret"].as_str().expect("a secret").to_owned();
    let code = started["Code"].as_str().expect("a code").to_owned();
    assert_eq!(started["Authenticated"], json!(false));
    assert_eq!(started["DeviceId"], json!("phone-1"));

    let status = harness
        .send(get(&format!("/QuickConnect/Connect?secret={secret}")))
        .await;
    assert_eq!(body_json(status).await["Authenticated"], json!(false));

    let web_token = harness.token("web-1").await;
    let authorize = |header: Option<String>| {
        let request = Request::post(format!("/QuickConnect/Authorize?code={code}"));
        let request = match header {
            Some(header) => request.header(header::AUTHORIZATION, header),
            None => request,
        };
        request.body(Body::empty()).expect("a request")
    };
    let refused = harness.send(authorize(None)).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    let authorized = harness
        .send(authorize(Some(web_header(&web_token, "web-1"))))
        .await;
    assert_eq!(authorized.status(), StatusCode::OK);
    assert_eq!(body_json(authorized).await, json!(true));

    let status = harness
        .send(get(&format!("/QuickConnect/Connect?Secret={secret}")))
        .await;
    assert_eq!(body_json(status).await["Authenticated"], json!(true));

    let response = harness
        .send(
            Request::post("/Users/AuthenticateWithQuickConnect")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "Secret": secret }).to_string()))
                .expect("a request"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let result = body_json(response).await;
    let token = result["AccessToken"].as_str().expect("a token").to_owned();
    assert_eq!(result["User"]["Name"], json!("Alice <i>"));
    assert_eq!(result["SessionInfo"]["DeviceId"], json!("phone-1"));
    assert_eq!(result["ServerId"], result["User"]["ServerId"]);

    let again = harness
        .send(
            Request::post("/Users/AuthenticateWithQuickConnect")
                .body(Body::from(json!({ "Secret": secret }).to_string()))
                .expect("a request"),
        )
        .await;
    assert_eq!(again.status(), StatusCode::UNAUTHORIZED);

    let home = harness
        .send(
            Request::get("/link")
                .header(header::COOKIE, harness.cookie())
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert!(
        home.headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .is_some()
    );
    let page = text(home).await;
    assert!(page.contains("Alice &lt;i&gt;"), "{page}");
    assert!(page.contains("Jellyfin Android"), "{page}");
    assert!(page.contains("Pixel &lt;b&gt;8&lt;/b&gt;"), "{page}");
    assert!(!page.contains("<b>8"), "{page}");
    assert!(!page.contains("/link/authorize"), "{page}");
    assert!(page.contains("Quick Connect in the user menu"), "{page}");

    let other_device = harness
        .send(
            Request::post("/QuickConnect/Authorize?code=000000")
                .header(
                    header::AUTHORIZATION,
                    format!(r#"MediaBrowser DeviceId="other", Token="{token}""#),
                )
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(other_device.status(), StatusCode::UNAUTHORIZED);

    let logout = harness
        .send(
            Request::post("/Sessions/Logout")
                .header("x-emby-token", &token)
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    let left: Vec<String> = harness
        .auth
        .store()
        .devices(harness.user.id)
        .expect("a read")
        .into_iter()
        .map(|device| device.device_id)
        .collect();
    assert_eq!(left, ["web-1"]);
    let after = harness
        .send(
            Request::post("/Sessions/Logout")
                .header("x-emby-token", &token)
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_request_without_a_device_id_is_refused() {
    let harness = Harness::new().await;
    let response = harness
        .send(
            Request::post("/QuickConnect/Initiate")
                .header(header::AUTHORIZATION, r#"MediaBrowser Client="x""#)
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_helper_revokes_a_device_and_logs_out() {
    let harness = Harness::new().await;
    let status = harness
        .auth
        .initiate(
            crabby_auth::Client {
                device_id: "tv-1".into(),
                device_name: "TV".into(),
                ..Default::default()
            },
            web::now(),
        )
        .expect("a request");
    harness
        .auth
        .authorize(harness.user.id, &status.code, web::now())
        .expect("authorized");
    harness
        .auth
        .authenticate(&status.secret, web::now())
        .await
        .expect("a token");
    let revoked = harness
        .link_form(
            "/link/revoke",
            &format!("csrf={}&device=tv-1", harness.csrf),
        )
        .await;
    assert_eq!(revoked.status(), StatusCode::SEE_OTHER);
    assert!(
        harness
            .auth
            .store()
            .devices(harness.user.id)
            .expect("a read")
            .is_empty()
    );
    let logout = harness
        .link_form("/link/logout", &format!("csrf={}", harness.csrf))
        .await;
    assert_eq!(logout.status(), StatusCode::SEE_OTHER);
    assert!(
        harness
            .auth
            .sessions()
            .get(&harness.session, web::now())
            .is_none()
    );
}

#[tokio::test]
async fn a_callback_needs_the_login_cookie() {
    let harness = Harness::new().await;
    let response = harness.send(get("/link/callback?state=abc&code=def")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers()[header::LOCATION]
        .to_str()
        .expect("a location");
    assert_eq!(location, "/link?done=login-failed");
    let cookies: Vec<&str> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert!(
        cookies
            .iter()
            .all(|cookie| !cookie.starts_with("crabby_link_session")),
        "{cookies:?}"
    );
}

#[tokio::test]
async fn an_unreachable_provider_gives_a_notice() {
    let harness = Harness::new().await;
    let response = harness.send(get("/link/login")).await;
    assert_eq!(
        response.headers()[header::LOCATION],
        "/link?done=unavailable"
    );
    let page = text(harness.send(get("/link?done=unavailable")).await).await;
    assert!(page.contains("not available"), "{page}");
    let page = text(harness.send(get("/link?done=%3Cscript%3E")).await).await;
    assert!(!page.contains("<script>"), "{page}");
}

#[test]
fn dates_use_the_jellyfin_format() {
    assert_eq!(web::iso8601(0), "1970-01-01T00:00:00.0000000Z");
    assert_eq!(web::iso8601(951_782_400), "2000-02-29T00:00:00.0000000Z");
    assert_eq!(web::iso8601(1_800_000_000), "2027-01-15T08:00:00.0000000Z");
    assert_eq!(web::iso8601(-1), "1969-12-31T23:59:59.0000000Z");
}

#[test]
fn cookies_are_found_by_name() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        header::COOKIE,
        "a=1; crabby_link_session=xyz; b=2"
            .parse()
            .expect("a header"),
    );
    assert_eq!(web::cookie(&headers, "crabby_link_session"), Some("xyz"));
    assert_eq!(web::cookie(&headers, "c"), None);
}

fn web_header(token: &str, device_id: &str) -> String {
    format!(
        r#"MediaBrowser Client="Jellyfin Web", Device="Firefox", DeviceId="{device_id}", Version="12.4.0", Token="{token}""#
    )
}

fn signed(method: &str, path: &str, header: &str, body: Body) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, header)
        .body(body)
        .expect("a request")
}

fn filled(template: &str) -> String {
    let mut path = String::new();
    let mut inside = false;
    for letter in template.chars() {
        match letter {
            '{' => {
                inside = true;
                path.push('x');
            }
            '}' => inside = false,
            _ if inside => {}
            _ => path.push(letter),
        }
    }
    path
}

#[test]
fn paths_match_without_regard_to_case() {
    let paths = [
        "/System/Info/Public",
        "/Users/Me",
        "/Users/{s2}/Images/{s4}",
        "/Videos/{s2}/stream.{s4}",
        "/web/{*path}",
    ];
    let canonical = |path| crate::routes::canonical(&paths, path);
    assert_eq!(
        canonical("/system/info/PUBLIC").as_deref(),
        Some("/System/Info/Public")
    );
    assert_eq!(canonical("/users/me").as_deref(), Some("/Users/Me"));
    assert_eq!(
        canonical("/users/AbC/images/primary").as_deref(),
        Some("/Users/AbC/Images/primary")
    );
    assert_eq!(
        canonical("/videos/Id/STREAM.MKV").as_deref(),
        Some("/Videos/Id/stream.MKV")
    );
    assert_eq!(canonical("/web/Index.html"), None);
    assert_eq!(canonical("/Users/Me"), None);
    assert_eq!(canonical("/unknown/Path").as_deref(), None);
}

#[test]
fn the_outgoing_media_server_agent_has_the_reported_version() {
    assert_eq!(
        crabby_egress::Persona::MediaServer.user_agent(),
        Some(format!("Jellyfin-Server/{}", crate::routes::API_VERSION).as_str())
    );
}

#[tokio::test]
async fn the_server_answers_jellyfin_web_before_login() {
    let harness = Harness::new().await;
    let response = harness.send(get("/system/info/public")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let info = body_json(response).await;
    assert_eq!(info["Version"], json!(crate::routes::API_VERSION));
    assert_eq!(info["ProductName"], json!("Jellyfin Server"));
    assert_eq!(info["StartupWizardCompleted"], json!(true));
    assert_eq!(info["Id"], json!(crate::ids::server()));
    let branding = body_json(harness.send(get("/Branding/Configuration")).await).await;
    assert!(
        branding["LoginDisclaimer"]
            .as_str()
            .is_some_and(|text| text.contains("/web") && text.contains("Quick Connect"))
    );
    let ping = harness.send(get("/System/Ping")).await;
    assert_eq!(body_json(ping).await, json!("Jellyfin Server"));
    let private = harness.send(get("/System/Info")).await;
    assert_eq!(private.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn other_endpoints_give_empty_answers_of_their_shape() {
    let harness = Harness::new().await;
    let plugins = harness.send(get("/Plugins")).await;
    assert_eq!(plugins.status(), StatusCode::OK);
    assert_eq!(body_json(plugins).await, json!([]));
    let entries = body_json(harness.send(get("/System/ActivityLog/Entries")).await).await;
    assert_eq!(entries["Items"], json!([]));
    assert_eq!(entries["TotalRecordCount"], json!(0));
    let task = body_json(harness.send(get("/scheduledtasks/abc")).await).await;
    assert_eq!(task["State"], json!("Idle"));
    assert_eq!(task["Triggers"], json!([]));
    let themes = body_json(harness.send(get("/Items/abc/ThemeMedia")).await).await;
    assert_eq!(themes["ThemeVideosResult"]["Items"], json!([]));
    assert_eq!(
        themes["SoundtrackSongsResult"]["TotalRecordCount"],
        json!(0)
    );
    let capabilities = harness
        .send(
            Request::post("/Sessions/Capabilities/Full")
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
    assert_eq!(capabilities.status(), StatusCode::NO_CONTENT);
    let splash = harness.send(get("/Branding/Splashscreen")).await;
    assert_eq!(splash.status(), StatusCode::NOT_FOUND);
    let unknown = harness.send(get("/NoSuchEndpoint")).await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn no_endpoint_of_the_specification_fails() {
    let harness = Harness::new().await;
    let token = harness.token("web-1").await;
    for (template, method, _) in crate::routes::ENDPOINTS {
        let path = filled(template);
        for header in [String::new(), web_header(&token, "web-1")] {
            let request = Request::builder()
                .method(*method)
                .uri(&path)
                .header(header::AUTHORIZATION, &header)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .expect("a request");
            let response = harness.send(request).await;
            assert!(
                !response.status().is_server_error(),
                "{method} {path} gave {}",
                response.status()
            );
        }
    }
}

#[tokio::test]
async fn a_signed_in_device_reads_its_user_and_system() {
    let harness = Harness::new().await;
    let token = harness.token("web-1").await;
    let header = web_header(&token, "web-1");
    let me = harness
        .send(signed("GET", "/Users/Me", &header, Body::empty()))
        .await;
    assert_eq!(me.status(), StatusCode::OK);
    let me = body_json(me).await;
    assert_eq!(me["Name"], json!("Alice <i>"));
    let id = me["Id"].as_str().expect("an id").to_owned();
    let dashed = format!(
        "{}-{}-{}-{}-{}",
        &id[..8],
        &id[8..12],
        &id[12..16],
        &id[16..20],
        &id[20..]
    )
    .to_ascii_uppercase();
    let user = harness
        .send(signed(
            "GET",
            &format!("/users/{dashed}"),
            &header,
            Body::empty(),
        ))
        .await;
    assert_eq!(body_json(user).await["Id"], json!(id));
    let other = harness
        .send(signed("GET", "/Users/0123", &header, Body::empty()))
        .await;
    assert_eq!(other.status(), StatusCode::NOT_FOUND);
    let info = harness
        .send(signed("GET", "/System/Info", &header, Body::empty()))
        .await;
    assert_eq!(body_json(info).await["StartupWizardCompleted"], json!(true));
    let wrong_device = harness
        .send(signed(
            "GET",
            "/Users/Me",
            &web_header(&token, "web-2"),
            Body::empty(),
        ))
        .await;
    assert_eq!(wrong_device.status(), StatusCode::UNAUTHORIZED);
    let without_device = harness
        .send(
            Request::get(format!("/Users/Me?api_key={token}"))
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(without_device.status(), StatusCode::UNAUTHORIZED);
    let with_query_device = harness
        .send(
            Request::get(format!("/Users/Me?api_key={token}&DeviceId=web-1"))
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(with_query_device.status(), StatusCode::OK);
}

#[tokio::test]
async fn display_preferences_are_stored_for_the_user() {
    let harness = Harness::new().await;
    let token = harness.token("web-1").await;
    let header = web_header(&token, "web-1");
    let me = body_json(
        harness
            .send(signed("GET", "/Users/Me", &header, Body::empty()))
            .await,
    )
    .await;
    let user = me["Id"].as_str().expect("an id");
    let path = &format!("/DisplayPreferences/usersettings?userId={user}&client=emby");
    let other = harness
        .send(signed(
            "GET",
            "/DisplayPreferences/usersettings?userId=x&client=emby",
            &header,
            Body::empty(),
        ))
        .await;
    assert_eq!(other.status(), StatusCode::FORBIDDEN);
    let initial = body_json(
        harness
            .send(signed("GET", path, &header, Body::empty()))
            .await,
    )
    .await;
    assert_eq!(initial["Id"], json!("usersettings"));
    assert_eq!(initial["Client"], json!("emby"));
    assert_eq!(initial["CustomPrefs"], json!({}));
    let mut changed = initial.clone();
    changed["CustomPrefs"] = json!({ "homesection0": "resume" });
    changed["Id"] = json!("other");
    let stored = harness
        .send(signed(
            "POST",
            path,
            &header,
            Body::from(changed.to_string()),
        ))
        .await;
    assert_eq!(stored.status(), StatusCode::NO_CONTENT);
    let read = body_json(
        harness
            .send(signed("GET", path, &header, Body::empty()))
            .await,
    )
    .await;
    assert_eq!(read["CustomPrefs"]["homesection0"], json!("resume"));
    assert_eq!(read["Id"], json!("usersettings"));
    let other_client = body_json(
        harness
            .send(signed(
                "GET",
                "/DisplayPreferences/usersettings?client=other",
                &header,
                Body::empty(),
            ))
            .await,
    )
    .await;
    assert_eq!(other_client["CustomPrefs"], json!({}));
    let refused = harness
        .send(signed("POST", path, &header, Body::from("[]")))
        .await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn jellyfin_web_is_served_with_and_without_compression() {
    let harness = Harness::new().await;
    let cookie = harness.web_cookie("web-1").await;
    let root = harness.send(get("/")).await;
    assert!(root.status().is_redirection());
    assert_eq!(root.headers()[header::LOCATION], "web/");
    let compressed = harness
        .send(
            Request::get("/web/")
                .header(header::COOKIE, &cookie)
                .header(header::ACCEPT_ENCODING, "br, gzip;q=0.8")
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(compressed.status(), StatusCode::OK);
    assert_eq!(compressed.headers()[header::CONTENT_ENCODING], "gzip");
    let tag = compressed.headers()[header::ETAG].clone();
    let plain = harness
        .send(
            Request::get("/web/index.html")
                .header(header::COOKIE, &cookie)
                .header(header::ACCEPT_ENCODING, "gzip;q=0")
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());
    assert!(
        plain.headers()[header::CONTENT_TYPE]
            .to_str()
            .is_ok_and(|kind| kind.starts_with("text/html"))
    );
    let page = text(plain).await;
    assert!(
        page.to_ascii_lowercase().starts_with("<!doctype html"),
        "{page}"
    );
    let revalidate = |tag: String, encoding: &'static str| {
        Request::get("/web/index.html")
            .header(header::COOKIE, &cookie)
            .header(header::IF_NONE_MATCH, tag)
            .header(header::ACCEPT_ENCODING, encoding)
            .body(Body::empty())
            .expect("a request")
    };
    let tag = tag.to_str().expect("a tag").to_owned();
    let cached = harness.send(revalidate(tag.clone(), "gzip")).await;
    assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
    let weak = harness.send(revalidate(format!("W/{tag}"), "gzip")).await;
    assert_eq!(weak.status(), StatusCode::NOT_MODIFIED);
    let other_encoding = harness.send(revalidate(tag, "identity")).await;
    assert_eq!(other_encoding.status(), StatusCode::OK);
    let config = harness.send(get("/web/config.json")).await;
    assert!(body_json(config).await["themes"].is_array());
    let missing = harness.send(get("/web/no-such-file.js")).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

fn public_login() -> String {
    format!(
        "{}/link/login?to=web",
        crabby_config::PUBLIC_URL.trim_end_matches('/')
    )
}

fn location(response: &Response) -> &str {
    response.headers()[header::LOCATION]
        .to_str()
        .expect("a location")
}

#[tokio::test]
async fn jellyfin_web_without_a_web_login_goes_to_the_identity_provider() {
    let harness = Harness::new().await;
    for request in [
        get("/web/"),
        get("/web/index.html"),
        with_cookie("/web/", "crabby_web=not-sealed"),
    ] {
        let response = harness.send(request).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), public_login());
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    let config = harness.send(get("/web/config.json")).await;
    assert_eq!(config.status(), StatusCode::OK);
    let login = harness.send(get("/link/login?to=web")).await;
    assert_eq!(location(&login), "/link?done=unavailable");
    assert!(
        set_cookies(&login)
            .iter()
            .any(|cookie| cookie.starts_with("crabby_link_next=web;")),
        "{:?}",
        set_cookies(&login)
    );
    let failed = harness
        .send(with_cookie(
            "/link/callback?state=abc&code=def",
            "crabby_link_next=web",
        ))
        .await;
    assert_eq!(location(&failed), "/link?done=login-failed");
    assert!(
        set_cookies(&failed)
            .iter()
            .any(|cookie| cookie.starts_with("crabby_link_next=;")),
        "{:?}",
        set_cookies(&failed)
    );
    let page = text(harness.send(get("/link?done=web-failed")).await).await;
    assert!(page.contains("Jellyfin Web cannot log in"), "{page}");
    assert!(page.contains("href=\"/web/\""), "{page}");
}

#[tokio::test]
async fn the_web_login_page_runs_only_its_own_script() {
    let harness = Harness::new().await;
    let expired = harness.send(get("/link/web")).await;
    assert_eq!(location(&expired), "/link?done=expired");
    let page = harness
        .send(with_cookie("/link/web", &harness.cookie()))
        .await;
    assert_eq!(page.status(), StatusCode::OK);
    let policy = page.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .expect("a policy")
        .to_owned();
    assert!(policy.contains("script-src 'self'"), "{policy}");
    assert!(!policy.contains("unsafe"), "{policy}");
    let page = text(page).await;
    assert!(
        page.contains(&format!("data-csrf=\"{}\"", harness.csrf)),
        "{page}"
    );
    assert!(page.contains("src=\"/link/web.js\""), "{page}");
    let script = harness.send(get("/link/web.js")).await;
    assert!(
        script.headers()[header::CONTENT_TYPE]
            .to_str()
            .is_ok_and(|kind| kind.starts_with("text/javascript"))
    );
    let script = text(script).await;
    assert!(script.contains("jellyfin_credentials"), "{script}");
    assert!(script.contains("_deviceId2"), "{script}");
}

#[tokio::test]
async fn jellyfin_web_gets_a_token_for_its_own_device_once() {
    let harness = Harness::new().await;
    let wrong = json!({"csrf": "wrong", "deviceId": "web-1"}).to_string();
    let refused = harness
        .send(
            Request::post("/link/web/token")
                .header(header::COOKIE, harness.cookie())
                .body(Body::from(wrong))
                .expect("a request"),
        )
        .await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let unnamed = harness.web_login("").await;
    assert_eq!(unnamed.status(), StatusCode::BAD_REQUEST);
    let response = harness.web_login("web-1").await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookies = set_cookies(&response);
    assert!(
        cookies
            .iter()
            .any(|cookie| cookie.starts_with("crabby_link_session=;")),
        "{cookies:?}"
    );
    let cookie = web_cookie(&response).expect("a web cookie");
    assert!(
        cookies.iter().any(|set| set.starts_with(&cookie)
            && set.contains("Path=/;")
            && set.contains("HttpOnly")),
        "{cookies:?}"
    );
    let login = body_json(response).await;
    assert_eq!(login["ServerId"], json!(crate::ids::server()));
    assert_eq!(login["UserId"], json!(crate::ids::user(&harness.user)));
    let token = login["AccessToken"].as_str().expect("a token");
    assert!(!cookie.contains(token), "the cookie holds the token");
    let info = harness
        .send(signed(
            "GET",
            "/System/Info",
            &web_header(token, "web-1"),
            Body::empty(),
        ))
        .await;
    assert_eq!(info.status(), StatusCode::OK);
    let other = harness
        .send(signed(
            "GET",
            "/System/Info",
            &web_header(token, "web-2"),
            Body::empty(),
        ))
        .await;
    assert_eq!(other.status(), StatusCode::UNAUTHORIZED);
    let device = harness
        .auth
        .device(token, web::now())
        .expect("the store")
        .expect("the device")
        .1;
    assert_eq!(device.client, "Jellyfin Web");
    assert_eq!(device.name, "Firefox");
    let served = harness.send(with_cookie("/web/", &cookie)).await;
    assert_eq!(served.status(), StatusCode::OK);
    let again = harness.web_login("web-1").await;
    assert_eq!(again.status(), StatusCode::FORBIDDEN);
    harness
        .auth
        .store()
        .revoke_device(harness.user.id, "web-1")
        .await
        .expect("a revocation");
    let revoked = harness.send(with_cookie("/web/", &cookie)).await;
    assert_eq!(location(&revoked), public_login());
}

#[tokio::test]
async fn a_logout_keeps_jellyfin_web_on_its_login_page() {
    let harness = Harness::new().await;
    let login = harness.web_login("web-1").await;
    let cookie = web_cookie(&login).expect("a web cookie");
    let token = body_json(login).await["AccessToken"]
        .as_str()
        .expect("a token")
        .to_owned();
    let logout = |cookie: Option<&str>| {
        let request = Request::post("/Sessions/Logout")
            .header(header::AUTHORIZATION, web_header(&token, "web-1"));
        let request = match cookie {
            Some(cookie) => request.header(header::COOKIE, cookie),
            None => request,
        };
        request.body(Body::empty()).expect("a request")
    };
    let first = harness.send(logout(Some(&cookie))).await;
    assert_eq!(first.status(), StatusCode::NO_CONTENT);
    let out = web_cookie(&first).expect("a logged-out cookie");
    assert_eq!(out, "crabby_web=out");
    let attributes = set_cookies(&first)
        .into_iter()
        .find(|set| set.starts_with("crabby_web="))
        .expect("the logged-out cookie");
    assert!(
        attributes.contains("; Path=/;") && attributes.contains("HttpOnly"),
        "{attributes}"
    );
    let linked = harness
        .send(with_cookie("/Branding/Configuration", &cookie))
        .await;
    assert_eq!(linked.headers()[header::VARY], "cookie");
    assert_eq!(linked.headers()[header::CACHE_CONTROL], "no-store");
    let linked = body_json(linked).await;
    assert!(
        linked["LoginDisclaimer"]
            .as_str()
            .is_some_and(|text| text.starts_with("<form")),
        "{linked}"
    );
    let second = harness.send(logout(Some(&cookie))).await;
    assert_eq!(second.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(web_cookie(&second).as_deref(), Some("crabby_web=out"));
    let other_client = harness.send(logout(None)).await;
    assert!(set_cookies(&other_client).is_empty());
    let page = harness.send(with_cookie("/web/", &out)).await;
    assert_eq!(page.status(), StatusCode::OK);
    let revoked = harness.send(with_cookie("/web/", &cookie)).await;
    assert_eq!(location(&revoked), public_login());
    let branding = body_json(
        harness
            .send(with_cookie("/Branding/Configuration", &out))
            .await,
    )
    .await;
    let disclaimer = branding["LoginDisclaimer"].as_str().expect("a disclaimer");
    assert!(
        disclaimer.starts_with("<form action=\"/link/login\" method=\"get\">"),
        "{disclaimer}"
    );
    assert!(
        disclaimer.contains("name=\"to\" value=\"web\""),
        "{disclaimer}"
    );
    assert!(disclaimer.contains(".manualLoginForm"), "{disclaimer}");
    let plain = body_json(harness.send(get("/Branding/Configuration")).await).await;
    let plain = plain["LoginDisclaimer"].as_str().expect("a disclaimer");
    assert!(!plain.contains('<'), "{plain}");
}

#[tokio::test]
async fn jellyfin_desktop_finds_the_server_before_the_web_login() {
    let harness = Harness::new().await;
    let agent = "JellyfinDesktop/2.0.0 (Linux; x86_64) Chrome/130.0.0.0";
    let request = |method: Method, path: &str| {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::USER_AGENT, agent)
            .body(Body::empty())
            .expect("a request")
    };
    let root = harness.send(request(Method::HEAD, "/")).await;
    assert!(root.status().is_redirection());
    assert_eq!(location(&root), "web/");
    for path in ["/web/", "/web/index.html"] {
        let resolved = harness.send(request(Method::HEAD, path)).await;
        assert_eq!(resolved.status(), StatusCode::OK, "{path}");
    }
    let info = harness
        .send(request(Method::GET, "/System/Info/Public"))
        .await;
    let info = body_json(info).await;
    assert!(
        info["Id"].as_str().is_some_and(|id| !id.is_empty()),
        "{info}"
    );
    let page = harness.send(request(Method::GET, "/web/")).await;
    assert_eq!(page.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&page), public_login());
}

const CLIENT_ORIGIN: &str = "http://tauri.localhost";
const ASKED_HEADERS: &str = "authorization, content-type";
const ASKED_METHOD: &str = "POST";
const ANY_ORIGIN: &str = "*";
const PREFLIGHT_CACHE_SECONDS: &str = "7200";
const PREFLIGHT_VARY: &str = "Access-Control-Request-Method, Access-Control-Request-Headers";
const COOKIE_VARY: &str = "cookie";

fn bare_preflight(path: &str) -> Request<Body> {
    Request::builder()
        .method(Method::OPTIONS)
        .uri(path)
        .header(header::ORIGIN, CLIENT_ORIGIN)
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, ASKED_METHOD)
        .body(Body::empty())
        .expect("a request")
}

fn preflight(path: &str) -> Request<Body> {
    let mut request = bare_preflight(path);
    request.headers_mut().insert(
        header::ACCESS_CONTROL_REQUEST_HEADERS,
        header::HeaderValue::from_static(ASKED_HEADERS),
    );
    request
}

fn no_origin(response: &Response) -> bool {
    response
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .is_none()
}

fn from_origin(mut request: Request<Body>) -> Request<Body> {
    request.headers_mut().insert(
        header::ORIGIN,
        header::HeaderValue::from_static(CLIENT_ORIGIN),
    );
    request
}

fn any_origin(response: &Response) -> bool {
    response
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .is_some_and(|value| value == ANY_ORIGIN)
}

#[tokio::test]
async fn a_client_on_another_origin_passes_the_preflight_and_reads_the_api() {
    let harness = Harness::new().await;
    for path in [
        "/Items/0123456789abcdef0123456789abcdef/PlaybackInfo",
        "/Users/AuthenticateWithQuickConnect",
        "/System/Info/Public",
        "/Not/A/Jellyfin/Path",
    ] {
        let response = harness.send(preflight(path)).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT, "{path}");
        assert!(any_origin(&response), "{path}");
        let headers = response.headers();
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_METHODS], ASKED_METHOD);
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_HEADERS], ASKED_HEADERS);
        assert_eq!(
            headers[header::ACCESS_CONTROL_MAX_AGE],
            PREFLIGHT_CACHE_SECONDS
        );
        assert_eq!(headers[header::VARY], PREFLIGHT_VARY);
        assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_CREDENTIALS));
    }
    let simple = harness.send(bare_preflight("/UserViews")).await;
    assert_eq!(simple.status(), StatusCode::NO_CONTENT);
    assert!(any_origin(&simple));
    assert!(
        !simple
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_HEADERS)
    );
    let branding = harness
        .send(from_origin(
            Request::get("/Branding/Configuration")
                .body(Body::empty())
                .expect("a request"),
        ))
        .await;
    assert!(any_origin(&branding));
    assert_eq!(branding.headers()[header::VARY], COOKIE_VARY);
    let token = harness.token("other-origin").await;
    let views = harness
        .send(from_origin(signed(
            "GET",
            "/UserViews",
            &web_header(&token, "other-origin"),
            Body::empty(),
        )))
        .await;
    assert_eq!(views.status(), StatusCode::OK);
    assert!(any_origin(&views));
    assert!(
        !views
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
    );
    let refused = harness
        .send(from_origin(
            Request::get("/UserViews")
                .body(Body::empty())
                .expect("a request"),
        ))
        .await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert!(any_origin(&refused));
    let public = harness
        .send(from_origin(
            Request::get("/System/Info/Public")
                .body(Body::empty())
                .expect("a request"),
        ))
        .await;
    assert_eq!(public.status(), StatusCode::OK);
    assert!(any_origin(&public));
}

#[tokio::test]
async fn the_link_helper_does_not_answer_other_origins() {
    let harness = Harness::new().await;
    for path in ["/link", "/link/revoke", "/LINK/Revoke", "/link/web/token"] {
        let response = harness.send(preflight(path)).await;
        assert_ne!(response.status(), StatusCode::NO_CONTENT, "{path}");
        assert!(no_origin(&response), "{path}");
    }
    let home = harness
        .send(from_origin(
            Request::get("/link")
                .body(Body::empty())
                .expect("a request"),
        ))
        .await;
    assert!(no_origin(&home));
    let token = harness
        .send(from_origin(
            Request::post("/link/web/token")
                .body(Body::empty())
                .expect("a request"),
        ))
        .await;
    assert!(no_origin(&token));
    for path in ["/%6Cink/web/token", "//link/web/token"] {
        let disguised = harness
            .send(from_origin(
                Request::post(path).body(Body::empty()).expect("a request"),
            ))
            .await;
        assert_eq!(disguised.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn an_android_web_view_keeps_the_quick_connect_login() {
    let harness = Harness::new().await;
    let agent = "Mozilla/5.0 (Linux; Android 14; Pixel 8 Build/AP2A; wv) AppleWebKit/537.36 \
                 (KHTML, like Gecko) Version/4.0 Chrome/131.0.0.0 Mobile Safari/537.36";
    let page = harness
        .send(
            Request::get("/web/")
                .header(header::USER_AGENT, agent)
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(page.status(), StatusCode::OK);
    let browser = harness
        .send(
            Request::get("/web/")
                .header(header::USER_AGENT, agent.replace("; wv)", ")"))
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(browser.status(), StatusCode::SEE_OTHER);
    let stale = harness
        .send(
            Request::get("/Branding/Configuration")
                .header(header::USER_AGENT, agent)
                .header(header::COOKIE, "crabby_web=out")
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    let token = harness.token("phone-web").await;
    let logout = harness
        .send(
            Request::post("/Sessions/Logout")
                .header(header::USER_AGENT, agent)
                .header(header::COOKIE, "crabby_web=out")
                .header(header::AUTHORIZATION, web_header(&token, "phone-web"))
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    assert!(set_cookies(&logout).is_empty());
    let stale = body_json(stale).await;
    assert!(
        stale["LoginDisclaimer"]
            .as_str()
            .is_some_and(|text| !text.contains('<')),
        "{stale}"
    );
}

#[tokio::test]
async fn a_web_device_id_matches_the_one_in_the_header() {
    let harness = Harness::new().await;
    let long = format!("TW96aWxsYS81LjAg+/{}", "QUJD".repeat(80));
    let response = harness.web_login(&long).await;
    assert_eq!(response.status(), StatusCode::OK);
    let token = body_json(response).await["AccessToken"]
        .as_str()
        .expect("a token")
        .to_owned();
    let encoded: String = long
        .chars()
        .map(|letter| match letter {
            '+' => "%2B".to_owned(),
            '/' => "%2F".to_owned(),
            other => other.to_string(),
        })
        .collect();
    let info = harness
        .send(signed(
            "GET",
            "/System/Info",
            &web_header(&token, &encoded),
            Body::empty(),
        ))
        .await;
    assert_eq!(info.status(), StatusCode::OK);
    let device = harness
        .auth
        .device(&token, web::now())
        .expect("the store")
        .expect("the device")
        .1;
    assert_eq!(device.device_id.chars().count(), 256);
    assert!(long.starts_with(&device.device_id));
}

#[test]
fn the_websocket_key_follows_the_standard() {
    assert_eq!(
        crate::socket::accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
}

const MASK: [u8; 4] = [1, 2, 3, 4];
const TEXT_FRAME: u8 = 0x1;
const CLOSE_FRAME: u8 = 0x8;
const PING_FRAME: u8 = 0x9;
const PONG_FRAME: u8 = 0xa;
const FINAL_BIT: u8 = 0x80;
const MASK_BIT: u8 = 0x80;
const GOING_AWAY: u16 = 1001;
const PROTOCOL_ERROR: u16 = 1002;
const PIPE_BYTES: usize = 4096;

fn client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    masked_frame(FINAL_BIT | opcode, payload)
}

fn masked_frame(first: u8, payload: &[u8]) -> Vec<u8> {
    let length = u8::try_from(payload.len()).expect("a short payload");
    let mut frame = vec![first, MASK_BIT | length];
    frame.extend_from_slice(&MASK);
    frame.extend(
        payload
            .iter()
            .enumerate()
            .map(|(index, byte)| byte ^ MASK[index % MASK.len()]),
    );
    frame
}

async fn server_frame(stream: &mut tokio::io::DuplexStream) -> (u8, Vec<u8>) {
    use tokio::io::AsyncReadExt;
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).await.expect("a frame head");
    assert_eq!(head[1] & MASK_BIT, 0, "server frames have no mask");
    let length = usize::from(head[1] & !MASK_BIT);
    let mut payload = vec![0u8; length];
    stream.read_exact(&mut payload).await.expect("a payload");
    (head[0] & !FINAL_BIT, payload)
}

#[tokio::test]
async fn the_websocket_keeps_the_connection_alive() {
    use tokio::io::AsyncWriteExt;
    let (mut client, server) = tokio::io::duplex(PIPE_BYTES);
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(crate::socket::serve(server, stopped));
    let (opcode, payload) = server_frame(&mut client).await;
    assert_eq!(opcode, TEXT_FRAME);
    let first: Value = serde_json::from_slice(&payload).expect("JSON");
    assert_eq!(first["MessageType"], json!("ForceKeepAlive"));
    assert_eq!(first["Data"], json!(60));
    client
        .write_all(&client_frame(TEXT_FRAME, br#"{"MessageType":"KeepAlive"}"#))
        .await
        .expect("a write");
    let (opcode, payload) = server_frame(&mut client).await;
    assert_eq!(opcode, TEXT_FRAME);
    let reply: Value = serde_json::from_slice(&payload).expect("JSON");
    assert_eq!(reply["MessageType"], json!("KeepAlive"));
    client
        .write_all(&client_frame(PING_FRAME, b"ping"))
        .await
        .expect("a write");
    assert_eq!(
        server_frame(&mut client).await,
        (PONG_FRAME, b"ping".to_vec())
    );
    stop.send(true).expect("a receiver");
    let (opcode, payload) = server_frame(&mut client).await;
    assert_eq!(opcode, CLOSE_FRAME);
    assert_eq!(payload, GOING_AWAY.to_be_bytes());
    drop(client);
    task.await.expect("the task").expect("a clean end");
}

#[tokio::test]
async fn the_websocket_refuses_frames_without_a_mask() {
    use tokio::io::AsyncWriteExt;
    let (mut client, server) = tokio::io::duplex(PIPE_BYTES);
    let (_stop, stopped) = watch::channel(false);
    let task = tokio::spawn(crate::socket::serve(server, stopped));
    server_frame(&mut client).await;
    client
        .write_all(&[FINAL_BIT | TEXT_FRAME, 2, b'h', b'i'])
        .await
        .expect("a write");
    let (opcode, payload) = server_frame(&mut client).await;
    assert_eq!(opcode, CLOSE_FRAME);
    assert_eq!(payload, PROTOCOL_ERROR.to_be_bytes());
    drop(client);
    task.await.expect("the task").expect("a clean end");
}

const CONTINUATION_FRAME: u8 = 0x0;
const NORMAL_CLOSE: u16 = 1000;
const LONG_CONTROL: usize = 126;

#[tokio::test]
async fn the_websocket_joins_fragments_around_a_ping() {
    use tokio::io::AsyncWriteExt;
    let (mut client, server) = tokio::io::duplex(PIPE_BYTES);
    let (_stop, stopped) = watch::channel(false);
    let task = tokio::spawn(crate::socket::serve(server, stopped));
    server_frame(&mut client).await;
    let mut frames = masked_frame(TEXT_FRAME, br#"{"MessageType":"#);
    frames.extend(client_frame(PING_FRAME, b"p"));
    frames.extend(masked_frame(
        FINAL_BIT | CONTINUATION_FRAME,
        br#""KeepAlive"}"#,
    ));
    frames.extend(client_frame(CLOSE_FRAME, &NORMAL_CLOSE.to_be_bytes()));
    client.write_all(&frames).await.expect("a write");
    assert_eq!(server_frame(&mut client).await, (PONG_FRAME, b"p".to_vec()));
    let (opcode, payload) = server_frame(&mut client).await;
    assert_eq!(opcode, TEXT_FRAME);
    let reply: Value = serde_json::from_slice(&payload).expect("JSON");
    assert_eq!(reply["MessageType"], json!("KeepAlive"));
    assert_eq!(
        server_frame(&mut client).await,
        (CLOSE_FRAME, NORMAL_CLOSE.to_be_bytes().to_vec())
    );
    drop(client);
    task.await.expect("the task").expect("a clean end");
}

#[tokio::test]
async fn the_websocket_refuses_long_control_frames_and_bad_text() {
    use tokio::io::AsyncWriteExt;
    for frame in [
        {
            let mut frame = vec![FINAL_BIT | PING_FRAME, MASK_BIT | 126];
            frame.extend_from_slice(&u16::try_from(LONG_CONTROL).expect("a length").to_be_bytes());
            frame.extend_from_slice(&MASK);
            frame.extend(std::iter::repeat_n(0u8, LONG_CONTROL));
            (frame, PROTOCOL_ERROR)
        },
        (client_frame(CLOSE_FRAME, &[3]), PROTOCOL_ERROR),
        (client_frame(TEXT_FRAME, &[0xff, 0xfe]), 1007),
    ] {
        let (bytes, code) = frame;
        let (mut client, server) = tokio::io::duplex(PIPE_BYTES);
        let (_stop, stopped) = watch::channel(false);
        let task = tokio::spawn(crate::socket::serve(server, stopped));
        server_frame(&mut client).await;
        client.write_all(&bytes).await.expect("a write");
        assert_eq!(
            server_frame(&mut client).await,
            (CLOSE_FRAME, code.to_be_bytes().to_vec())
        );
        drop(client);
        task.await.expect("the task").expect("a clean end");
    }
}

#[tokio::test]
async fn the_websocket_upgrade_needs_a_token_and_headers() {
    let harness = Harness::new().await;
    let token = harness.token("web-1").await;
    let anonymous = harness.send(get("/socket")).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let plain = harness
        .send(get(&format!("/socket?api_key={token}&deviceId=web-1")))
        .await;
    assert_eq!(plain.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_websocket_upgrades_over_a_real_connection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let harness = Harness::new().await;
    let token = harness.token("web-1").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let address = listener.local_addr().expect("an address");
    let app = router(harness.app());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("a connection");
    let request = format!(
        "GET /socket?api_key={token}&deviceId=web-1 HTTP/1.1\r\nHost: {address}\r\n\
         Upgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("a request");
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).await.expect("a response");
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).expect("text").to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 101"), "{head}");
    assert!(
        head.contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="),
        "{head}"
    );
    let mut frame = [0u8; 2];
    stream.read_exact(&mut frame).await.expect("a frame");
    assert_eq!(frame[0], FINAL_BIT | TEXT_FRAME);
    let mut payload = vec![0u8; usize::from(frame[1])];
    stream.read_exact(&mut payload).await.expect("a payload");
    let first: Value = serde_json::from_slice(&payload).expect("JSON");
    assert_eq!(first["MessageType"], json!("ForceKeepAlive"));
    server.abort();
}

#[test]
fn a_saved_time_gives_the_wait_until_the_next_refresh() {
    let limit = std::time::Duration::from_secs(100);
    assert_eq!(seconds_until(150, 100, limit).as_secs(), 50);
    assert!(seconds_until(50, 100, limit).is_zero());
    assert_eq!(seconds_until(i64::MAX, i64::MIN, limit), limit);
    assert!(seconds_until(i64::MIN, i64::MAX, limit).is_zero());
}

#[test]
fn a_failed_refresh_is_retried_soon_and_then_less_often() {
    let limit = FIRST_METADATA_RETRY * 5;
    let mut backoff = Backoff::new(limit);
    let waits: Vec<_> = (0..4).map(|_| backoff.next(Refresh::Failed)).collect();
    assert_eq!(
        waits,
        [
            Some(FIRST_METADATA_RETRY),
            Some(FIRST_METADATA_RETRY * 2),
            Some(FIRST_METADATA_RETRY * 4),
            Some(limit)
        ]
    );
    assert_eq!(backoff.next(Refresh::Done), None);
    assert_eq!(backoff.next(Refresh::Failed), Some(FIRST_METADATA_RETRY));
    let short = FIRST_METADATA_RETRY / 2;
    assert_eq!(Backoff::new(short).next(Refresh::Failed), Some(short));
}

#[test]
fn a_long_unreachable_network_falls_back_to_the_longer_waits() {
    let mut backoff = Backoff::new(FIRST_METADATA_RETRY * 1000);
    for _ in 0..UNREACHABLE_RETRIES {
        let wait = backoff.next(Refresh::Unreachable).expect("a wait");
        assert!(wait <= UNREACHABLE_RETRY_LIMIT);
    }
    assert_eq!(
        backoff.next(Refresh::Unreachable),
        Some(FIRST_METADATA_RETRY)
    );
    assert_eq!(
        backoff.next(Refresh::Unreachable),
        Some(FIRST_METADATA_RETRY * 2)
    );
    assert_eq!(backoff.next(Refresh::Done), None);
    assert_eq!(
        backoff.next(Refresh::Unreachable),
        Some(FIRST_UNREACHABLE_RETRY)
    );
}

#[test]
fn an_unreachable_network_is_retried_within_a_minute() {
    let mut backoff = Backoff::new(FIRST_METADATA_RETRY * 1000);
    let waits: Vec<_> = (0..6).map(|_| backoff.next(Refresh::Unreachable)).collect();
    assert_eq!(waits[0], Some(FIRST_UNREACHABLE_RETRY));
    assert_eq!(waits[1], Some(FIRST_UNREACHABLE_RETRY * 2));
    assert_eq!(waits[5], Some(UNREACHABLE_RETRY_LIMIT));
    assert_eq!(backoff.next(Refresh::Failed), Some(FIRST_METADATA_RETRY));
    assert_eq!(backoff.next(Refresh::Done), None);
    assert_eq!(
        backoff.next(Refresh::Unreachable),
        Some(FIRST_UNREACHABLE_RETRY)
    );
}
