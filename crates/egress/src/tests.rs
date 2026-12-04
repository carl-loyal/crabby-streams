use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crabby_config::credentials::{IndexerKey, Secret};
use crabby_config::{Indexer, IndexerLimits, torbox};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};
use wreq::Method;
use wreq::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue, USER_AGENT};
use wreq_util::Profile;

use crate::lanes::{
    PLAYBACK_RESERVED_REQUESTS, PLAYBACK_START_WINDOWS, RESCUE_RESERVED_REQUESTS,
    SMALLEST_YIELDED_REST, SPARE_RESERVE_LANES,
};
use crate::line::Stage;
use crate::{
    AddressOrder, Anonymous, Credentialed, Error, Lanes, PROFILE, Persona, Placement, Priority,
    RateLimiter, Received, SubtitleHeaders, Turn, send_limited,
};

const SECRET: &str = "secret-value-for-the-test";
const ALLOWED_ADDRESS: &str = "127.0.0.1:0";
const OTHER_ADDRESS: &str = "127.0.0.2:0";
const LOOPBACK_TEST_HOST: &str = "replica.localhost";
const NAME_PORT: u16 = 443;
const THIRD_ADDRESS: &str = "127.0.0.3:0";
const NO_CONNECTION_WAIT: Duration = Duration::from_millis(300);
const REQUEST_HEAD_LIMIT: usize = 16 * 1024;
const LONG_RETRY_AFTER: Duration = Duration::from_secs(3600);
const LANE_COUNT: usize = 2;
const PRIORITY_LANES: usize = 4;
const SHARE_TEST_LANES: usize = 8;
const START_STAGGER: Duration = Duration::from_millis(10);
const SOCKETS_PER_LANE: usize = 2;
const SINGLE_LANE: usize = 1;
const UNUSED_LANE_URL: &str = "http://127.0.0.1:9/file";
const LANE_WAIT: Duration = Duration::from_millis(100);
const RANGE_REQUESTS: usize = 40;
const RANGE_BYTES: u64 = 4096;
const FILE_BYTES: u64 = 1 << 20;
const ANSWER_DELAY: Duration = Duration::from_millis(5);
const CLOSE_SETTLE: Duration = Duration::from_millis(300);
const UNHINDERED_REQUESTS: NonZeroU32 = NonZeroU32::new(1000).unwrap();
const LIMITER_WINDOW: Duration = Duration::from_millis(300);
const PACED_REQUESTS: NonZeroU32 = NonZeroU32::new(2).unwrap();
const SHARED_PACE: NonZeroU32 = NonZeroU32::new(6).unwrap();
const BACKGROUND_STARTS: u32 = 2;
const PACED_ROUNDS: u32 = 3;
const REFUSAL_PAUSE: Duration = Duration::from_secs(1);
const TIMER_SLACK: Duration = Duration::from_millis(50);
const REFUSAL_BODY: &str = "{\"error\":\"RATE_LIMIT_EXCEEDED\"}";
const BODY_PAUSE: Duration = Duration::from_millis(200);
const PIECES_AFTER_A_PAUSE: usize = 2;
const PLAYBACK_START_WAIT: Duration = Duration::from_secs(5);
const LEFT_AT_ONCE: usize = 20;
const TEST_WORKERS: usize = 2;
const WAITING_LANES: usize = 3;
const DRAIN_SLACK: Duration = Duration::from_secs(2);
const SLOW_PIECES: usize = 30;
const SLOW_PIECE_BYTES: u64 = 4096;
const SLOW_PIECES_READ: u64 = 4;
const WRITES_TO_SEE_A_CLOSE: u32 = 3;
const QUICK_PIECES: usize = 10;
const EARLY_PIECES_READ: u64 = 1;
const YIELDING_RANGE_BYTES: u64 = 2 * SMALLEST_YIELDED_REST;
const LANES_BESIDE_ONE_SPARE: usize = PRIORITY_LANES - 1;
const PAUSES_TO_YIELD: u32 = 3;
const SPARE_LANES_IN_USE: usize = 2;
const SHORTEST_REFUSAL_PAUSE: Duration = Duration::from_secs(1);
const LONG_ANSWER_BYTES: u64 = 4 * crate::lanes::LONGEST_DRAINED_REST;
const LONG_FILE_BYTES: u64 = 2 * LONG_ANSWER_BYTES;

fn chrome_version(profile: Profile) -> Option<u32> {
    format!("{profile:?}").strip_prefix("Chrome")?.parse().ok()
}

async fn listen(address: &str) -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind(address).await.expect("bind a test port");
    let address = listener.local_addr().expect("read the test address");
    (listener, address)
}

fn answer_once(listener: TcpListener, response: String) -> JoinHandle<String> {
    let raw = answer_once_raw(listener, response);
    tokio::spawn(async move { raw.await.expect("the request head").to_lowercase() })
}

fn answer_once_raw(listener: TcpListener, response: String) -> JoinHandle<String> {
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept the request");
        let mut head = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n")
            && head.len() < REQUEST_HEAD_LIMIT
        {
            let count = stream.read(&mut buffer).await.expect("read the request");
            if count == 0 {
                break;
            }
            head.extend_from_slice(&buffer[..count]);
        }
        stream
            .write_all(response.as_bytes())
            .await
            .expect("write the response");
        String::from_utf8_lossy(&head).into_owned()
    })
}

async fn assert_no_connection(listener: &TcpListener) {
    let accepted = tokio::time::timeout(NO_CONNECTION_WAIT, listener.accept()).await;
    assert!(accepted.is_err(), "a connection reached the other host");
}

fn ok_response() -> String {
    "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok".to_owned()
}

fn plain_http_client(address: SocketAddr, placement: Placement) -> Credentialed {
    Credentialed::for_plain_http_tests(
        &[&format!("http://{address}/")],
        Secret::from(SECRET.to_owned()),
        placement,
    )
    .expect("make the client")
}

fn example_indexer(url: &'static str) -> Indexer {
    Indexer {
        name: "example",
        url,
        api_key: true,
        spoof: true,
        happy_eyeballs: true,
        limits: IndexerLimits::default(),
    }
}

fn indexer_client(indexer: Indexer) -> Credentialed {
    Credentialed::indexer(IndexerKey {
        indexer,
        key: Secret::from(SECRET.to_owned()),
    })
    .expect("make the client")
}

#[test]
fn the_profile_is_the_newest_chrome_profile_of_wreq_util() {
    let newest = Profile::VARIANTS
        .iter()
        .filter_map(|profile| chrome_version(*profile))
        .max();
    assert!(chrome_version(PROFILE).is_some());
    assert_eq!(chrome_version(PROFILE), newest);
}

#[test]
fn torbox_credentials_refuse_other_hosts() {
    let client = Credentialed::torbox(Secret::from(SECRET.to_owned())).expect("make the client");
    for host in torbox::CREDENTIAL_HOSTS {
        assert!(
            client
                .get(&format!("https://{host}/v1/api/user/me"))
                .is_ok()
        );
    }
    assert!(client.get("https://API.TORBOX.APP/v1/api/user/me").is_ok());
    for url in [
        "https://example.org/",
        "https://api.torbox.app.example.org/",
        "https://api.torbox.app./",
        "https://api.torbox.app:8443/",
        "https://torbox.app/",
        "https://127.0.0.1/",
        "https://[::1]/",
    ] {
        assert!(
            matches!(client.get(url), Err(Error::ForbiddenHost(_))),
            "{url}"
        );
    }
    assert!(matches!(
        client.get("http://api.torbox.app/"),
        Err(Error::InsecureScheme)
    ));
    assert!(matches!(
        client.get("https://user:pass@api.torbox.app/"),
        Err(Error::Credentials)
    ));
    assert!(matches!(client.get("not a url"), Err(Error::InvalidUrl(_))));
}

#[test]
fn an_indexer_key_goes_only_to_its_indexer() {
    let client = indexer_client(example_indexer("https://indexer.example.org/1/api"));
    for url in [
        "https://indexer.example.org/1/api?t=search",
        "https://indexer.example.org/1/download?id=7",
    ] {
        assert!(client.get(url).is_ok(), "{url}");
    }
    for url in [
        "https://other.example.org/1/api",
        "https://indexer.example.org:9999/1/api",
        "https://indexer.example.org/2/api",
        "https://indexer.example.org/1/../2/api",
        "https://indexer.example.org/1/%2e%2e/2/api",
    ] {
        assert!(
            matches!(client.get(url), Err(Error::ForbiddenHost(_))),
            "{url}"
        );
    }
}

#[test]
fn a_request_cannot_set_identifying_headers() {
    let client = Credentialed::torbox(Secret::from(SECRET.to_owned())).expect("make the client");
    for name in [USER_AGENT, AUTHORIZATION] {
        let request = client
            .get("https://api.torbox.app/v1/api/user/me")
            .expect("allowed")
            .header(name, HeaderValue::from_static("value"));
        assert!(matches!(request, Err(Error::ForbiddenHeader(_))));
    }
}

#[test]
fn the_anonymous_client_accepts_only_public_https_names() {
    let client = Anonymous::new(Persona::Browser).expect("make the client");
    assert!(
        client
            .get("https://torrentio.strem.fun/manifest.json")
            .is_ok()
    );
    assert!(matches!(
        client.get("http://torrentio.strem.fun/"),
        Err(Error::InsecureScheme)
    ));
    for url in [
        "https://127.0.0.1/",
        "https://[::1]/",
        "https://localhost/",
        "https://a.localhost/",
        "https://api.torbox.replica.localhost/",
        "https://example.org./",
    ] {
        assert!(
            matches!(client.get(url), Err(Error::ForbiddenHost(_))),
            "{url}"
        );
    }
}

#[test]
fn the_debug_output_hides_the_secret() {
    let client = Credentialed::torbox(Secret::from(SECRET.to_owned())).expect("make the client");
    assert!(!format!("{client:?}").contains(SECRET));
    let request = client
        .get("https://api.torbox.app/v1/api/user/me")
        .expect("allowed");
    let shown = format!("{request:?}");
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(!shown.contains("/v1/api"), "{shown}");
}

#[tokio::test]
async fn a_refused_request_makes_no_connection() {
    let (other, other_address) = listen(OTHER_ADDRESS).await;
    let client = Credentialed::for_plain_http_tests(
        &["http://127.0.0.1:1/"],
        Secret::from(SECRET.to_owned()),
        Placement::Bearer,
    )
    .expect("make the client");
    let refused = client.get(&format!("http://{other_address}/"));
    assert!(matches!(refused, Err(Error::ForbiddenHost(_))));
    assert_no_connection(&other).await;
}

#[tokio::test]
async fn the_credential_does_not_follow_a_redirect() {
    let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
    let (other, other_address) = listen(OTHER_ADDRESS).await;
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nlocation: http://{other_address}/steal\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
    );
    let request = answer_once(allowed, redirect);
    let client = plain_http_client(allowed_address, Placement::Bearer);
    let response = client
        .get(&format!("http://{allowed_address}/start"))
        .expect("allowed")
        .send()
        .await
        .expect("get the redirect");
    assert_eq!(response.status(), 302);
    let shown = format!("{response:?}");
    assert!(!shown.contains("/start"), "{shown}");
    let head = request.await.expect("read the request");
    assert!(
        head.contains(&format!("authorization: bearer {SECRET}")),
        "{head}"
    );
    assert_no_connection(&other).await;
}

#[test]
fn only_localhost_and_its_subdomains_are_loopback_names() {
    for name in [
        "localhost",
        "localhost.",
        "LocalHost",
        "a.localhost",
        "api.torbox.replica.localhost",
        "API.Replica.LOCALHOST.",
    ] {
        assert!(crate::names::is_loopback_name(name), "{name}");
    }
    for name in [
        "",
        ".localhost",
        "xlocalhost",
        "evil-localhost",
        "localhost.example.org",
        "localhost.localdomain",
        "api.torbox.app",
    ] {
        assert!(!crate::names::is_loopback_name(name), "{name}");
    }
}

#[tokio::test]
async fn a_loopback_name_resolves_without_a_query() {
    let found = crate::names::lookup("api.torbox.replica.localhost", NAME_PORT)
        .await
        .expect("resolve a loopback name");
    assert_eq!(
        found,
        [
            SocketAddr::from(([127, 0, 0, 1], NAME_PORT)),
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, NAME_PORT)),
        ]
    );
}

#[tokio::test]
async fn the_credential_reaches_a_loopback_name_on_loopback() {
    let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
    let base = format!("http://{LOOPBACK_TEST_HOST}:{}/", allowed_address.port());
    let request = answer_once(allowed, ok_response());
    let client = Credentialed::for_plain_http_tests(
        &[&base],
        Secret::from(SECRET.to_owned()),
        Placement::Bearer,
    )
    .expect("make the client");
    let response = client
        .get(&format!("{base}probe"))
        .expect("allowed")
        .send()
        .await
        .expect("reach the loopback name");
    assert_eq!(response.status(), 200);
    let head = request.await.expect("read the request");
    assert!(head.contains(LOOPBACK_TEST_HOST), "{head}");
    assert!(
        head.contains(&format!("authorization: bearer {SECRET}")),
        "{head}"
    );
}

#[tokio::test]
async fn the_anonymous_client_does_not_follow_a_redirect_to_an_address() {
    let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
    let (other, other_address) = listen(OTHER_ADDRESS).await;
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nlocation: http://{other_address}/inside\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
    );
    let request = answer_once(allowed, redirect);
    let client = Anonymous::for_plain_http_tests(Persona::Browser).expect("make the client");
    let response = client
        .get(&format!("http://{allowed_address}/"))
        .expect("valid")
        .send()
        .await
        .expect("get the redirect");
    assert_eq!(response.status(), 302);
    request.await.expect("read the request");
    assert_no_connection(&other).await;
}

#[tokio::test]
async fn the_anonymous_client_does_not_follow_a_redirect_to_a_loopback_name() {
    let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
    let (other, other_address) = listen(ALLOWED_ADDRESS).await;
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nlocation: https://{LOOPBACK_TEST_HOST}:{}/inside\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        other_address.port()
    );
    let request = answer_once(allowed, redirect);
    let client = Anonymous::for_plain_http_tests(Persona::Browser).expect("make the client");
    let response = client
        .get(&format!("http://{allowed_address}/"))
        .expect("valid")
        .send()
        .await
        .expect("get the redirect");
    assert_eq!(response.status(), 302);
    request.await.expect("read the request");
    assert_no_connection(&other).await;
}

#[tokio::test]
async fn a_refused_connection_is_a_connect_error() {
    let (closed, closed_address) = listen(ALLOWED_ADDRESS).await;
    drop(closed);
    let client = Anonymous::for_plain_http_tests(Persona::Browser).expect("make the client");
    let error = client
        .get(&format!("http://{closed_address}/"))
        .expect("valid")
        .send()
        .await
        .expect_err("no server");
    assert!(error.is_connect(), "{error:?}");
    assert!(!Error::Status(crate::StatusCode::BAD_GATEWAY).is_connect());
}

