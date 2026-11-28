use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use crabby_meta::ItemKey;
use serde_json::json;

use super::catalog::{ANIME_SHOW, ARRIVAL, COASTLINE, JPEG_SIGNATURE};
use super::{Harness, body_json, get, signed, web_header};
use crate::items::id;

const POSTER: &str = "101poster.jpg";

fn arrival() -> String {
    id(ItemKey::Movie(ARRIVAL))
}

const SIGNATURE_LENGTH: usize = 3;

async fn served(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body");
    String::from_utf8_lossy(bytes.get(SIGNATURE_LENGTH..).unwrap_or_default()).into_owned()
}

fn header_text(response: &Response, name: header::HeaderName) -> String {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn a_tagged_image_is_served_without_a_token() {
    let harness = Harness::new().await;
    let path = format!(
        "/Items/{}/Images/Primary?fillHeight=300&fillWidth=200&quality=96&tag={POSTER}",
        arrival()
    );
    let response = harness.send(get(&path)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_text(&response, header::CONTENT_TYPE), "image/jpeg");
    assert!(header_text(&response, header::CACHE_CONTROL).contains("immutable"));
    assert!(header_text(&response, header::CONTENT_SECURITY_POLICY).contains("sandbox"));
    assert_eq!(
        header_text(&response, header::X_CONTENT_TYPE_OPTIONS),
        "nosniff"
    );
    let etag = header_text(&response, header::ETAG);
    assert_eq!(served(response).await, format!("w342/{POSTER}"));
    let cached = Request::get(&path)
        .header(header::IF_NONE_MATCH, etag)
        .body(Body::empty())
        .expect("a request");
    assert_eq!(
        harness.send(cached).await.status(),
        StatusCode::NOT_MODIFIED
    );
    let by_height = format!(
        "/Items/{}/Images/Primary?maxHeight=300&tag={POSTER}",
        arrival()
    );
    assert_eq!(
        served(harness.send(get(&by_height)).await).await,
        format!("w342/{POSTER}")
    );
    let long = format!(
        "/Items/{}/Images/Primary/0/{POSTER}/jpg/1000/1500/0/0",
        arrival()
    );
    assert_eq!(
        served(harness.send(get(&long)).await).await,
        format!("w780/{POSTER}")
    );
    let weak = Request::get(&path)
        .header(header::IF_NONE_MATCH, format!("W/\"{POSTER}\""))
        .body(Body::empty())
        .expect("a request");
    assert_eq!(harness.send(weak).await.status(), StatusCode::NOT_MODIFIED);
    let logo = format!(
        "/Items/{}/Images/Logo?maxWidth=300&tag=raster.svg",
        arrival()
    );
    let response = harness.send(get(&logo)).await;
    assert_eq!(header_text(&response, header::CONTENT_TYPE), "image/png");
    let logo = format!(
        "/Items/{}/Images/logo?maxWidth=300&tag=vector.svg",
        arrival()
    );
    let response = harness.send(get(&logo)).await;
    assert_eq!(
        header_text(&response, header::CONTENT_TYPE),
        "image/svg+xml"
    );
}

#[tokio::test]
async fn an_image_needs_a_known_kind_and_a_valid_file() {
    let harness = Harness::new().await;
    let item = arrival();
    for path in [
        format!("/Items/{item}/Images/Primary"),
        format!("/Items/{item}/Images/Primary?tag=..%2Fx.jpg"),
        format!("/Items/{item}/Images/Primary?tag=x.gif"),
        format!("/Items/{item}/Images/Banner?tag={POSTER}"),
        format!("/Items/{item}/Images/Backdrop/1?tag=101backdrop.jpg"),
        format!("/Items/{item}/Images/Primary?tag=missing.jpg"),
        format!("/Items/abc/Images/Primary?tag={POSTER}"),
    ] {
        let response = harness.send(get(&path)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let backdrop = format!("/Items/{item}/Images/Backdrop/0?tag=101backdrop.jpg&maxWidth=1280");
    assert_eq!(
        served(harness.send(get(&backdrop)).await).await,
        "w1280/101backdrop.jpg"
    );
    let episode = id(ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: 1,
    });
    let still = format!("/Items/{episode}/Images/Primary?maxWidth=250&tag=still.jpg");
    assert_eq!(
        served(harness.send(get(&still)).await).await,
        "w300/still.jpg"
    );
}

#[tokio::test]
async fn an_untagged_image_is_found_for_a_signed_in_device() {
    let harness = Harness::new().await;
    let token = harness.token("web-1").await;
    let header = web_header(&token, "web-1");
    let item = arrival();
    let path = format!("/Items/{item}/Images/Primary");
    let response = harness
        .send(signed("GET", &path, &header, Body::empty()))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(header_text(&response, header::CACHE_CONTROL).starts_with("private"));
    assert_eq!(served(response).await, format!("w500/{POSTER}"));
    let details = body_json(
        harness
            .send(signed(
                "GET",
                &format!("/Items/{item}"),
                &header,
                Body::empty(),
            ))
            .await,
    )
    .await;
    assert_eq!(details["ImageTags"]["Primary"], json!(POSTER));
    let list = body_json(
        harness
            .send(signed(
                "GET",
                &format!("/Items/{item}/Images"),
                &header,
                Body::empty(),
            ))
            .await,
    )
    .await;
    assert_eq!(list[0]["ImageType"], json!("Primary"));
    assert_eq!(list[0]["ImageTag"], json!(POSTER));
    assert_eq!(list[1]["ImageType"], json!("Backdrop"));
    assert_eq!(list[1]["ImageIndex"], json!(0));
    let unsigned = harness.send(get(&format!("/Items/{item}/Images"))).await;
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn untagged_images_follow_the_user_and_allow_the_original_size() {
    let harness = Harness::new().await;
    let token = harness.token("web-1").await;
    let header = web_header(&token, "web-1");
    let item = arrival();
    let long = format!("/Items/{item}/Images/Primary/0/x/jpg/1000/1500/0/0");
    let response = harness
        .send(signed("GET", &long, &header, Body::empty()))
        .await;
    assert_eq!(served(response).await, format!("original/{POSTER}"));
    let anime = id(ItemKey::Show(ANIME_SHOW));
    let response = harness
        .send(signed(
            "GET",
            &format!("/Items/{anime}/Images/Primary"),
            &header,
            Body::empty(),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = harness
        .send(get(&format!("/Items/{item}/Images/Primary")))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(JPEG_SIGNATURE.len(), SIGNATURE_LENGTH);
}
