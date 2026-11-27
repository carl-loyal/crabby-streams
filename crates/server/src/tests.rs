use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use crabby_auth::{Auth, Error, Reply, Transport};
use crabby_config::credentials::Secret;
use crabby_store::{Store, User};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{router, web};

const STORAGE_SECRET: &str = "0123456789abcdef0123456789abcdef-server-test";
const BODY_LIMIT: usize = 1 << 20;
const CLIENT_HEADER: &str = r#"MediaBrowser Client="Jellyfin Android", Device="Pixel <b>8</b>", DeviceId="phone-1", Version="2.6.3""#;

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

struct Harness {
    directory: PathBuf,
    auth: Arc<Auth<Offline>>,
    user: User,
    session: String,
    csrf: String,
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
        let auth = Arc::new(Auth::new(store, Offline));
        let session = auth
            .sessions()
            .create(user.id, web::now())
            .expect("a session");
        let csrf = auth
            .sessions()
            .get(&session, web::now())
            .expect("the session")
            .csrf;
        Self {
            directory,
            auth,
            user,
            session,
            csrf,
        }
    }

    async fn send(&self, request: Request<Body>) -> Response {
        router(Arc::clone(&self.auth))
            .oneshot(request)
            .await
            .expect("a response")
    }

    fn cookie(&self) -> String {
        format!("crabby_link_session={}", self.session)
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
    assert!(text(response).await.contains("Quick Connect"));
}

#[tokio::test]
async fn quick_connect_links_a_device_through_the_helper() {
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

    let refused = harness
        .link_form("/link/authorize", &format!("csrf=wrong&code={code}"))
        .await;
    assert_eq!(refused.status(), StatusCode::SEE_OTHER);
    let authorized = harness
        .link_form(
            "/link/authorize",
            &format!("csrf={}&code={code}", harness.csrf),
        )
        .await;
    assert_eq!(authorized.status(), StatusCode::OK);
    let page = text(authorized).await;
    assert!(page.contains("is authorized"), "{page}");
    assert!(page.contains("Pixel &lt;b&gt;8&lt;/b&gt;"), "{page}");
    assert!(!page.contains("<b>8"), "{page}");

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
    assert!(
        harness
            .auth
            .store()
            .devices(harness.user.id)
            .expect("a read")
            .is_empty()
    );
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