#[tokio::test]
async fn each_request_uses_the_chrome_profile() {
    let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once(allowed, ok_response());
    let version = chrome_version(PROFILE).expect("a Chrome profile");
    let client = Anonymous::for_plain_http_tests(Persona::Browser).expect("make the client");
    let response = client
        .get(&format!("http://{allowed_address}/"))
        .expect("valid")
        .send()
        .await
        .expect("get the response");
    assert_eq!(response.status(), 200);
    let head = request.await.expect("read the request");
    assert!(head.contains("user-agent: mozilla/5.0"), "{head}");
    assert!(head.contains(&format!("chrome/{version}")), "{head}");
    assert!(!head.contains("authorization"), "{head}");
    assert!(!head.contains("cookie"), "{head}");
    assert!(!head.contains("referer"), "{head}");
}

#[tokio::test]
async fn a_query_credential_replaces_a_given_key() {
    let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once(allowed, ok_response());
    let client = plain_http_client(allowed_address, Placement::Query("apikey"));
    client
        .get(&format!(
            "http://{allowed_address}/api?apikey=attacker&t=caps"
        ))
        .expect("allowed")
        .query("apikey", "caller")
        .send()
        .await
        .expect("get the response");
    let head = request.await.expect("read the request");
    assert!(head.contains(&format!("apikey={SECRET}")), "{head}");
    assert_eq!(head.matches("apikey=").count(), 1, "{head}");
    assert!(head.contains("t=caps"), "{head}");
    assert!(!head.contains("authorization"), "{head}");
}

#[tokio::test]
async fn a_long_retry_after_fails_at_once() {
    let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
    let limited = format!(
        "HTTP/1.1 429 Too Many Requests\r\nretry-after: {}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        LONG_RETRY_AFTER.as_secs()
    );
    let request = answer_once(allowed, limited);
    let client = plain_http_client(allowed_address, Placement::Bearer);
    let limiter = RateLimiter::per_minute(NonZeroU32::new(300).expect("above zero"));
    let result = send_limited(&[&limiter], || {
        client.get(&format!("http://{allowed_address}/api"))
    })
    .await;
    assert!(
        matches!(result, Err(Error::RateLimited(wait)) if wait == LONG_RETRY_AFTER),
        "{result:?}"
    );
    request.await.expect("read the request");
}

#[tokio::test]
async fn a_transport_error_does_not_show_the_url() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    drop(listener);
    let client = plain_http_client(address, Placement::Query("apikey"));
    let error = client
        .get(&format!("http://{address}/api"))
        .expect("allowed")
        .send()
        .await
        .expect_err("nothing listens");
    let shown = format!("{error} {error:?}");
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(!shown.contains("/api"), "{shown}");
}

#[tokio::test]
async fn a_public_request_has_no_credential() {
    let (listener, address) = listen("127.0.0.1:0").await;
    let client = plain_http_client(address, Placement::Basic("client"));
    let head = answer_once(listener, ok_response());
    client
        .public(Method::GET, &format!("http://{address}/keys"))
        .expect("allowed")
        .send()
        .await
        .expect("an answer");
    let head = head.await.expect("the request head");
    assert!(!head.contains("authorization"), "{head}");
}

#[tokio::test]
async fn a_bearer_request_sends_only_the_given_token() {
    const TOKEN: &str = "access-token-value";
    let (listener, address) = listen("127.0.0.1:0").await;
    let client = plain_http_client(address, Placement::Basic("client"));
    let head = answer_once(listener, ok_response());
    let token = Secret::from(TOKEN.to_owned());
    client
        .with_bearer(Method::GET, &format!("http://{address}/userinfo"), &token)
        .expect("allowed")
        .send()
        .await
        .expect("an answer");
    let head = head.await.expect("the request head");
    assert!(
        head.contains(&format!("authorization: bearer {TOKEN}")),
        "{head}"
    );
    assert!(!head.contains(&SECRET.to_lowercase()), "{head}");
}

#[test]
fn public_and_bearer_requests_keep_the_host_check() {
    let client = Credentialed::oidc(Secret::from(SECRET.to_owned())).expect("make the client");
    let token = Secret::from("token".to_owned());
    assert!(matches!(
        client.public(Method::GET, "https://other.example.org/keys"),
        Err(Error::ForbiddenHost(_))
    ));
    assert!(matches!(
        client.with_bearer(Method::GET, "https://other.example.org/userinfo", &token),
        Err(Error::ForbiddenHost(_))
    ));
    assert!(
        client
            .with_bearer(
                Method::GET,
                "https://idm.example.org/oauth2/openid/crabby-streams/userinfo",
                &token
            )
            .is_ok()
    );
}

#[tokio::test]
async fn a_key_in_the_query_replaces_the_bearer_header() {
    let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once(allowed, ok_response());
    let client = plain_http_client(allowed_address, Placement::Bearer);
    client
        .with_key_in_query(
            Method::GET,
            &format!("http://{allowed_address}/torrents/requestdl?token=other"),
            "token",
        )
        .expect("allowed")
        .query("torrent_id", "1")
        .send()
        .await
        .expect("get the response");
    let head = request.await.expect("read the request");
    assert!(head.contains(&format!("token={SECRET}")), "{head}");
    assert_eq!(head.matches("token=").count(), 1, "{head}");
    assert!(head.contains("torrent_id=1"), "{head}");
    assert!(!head.contains("authorization"), "{head}");
}

#[tokio::test]
async fn a_limited_body_refuses_a_large_response() {
    const LIMIT: u64 = 4;
    let (first, first_address) = listen(ALLOWED_ADDRESS).await;
    let declared = answer_once(
        first,
        ok_response()
            .replace("content-length: 2", "content-length: 5")
            .replace("\r\n\r\nok", "\r\n\r\nhello"),
    );
    let client = plain_http_client(first_address, Placement::Bearer);
    let refused = client
        .get(&format!("http://{first_address}/large"))
        .expect("allowed")
        .send()
        .await
        .expect("get the response")
        .bytes_limited(LIMIT)
        .await;
    assert!(
        matches!(refused, Err(Error::TooLarge(LIMIT))),
        "{refused:?}"
    );
    declared.await.expect("read the request");
    let (second, second_address) = listen(ALLOWED_ADDRESS).await;
    let small = answer_once(second, ok_response());
    let client = plain_http_client(second_address, Placement::Bearer);
    let body = client
        .get(&format!("http://{second_address}/small"))
        .expect("allowed")
        .send()
        .await
        .expect("get the response")
        .bytes_limited(LIMIT)
        .await
        .expect("a small body");
    assert_eq!(&body[..], b"ok");
    small.await.expect("read the request");
}

#[test]
fn news_addresses_alternate_between_families() {
    let address = |text: &str| text.parse::<std::net::SocketAddr>().expect("an address");
    let ordered = crate::interleave(vec![
        address("[2001:db8::1]:563"),
        address("[2001:db8::2]:563"),
        address("192.0.2.1:563"),
        address("[2001:db8::3]:563"),
    ]);
    assert_eq!(
        ordered,
        vec![
            address("[2001:db8::1]:563"),
            address("192.0.2.1:563"),
            address("[2001:db8::2]:563"),
            address("[2001:db8::3]:563"),
        ]
    );
    assert!(crate::interleave(Vec::new()).is_empty());
}

fn partial_response(range: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 206 Partial Content\r\ncontent-range: {range}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn read_body(mut body: crate::Body) -> Result<Vec<u8>, Error> {
    let mut data = Vec::new();
    while let Some(chunk) = body.next().await {
        data.extend_from_slice(&chunk?);
    }
    Ok(data)
}

#[tokio::test]
async fn ranges_ask_for_an_end_and_no_encoding() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let server = answer_once(listener, partial_response("bytes 2-5/10", "cdef"));
    let client = Anonymous::for_plain_http_tests(Persona::Browser).expect("make the client");
    let body = client
        .range(&format!("http://{address}/file"), 2, 6, 10)
        .await
        .expect("a partial response");
    assert_eq!(body.remaining(), 4);
    assert_eq!(read_body(body).await.expect("the body"), b"cdef");
    let head = server.await.expect("read the request");
    assert!(head.contains("range: bytes=2-5\r\n"), "{head}");
    assert!(head.contains("accept-encoding: identity\r\n"), "{head}");
}

#[tokio::test]
async fn ranges_refuse_other_answers() {
    let client = Anonymous::for_plain_http_tests(Persona::Browser).expect("make the client");
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let server = answer_once(listener, partial_response("bytes 0-3/10", "abcd"));
    let wrong = client
        .range(&format!("http://{address}/file"), 2, 6, 10)
        .await;
    assert!(matches!(wrong, Err(Error::Range)), "{wrong:?}");
    server.await.expect("read the request");
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let server = answer_once(listener, partial_response("bytes 2-5/11", "cdef"));
    let resized = client
        .range(&format!("http://{address}/file"), 2, 6, 10)
        .await;
    assert!(matches!(resized, Err(Error::Range)), "{resized:?}");
    server.await.expect("read the request");
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let compressed = partial_response("bytes 2-5/10", "cdef").replacen(
        "\r\n",
        "\r\ncontent-encoding: gzip\r\n",
        1,
    );
    let server = answer_once(listener, compressed);
    let encoded = client
        .range(&format!("http://{address}/file"), 2, 6, 10)
        .await;
    assert!(matches!(encoded, Err(Error::Range)), "{encoded:?}");
    server.await.expect("read the request");
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let server = answer_once(
        listener,
        "HTTP/1.1 429 Too Many Requests\r\nretry-after: 2\r\ncontent-length: 0\r\n\r\n".to_owned(),
    );
    let limited = client
        .range(&format!("http://{address}/file"), 2, 6, 10)
        .await;
    assert!(
        matches!(limited, Err(Error::RateLimited(wait)) if wait == Duration::from_secs(2)),
        "{limited:?}"
    );
    server.await.expect("read the request");
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let server = answer_once(listener, ok_response());
    let whole = client
        .range(&format!("http://{address}/file"), 2, 6, 10)
        .await;
    assert!(matches!(whole, Err(Error::Status(_))), "{whole:?}");
    server.await.expect("read the request");
    let empty = client.range("http://127.0.0.1:1/file", 4, 4, 10).await;
    assert!(matches!(empty, Err(Error::Range)), "{empty:?}");
    let past = client.range("http://127.0.0.1:1/file", 4, 11, 10).await;
    assert!(matches!(past, Err(Error::Range)), "{past:?}");
}

#[tokio::test]
async fn ranges_stop_at_the_requested_end() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let server = answer_once(listener, partial_response("bytes 0-1/10", "abcdef"));
    let client = Anonymous::for_plain_http_tests(Persona::Browser).expect("make the client");
    let body = client
        .range(&format!("http://{address}/file"), 0, 2, 10)
        .await
        .expect("a partial response");
    assert_eq!(read_body(body).await.expect("the body"), b"ab");
    server.await.expect("read the request");
}

#[tokio::test]
async fn each_service_persona_sends_its_own_user_agent_without_browser_hints() {
    for persona in [
        Persona::MediaServer,
        Persona::IndexerManager,
        Persona::Program,
    ] {
        let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
        let request = answer_once(allowed, ok_response());
        let client = Anonymous::for_plain_http_tests(persona).expect("make the client");
        let response = client
            .get(&format!("http://{allowed_address}/"))
            .expect("valid")
            .send()
            .await
            .expect("get the response");
        assert_eq!(response.status(), 200);
        let head = request.await.expect("read the request");
        let agent = persona.user_agent().expect("a user agent").to_lowercase();
        assert!(head.contains(&format!("user-agent: {agent}\r\n")), "{head}");
        assert!(head.starts_with("get / http/1.1\r\n"), "{head}");
        assert!(!head.contains("mozilla"), "{head}");
        assert!(!head.contains("sec-ch-ua"), "{head}");
        assert!(!head.contains("sec-fetch"), "{head}");
    }
}

#[test]
fn the_media_server_persona_names_a_jellyfin_server() {
    let agent = Persona::MediaServer.user_agent().expect("a user agent");
    assert!(agent.starts_with("Jellyfin-Server/"), "{agent}");
    assert_eq!(Persona::Browser.user_agent(), None);
    assert_eq!(Persona::MetadataLibrary.user_agent(), None);
}

#[test]
fn the_indexer_manager_persona_names_prowlarr() {
    let agent = Persona::IndexerManager.user_agent().expect("a user agent");
    assert!(agent.starts_with("Prowlarr/"), "{agent}");
    assert_ne!(Persona::MediaServer.user_agent(), Some(agent));
}

#[test]
fn the_program_persona_names_this_program_and_its_version() {
    let agent = Persona::Program.user_agent().expect("a user agent");
    assert_eq!(
        agent,
        format!("crabby-streams/{}", env!("CARGO_PKG_VERSION"))
    );
}

const INDEXER_NAME: &str = "indexer.test";
const FILL_WAIT: Duration = Duration::from_millis(200);
const RACE_WAIT: Duration = Duration::from_secs(2);

async fn silent_address(port: u16) -> (tokio::net::TcpListener, Vec<tokio::net::TcpStream>) {
    let address: SocketAddr = format!("127.0.0.2:{port}").parse().expect("an address");
    let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
    socket.bind(address).expect("bind the silent address");
    let listener = socket.listen(0).expect("listen");
    let mut queued = Vec::new();
    while let Ok(stream) =
        tokio::time::timeout(FILL_WAIT, tokio::net::TcpStream::connect(address)).await
    {
        queued.push(stream.expect("fill the queue"));
    }
    (listener, queued)
}

async fn indexer_reaches_second_address(happy_eyeballs: bool) -> bool {
    let (answering, address) = listen(ALLOWED_ADDRESS).await;
    let (_silent, _queued) = silent_address(address.port()).await;
    let silent: SocketAddr = format!("127.0.0.2:{}", address.port())
        .parse()
        .expect("an address");
    let request = answer_once(answering, ok_response());
    let indexer = Indexer {
        spoof: false,
        happy_eyeballs,
        ..example_indexer("https://indexer.example.org/api")
    };
    let client = Anonymous::for_indexer_tests(&indexer, INDEXER_NAME, &[silent, address])
        .expect("make the client");
    let url = format!("http://{INDEXER_NAME}:{}/", address.port());
    let sending = client.get(&url).expect("valid").send();
    let reached = tokio::time::timeout(RACE_WAIT, sending).await.is_ok();
    request.abort();
    reached
}

#[tokio::test]
async fn an_indexer_with_happy_eyeballs_tries_the_next_address_while_the_first_is_silent() {
    assert!(indexer_reaches_second_address(true).await);
}

#[tokio::test]
async fn an_indexer_without_happy_eyeballs_waits_for_the_first_address() {
    assert!(!indexer_reaches_second_address(false).await);
}

#[tokio::test]
async fn a_keyless_indexer_sends_the_user_agent_of_its_spoof_setting() {
    for (spoof, persona) in [(false, Persona::Program), (true, Persona::IndexerManager)] {
        let (listener, address) = listen(ALLOWED_ADDRESS).await;
        let request = answer_once(listener, ok_response());
        let indexer = Indexer {
            spoof,
            ..example_indexer("https://indexer.example.org/api")
        };
        let client = Anonymous::for_indexer_tests(&indexer, INDEXER_NAME, &[address])
            .expect("make the client");
        let url = format!("http://{INDEXER_NAME}:{}/", address.port());
        let response = client
            .get(&url)
            .expect("valid")
            .send()
            .await
            .expect("a response");
        assert_eq!(response.status(), 200);
        let head = request.await.expect("read the request");
        let agent = persona.user_agent().expect("a user agent").to_lowercase();
        assert!(head.contains(&format!("user-agent: {agent}\r\n")), "{head}");
    }
}

