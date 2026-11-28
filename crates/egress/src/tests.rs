use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::time::Duration;

use crabby_config::credentials::{IndexerKey, Secret};
use crabby_config::{Indexer, torbox};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use wreq::Method;
use wreq::header::{AUTHORIZATION, HeaderValue, USER_AGENT};
use wreq_util::Profile;

use crate::{
    Anonymous, Credentialed, Error, PROFILE, Persona, Placement, RateLimiter, send_limited,
};

const SECRET: &str = "secret-value-for-the-test";
const ALLOWED_ADDRESS: &str = "127.0.0.1:0";
const OTHER_ADDRESS: &str = "127.0.0.2:0";
const NO_CONNECTION_WAIT: Duration = Duration::from_millis(300);
const REQUEST_HEAD_LIMIT: usize = 16 * 1024;
const LONG_RETRY_AFTER: Duration = Duration::from_secs(3600);

fn chrome_version(profile: Profile) -> Option<u32> {
    format!("{profile:?}").strip_prefix("Chrome")?.parse().ok()
}

async fn listen(address: &str) -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind(address).await.expect("bind a test port");
    let address = listener.local_addr().expect("read the test address");
    (listener, address)
}

fn answer_once(listener: TcpListener, response: String) -> JoinHandle<String> {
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
        String::from_utf8_lossy(&head).to_lowercase()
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

fn indexer_client(url: &'static str) -> Credentialed {
    let indexer = Indexer {
        name: "example",
        url,
        api_key: true,
    };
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
    let client = indexer_client("https://indexer.example.org/1/api");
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
    for persona in [Persona::MediaServer, Persona::IndexerManager] {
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
}
