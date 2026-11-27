use std::net::SocketAddr;
use std::time::Duration;

use crabby_config::credentials::{IndexerKey, Secret};
use crabby_config::{Indexer, torbox};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use wreq_util::Profile;

use crate::client::Credentialed;
use crate::{Anonymous, Error, PROFILE, Placement, send};

const SECRET: &str = "secret-value-for-the-test";
const ALLOWED_ADDRESS: &str = "127.0.0.1:0";
const OTHER_ADDRESS: &str = "127.0.0.2:0";
const NO_CONNECTION_WAIT: Duration = Duration::from_millis(300);
const REQUEST_HEAD_LIMIT: usize = 16 * 1024;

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
    let client = Credentialed::torbox(Secret::for_tests(SECRET)).expect("make the client");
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
    let indexer = Indexer {
        name: "example",
        url: "https://indexer.example.org/api",
        api_key: true,
    };
    let client = Credentialed::indexer(IndexerKey {
        indexer,
        key: Secret::for_tests(SECRET),
    })
    .expect("make the client");
    assert_eq!(client.hosts(), ["indexer.example.org"]);
    assert!(
        client
            .get("https://indexer.example.org/api?t=search")
            .is_ok()
    );
    assert!(matches!(
        client.get("https://other.example.org/api"),
        Err(Error::ForbiddenHost(_))
    ));
}

#[test]
fn the_debug_output_hides_the_secret() {
    let client = Credentialed::torbox(Secret::for_tests(SECRET)).expect("make the client");
    assert!(!format!("{client:?}").contains(SECRET));
}

#[tokio::test]
async fn a_refused_request_makes_no_connection() {
    let (other, other_address) = listen(OTHER_ADDRESS).await;
    let client = Credentialed::for_plain_http_tests(
        &["127.0.0.1"],
        Secret::for_tests(SECRET),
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
    let client = Credentialed::for_plain_http_tests(
        &["127.0.0.1"],
        Secret::for_tests(SECRET),
        Placement::Bearer,
    )
    .expect("make the client");
    let response = send(
        client
            .get(&format!("http://{allowed_address}/start"))
            .expect("allowed"),
    )
    .await
    .expect("get the redirect");
    assert_eq!(response.status(), 302);
    let head = request.await.expect("read the request");
    assert!(
        head.contains(&format!("authorization: bearer {SECRET}")),
        "{head}"
    );
    assert_no_connection(&other).await;
}

#[tokio::test]
async fn each_request_uses_the_chrome_profile() {
    let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once(allowed, ok_response());
    let version = chrome_version(PROFILE).expect("a Chrome profile");
    let client = Anonymous::new().expect("make the client");
    let response = send(
        client
            .get(&format!("http://{allowed_address}/"))
            .expect("valid"),
    )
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
async fn a_query_credential_reaches_only_the_allowed_host() {
    let (allowed, allowed_address) = listen(ALLOWED_ADDRESS).await;
    let request = answer_once(allowed, ok_response());
    let client = Credentialed::for_plain_http_tests(
        &["127.0.0.1"],
        Secret::for_tests(SECRET),
        Placement::Query("apikey"),
    )
    .expect("make the client");
    send(
        client
            .get(&format!("http://{allowed_address}/api?t=caps"))
            .expect("allowed"),
    )
    .await
    .expect("get the response");
    let head = request.await.expect("read the request");
    assert!(head.contains(&format!("apikey={SECRET}")), "{head}");
    assert!(!head.contains("authorization"), "{head}");
}

#[tokio::test]
async fn a_transport_error_does_not_show_the_url() {
    let (listener, address) = listen(ALLOWED_ADDRESS).await;
    drop(listener);
    let client = Credentialed::for_plain_http_tests(
        &["127.0.0.1"],
        Secret::for_tests(SECRET),
        Placement::Query("apikey"),
    )
    .expect("make the client");
    let error = send(
        client
            .get(&format!("http://{address}/api"))
            .expect("allowed"),
    )
    .await
    .expect_err("nothing listens");
    let shown = format!("{error} {error:?}");
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(!shown.contains("/api"), "{shown}");
}