#[tokio::test]
async fn the_program_persona_sends_no_imitated_headers() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once(listener, ok_response());
    let client = Anonymous::for_plain_http_tests(Persona::Program).expect("make the client");
    client
        .get(&format!("http://{address}/"))
        .expect("valid")
        .send()
        .await
        .expect("get the response");
    let head = request.await.expect("read the request");
    assert!(
        head.contains("accept-encoding: zstd,gzip,deflate,br\r\n"),
        "{head}"
    );
    assert!(!head.contains("prowlarr"), "{head}");
}

#[tokio::test]
async fn the_program_persona_copies_neither_the_hello_of_dotnet_nor_of_chrome() {
    let hello = client_hello(Persona::Program).await;
    let kinds = kinds(&hello);
    assert_ne!(hello.ciphers, DOTNET_CIPHER_IDS);
    assert!(!kinds.iter().any(|kind| grease(*kind)), "{kinds:?}");
    assert!(!hello.ciphers.iter().any(|cipher| grease(*cipher)));
    for browser_only in [
        COMPRESS_CERTIFICATE_EXTENSION,
        OLD_ALPS_EXTENSION,
        NEW_ALPS_EXTENSION,
        ECH_EXTENSION,
    ] {
        assert!(!kinds.contains(&browser_only), "{kinds:?}");
    }
    assert_ne!(kinds, openssl_extension_order(true));
    assert_ne!(kinds, openssl_extension_order(false));
}

const DOTNET_PERSONAS: [Persona; 3] = [
    Persona::MediaServer,
    Persona::MetadataLibrary,
    Persona::IndexerManager,
];
const RECORD_HEADER_BYTES: usize = 5;
const HANDSHAKE_HEADER_BYTES: usize = 4;
const RANDOM_BYTES: usize = 32;
const VERSION_BYTES: usize = 2;
const ALPN_EXTENSION: u16 = 16;
const COMPRESS_CERTIFICATE_EXTENSION: u16 = 27;
const OLD_ALPS_EXTENSION: u16 = 0x4469;
const NEW_ALPS_EXTENSION: u16 = 0x44cd;
const ECH_EXTENSION: u16 = 0xfe0d;
const GREASE_MASK: u16 = 0x0f0f;
const GREASE_PATTERN: u16 = 0x0a0a;
const DOTNET_CIPHER_IDS: [u16; 11] = [
    0x1302, 0x1303, 0x1301, 0xc02c, 0xc02b, 0xc030, 0xc02f, 0xc024, 0xc023, 0xc028, 0xc027,
];
const RENEGOTIATION_INFO: u16 = 0xff01;
const SERVER_NAME: u16 = 0x0000;
const HELLO_NAME: &str = "hello.example.org";
const HOST_NAME_TYPE: u8 = 0;
const SESSION_ID_BYTES: usize = 32;
const NULL_COMPRESSION: &[u8] = &[0];
const EMPTY_RENEGOTIATION: &[u8] = &[0];
const UNCOMPRESSED_POINTS: &[u8] = &[1, 0];
const OCSP_REQUEST: &[u8] = &[1, 0, 0, 0, 0];
const TLS13_AND_TLS12: &[u8] = &[4, 3, 4, 3, 3];
const PSK_WITH_KEY_EXCHANGE: &[u8] = &[1, 1];
const EC_POINT_FORMATS: u16 = 0x000b;
const SUPPORTED_GROUPS: u16 = 0x000a;
const SESSION_TICKET: u16 = 0x0023;
const STATUS_REQUEST: u16 = 0x0005;
const EXTENDED_MASTER_SECRET: u16 = 0x0017;
const SIGNATURE_ALGORITHMS: u16 = 0x000d;
const SUPPORTED_VERSIONS: u16 = 0x002b;
const PSK_KEY_EXCHANGE_MODES: u16 = 0x002d;
const KEY_SHARE: u16 = 0x0033;
const DOTNET_GROUP_IDS: [u16; 5] = [0x11ec, 0x001d, 0x0017, 0x0018, 0x0019];
const DOTNET_KEY_SHARE_IDS: [u16; 2] = [0x11ec, 0x001d];
const DOTNET_SIGNATURE_IDS: [u16; 10] = [
    0x0403, 0x0503, 0x0603, 0x0807, 0x0804, 0x0805, 0x0806, 0x0401, 0x0501, 0x0601,
];
const LIST_LENGTH_BYTES: usize = 2;
const KEY_SHARE_ENTRY_HEADER_BYTES: usize = 4;
const VERSION_LIST_LENGTH_BYTES: usize = 1;
const CHROME_EXTENSION_SET: [u16; 16] = [
    0x0000, 0x0005, 0x000a, 0x000b, 0x000d, 0x0010, 0x0012, 0x0017, 0x001b, 0x0023, 0x002b, 0x002d,
    0x0033, 0x44cd, 0xfe0d, 0xff01,
];
const CHROME_CIPHER_IDS: [u16; 15] = [
    0x1301, 0x1302, 0x1303, 0xc02b, 0xc02f, 0xc02c, 0xc030, 0xcca9, 0xcca8, 0xc013, 0xc014, 0x009c,
    0x009d, 0x002f, 0x0035,
];
const CHROME_GROUP_IDS: [u16; 4] = [0x11ec, 0x001d, 0x0017, 0x0018];
const CHROME_KEY_SHARE_IDS: [u16; 2] = [0x11ec, 0x001d];
const CHROME_SIGNATURE_IDS: [u16; 8] = [
    0x0403, 0x0804, 0x0401, 0x0503, 0x0805, 0x0501, 0x0806, 0x0601,
];
const CHROME_VERSION_IDS: [u16; 2] = [0x0304, 0x0303];
const CAPTURE_WAIT: Duration = Duration::from_secs(10);
const H2_AND_HTTP1: &[u8] = b"\x00\x0c\x02h2\x08http/1.1";
const H2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const FRAME_HEADER_BYTES: usize = 9;
const SETTING_BYTES: usize = 6;
const SETTINGS_FRAME: u8 = 4;
const WINDOW_UPDATE_FRAME: u8 = 8;
const ENABLE_PUSH: u16 = 2;
const INITIAL_WINDOW_SIZE: u16 = 4;
const DOTNET_STREAM_WINDOW: u32 = 65_535;
const DOTNET_WINDOW_INCREMENT: u32 = 64 * 1024 * 1024 - 65_535;

struct Hello {
    session_id: Vec<u8>,
    ciphers: Vec<u16>,
    compression: Vec<u8>,
    extensions: Vec<(u16, Vec<u8>)>,
}

fn number(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

fn parse_hello(record: &[u8]) -> Hello {
    let mut at = RECORD_HEADER_BYTES + HANDSHAKE_HEADER_BYTES + VERSION_BYTES + RANDOM_BYTES;
    let session_bytes = usize::from(record[at]);
    let session_id = record[at + 1..at + 1 + session_bytes].to_vec();
    at += 1 + session_bytes;
    let cipher_bytes = usize::from(number(record, at));
    let ciphers = record[at + 2..at + 2 + cipher_bytes]
        .chunks(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect();
    at += 2 + cipher_bytes;
    let compression_bytes = usize::from(record[at]);
    let compression = record[at + 1..at + 1 + compression_bytes].to_vec();
    at += 1 + compression_bytes;
    let end = at + 2 + usize::from(number(record, at));
    at += 2;
    let mut extensions = Vec::new();
    while at < end {
        let kind = number(record, at);
        let length = usize::from(number(record, at + 2));
        extensions.push((kind, record[at + 4..at + 4 + length].to_vec()));
        at += 4 + length;
    }
    Hello {
        session_id,
        ciphers,
        compression,
        extensions,
    }
}

async fn read_exactly(stream: &mut tokio::net::TcpStream, wanted: usize) -> Vec<u8> {
    let mut bytes = vec![0; wanted];
    stream.read_exact(&mut bytes).await.expect("read the bytes");
    bytes
}

async fn client_hello(persona: Persona) -> Hello {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let capture = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept the connection");
        let mut record = read_exactly(&mut stream, RECORD_HEADER_BYTES).await;
        let length = usize::from(number(&record, 3));
        record.extend(read_exactly(&mut stream, length).await);
        record
    });
    let client = Anonymous::for_named_tests(persona, HELLO_NAME, address).expect("make the client");
    let url = format!("https://{HELLO_NAME}:{}/", address.port());
    let sending = tokio::spawn(async move {
        let _ = client.get(&url).expect("valid").send().await;
    });
    let record = captured(capture).await;
    sending.abort();
    parse_hello(&record)
}

fn server_name(name: &str) -> Vec<u8> {
    let name_bytes = u16::try_from(name.len()).expect("a short name");
    let list_bytes = name_bytes + 3;
    let mut data = list_bytes.to_be_bytes().to_vec();
    data.push(HOST_NAME_TYPE);
    data.extend(name_bytes.to_be_bytes());
    data.extend(name.as_bytes());
    data
}

async fn captured<T>(capture: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(CAPTURE_WAIT, capture)
        .await
        .expect("the client connects in time")
        .expect("capture the bytes")
}

fn frame_length(header: &[u8]) -> usize {
    let length = u32::from_be_bytes([0, header[0], header[1], header[2]]);
    usize::try_from(length).expect("a frame length fits")
}

fn extension(hello: &Hello, wanted: u16) -> &[u8] {
    hello
        .extensions
        .iter()
        .find(|(kind, _)| *kind == wanted)
        .map_or(&[][..], |(_, data)| data.as_slice())
}

fn listed(data: &[u8]) -> Vec<u16> {
    data.get(LIST_LENGTH_BYTES..)
        .unwrap_or_default()
        .chunks(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect()
}

fn key_share_groups(data: &[u8]) -> Vec<u16> {
    let mut groups = Vec::new();
    let mut at = LIST_LENGTH_BYTES;
    while at + KEY_SHARE_ENTRY_HEADER_BYTES <= data.len() {
        groups.push(number(data, at));
        at += KEY_SHARE_ENTRY_HEADER_BYTES + usize::from(number(data, at + 2));
    }
    groups
}

fn openssl_extension_order(multiplexed: bool) -> Vec<u16> {
    let mut order = vec![
        RENEGOTIATION_INFO,
        SERVER_NAME,
        EC_POINT_FORMATS,
        SUPPORTED_GROUPS,
        SESSION_TICKET,
        STATUS_REQUEST,
    ];
    if multiplexed {
        order.push(ALPN_EXTENSION);
    }
    order.extend([
        EXTENDED_MASTER_SECRET,
        SIGNATURE_ALGORITHMS,
        SUPPORTED_VERSIONS,
        PSK_KEY_EXCHANGE_MODES,
        KEY_SHARE,
    ]);
    order
}

fn kinds(hello: &Hello) -> Vec<u16> {
    hello.extensions.iter().map(|(kind, _)| *kind).collect()
}

fn grease(value: u16) -> bool {
    value & GREASE_MASK == GREASE_PATTERN
}

#[tokio::test]
async fn the_service_personas_send_a_plain_client_hello_without_browser_extensions() {
    for persona in DOTNET_PERSONAS {
        let hello = client_hello(persona).await;
        let kinds = kinds(&hello);
        assert!(
            !kinds.iter().any(|kind| grease(*kind)),
            "{persona:?} {kinds:?}"
        );
        assert!(!hello.ciphers.iter().any(|cipher| grease(*cipher)));
        for browser_only in [
            COMPRESS_CERTIFICATE_EXTENSION,
            OLD_ALPS_EXTENSION,
            NEW_ALPS_EXTENSION,
            ECH_EXTENSION,
        ] {
            assert!(!kinds.contains(&browser_only), "{persona:?} {kinds:?}");
        }
        assert_eq!(hello.ciphers, DOTNET_CIPHER_IDS, "{persona:?}");
        assert_eq!(hello.session_id.len(), SESSION_ID_BYTES, "{persona:?}");
        assert_eq!(hello.compression, NULL_COMPRESSION, "{persona:?}");
        for (kind, payload) in [
            (RENEGOTIATION_INFO, EMPTY_RENEGOTIATION),
            (SERVER_NAME, server_name(HELLO_NAME).as_slice()),
            (EC_POINT_FORMATS, UNCOMPRESSED_POINTS),
            (SESSION_TICKET, &[][..]),
            (STATUS_REQUEST, OCSP_REQUEST),
            (EXTENDED_MASTER_SECRET, &[][..]),
            (SUPPORTED_VERSIONS, TLS13_AND_TLS12),
            (PSK_KEY_EXCHANGE_MODES, PSK_WITH_KEY_EXCHANGE),
        ] {
            assert_eq!(extension(&hello, kind), payload, "{persona:?} {kind:#06x}");
        }
        assert_eq!(
            kinds,
            openssl_extension_order(persona == Persona::IndexerManager),
            "{persona:?}"
        );
        assert_eq!(
            listed(extension(&hello, SUPPORTED_GROUPS)),
            DOTNET_GROUP_IDS,
            "{persona:?}"
        );
        assert_eq!(
            key_share_groups(extension(&hello, KEY_SHARE)),
            DOTNET_KEY_SHARE_IDS,
            "{persona:?}"
        );
        assert_eq!(
            listed(extension(&hello, SIGNATURE_ALGORITHMS)),
            DOTNET_SIGNATURE_IDS,
            "{persona:?}"
        );
        let alpn = hello
            .extensions
            .iter()
            .find(|(kind, _)| *kind == ALPN_EXTENSION)
            .map(|(_, data)| data.as_slice());
        if persona == Persona::IndexerManager {
            assert_eq!(alpn, Some(H2_AND_HTTP1));
        } else {
            assert_eq!(alpn, None, "{persona:?}");
        }
        assert_eq!(self::kinds(&client_hello(persona).await), kinds);
    }
}

fn without_grease(values: impl IntoIterator<Item = u16>) -> Vec<u16> {
    values.into_iter().filter(|value| !grease(*value)).collect()
}

fn versions(data: &[u8]) -> Vec<u16> {
    data.get(VERSION_LIST_LENGTH_BYTES..)
        .unwrap_or_default()
        .chunks(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect()
}

#[tokio::test]
async fn the_browser_persona_sends_the_chrome_client_hello() {
    let first = client_hello(Persona::Browser).await;
    let second = client_hello(Persona::Browser).await;
    for hello in [&first, &second] {
        let kinds = kinds(hello);
        assert!(grease(kinds[0]), "{kinds:04x?}");
        assert!(grease(hello.ciphers[0]), "{:04x?}", hello.ciphers);
        let mut set = without_grease(kinds);
        set.sort_unstable();
        assert_eq!(set, CHROME_EXTENSION_SET);
        assert_eq!(
            without_grease(hello.ciphers.iter().copied()),
            CHROME_CIPHER_IDS
        );
        assert_eq!(
            without_grease(listed(extension(hello, SUPPORTED_GROUPS))),
            CHROME_GROUP_IDS
        );
        assert_eq!(
            without_grease(key_share_groups(extension(hello, KEY_SHARE))),
            CHROME_KEY_SHARE_IDS
        );
        assert_eq!(
            listed(extension(hello, SIGNATURE_ALGORITHMS)),
            CHROME_SIGNATURE_IDS
        );
        assert_eq!(
            without_grease(versions(extension(hello, SUPPORTED_VERSIONS))),
            CHROME_VERSION_IDS
        );
        assert_eq!(extension(hello, ALPN_EXTENSION), H2_AND_HTTP1);
        assert_eq!(
            extension(hello, SERVER_NAME),
            server_name(HELLO_NAME).as_slice()
        );
        assert_eq!(extension(hello, EC_POINT_FORMATS), UNCOMPRESSED_POINTS);
        assert_eq!(
            extension(hello, PSK_KEY_EXCHANGE_MODES),
            PSK_WITH_KEY_EXCHANGE
        );
        assert_eq!(hello.session_id.len(), SESSION_ID_BYTES);
        assert_eq!(hello.compression, NULL_COMPRESSION);
        assert!(!self::kinds(hello).contains(&OLD_ALPS_EXTENSION));
    }
    assert_ne!(
        without_grease(kinds(&first)),
        without_grease(kinds(&second)),
        "Chrome permutes the extension order on each connection"
    );
}

async fn raw_head(persona: Persona) -> String {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let capture = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept the request");
        let mut head = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let count = stream.read(&mut buffer).await.expect("read the request");
            if count == 0 {
                break;
            }
            head.extend_from_slice(&buffer[..count]);
        }
        stream
            .write_all(ok_response().as_bytes())
            .await
            .expect("write the response");
        String::from_utf8(head).expect("an ASCII head")
    });
    let client = Anonymous::for_plain_http_tests(persona).expect("make the client");
    let response = client
        .get(&format!("http://{address}/"))
        .expect("valid")
        .send()
        .await
        .expect("get the response");
    assert_eq!(response.status(), 200);
    captured(capture).await
}

#[tokio::test]
async fn the_service_personas_write_the_header_names_and_encodings_of_dotnet() {
    let media = raw_head(Persona::MediaServer).await;
    assert!(media.starts_with("GET / HTTP/1.1\r\nHost: "), "{media}");
    let agent = Persona::MediaServer.user_agent().expect("a user agent");
    assert!(
        media.contains(&format!("\r\nUser-Agent: {agent}\r\n")),
        "{media}"
    );
    assert!(
        media.contains("\r\nAccept-Encoding: gzip, deflate, br\r\n"),
        "{media}"
    );
    let library = raw_head(Persona::MetadataLibrary).await;
    assert!(library.starts_with("GET / HTTP/1.1\r\nHost: "), "{library}");
    assert!(!library.to_lowercase().contains("user-agent"), "{library}");
    assert!(
        library.contains("\r\nAccept-Encoding: gzip, deflate, br\r\n"),
        "{library}"
    );
    let indexer = raw_head(Persona::IndexerManager).await;
    assert!(
        indexer.contains("\r\nAccept-Encoding: gzip, br\r\n"),
        "{indexer}"
    );
    for head in [media, library, indexer] {
        assert!(!head.contains("zstd"), "{head}");
        assert!(!head.to_lowercase().contains("\r\naccept: "), "{head}");
    }
}

#[tokio::test]
async fn the_indexer_persona_opens_http2_with_the_settings_of_dotnet() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let capture = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept the connection");
        let preface = read_exactly(&mut stream, H2_PREFACE.len()).await;
        let settings_header = read_exactly(&mut stream, FRAME_HEADER_BYTES).await;
        let length = frame_length(&settings_header);
        let settings = read_exactly(&mut stream, length).await;
        let update_header = read_exactly(&mut stream, FRAME_HEADER_BYTES).await;
        let update = read_exactly(&mut stream, frame_length(&update_header)).await;
        (preface, settings_header, settings, update_header, update)
    });
    let client =
        Anonymous::for_prior_knowledge_tests(Persona::IndexerManager).expect("make the client");
    let request = client
        .get(&format!("http://{address}/"))
        .expect("valid")
        .send();
    let _ = tokio::time::timeout(NO_CONNECTION_WAIT, request).await;
    let (preface, settings_header, settings, update_header, update) = captured(capture).await;
    assert_eq!(preface, H2_PREFACE);
    assert_eq!(settings_header[3], SETTINGS_FRAME);
    let entries: Vec<(u16, u32)> = settings
        .chunks(SETTING_BYTES)
        .map(|entry| {
            (
                number(entry, 0),
                u32::from_be_bytes([entry[2], entry[3], entry[4], entry[5]]),
            )
        })
        .collect();
    assert_eq!(
        entries,
        vec![
            (ENABLE_PUSH, 0),
            (INITIAL_WINDOW_SIZE, DOTNET_STREAM_WINDOW)
        ]
    );
    assert_eq!(update_header[3], WINDOW_UPDATE_FRAME);
    assert_eq!(
        u32::from_be_bytes([update[0], update[1], update[2], update[3]]),
        DOTNET_WINDOW_INCREMENT
    );
}

#[test]
fn each_service_uses_the_persona_of_its_usual_client() {
    let torbox = Credentialed::torbox(Secret::from(SECRET.to_owned())).expect("make the client");
    assert_eq!(
        torbox.persona(&format!("{}/torrents/mylist", torbox::API_URL)),
        Some(Persona::Browser)
    );
    assert_eq!(
        torbox.persona(&format!("{}/torznab/api", torbox::SEARCH_URL)),
        Some(Persona::IndexerManager)
    );
    let tmdb = Credentialed::tmdb(Secret::from(SECRET.to_owned())).expect("make the client");
    assert_eq!(
        tmdb.persona(&format!("{}movie/1", crabby_config::tmdb::API_URL)),
        Some(Persona::MetadataLibrary)
    );
    let indexer = indexer_client(example_indexer("https://indexer.example.org/api"));
    assert_eq!(
        indexer.persona("https://indexer.example.org/api?t=search"),
        Some(Persona::IndexerManager)
    );
    assert_eq!(indexer.address_order(), AddressOrder::Race);
    let honest = indexer_client(Indexer {
        spoof: false,
        happy_eyeballs: false,
        ..example_indexer("https://indexer.example.org/api")
    });
    assert_eq!(
        honest.persona("https://indexer.example.org/api?t=search"),
        Some(Persona::Program)
    );
    assert_eq!(honest.address_order(), AddressOrder::Sequential);
    let oidc = Credentialed::oidc(Secret::from(SECRET.to_owned())).expect("make the client");
    assert_eq!(
        oidc.persona(crabby_config::oidc::ISSUER),
        Some(Persona::MediaServer)
    );
}

#[derive(Default)]
struct Sockets {
    open: AtomicUsize,
    peak: AtomicUsize,
    opened: AtomicUsize,
    refusals: AtomicUsize,
    retry_after_seconds: AtomicUsize,
    requests: AtomicUsize,
    answer_bytes: AtomicU64,
    file_bytes: AtomicU64,
    pause_in_body: AtomicBool,
    chunked_refusal: AtomicBool,
    closes_in_body: AtomicUsize,
    stalls_in_body: AtomicUsize,
    slow_pieces: AtomicUsize,
}

impl Sockets {
    fn answer(&self) -> (u64, u64) {
        let answer = Some(self.answer_bytes.load(Ordering::SeqCst)).filter(|bytes| *bytes > 0);
        let file = Some(self.file_bytes.load(Ordering::SeqCst)).filter(|bytes| *bytes > 0);
        (answer.unwrap_or(RANGE_BYTES), file.unwrap_or(FILE_BYTES))
    }
}

fn test_lanes(count: usize) -> Lanes {
    let pace = (UNHINDERED_REQUESTS, LIMITER_WINDOW);
    Lanes::for_plain_http_tests(Persona::Browser, count, pace).expect("make the lanes")
}

fn refusal(sockets: &Sockets) -> Option<(String, String)> {
    sockets
        .refusals
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
            left.checked_sub(1)
        })
        .ok()?;
    let seconds = sockets.retry_after_seconds.load(Ordering::SeqCst);
    let length = REFUSAL_BODY.len();
    if sockets.chunked_refusal.load(Ordering::SeqCst) {
        return Some((
            format!(
                "HTTP/1.1 429 Too Many Requests\r\nretry-after: {seconds}\r\ntransfer-encoding: chunked\r\n\r\n"
            ),
            format!("{length:x}\r\n{REFUSAL_BODY}\r\n0\r\n\r\n"),
        ));
    }
    Some((
        format!(
            "HTTP/1.1 429 Too Many Requests\r\nretry-after: {seconds}\r\ncontent-length: {length}\r\n\r\n"
        ),
        REFUSAL_BODY.to_owned(),
    ))
}

fn serve_ranges(listener: TcpListener, sockets: Arc<Sockets>) {
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            sockets.opened.fetch_add(1, Ordering::SeqCst);
            let open = sockets.open.fetch_add(1, Ordering::SeqCst) + 1;
            sockets.peak.fetch_max(open, Ordering::SeqCst);
            let sockets = Arc::clone(&sockets);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buffer = [0_u8; 1024];
                while let Ok(count) = stream.read(&mut buffer).await {
                    if count == 0 {
                        break;
                    }
                    head.extend_from_slice(&buffer[..count]);
                    if !head.windows(4).any(|window| window == b"\r\n\r\n") {
                        continue;
                    }
                    head.clear();
                    sockets.requests.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(ANSWER_DELAY).await;
                    if let Some((answer, refusal_body)) = refusal(&sockets) {
                        if stream.write_all(answer.as_bytes()).await.is_err() {
                            break;
                        }
                        tokio::time::sleep(ANSWER_DELAY).await;
                        if stream.write_all(refusal_body.as_bytes()).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    let (length, file) = sockets.answer();
                    let last = length - 1;
                    let answer = format!(
                        "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 0-{last}/{file}\r\ncontent-length: {length}\r\n\r\n"
                    );
                    let body = vec![0_u8; usize::try_from(length).expect("a range in memory")];
                    let slow_pieces = sockets.slow_pieces.load(Ordering::SeqCst);
                    let split = if slow_pieces > 0 { 0 } else { body.len() / 2 };
                    let pieces = if slow_pieces > 0 {
                        slow_pieces
                    } else {
                        PIECES_AFTER_A_PAUSE
                    };
                    let (first, rest) = body.split_at(split);
                    if stream.write_all(answer.as_bytes()).await.is_err()
                        || stream.write_all(first).await.is_err()
                    {
                        break;
                    }
                    let mut failed = false;
                    for piece in rest.chunks(rest.len().div_ceil(pieces)) {
                        if sockets.pause_in_body.load(Ordering::SeqCst) {
                            tokio::time::sleep(BODY_PAUSE).await;
                        }
                        let closing = sockets
                            .closes_in_body
                            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                                left.checked_sub(1)
                            })
                            .is_ok();
                        if closing {
                            failed = true;
                            break;
                        }
                        let stalling = sockets
                            .stalls_in_body
                            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                                left.checked_sub(1)
                            })
                            .is_ok();
                        if stalling {
                            tokio::time::sleep(LONG_RETRY_AFTER).await;
                        }
                        if stream.write_all(piece).await.is_err() {
                            failed = true;
                            break;
                        }
                    }
                    if failed {
                        break;
                    }
                }
                sockets.open.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
}

async fn ranges_through_lanes(lanes: &Arc<Lanes>, urls: &[String]) {
    let mut requests = JoinSet::new();
    for request in 0..RANGE_REQUESTS {
        let lanes = Arc::clone(lanes);
        let url = urls[request % urls.len()].clone();
        let priority = if request % 2 == 0 {
            Priority::Playback
        } else {
            Priority::Background
        };
        requests.spawn(async move {
            let lane = lanes.take(&url, priority).await.expect("a lane");
            let mut body = lane
                .range(&url, 0, RANGE_BYTES, FILE_BYTES)
                .await
                .expect("a range");
            let mut received = 0;
            while let Some(chunk) = body.next().await {
                received += chunk.expect("a chunk").len() as u64;
            }
            assert_eq!(received, RANGE_BYTES);
        });
    }
    while let Some(done) = requests.join_next().await {
        done.expect("a finished request");
    }
    tokio::time::sleep(CLOSE_SETTLE).await;
}

#[tokio::test]
async fn cdn_lanes_hold_at_most_two_sockets_each_across_hosts() {
    let sockets = Arc::new(Sockets::default());
    let mut urls = Vec::new();
    for address in [ALLOWED_ADDRESS, OTHER_ADDRESS, THIRD_ADDRESS] {
        let (listener, address) = listen(address).await;
        serve_ranges(listener, Arc::clone(&sockets));
        urls.push(format!("http://{address}/file"));
    }
    let lanes = Arc::new(test_lanes(LANE_COUNT));
    ranges_through_lanes(&lanes, &urls).await;
    let peak = sockets.peak.load(Ordering::SeqCst);
    assert!(
        peak <= LANE_COUNT * SOCKETS_PER_LANE,
        "{peak} sockets were open at once"
    );
    let open = sockets.open.load(Ordering::SeqCst);
    assert!(open <= LANE_COUNT, "{open} idle sockets stayed open");
}

#[tokio::test]
async fn cdn_lanes_keep_their_sockets_for_the_next_request() {
    let sockets = Arc::new(Sockets::default());
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    serve_ranges(listener, Arc::clone(&sockets));
    let urls = [format!("http://{address}/file")];
    let lanes = Arc::new(test_lanes(LANE_COUNT));
    ranges_through_lanes(&lanes, &urls).await;
    let opened = sockets.opened.load(Ordering::SeqCst);
    assert!(
        opened <= LANE_COUNT * SOCKETS_PER_LANE,
        "{opened} sockets were opened for {RANGE_REQUESTS} requests"
    );
}

#[tokio::test]
async fn a_lane_only_serves_the_host_it_was_taken_for() {
    let (_, first_address) = listen(ALLOWED_ADDRESS).await;
    let (_, second_address) = listen(OTHER_ADDRESS).await;
    let lanes = test_lanes(LANE_COUNT);
    let lane = lanes
        .take(&format!("http://{first_address}/file"), Priority::Playback)
        .await
        .expect("a lane");
    let refused = lane
        .range(
            &format!("http://{second_address}/file?token=secret"),
            0,
            RANGE_BYTES,
            FILE_BYTES,
        )
        .await;
    let Err(Error::ForbiddenHost(origin)) = refused else {
        panic!("a lane served another host");
    };
    assert!(!origin.contains("secret"), "{origin}");
}

#[tokio::test]
async fn a_lane_closes_its_socket_to_the_old_host_before_it_serves_a_new_one() {
    let sockets = Arc::new(Sockets::default());
    let (first, first_address) = listen(ALLOWED_ADDRESS).await;
    let (second, second_address) = listen(OTHER_ADDRESS).await;
    serve_ranges(first, Arc::clone(&sockets));
    serve_ranges(second, Arc::clone(&sockets));
    let lanes = test_lanes(SINGLE_LANE);
    for address in [first_address, second_address] {
        let url = format!("http://{address}/file");
        let lane = lanes.take(&url, Priority::Playback).await.expect("a lane");
        let mut body = lane
            .range(&url, 0, RANGE_BYTES, FILE_BYTES)
            .await
            .expect("a range");
        tokio::time::sleep(CLOSE_SETTLE).await;
        let open = sockets.open.load(Ordering::SeqCst);
        assert_eq!(open, 1, "{open} sockets were open for one lane");
        while let Some(chunk) = body.next().await {
            chunk.expect("a chunk");
        }
    }
}

#[tokio::test]
async fn background_requests_leave_lanes_for_playback() {
    let lanes = test_lanes(PRIORITY_LANES);
    let url = UNUSED_LANE_URL;
    let first = lanes.take(url, Priority::Background).await.expect("a lane");
    let _second = lanes.take(url, Priority::Background).await.expect("a lane");
    assert!(
        tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Background))
            .await
            .is_err(),
        "background requests took more than half of the lanes"
    );
    let _playback = lanes.take(url, Priority::Playback).await.expect("a lane");
    let _more_playback = lanes.take(url, Priority::Playback).await.expect("a lane");
    assert!(
        tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Playback))
            .await
            .is_err(),
        "more requests ran than there are lanes"
    );
    drop(first);
    tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Background))
        .await
        .expect("a free background lane")
        .expect("a lane");
}

#[tokio::test(start_paused = true)]
async fn spare_requests_run_beside_playback_only_with_lanes_to_spare() {
    let lanes = test_lanes(PRIORITY_LANES);
    let url = UNUSED_LANE_URL;
    for priority in [Priority::Playback, Priority::Background] {
        let first = lanes.take(url, priority).await.expect("a lane");
        let beside = tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Spare))
            .await
            .unwrap_or_else(|_| panic!("no spare lane next to one {priority:?} request"))
            .expect("a lane");
        assert!(
            tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Spare))
                .await
                .is_err(),
            "a spare request took one of the last {SPARE_RESERVE_LANES} lanes"
        );
        drop(beside);
        let second = lanes.take(url, Priority::Playback).await.expect("a lane");
        assert!(
            tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Spare))
                .await
                .is_err(),
            "a spare request ran while only {SPARE_RESERVE_LANES} lanes were free"
        );
        drop(first);
        drop(second);
    }
}

#[tokio::test(start_paused = true)]
async fn a_queued_spare_request_gives_way_to_a_later_playback_request() {
    let lanes = Arc::new(test_lanes(PRIORITY_LANES));
    let url = UNUSED_LANE_URL;
    let _playing = lanes.playing();
    let first = lanes.take(url, Priority::Spare).await.expect("a lane");
    let _second = lanes.take(url, Priority::Spare).await.expect("a lane");
    let queued = {
        let lanes = Arc::clone(&lanes);
        tokio::spawn(async move { lanes.take(url, Priority::Spare).await.map(drop) })
    };
    tokio::time::sleep(LANE_WAIT).await;
    let playback = lanes.take(url, Priority::Playback).await.expect("a lane");
    drop(first);
    tokio::time::sleep(LANE_WAIT).await;
    assert!(
        !queued.is_finished(),
        "a queued spare request took a lane that playback may need"
    );
    drop(playback);
    tokio::time::timeout(LANE_WAIT, queued)
        .await
        .expect("the spare request after the playback request")
        .expect("the task")
        .expect("a lane");
}

#[tokio::test(start_paused = true)]
async fn a_background_request_gets_a_start_while_playback_uses_most_of_the_pace() {
    let pace = (SHARED_PACE, LIMITER_WINDOW);
    let lanes = Arc::new(
        Lanes::for_plain_http_tests(Persona::Browser, SHARE_TEST_LANES, pace)
            .expect("make the lanes"),
    );
    let url = UNUSED_LANE_URL;
    let _playing = lanes.playing();
    let playback_starts_per_window = SHARED_PACE.get() - 1;
    let playback = {
        let lanes = Arc::clone(&lanes);
        tokio::spawn(async move {
            loop {
                let _ = lanes.take(url, Priority::Playback).await;
                tokio::time::sleep(LIMITER_WINDOW / playback_starts_per_window).await;
            }
        })
    };
    tokio::time::sleep(LIMITER_WINDOW * PLAYBACK_START_WINDOWS).await;
    tokio::time::timeout(LIMITER_WINDOW * 2, lanes.take(url, Priority::Background))
        .await
        .expect("a background start beside a busy playback")
        .map(drop)
        .expect("a lane");
    playback.abort();
}

#[tokio::test(start_paused = true)]
async fn just_after_playback_begins_waiting_playback_requests_get_the_freed_starts_first() {
    let pace = (SHARED_PACE, LIMITER_WINDOW);
    let lanes = Arc::new(
        Lanes::for_plain_http_tests(Persona::Browser, SHARE_TEST_LANES, pace)
            .expect("make the lanes"),
    );
    let url = UNUSED_LANE_URL;
    let take = |priority| {
        let lanes = Arc::clone(&lanes);
        tokio::spawn(async move { lanes.take(url, priority).await.map(drop) })
    };
    let idle_starts = SHARED_PACE.get() as usize - PLAYBACK_RESERVED_REQUESTS;
    for priority in std::iter::repeat_n(Priority::Background, idle_starts).chain(
        std::iter::repeat_n(Priority::Playback, PLAYBACK_RESERVED_REQUESTS),
    ) {
        if priority == Priority::Playback {
            tokio::time::sleep(START_STAGGER).await;
        }
        take(priority).await.expect("the task").expect("a lane");
    }
    let _playing = lanes.playing();
    let background = take(Priority::Background);
    tokio::time::sleep(START_STAGGER).await;
    let playback: Vec<_> = (0..idle_starts).map(|_| take(Priority::Playback)).collect();
    let since_the_first_starts = START_STAGGER * 3;
    let before_the_playback_starts_expire = START_STAGGER / 2;
    tokio::time::sleep(LIMITER_WINDOW - since_the_first_starts + before_the_playback_starts_expire)
        .await;
    for request in playback {
        assert!(
            request.is_finished(),
            "a playback request waited while a background request took a freed start"
        );
    }
    assert!(!background.is_finished());
    tokio::time::timeout(LIMITER_WINDOW * 2, background)
        .await
        .expect("the background request after the playback requests")
        .expect("the task")
        .expect("a lane");
}

#[tokio::test(start_paused = true)]
async fn just_after_playback_begins_shared_requests_leave_the_kept_starts_to_playback() {
    let pace = (SHARED_PACE, LIMITER_WINDOW);
    let lanes = Arc::new(
        Lanes::for_plain_http_tests(Persona::Browser, SHARE_TEST_LANES, pace)
            .expect("make the lanes"),
    );
    let url = UNUSED_LANE_URL;
    let _playing = lanes.playing();
    let used_by_playback = SHARED_PACE.get() as usize - PLAYBACK_RESERVED_REQUESTS;
    for _ in 0..used_by_playback {
        lanes
            .take(url, Priority::Playback)
            .await
            .map(drop)
            .expect("a lane");
    }
    for priority in [Priority::Background, Priority::Spare] {
        assert!(
            tokio::time::timeout(START_STAGGER, lanes.take(url, priority))
                .await
                .is_err(),
            "a shared request took a start kept for a playback that just began"
        );
    }
    tokio::time::sleep(LIMITER_WINDOW * PLAYBACK_START_WINDOWS).await;
    for _ in 0..used_by_playback {
        lanes
            .take(url, Priority::Playback)
            .await
            .map(drop)
            .expect("a lane");
    }
    tokio::time::timeout(START_STAGGER, lanes.take(url, Priority::Background))
        .await
        .expect("a shared start in steady playback")
        .map(drop)
        .expect("a lane");
}

#[tokio::test(start_paused = true)]
async fn only_playback_that_begins_after_a_pause_opens_a_start_phase() {
    let pace = (SHARED_PACE, LIMITER_WINDOW);
    let lanes = Arc::new(
        Lanes::for_plain_http_tests(Persona::Browser, SHARE_TEST_LANES, pace)
            .expect("make the lanes"),
    );
    let url = UNUSED_LANE_URL;
    let _playing = lanes.playing();
    tokio::time::sleep(LIMITER_WINDOW * PLAYBACK_START_WINDOWS).await;
    let used_by_playback = SHARED_PACE.get() as usize - PLAYBACK_RESERVED_REQUESTS;
    let fill = || async {
        for _ in 0..used_by_playback {
            lanes
                .take(url, Priority::Playback)
                .await
                .map(drop)
                .expect("a lane");
        }
    };
    fill().await;
    let another_feed = lanes.playing();
    tokio::time::timeout(START_STAGGER, lanes.take(url, Priority::Background))
        .await
        .expect("a shared start beside a second feed of a running playback")
        .map(drop)
        .expect("a lane");
    drop(another_feed);
    drop(_playing);
    tokio::time::sleep(LIMITER_WINDOW).await;
    let _again = lanes.playing();
    fill().await;
    assert!(
        tokio::time::timeout(START_STAGGER, lanes.take(url, Priority::Background))
            .await
            .is_err(),
        "a shared request took a start kept for a playback that began again"
    );
}

#[tokio::test(start_paused = true)]
async fn in_steady_playback_shared_requests_do_not_wait_behind_waiting_playback_requests() {
    let pace = (SHARED_PACE, LIMITER_WINDOW);
    let lanes = Arc::new(
        Lanes::for_plain_http_tests(Persona::Browser, SHARE_TEST_LANES, pace)
            .expect("make the lanes"),
    );
    let url = UNUSED_LANE_URL;
    let _playing = lanes.playing();
    let busy_playback: Vec<_> = (0..PLAYBACK_RESERVED_REQUESTS)
        .map(|_| {
            let lanes = Arc::clone(&lanes);
            tokio::spawn(async move {
                loop {
                    let _ = lanes.take(url, Priority::Playback).await;
                }
            })
        })
        .collect();
    tokio::time::sleep(LIMITER_WINDOW * PLAYBACK_START_WINDOWS).await;
    for priority in [Priority::Background, Priority::Spare] {
        tokio::time::timeout(LIMITER_WINDOW, lanes.take(url, priority))
            .await
            .expect("a shared start while playback always waits")
            .map(drop)
            .expect("a lane");
    }
    for task in busy_playback {
        task.abort();
    }
}

#[tokio::test(start_paused = true)]
async fn a_waiting_background_request_starts_at_once_when_playback_ends() {
    let pace = (SHARED_PACE, LIMITER_WINDOW);
    let lanes = Arc::new(
        Lanes::for_plain_http_tests(Persona::Browser, SHARE_TEST_LANES, pace)
            .expect("make the lanes"),
    );
    let url = UNUSED_LANE_URL;
    let playing = lanes.playing();
    for _ in 0..BACKGROUND_STARTS {
        tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Background))
            .await
            .expect("a background start while playback runs")
            .map(drop)
            .expect("a lane");
    }
    let waiting = {
        let lanes = Arc::clone(&lanes);
        tokio::spawn(async move { lanes.take(url, Priority::Background).await.map(drop) })
    };
    tokio::time::sleep(LANE_WAIT).await;
    assert!(
        !waiting.is_finished(),
        "a background request went past its share while playback runs"
    );
    drop(playing);
    tokio::time::timeout(LANE_WAIT, waiting)
        .await
        .expect("the background request as soon as playback ended")
        .expect("the task")
        .expect("a lane");
}

#[tokio::test(start_paused = true)]
async fn spare_requests_keep_to_their_share_of_the_lanes_only_while_playback_runs() {
    let lanes = test_lanes(SHARE_TEST_LANES);
    let url = UNUSED_LANE_URL;
    let mut spares = Vec::new();
    for _ in 0..SHARE_TEST_LANES - SPARE_RESERVE_LANES {
        let spare = tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Spare))
            .await
            .expect("a spare lane while nothing plays")
            .expect("a lane");
        spares.push(spare);
    }
    assert!(
        tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Spare))
            .await
            .is_err(),
        "spare requests took the lanes kept free while nothing plays"
    );
    drop(spares.pop());
    let playing = lanes.playing();
    assert!(
        tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Spare))
            .await
            .is_err(),
        "a spare request went past its share while playback runs"
    );
    drop(playing);
    tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Spare))
        .await
        .expect("a spare lane after the playback ended")
        .expect("a lane");
}

#[tokio::test(start_paused = true)]
async fn a_spare_request_waiting_for_another_spare_runs_when_that_one_ends() {
    let lanes = test_lanes(PRIORITY_LANES);
    let url = UNUSED_LANE_URL;
    let _playback = lanes.take(url, Priority::Playback).await.expect("a lane");
    let first = lanes.take(url, Priority::Spare).await.expect("a lane");
    let second = lanes.take(url, Priority::Spare);
    tokio::pin!(second);
    assert!(
        tokio::time::timeout(LANE_WAIT, &mut second).await.is_err(),
        "a second spare request took one of the last {SPARE_RESERVE_LANES} lanes"
    );
    drop(first);
    tokio::time::timeout(LANE_WAIT, second)
        .await
        .expect("the second spare request after the first one")
        .expect("a lane");
}

async fn yielding_range() -> (Arc<Sockets>, String, Arc<Lanes>, (Received, u64)) {
    let (sockets, url) = pausing_server(YIELDING_RANGE_BYTES, YIELDING_RANGE_BYTES).await;
    sockets.slow_pieces.store(QUICK_PIECES, Ordering::SeqCst);
    let lanes = Arc::new(test_lanes(PRIORITY_LANES));
    let range = (0, YIELDING_RANGE_BYTES);
    let mut spare = lanes.stream(&url, range, YIELDING_RANGE_BYTES, Priority::Spare);
    let first = spare.recv().await.expect("a chunk").expect("the bytes");
    (sockets, url, lanes, (spare, first.len() as u64))
}

async fn bytes_until_the_end(mut received: Received) -> u64 {
    let mut bytes = 0;
    while let Some(chunk) = received.recv().await {
        bytes += chunk.expect("the bytes").len() as u64;
    }
    bytes
}

#[tokio::test]
async fn a_spare_range_gives_its_lane_to_a_waiting_playback_request() {
    let (_sockets, url, lanes, (spare, first)) = yielding_range().await;
    let mut playback = Vec::new();
    for _ in 0..LANES_BESIDE_ONE_SPARE {
        playback.push(lanes.take(&url, Priority::Playback).await.expect("a lane"));
    }
    let waiting = tokio::time::timeout(
        BODY_PAUSE * PAUSES_TO_YIELD,
        lanes.take(&url, Priority::Playback),
    )
    .await
    .expect("the spare range kept its lane from a playback request")
    .expect("a lane");
    drop(waiting);
    let received = first + bytes_until_the_end(spare).await;
    assert!(
        received < YIELDING_RANGE_BYTES,
        "the spare range was read to its end"
    );
}

#[tokio::test]
async fn one_waiting_playback_request_makes_only_one_spare_range_give_way() {
    let (sockets, url, lanes, (first_spare, first_bytes)) = yielding_range().await;
    let range = (0, YIELDING_RANGE_BYTES);
    let mut second_spare = lanes.stream(&url, range, YIELDING_RANGE_BYTES, Priority::Spare);
    let second_first = second_spare
        .recv()
        .await
        .expect("a chunk")
        .expect("the bytes");
    let mut playback = Vec::new();
    for _ in 0..PRIORITY_LANES - SPARE_LANES_IN_USE {
        playback.push(lanes.take(&url, Priority::Playback).await.expect("a lane"));
    }
    let waiting = tokio::time::timeout(
        BODY_PAUSE * PAUSES_TO_YIELD,
        lanes.take(&url, Priority::Playback),
    )
    .await
    .expect("no spare range gave its lane to the playback request")
    .expect("a lane");
    let (first, second) = tokio::join!(
        bytes_until_the_end(first_spare),
        bytes_until_the_end(second_spare)
    );
    let whole = [first + first_bytes, second + second_first.len() as u64]
        .into_iter()
        .filter(|bytes| *bytes == YIELDING_RANGE_BYTES)
        .count();
    assert_eq!(whole, 1, "not exactly one spare range gave way");
    assert_eq!(sockets.requests.load(Ordering::SeqCst), SPARE_LANES_IN_USE);
    drop(waiting);
}

#[tokio::test]
async fn a_spare_range_keeps_its_lane_while_only_background_requests_wait_for_their_share() {
    let (sockets, url, lanes, (spare, first)) = yielding_range().await;
    let mut background = Vec::new();
    for _ in 0..PRIORITY_LANES / 2 {
        background.push(
            lanes
                .take(&url, Priority::Background)
                .await
                .expect("a lane"),
        );
    }
    let queued = {
        let lanes = Arc::clone(&lanes);
        let url = url.clone();
        tokio::spawn(async move { lanes.take(&url, Priority::Background).await.map(drop) })
    };
    let received = first + bytes_until_the_end(spare).await;
    assert_eq!(received, YIELDING_RANGE_BYTES, "the spare range gave way");
    assert_eq!(sockets.requests.load(Ordering::SeqCst), 1);
    drop(background);
    queued.await.expect("the task").expect("a lane");
}

#[tokio::test]
async fn spare_requests_leave_the_background_lanes_free() {
    let lanes = test_lanes(PRIORITY_LANES);
    let url = UNUSED_LANE_URL;
    let _first = lanes.take(url, Priority::Spare).await.expect("a lane");
    let _second = lanes.take(url, Priority::Spare).await.expect("a lane");
    tokio::time::timeout(LANE_WAIT, lanes.take(url, Priority::Background))
        .await
        .expect("a background lane next to spare requests")
        .expect("a lane");
}

async fn serve_refusing(refusals: usize, retry_after: Duration) -> (Arc<Sockets>, String) {
    let sockets = Arc::new(Sockets::default());
    sockets.refusals.store(refusals, Ordering::SeqCst);
    let seconds = usize::try_from(retry_after.as_secs()).expect("a short pause");
    sockets.retry_after_seconds.store(seconds, Ordering::SeqCst);
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    serve_ranges(listener, Arc::clone(&sockets));
    (sockets, format!("http://{address}/file"))
}

#[tokio::test]
async fn a_refused_range_keeps_the_socket_of_its_lane() {
    let (sockets, url) = serve_refusing(1, Duration::ZERO).await;
    let lanes = test_lanes(SINGLE_LANE);
    let refused = lanes
        .take(&url, Priority::Playback)
        .await
        .expect("a lane")
        .range(&url, 0, RANGE_BYTES, FILE_BYTES)
        .await;
    assert!(
        matches!(refused, Err(Error::RateLimited(_))),
        "the refusal was not seen"
    );
    let lane = lanes.take(&url, Priority::Playback).await.expect("a lane");
    let body = lane
        .range(&url, 0, RANGE_BYTES, FILE_BYTES)
        .await
        .expect("a range");
    read_body(body).await.expect("the body");
    let opened = sockets.opened.load(Ordering::SeqCst);
    assert_eq!(opened, 1, "{opened} sockets were opened for one lane");
}

#[tokio::test]
async fn a_refusal_pauses_every_lane() {
    let (_sockets, url) = serve_refusing(1, REFUSAL_PAUSE).await;
    let lanes = test_lanes(LANE_COUNT);
    let first = lanes.take(&url, Priority::Playback).await.expect("a lane");
    let refused = first.range(&url, 0, RANGE_BYTES, FILE_BYTES).await;
    let refused_at = tokio::time::Instant::now();
    assert!(
        matches!(refused, Err(Error::RateLimited(wait)) if wait == REFUSAL_PAUSE),
        "the refusal was not seen"
    );
    let second = lanes.take(&url, Priority::Playback).await.expect("a lane");
    let body = second
        .range(&url, 0, RANGE_BYTES, FILE_BYTES)
        .await
        .expect("a range");
    read_body(body).await.expect("the body");
    let waited = refused_at.elapsed();
    assert!(
        waited + TIMER_SLACK >= REFUSAL_PAUSE,
        "another lane sent a request {waited:?} after the refusal"
    );
}

#[tokio::test]
async fn cdn_lanes_start_only_the_allowed_number_of_requests_in_each_window() {
    let (_sockets, url) = serve_refusing(0, Duration::ZERO).await;
    let pace = (PACED_REQUESTS, LIMITER_WINDOW);
    let lanes =
        Lanes::for_plain_http_tests(Persona::Browser, LANE_COUNT, pace).expect("make the lanes");
    let started = tokio::time::Instant::now();
    let total = PACED_REQUESTS.get() * PACED_ROUNDS;
    for _ in 0..total {
        let lane = lanes.take(&url, Priority::Playback).await.expect("a lane");
        let body = lane
            .range(&url, 0, RANGE_BYTES, FILE_BYTES)
            .await
            .expect("a range");
        read_body(body).await.expect("the body");
    }
    let spent = started.elapsed();
    let least = LIMITER_WINDOW * (PACED_ROUNDS - 1);
    assert!(
        spent + TIMER_SLACK >= least,
        "{total} requests took only {spent:?}"
    );
}

async fn range_on_a_new_lane(lanes: &Lanes, url: &str, priority: Priority) {
    let lane = lanes.take(url, priority).await.expect("a lane");
    let body = lane
        .range(url, 0, RANGE_BYTES, FILE_BYTES)
        .await
        .expect("a range");
    read_body(body).await.expect("the body");
}

#[tokio::test]
async fn background_requests_during_playback_leave_request_starts_for_playback() {
    let (_sockets, url) = serve_refusing(0, Duration::ZERO).await;
    let pace = (SHARED_PACE, LONG_RETRY_AFTER);
    let lanes =
        Lanes::for_plain_http_tests(Persona::Browser, LANE_COUNT, pace).expect("make the lanes");
    let _playing = lanes.playing();
    for _ in 0..BACKGROUND_STARTS {
        tokio::time::timeout(
            PLAYBACK_START_WAIT,
            range_on_a_new_lane(&lanes, &url, Priority::Background),
        )
        .await
        .expect("a background request started");
    }
    assert!(
        tokio::time::timeout(
            LANE_WAIT,
            range_on_a_new_lane(&lanes, &url, Priority::Background)
        )
        .await
        .is_err(),
        "background requests used more than a third of the request starts"
    );
    for _ in BACKGROUND_STARTS..SHARED_PACE.get() {
        tokio::time::timeout(
            PLAYBACK_START_WAIT,
            range_on_a_new_lane(&lanes, &url, Priority::Playback),
        )
        .await
        .expect("a playback request started");
    }
}

#[tokio::test]
async fn background_requests_without_playback_use_all_but_the_starts_kept_for_playback() {
    let (_sockets, url) = serve_refusing(0, Duration::ZERO).await;
    let pace = (SHARED_PACE, LONG_RETRY_AFTER);
    let lanes =
        Lanes::for_plain_http_tests(Persona::Browser, LANE_COUNT, pace).expect("make the lanes");
    let idle_starts = SHARED_PACE.get() as usize - PLAYBACK_RESERVED_REQUESTS;
    for priority in [Priority::Background, Priority::Spare]
        .into_iter()
        .cycle()
        .take(idle_starts)
    {
        tokio::time::timeout(
            PLAYBACK_START_WAIT,
            range_on_a_new_lane(&lanes, &url, priority),
        )
        .await
        .unwrap_or_else(|_| panic!("a {priority:?} request did not start while nothing plays"));
    }
    assert!(
        tokio::time::timeout(
            LANE_WAIT,
            range_on_a_new_lane(&lanes, &url, Priority::Background)
        )
        .await
        .is_err(),
        "background requests took the request starts kept for playback"
    );
    for _ in 0..PLAYBACK_RESERVED_REQUESTS {
        tokio::time::timeout(
            LANE_WAIT,
            range_on_a_new_lane(&lanes, &url, Priority::Playback),
        )
        .await
        .expect("a playback request started at once");
    }
}

async fn refused_then_reused(sockets: &Sockets, url: &str) {
    let lanes = test_lanes(SINGLE_LANE);
    let refused = lanes
        .take(url, Priority::Playback)
        .await
        .expect("a lane")
        .range(url, 0, RANGE_BYTES, FILE_BYTES)
        .await;
    assert!(
        matches!(refused, Err(Error::RateLimited(wait)) if wait >= SHORTEST_REFUSAL_PAUSE),
        "the refusal was not seen with a pause: {refused:?}"
    );
    let lane = lanes.take(url, Priority::Playback).await.expect("a lane");
    let body = lane
        .range(url, 0, RANGE_BYTES, FILE_BYTES)
        .await
        .expect("a range");
    read_body(body).await.expect("the body");
    let opened = sockets.opened.load(Ordering::SeqCst);
    assert_eq!(opened, 1, "{opened} sockets were opened for one lane");
}

#[tokio::test]
async fn a_chunked_refusal_keeps_the_socket_and_pauses_the_lanes() {
    let (sockets, url) = serve_refusing(1, Duration::ZERO).await;
    sockets.chunked_refusal.store(true, Ordering::SeqCst);
    refused_then_reused(&sockets, &url).await;
}

#[tokio::test]
async fn a_pause_longer_than_callers_wait_fails_at_once() {
    let (_sockets, url) = serve_refusing(1, LONG_RETRY_AFTER).await;
    let lanes = Arc::new(test_lanes(LANE_COUNT));
    let refused = lanes
        .take(&url, Priority::Playback)
        .await
        .expect("a lane")
        .range(&url, 0, RANGE_BYTES, FILE_BYTES)
        .await;
    assert!(matches!(refused, Err(Error::RateLimited(_))), "{refused:?}");
    let mut received = lanes.stream(&url, (0, RANGE_BYTES), FILE_BYTES, Priority::Playback);
    let answer = tokio::time::timeout(LANE_WAIT, received.recv())
        .await
        .expect("an answer at once");
    assert!(
        matches!(answer, Some(Err(Error::RateLimited(_)))),
        "{answer:?}"
    );
}

async fn pausing_server(length: u64, file: u64) -> (Arc<Sockets>, String) {
    let (sockets, url) = serve_refusing(0, Duration::ZERO).await;
    sockets.answer_bytes.store(length, Ordering::SeqCst);
    sockets.file_bytes.store(file, Ordering::SeqCst);
    sockets.pause_in_body.store(true, Ordering::SeqCst);
    (sockets, url)
}

async fn read_all(mut received: Received) {
    while let Some(chunk) = received.recv().await {
        chunk.expect("the bytes");
    }
}

async fn first_chunk_then_leave(lanes: &Arc<Lanes>, url: &str, (length, file): (u64, u64)) {
    let mut received = lanes.stream(url, (0, length), file, Priority::Playback);
    received.recv().await.expect("a chunk").expect("the bytes");
}

#[tokio::test]
async fn a_short_rest_after_the_reader_left_is_read_so_the_lane_keeps_its_socket() {
    let (sockets, url) = pausing_server(RANGE_BYTES, FILE_BYTES).await;
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    first_chunk_then_leave(&lanes, &url, (RANGE_BYTES, FILE_BYTES)).await;
    read_all(lanes.stream(&url, (0, RANGE_BYTES), FILE_BYTES, Priority::Playback)).await;
    let opened = sockets.opened.load(Ordering::SeqCst);
    assert_eq!(opened, 1, "{opened} sockets were opened for one lane");
}

#[test]
fn a_rest_that_breaks_after_the_reader_left_gives_back_the_lane() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(TEST_WORKERS)
        .enable_all()
        .build()
        .expect("a runtime");
    let came_back = runtime.block_on(async {
        let (sockets, url) = pausing_server(RANGE_BYTES, FILE_BYTES).await;
        sockets.closes_in_body.store(1, Ordering::SeqCst);
        let lanes = Arc::new(test_lanes(SINGLE_LANE));
        first_chunk_then_leave(&lanes, &url, (RANGE_BYTES, FILE_BYTES)).await;
        let next = lanes.stream(&url, (0, RANGE_BYTES), FILE_BYTES, Priority::Playback);
        tokio::time::timeout(PLAYBACK_START_WAIT, read_all(next)).await
    });
    runtime.shutdown_background();
    came_back.expect("the lane came back after the broken rest");
}

#[tokio::test]
async fn a_stalled_rest_after_the_reader_left_gives_back_the_lane_in_time() {
    let (sockets, url) = pausing_server(RANGE_BYTES, FILE_BYTES).await;
    sockets.stalls_in_body.store(1, Ordering::SeqCst);
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    first_chunk_then_leave(&lanes, &url, (RANGE_BYTES, FILE_BYTES)).await;
    let next = lanes.stream(&url, (0, RANGE_BYTES), FILE_BYTES, Priority::Playback);
    tokio::time::timeout(
        crate::lanes::LONGEST_DRAIN_TIME + DRAIN_SLACK,
        read_all(next),
    )
    .await
    .expect("the lane came back after the drain time");
}

#[tokio::test]
async fn a_long_pause_that_starts_during_the_wait_for_a_start_fails_the_wait() {
    let (_sockets, url) = serve_refusing(1, LONG_RETRY_AFTER).await;
    let pace = (PACED_REQUESTS, LONG_RETRY_AFTER);
    let lanes = Arc::new(
        Lanes::for_plain_http_tests(Persona::Browser, WAITING_LANES, pace).expect("make the lanes"),
    );
    let refused_lane = lanes.take(&url, Priority::Playback).await.expect("a lane");
    let _held = lanes.take(&url, Priority::Playback).await.expect("a lane");
    let mut waiting = lanes.stream(&url, (0, RANGE_BYTES), FILE_BYTES, Priority::Playback);
    tokio::time::sleep(TIMER_SLACK).await;
    let refused = refused_lane.range(&url, 0, RANGE_BYTES, FILE_BYTES).await;
    assert!(matches!(refused, Err(Error::RateLimited(_))), "{refused:?}");
    let answer = tokio::time::timeout(
        crate::lanes::PAUSE_CHECK_INTERVAL + DRAIN_SLACK,
        waiting.recv(),
    )
    .await
    .expect("the waiting range failed in time");
    assert!(
        matches!(answer, Some(Err(Error::RateLimited(_)))),
        "{answer:?}"
    );
}

async fn leave_a_paced_range(lanes: &Arc<Lanes>, url: &str, pieces: usize, read_pieces: u64) {
    let length = SLOW_PIECE_BYTES * pieces as u64;
    let mut received = lanes.stream(url, (0, length), FILE_BYTES, Priority::Playback);
    let mut read = 0;
    while read < SLOW_PIECE_BYTES * read_pieces {
        let chunk = received.recv().await.expect("a chunk").expect("the bytes");
        read += chunk.len() as u64;
    }
}

async fn paced_server(pieces: usize) -> (Arc<Sockets>, String) {
    let length = SLOW_PIECE_BYTES * pieces as u64;
    let (sockets, url) = pausing_server(length, FILE_BYTES).await;
    sockets.slow_pieces.store(pieces, Ordering::SeqCst);
    (sockets, url)
}

#[tokio::test]
async fn a_rest_too_slow_to_read_in_the_drain_time_closes_the_socket_at_once() {
    let (sockets, url) = paced_server(SLOW_PIECES).await;
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    leave_a_paced_range(&lanes, &url, SLOW_PIECES, SLOW_PIECES_READ).await;
    tokio::time::sleep(BODY_PAUSE * WRITES_TO_SEE_A_CLOSE + CLOSE_SETTLE).await;
    let open = sockets.open.load(Ordering::SeqCst);
    assert_eq!(open, 0, "the socket stayed open to read a slow rest");
}

#[tokio::test]
async fn a_slow_rest_left_early_closes_the_socket_once_its_rate_is_known() {
    let (sockets, url) = paced_server(SLOW_PIECES).await;
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    leave_a_paced_range(&lanes, &url, SLOW_PIECES, EARLY_PIECES_READ).await;
    let known = BODY_PAUSE * u32::try_from(SLOW_PIECES_READ).expect("a few pieces");
    tokio::time::sleep(known + BODY_PAUSE * WRITES_TO_SEE_A_CLOSE + CLOSE_SETTLE).await;
    let open = sockets.open.load(Ordering::SeqCst);
    assert_eq!(open, 0, "the socket stayed open to read a slow rest");
}

#[tokio::test]
async fn a_rest_that_fits_in_the_drain_time_is_read_so_the_lane_keeps_its_socket() {
    let (sockets, url) = paced_server(QUICK_PIECES).await;
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    leave_a_paced_range(&lanes, &url, QUICK_PIECES, SLOW_PIECES_READ).await;
    sockets.slow_pieces.store(0, Ordering::SeqCst);
    let length = SLOW_PIECE_BYTES * QUICK_PIECES as u64;
    read_all(lanes.stream(&url, (0, length), FILE_BYTES, Priority::Playback)).await;
    let opened = sockets.opened.load(Ordering::SeqCst);
    assert_eq!(opened, 1, "{opened} sockets were opened for one lane");
}

#[tokio::test]
async fn a_long_rest_after_the_reader_left_closes_the_socket_at_once() {
    let (sockets, url) = pausing_server(LONG_ANSWER_BYTES, LONG_FILE_BYTES).await;
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    first_chunk_then_leave(&lanes, &url, (LONG_ANSWER_BYTES, LONG_FILE_BYTES)).await;
    tokio::time::sleep(BODY_PAUSE + CLOSE_SETTLE).await;
    let open = sockets.open.load(Ordering::SeqCst);
    assert_eq!(open, 0, "the socket stayed open to read a long rest");
}

#[tokio::test]
async fn ranges_left_at_once_send_no_request() {
    let (sockets, url) = pausing_server(RANGE_BYTES, FILE_BYTES).await;
    let lanes = Arc::new(test_lanes(LANE_COUNT));
    for _ in 0..LEFT_AT_ONCE {
        drop(lanes.stream(&url, (0, RANGE_BYTES), FILE_BYTES, Priority::Playback));
    }
    tokio::time::sleep(CLOSE_SETTLE).await;
    let requests = sockets.requests.load(Ordering::SeqCst);
    assert_eq!(requests, 0, "{requests} requests reached the server");
}

#[tokio::test]
async fn a_range_left_before_it_has_a_lane_sends_no_request() {
    let (sockets, url) = pausing_server(RANGE_BYTES, FILE_BYTES).await;
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    let mut holding = lanes.stream(&url, (0, RANGE_BYTES), FILE_BYTES, Priority::Playback);
    holding.recv().await.expect("a chunk").expect("the bytes");
    drop(lanes.stream(&url, (0, RANGE_BYTES), FILE_BYTES, Priority::Playback));
    read_all(holding).await;
    tokio::time::sleep(CLOSE_SETTLE).await;
    let requests = sockets.requests.load(Ordering::SeqCst);
    assert_eq!(requests, 1, "{requests} requests reached the server");
}

#[test]
fn cdn_lanes_try_version_four_addresses_first() {
    let resolved: Vec<SocketAddr> = [
        "[2001:db8::1]:443",
        "192.0.2.1:443",
        "[2001:db8::2]:443",
        "192.0.2.2:443",
    ]
    .iter()
    .map(|address| address.parse().expect("an address"))
    .collect();
    let ordered = crate::client::version_four_first(resolved.iter().copied());
    assert_eq!(
        ordered,
        [resolved[1], resolved[3], resolved[0], resolved[2]]
    );
}

const SUBTITLE_PERSONAS: [Persona; 3] = [
    Persona::SubtitleManager(SubtitleHeaders::Session),
    Persona::SubtitleManager(SubtitleHeaders::Replaced),
    Persona::SubtitleManager(SubtitleHeaders::ProductOnly),
];
const PYTHON_CIPHER_IDS: [u16; 17] = [
    0x1302, 0x1303, 0x1301, 0xc02c, 0xc030, 0xc02b, 0xc02f, 0xcca9, 0xcca8, 0xc024, 0xc028, 0xc023,
    0xc027, 0x009f, 0x009e, 0x006b, 0x0067,
];
const PYTHON_GROUP_IDS: [u16; 7] = [0x11ec, 0x001d, 0x0017, 0x0018, 0x0019, 0x0100, 0x0101];
const PYTHON_EXTENSION_ORDER: [u16; 10] = [
    RENEGOTIATION_INFO,
    SERVER_NAME,
    EC_POINT_FORMATS,
    SUPPORTED_GROUPS,
    ALPN_EXTENSION,
    EXTENDED_MASTER_SECRET,
    SIGNATURE_ALGORITHMS,
    SUPPORTED_VERSIONS,
    PSK_KEY_EXCHANGE_MODES,
    KEY_SHARE,
];
const HTTP1_ONLY: &[u8] = b"\x00\x09\x08http/1.1";
const SESSION_TOKEN: &str = "session-token-for-the-test";
const HEAD_END: &str = "\r\n\r\n";
const DOWNLOAD_BODY: &str = r#"{"file_id":1,"sub_format":"srt"}"#;

#[tokio::test]
async fn the_subtitle_manager_persona_sends_the_hello_of_python_requests() {
    for persona in SUBTITLE_PERSONAS {
        let hello = client_hello(persona).await;
        assert_eq!(hello.ciphers, PYTHON_CIPHER_IDS, "{persona:?}");
        assert_eq!(hello.session_id.len(), SESSION_ID_BYTES, "{persona:?}");
        assert_eq!(hello.compression, NULL_COMPRESSION, "{persona:?}");
        assert_eq!(kinds(&hello), PYTHON_EXTENSION_ORDER, "{persona:?}");
        for (kind, payload) in [
            (RENEGOTIATION_INFO, EMPTY_RENEGOTIATION),
            (SERVER_NAME, server_name(HELLO_NAME).as_slice()),
            (ALPN_EXTENSION, HTTP1_ONLY),
            (EXTENDED_MASTER_SECRET, &[][..]),
            (SUPPORTED_VERSIONS, TLS13_AND_TLS12),
            (PSK_KEY_EXCHANGE_MODES, PSK_WITH_KEY_EXCHANGE),
        ] {
            assert_eq!(extension(&hello, kind), payload, "{persona:?} {kind:#06x}");
        }
        assert_eq!(
            listed(extension(&hello, SUPPORTED_GROUPS)),
            PYTHON_GROUP_IDS,
            "{persona:?}"
        );
        assert_eq!(
            key_share_groups(extension(&hello, KEY_SHARE)),
            DOTNET_KEY_SHARE_IDS,
            "{persona:?}"
        );
        assert_eq!(
            listed(extension(&hello, SIGNATURE_ALGORITHMS)),
            DOTNET_SIGNATURE_IDS,
            "{persona:?}"
        );
    }
}

#[test]
fn the_subtitle_manager_persona_names_bazarr() {
    let agent = Persona::SubtitleManager(SubtitleHeaders::Session)
        .user_agent()
        .expect("a user agent");
    assert!(agent.starts_with("Bazarr/"), "{agent}");
    assert_eq!(
        Persona::SubtitleManager(SubtitleHeaders::Replaced).user_agent(),
        Some(agent)
    );
    assert_eq!(
        Persona::SubtitleManager(SubtitleHeaders::ProductOnly).user_agent(),
        Some("Bazarr")
    );
}

#[tokio::test]
async fn the_session_headers_follow_python_requests() {
    for headers in [SubtitleHeaders::Session, SubtitleHeaders::ProductOnly] {
        let persona = Persona::SubtitleManager(headers);
        let (listener, address) = listen(ALLOWED_ADDRESS).await;
        let request = answer_once_raw(listener, ok_response());
        let client = Anonymous::for_plain_http_tests(persona).expect("make the client");
        client
            .get(&format!("http://{address}/animes/1"))
            .expect("valid")
            .send()
            .await
            .expect("get the response");
        let head = request.await.expect("read the request");
        let agent = persona.user_agent().expect("a user agent");
        assert_eq!(
            head,
            format!(
                "GET /animes/1 HTTP/1.1\r\nHost: {address}\r\nUser-Agent: {agent}\r\n\
                 Accept-Encoding: gzip, deflate\r\nAccept: */*\r\nConnection: keep-alive\r\n\r\n"
            ),
            "{persona:?}"
        );
    }
}

fn replaced_client(address: SocketAddr, placement: Placement) -> Credentialed {
    Credentialed::for_plain_http_persona_tests(
        &[&format!("http://{address}/api/v1/")],
        Secret::from(SECRET.to_owned()),
        placement,
        Persona::SubtitleManager(SubtitleHeaders::Replaced),
    )
    .expect("make the client")
}

#[tokio::test]
async fn replaced_headers_put_the_key_header_after_the_user_agent() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once_raw(listener, ok_response());
    let client = replaced_client(address, Placement::Header("api-key"));
    client
        .get(&format!("http://{address}/api/v1/subtitles?imdb_id=1"))
        .expect("allowed")
        .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
        .expect("allowed header")
        .send()
        .await
        .expect("get the response");
    let head = request.await.expect("read the request");
    let agent = Persona::SubtitleManager(SubtitleHeaders::Replaced)
        .user_agent()
        .expect("a user agent");
    assert_eq!(
        head,
        format!(
            "GET /api/v1/subtitles?imdb_id=1 HTTP/1.1\r\nHost: {address}\r\n\
             Accept-Encoding: identity\r\nUser-Agent: {agent}\r\nApi-Key: {SECRET}\r\n\
             Content-Type: application/json\r\n\r\n"
        )
    );
}

#[tokio::test]
async fn a_request_token_follows_the_request_headers() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once_raw(listener, ok_response());
    let client = replaced_client(address, Placement::Header("api-key"));
    let token = Secret::from(SESSION_TOKEN.to_owned());
    client
        .with_token(
            Method::POST,
            &format!("http://{address}/api/v1/download"),
            &token,
        )
        .expect("allowed")
        .header(ACCEPT, HeaderValue::from_static("application/json"))
        .expect("allowed header")
        .json(&serde_json::json!({"file_id": 1, "sub_format": "srt"}))
        .expect("encode the body")
        .send()
        .await
        .expect("get the response");
    let request = request.await.expect("read the request");
    let (head, _) = request.split_once(HEAD_END).expect("a full head");
    let agent = Persona::SubtitleManager(SubtitleHeaders::Replaced)
        .user_agent()
        .expect("a user agent");
    let body_bytes = DOWNLOAD_BODY.len();
    assert_eq!(
        format!("{head}{HEAD_END}"),
        format!(
            "POST /api/v1/download HTTP/1.1\r\nHost: {address}\r\n\
             Accept-Encoding: identity\r\nUser-Agent: {agent}\r\nApi-Key: {SECRET}\r\n\
             Content-Type: application/json\r\nAccept: application/json\r\n\
             Authorization: Bearer {SESSION_TOKEN}\r\nContent-Length: {body_bytes}\r\n\r\n"
        )
    );
}

#[tokio::test]
async fn a_session_token_comes_before_the_request_headers() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once_raw(listener, ok_response());
    let client = replaced_client(address, Placement::Header("api-key"));
    let token = Secret::from(SESSION_TOKEN.to_owned());
    client
        .with_session(
            Method::POST,
            &format!("http://{address}/api/v1/download"),
            &token,
        )
        .expect("allowed")
        .header(ACCEPT, HeaderValue::from_static("application/json"))
        .expect("allowed header")
        .json(&serde_json::json!({"file_id": 1, "sub_format": "srt"}))
        .expect("encode the body")
        .send()
        .await
        .expect("get the response");
    let request = request.await.expect("read the request");
    let (head, _) = request.split_once(HEAD_END).expect("a full head");
    let agent = Persona::SubtitleManager(SubtitleHeaders::Replaced)
        .user_agent()
        .expect("a user agent");
    let body_bytes = DOWNLOAD_BODY.len();
    assert_eq!(
        format!("{head}{HEAD_END}"),
        format!(
            "POST /api/v1/download HTTP/1.1\r\nHost: {address}\r\n\
             Accept-Encoding: identity\r\nUser-Agent: {agent}\r\nApi-Key: {SECRET}\r\n\
             Content-Type: application/json\r\n\
             Authorization: Bearer {SESSION_TOKEN}\r\nAccept: application/json\r\nContent-Length: {body_bytes}\r\n\r\n"
        )
    );
}

#[tokio::test]
async fn a_python_json_body_uses_the_separators_and_escapes_of_python() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once_raw(listener, ok_response());
    #[derive(serde::Serialize)]
    struct Login {
        username: &'static str,
        list: [u8; 2],
    }
    let client = replaced_client(address, Placement::Header("api-key"));
    client
        .post(&format!("http://{address}/api/v1/login"))
        .expect("allowed")
        .python_json(&Login {
            username: "caf\u{e9} \u{1f600}\u{7f}\"\\",
            list: [1, 2],
        })
        .expect("encode the body")
        .send()
        .await
        .expect("get the response");
    let request = request.await.expect("read the request");
    let (head, body) = request.split_once(HEAD_END).expect("a full head");
    assert_eq!(
        body,
        r#"{"username": "caf\u00e9 \ud83d\ude00\u007f\"\\", "list": [1, 2]}"#
    );
    assert!(
        head.contains("\r\nContent-Type: application/json\r\n"),
        "{head}"
    );
}

#[test]
fn a_subtitle_client_reaches_only_its_bases() {
    let client = Credentialed::subtitles(
        &[
            "https://api.example.org/api/v1",
            "https://www.example.org/download/",
        ],
        Secret::from(SECRET.to_owned()),
        Placement::Header("Api-Key"),
        SubtitleHeaders::Replaced,
    )
    .expect("make the client");
    let persona = Some(Persona::SubtitleManager(SubtitleHeaders::Replaced));
    assert_eq!(
        client.persona("https://api.example.org/api/v1/subtitles"),
        persona
    );
    assert_eq!(
        client.persona("https://www.example.org/download/ABC/subfile/a.srt"),
        persona
    );
    assert_eq!(client.persona("https://www.example.org/api/v1/login"), None);
    assert_eq!(
        client.persona("https://other.example.org/api/v1/subtitles"),
        None
    );
    assert_eq!(client.address_order(), AddressOrder::Sequential);
    assert!(matches!(
        Credentialed::subtitles(
            &["http://api.example.org/api/v1"],
            Secret::from(SECRET.to_owned()),
            Placement::Header("Api-Key"),
            SubtitleHeaders::Replaced,
        ),
        Err(Error::InsecureScheme)
    ));
}

#[tokio::test]
async fn a_query_key_with_replaced_headers_sends_no_other_header() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once_raw(listener, ok_response());
    let client = replaced_client(address, Placement::Query("api_key"));
    client
        .get(&format!("http://{address}/api/v1/subtitles?imdb_id=1"))
        .expect("allowed")
        .send()
        .await
        .expect("get the response");
    let head = request.await.expect("read the request");
    let agent = Persona::SubtitleManager(SubtitleHeaders::Replaced)
        .user_agent()
        .expect("a user agent");
    assert_eq!(
        head,
        format!(
            "GET /api/v1/subtitles?imdb_id=1&api_key={SECRET} HTTP/1.1\r\nHost: {address}\r\n\
             Accept-Encoding: identity\r\nUser-Agent: {agent}\r\n\r\n"
        )
    );
}

#[tokio::test]
async fn a_query_key_takes_the_place_of_a_given_parameter() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once(listener, ok_response());
    let client = replaced_client(address, Placement::Query("api_key"));
    client
        .get(&format!("http://{address}/api/v1/subtitles"))
        .expect("allowed")
        .query("type", "movie")
        .query("api_key", "placeholder")
        .query("subs_per_page", "30")
        .query("api_key", "again")
        .send()
        .await
        .expect("get the response");
    let head = request.await.expect("read the request");
    let wanted =
        format!("get /api/v1/subtitles?type=movie&api_key={SECRET}&subs_per_page=30 http/1.1\r\n");
    assert!(head.starts_with(&wanted), "{head}");
}

#[test]
fn a_session_token_needs_a_key_outside_the_authorization_header() {
    let token = Secret::from(SESSION_TOKEN.to_owned());
    for placement in [
        Placement::Bearer,
        Placement::Basic("client"),
        Placement::Header("Authorization"),
    ] {
        let client = Credentialed::for_plain_http_tests(
            &["http://127.0.0.1:9/api/v1/"],
            Secret::from(SECRET.to_owned()),
            placement,
        )
        .expect("make the client");
        assert!(matches!(
            client.with_session(Method::GET, "http://127.0.0.1:9/api/v1/x", &token),
            Err(Error::SharedAuthorization)
        ));
    }
}

#[test]
fn a_session_request_keeps_the_host_check() {
    let token = Secret::from(SESSION_TOKEN.to_owned());
    let client = Credentialed::for_plain_http_tests(
        &["http://127.0.0.1:9/api/v1/"],
        Secret::from(SECRET.to_owned()),
        Placement::Header("api-key"),
    )
    .expect("make the client");
    for url in [
        "http://127.0.0.2:9/api/v1/x",
        "http://127.0.0.1:10/api/v1/x",
        "http://127.0.0.1:9/other/x",
    ] {
        assert!(
            matches!(
                client.with_session(Method::GET, url, &token),
                Err(Error::ForbiddenHost(_))
            ),
            "{url}"
        );
    }
}

#[tokio::test]
async fn a_header_key_does_not_go_to_a_public_request() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once(listener, ok_response());
    let client = replaced_client(address, Placement::Header("api-key"));
    client
        .public(Method::GET, &format!("http://{address}/api/v1/infos"))
        .expect("allowed")
        .send()
        .await
        .expect("get the response");
    let head = request.await.expect("read the request");
    assert!(!head.contains("api-key"), "{head}");
    assert!(!head.contains(SECRET), "{head}");
}

async fn first_answer(mut received: Received) -> Option<Result<crate::Bytes, Error>> {
    tokio::time::timeout(LANE_WAIT, received.recv())
        .await
        .expect("an answer at once")
}

fn rescue(lanes: &Arc<Lanes>, url: &str) -> Received {
    lanes.rescue(url, (0, RANGE_BYTES), FILE_BYTES, Arc::default())
}

#[tokio::test]
async fn a_retired_range_left_by_its_reader_is_not_read_to_the_end() {
    let (sockets, url) = pausing_server(RANGE_BYTES, FILE_BYTES).await;
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    let retire = Arc::new(AtomicBool::new(false));
    let range = (0, RANGE_BYTES);
    let mut received = lanes.stream_retiring(
        &url,
        range,
        FILE_BYTES,
        Priority::Playback,
        Arc::clone(&retire),
        None,
    );
    received.recv().await.expect("a chunk").expect("the bytes");
    retire.store(true, Ordering::SeqCst);
    drop(received);
    read_all(lanes.stream(&url, range, FILE_BYTES, Priority::Playback)).await;
    let opened = sockets.opened.load(Ordering::SeqCst);
    assert_eq!(
        opened, 2,
        "the retired range was read to the end to keep its socket"
    );
}

#[tokio::test]
async fn only_one_rescue_runs_at_a_time() {
    let (_sockets, url) = pausing_server(RANGE_BYTES, FILE_BYTES).await;
    let lanes = Arc::new(test_lanes(LANE_COUNT));
    let mut running = rescue(&lanes, &url);
    running.recv().await.expect("a chunk").expect("the bytes");
    let refused = first_answer(rescue(&lanes, &url)).await;
    assert!(matches!(refused, Some(Err(Error::Busy))), "{refused:?}");
    read_all(running).await;
    tokio::time::sleep(TIMER_SLACK).await;
    read_all(rescue(&lanes, &url)).await;
}

#[tokio::test]
async fn a_rescue_does_not_wait_for_a_lane() {
    let (_sockets, url) = serve_refusing(0, Duration::ZERO).await;
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    let held = lanes.take(&url, Priority::Playback).await.expect("a lane");
    let refused = first_answer(rescue(&lanes, &url)).await;
    assert!(matches!(refused, Some(Err(Error::Busy))), "{refused:?}");
    drop(held);
    read_all(rescue(&lanes, &url)).await;
}

#[tokio::test]
async fn a_rescue_leaves_the_last_request_start_to_playback() {
    let (_sockets, url) = serve_refusing(0, Duration::ZERO).await;
    let pace = (SHARED_PACE, LONG_RETRY_AFTER);
    let lanes = Arc::new(
        Lanes::for_plain_http_tests(Persona::Browser, SHARE_TEST_LANES, pace)
            .expect("make the lanes"),
    );
    let before_the_rescue = SHARED_PACE.get() as usize - RESCUE_RESERVED_REQUESTS - 1;
    for _ in 0..before_the_rescue {
        range_on_a_new_lane(&lanes, &url, Priority::Playback).await;
    }
    read_all(rescue(&lanes, &url)).await;
    let refused = first_answer(rescue(&lanes, &url)).await;
    assert!(matches!(refused, Some(Err(Error::Busy))), "{refused:?}");
    tokio::time::timeout(
        LANE_WAIT,
        range_on_a_new_lane(&lanes, &url, Priority::Playback),
    )
    .await
    .expect("the kept start went to playback");
}

const ONE_START: NonZeroU32 = NonZeroU32::new(1).unwrap();
const TWO_STARTS: NonZeroU32 = NonZeroU32::new(2).unwrap();
const QUEUED_TURNS: usize = 2;
const NEXT_RANGE_WAIT: Duration = BODY_PAUSE;

type Granted = Arc<std::sync::Mutex<Vec<&'static str>>>;

fn paced_lanes(count: usize, starts: NonZeroU32, window: Duration) -> Arc<Lanes> {
    Arc::new(
        Lanes::for_plain_http_tests(Persona::Browser, count, (starts, window))
            .expect("make the lanes"),
    )
}

fn granted_names(granted: &Granted) -> Vec<&'static str> {
    granted.lock().expect("the granted names").clone()
}

fn hold_in_turn(
    lanes: &Arc<Lanes>,
    turn: Turn,
    name: &'static str,
    granted: &Granted,
) -> JoinHandle<()> {
    let lanes = Arc::clone(lanes);
    let granted = Arc::clone(granted);
    tokio::spawn(async move {
        let _lane = lanes
            .take_in_line(UNUSED_LANE_URL, Priority::Playback, Some(&turn))
            .await
            .expect("a lane");
        drop(turn);
        granted.lock().expect("the granted names").push(name);
        std::future::pending::<()>().await;
    })
}

async fn use_the_start(lanes: &Lanes) {
    drop(
        lanes
            .take(UNUSED_LANE_URL, Priority::Playback)
            .await
            .expect("a lane"),
    );
}

#[tokio::test(start_paused = true)]
async fn playback_requests_get_lanes_in_the_order_they_lined_up() {
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    let granted = Granted::default();
    let held = lanes
        .take(UNUSED_LANE_URL, Priority::Playback)
        .await
        .expect("a lane");
    let first = lanes.line_up();
    let second = lanes.line_up();
    let _second = hold_in_turn(&lanes, second, "second", &granted);
    tokio::time::sleep(LANE_WAIT).await;
    let _first = hold_in_turn(&lanes, first, "first", &granted);
    tokio::time::sleep(LANE_WAIT).await;
    drop(held);
    tokio::time::sleep(LANE_WAIT).await;
    assert_eq!(granted_names(&granted), ["first"]);
}

#[tokio::test(start_paused = true)]
async fn a_playback_request_leaves_the_start_to_an_earlier_one_that_waits_for_it() {
    let lanes = paced_lanes(PRIORITY_LANES, ONE_START, LIMITER_WINDOW);
    let granted = Granted::default();
    use_the_start(&lanes).await;
    let first = lanes.line_up();
    first.reach(Stage::Start);
    let _second = hold_in_turn(&lanes, lanes.line_up(), "second", &granted);
    tokio::time::sleep(LIMITER_WINDOW + TIMER_SLACK).await;
    assert_eq!(granted_names(&granted), Vec::<&str>::new());
    drop(first);
    tokio::time::sleep(LANE_WAIT).await;
    assert_eq!(granted_names(&granted), ["second"]);
}

#[tokio::test(start_paused = true)]
async fn a_late_request_with_an_old_rank_does_not_hold_back_one_that_has_a_lane() {
    let lanes = paced_lanes(SINGLE_LANE, ONE_START, LIMITER_WINDOW);
    let granted = Granted::default();
    use_the_start(&lanes).await;
    let rank = lanes.line_up().rank();
    let later = hold_in_turn(&lanes, lanes.line_up(), "later", &granted);
    tokio::time::sleep(TIMER_SLACK).await;
    let _again = hold_in_turn(&lanes, lanes.line_up_at(rank), "again", &granted);
    tokio::time::sleep(LIMITER_WINDOW).await;
    assert_eq!(granted_names(&granted), ["later"]);
    later.abort();
    tokio::time::sleep(LIMITER_WINDOW + TIMER_SLACK).await;
    assert_eq!(granted_names(&granted), ["later", "again"]);
}

#[tokio::test(start_paused = true)]
async fn a_dropped_turn_does_not_hold_back_later_requests() {
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    drop(lanes.line_up());
    let later = lanes.line_up();
    tokio::time::timeout(
        LANE_WAIT,
        lanes.take_in_line(UNUSED_LANE_URL, Priority::Playback, Some(&later)),
    )
    .await
    .expect("a lane at once")
    .map(drop)
    .expect("a lane");
}

#[tokio::test(start_paused = true)]
async fn a_request_dropped_while_it_waits_in_line_lets_the_next_one_go() {
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    let granted = Granted::default();
    let blocker = lanes.line_up();
    let first = hold_in_turn(&lanes, lanes.line_up(), "first", &granted);
    let _second = hold_in_turn(&lanes, lanes.line_up(), "second", &granted);
    tokio::time::sleep(LANE_WAIT).await;
    first.abort();
    tokio::time::sleep(LANE_WAIT).await;
    blocker.reach(Stage::Queued);
    tokio::time::sleep(LANE_WAIT).await;
    assert_eq!(granted_names(&granted), ["second"]);
}

#[tokio::test(start_paused = true)]
async fn background_requests_do_not_wait_in_the_playback_line() {
    let lanes = Arc::new(test_lanes(PRIORITY_LANES));
    let _waiting = lanes.line_up();
    tokio::time::timeout(LANE_WAIT, lanes.take(UNUSED_LANE_URL, Priority::Background))
        .await
        .expect("a lane at once")
        .map(drop)
        .expect("a lane");
}

#[tokio::test(start_paused = true)]
async fn only_playback_ranges_keep_a_turn_and_they_take_it_before_they_run() {
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    let range = (0, RANGE_BYTES);
    let turn = lanes.line_up();
    let _background = lanes.stream_retiring(
        UNUSED_LANE_URL,
        range,
        FILE_BYTES,
        Priority::Background,
        Arc::default(),
        Some(turn),
    );
    assert_eq!(lanes.turns_in_line(), 0);
    let _playback = lanes.stream(UNUSED_LANE_URL, range, FILE_BYTES, Priority::Playback);
    assert_eq!(lanes.turns_in_line(), 1);
}

#[tokio::test]
async fn playback_ranges_are_answered_in_the_order_they_lined_up() {
    let (_sockets, url) = serve_refusing(0, Duration::ZERO).await;
    let lanes = Arc::new(test_lanes(SINGLE_LANE));
    let range = (0, RANGE_BYTES);
    let held = lanes.take(&url, Priority::Playback).await.expect("a lane");
    let first = lanes.line_up();
    let second = lanes.line_up();
    let ranged = |turn| {
        lanes.stream_retiring(
            &url,
            range,
            FILE_BYTES,
            Priority::Playback,
            Arc::default(),
            Some(turn),
        )
    };
    let mut later = ranged(second);
    tokio::time::sleep(LANE_WAIT).await;
    let mut earlier = ranged(first);
    tokio::time::sleep(LANE_WAIT).await;
    drop(held);
    earlier.recv().await.expect("a chunk").expect("the bytes");
    assert!(
        later.try_recv().is_err(),
        "the range that lined up later was answered first"
    );
    read_all(earlier).await;
    read_all(later).await;
}

#[tokio::test]
async fn a_playback_range_leaves_the_line_when_it_starts_not_when_it_ends() {
    let (_sockets, url) = pausing_server(RANGE_BYTES, FILE_BYTES).await;
    let lanes = paced_lanes(LANE_COUNT, TWO_STARTS, LONG_RETRY_AFTER);
    let range = (0, RANGE_BYTES);
    let mut open = lanes.stream(&url, range, FILE_BYTES, Priority::Playback);
    open.recv().await.expect("a chunk").expect("the bytes");
    let mut next = lanes.stream(&url, range, FILE_BYTES, Priority::Playback);
    tokio::time::timeout(NEXT_RANGE_WAIT, next.recv())
        .await
        .expect("the next range while the first is open")
        .expect("a chunk")
        .expect("the bytes");
    read_all(open).await;
    read_all(next).await;
}

#[tokio::test(start_paused = true)]
async fn every_playback_request_queued_for_a_lane_is_owed_one() {
    let lanes = Arc::new(test_lanes(LANE_COUNT));
    let granted = Granted::default();
    let mut held = Vec::new();
    for _ in 0..LANE_COUNT {
        held.push(
            lanes
                .take(UNUSED_LANE_URL, Priority::Playback)
                .await
                .expect("a lane"),
        );
    }
    let _queued: Vec<_> = (0..QUEUED_TURNS)
        .map(|_| hold_in_turn(&lanes, lanes.line_up(), "queued", &granted))
        .collect();
    tokio::time::sleep(LANE_WAIT).await;
    assert_eq!(lanes.owed_and_waiting(), (QUEUED_TURNS, QUEUED_TURNS));
}

#[tokio::test(start_paused = true)]
async fn a_playback_request_does_not_wait_for_earlier_ones_while_starts_are_left_for_them() {
    let lanes = paced_lanes(PRIORITY_LANES, TWO_STARTS, LONG_RETRY_AFTER);
    let earlier = lanes.line_up();
    earlier.reach(Stage::Start);
    let later = lanes.line_up();
    tokio::time::timeout(
        LANE_WAIT,
        lanes.take_in_line(UNUSED_LANE_URL, Priority::Playback, Some(&later)),
    )
    .await
    .expect("a start at once")
    .map(drop)
    .expect("a lane");
}
