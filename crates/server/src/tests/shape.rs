use std::sync::OnceLock;

use axum::body::Body;
use axum::http::StatusCode;
use crabby_meta::ItemKey;
use serde_json::{Map, Value, json};

use super::catalog::{ARRIVAL, COASTLINE, PERSON};
use super::{CLIENT_HEADER, Harness, body_json, signed, web_header};
use crate::items::id;

const SCHEMA_PREFIX: &str = "#/components/schemas/";
const JSON_TYPE: &str = "json";
const SUCCESS: &str = "200";
const GUID_DIGITS: usize = 32;
const DASHED_GUID_LENGTH: usize = 36;
const DATE_SEPARATOR: char = 'T';
const DEEP_WRONG_VALUE: i64 = 5;
const HALF_RUNTIME_TICKS: i64 = 30_000_000_000;

fn document() -> &'static Value {
    static DOCUMENT: OnceLock<Value> = OnceLock::new();
    DOCUMENT.get_or_init(|| {
        let text = std::fs::read(env!("CRABBY_JELLYFIN_OPENAPI")).expect("the OpenAPI document");
        serde_json::from_slice(&text).expect("an OpenAPI document")
    })
}

fn template(path: &str) -> Option<&'static str> {
    let wanted: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let mut best: Option<(&str, usize)> = None;
    for template in document()["paths"].as_object()?.keys() {
        let parts: Vec<&str> = template.trim_start_matches('/').split('/').collect();
        if parts.len() != wanted.len() {
            continue;
        }
        let mut literal = 0;
        let fits = parts.iter().zip(&wanted).all(|(part, segment)| {
            if part.starts_with('{') {
                true
            } else if part.eq_ignore_ascii_case(segment) {
                literal += 1;
                true
            } else {
                false
            }
        });
        if fits && best.is_none_or(|(_, known)| literal > known) {
            best = Some((template, literal));
        }
    }
    best.map(|(template, _)| template)
}

fn response_schema(path: &str, method: &str) -> &'static Value {
    let template = template(path).unwrap_or_else(|| panic!("no template for {path}"));
    let content = document()["paths"][template][method.to_ascii_lowercase()]["responses"][SUCCESS]
        ["content"]
        .as_object()
        .unwrap_or_else(|| panic!("no content for {method} {template}"));
    content
        .iter()
        .find(|(kind, _)| kind.contains(JSON_TYPE))
        .map(|(_, body)| &body["schema"])
        .unwrap_or_else(|| panic!("no JSON body for {method} {template}"))
}

fn target(schema: &Value) -> &Value {
    let reference = schema.get("$ref").or_else(|| {
        schema
            .get("allOf")
            .and_then(|all| all.as_array())
            .filter(|all| all.len() == 1)
            .and_then(|all| all[0].get("$ref"))
    });
    match reference
        .and_then(Value::as_str)
        .and_then(|name| name.strip_prefix(SCHEMA_PREFIX))
    {
        Some(name) => target(&document()["components"]["schemas"][name]),
        None => schema,
    }
}

fn nullable(schema: &Value) -> bool {
    schema["nullable"].as_bool().unwrap_or(false)
        || target(schema)["nullable"].as_bool() == Some(true)
}

fn guid(text: &str) -> bool {
    let digits = text.chars().filter(|character| *character != '-').count();
    (text.len() == GUID_DIGITS || text.len() == DASHED_GUID_LENGTH)
        && digits == GUID_DIGITS
        && text
            .chars()
            .all(|character| character == '-' || character.is_ascii_hexdigit())
}

fn check(schema: &Value, value: &Value, at: &str, errors: &mut Vec<String>) {
    if value.is_null() {
        if !nullable(schema) {
            errors.push(format!("{at}: null is not allowed"));
        }
        return;
    }
    let schema = target(schema);
    for choice in ["oneOf", "anyOf"] {
        if let Some(choices) = schema[choice].as_array() {
            let fits = choices.iter().any(|option| {
                let mut found = Vec::new();
                check(option, value, at, &mut found);
                found.is_empty()
            });
            if !fits {
                errors.push(format!("{at}: no {choice} branch fits"));
            }
            return;
        }
    }
    if let Some(allowed) = schema["enum"].as_array()
        && !allowed.contains(value)
    {
        errors.push(format!("{at}: {value} is not in the enumeration"));
        return;
    }
    let kind = schema["type"].as_str();
    let format = schema["format"].as_str();
    let fits = match (kind, value) {
        (Some("string"), Value::String(text)) => match format {
            Some("uuid") => guid(text),
            Some("date-time") => text.contains(DATE_SEPARATOR),
            _ => true,
        },
        (Some("integer"), Value::Number(number)) => match format {
            Some("int32") => number
                .as_i64()
                .is_some_and(|whole| i32::try_from(whole).is_ok()),
            _ => number.is_i64() || number.is_u64(),
        },
        (Some("number"), Value::Number(_)) | (Some("boolean"), Value::Bool(_)) => true,
        (Some("array"), Value::Array(items)) => {
            for (index, item) in items.iter().enumerate() {
                check(&schema["items"], item, &format!("{at}[{index}]"), errors);
            }
            true
        }
        (Some("object") | None, Value::Object(fields)) => {
            object(schema, fields, at, errors);
            true
        }
        (None, _) => schema.as_object().is_some_and(Map::is_empty),
        _ => false,
    };
    if !fits {
        errors.push(format!("{at}: {value} does not fit {schema}"));
    }
}

fn object(schema: &Value, fields: &Map<String, Value>, at: &str, errors: &mut Vec<String>) {
    let properties = schema["properties"].as_object();
    let extra = &schema["additionalProperties"];
    for (name, field) in fields {
        let place = format!("{at}.{name}");
        match properties.and_then(|known| known.get(name)) {
            Some(property) => check(property, field, &place, errors),
            None if extra.is_object() => check(extra, field, &place, errors),
            None if properties.is_some() || extra == &Value::Bool(false) => {
                errors.push(format!("{place}: the property is not in the schema"));
            }
            None => {}
        }
    }
    for (name, property) in properties.into_iter().flatten() {
        if !fields.contains_key(name) && !nullable(property) {
            errors.push(format!("{at}.{name}: the property is missing"));
        }
    }
}

struct Client {
    harness: Harness,
    header: String,
}

impl Client {
    async fn new() -> Self {
        let harness = Harness::new().await;
        let token = harness.token("web-1").await;
        let header = web_header(&token, "web-1");
        Self { harness, header }
    }

    async fn call(&self, method: &str, path: &str, body: &Value) -> Value {
        let body = if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        };
        let response = self
            .harness
            .send(signed(method, path, &self.header, body))
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{method} {path}");
        body_json(response).await
    }

    async fn errors(&self, method: &str, path: &str, body: &Value) -> Vec<String> {
        let value = self.call(method, path, body).await;
        let route = path.split_once('?').map_or(path, |(route, _)| route);
        let mut errors = Vec::new();
        check(
            response_schema(route, method),
            &value,
            &format!("{method} {route}"),
            &mut errors,
        );
        errors
    }
}

fn view(views: &Value, kind: &str) -> String {
    views["Items"]
        .as_array()
        .expect("the views")
        .iter()
        .find(|view| view["CollectionType"] == json!(kind))
        .and_then(|view| view["Id"].as_str())
        .unwrap_or_else(|| panic!("a view of {kind}"))
        .to_owned()
}

#[test]
fn the_checker_finds_wrong_shapes() {
    let schema = json!({"$ref": "#/components/schemas/UserItemDataDto"});
    let mut errors = Vec::new();
    check(
        &schema,
        &json!({"Played": "yes", "Unknown": 1, "PlayCount": null, "Key": "k", "ItemId": "x"}),
        "data",
        &mut errors,
    );
    assert!(errors.iter().any(|error| error.starts_with("data.Played")));
    assert!(errors.iter().any(|error| error.starts_with("data.Unknown")));
    assert!(errors.iter().any(|error| error.starts_with("data.ItemId")));
    assert!(
        errors
            .iter()
            .any(|error| error == "data.IsFavorite: the property is missing")
    );
    let mut none = Vec::new();
    check(
        &schema,
        &json!({
            "Played": true,
            "PlayCount": 1,
            "Key": "k",
            "ItemId": "0123456789abcdef0123456789abcdef",
            "IsFavorite": false,
            "PlaybackPositionTicks": 0,
        }),
        "data",
        &mut none,
    );
    assert_eq!(none, Vec::<String>::new());
    assert_eq!(template("/items/abc"), Some("/Items/{itemId}"));
    assert_eq!(template("/Items/Latest"), Some("/Items/Latest"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_answers_fit_the_openapi_document() {
    let client = Client::new().await;
    let views = client.call("GET", "/UserViews", &Value::Null).await;
    let movies = view(&views, "movies");
    let shows = view(&views, "tvshows");
    let movie = id(ItemKey::Movie(ARRIVAL));
    let show = id(ItemKey::Show(COASTLINE));
    let episode = id(ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: 1,
    });
    let person = id(ItemKey::Person(PERSON));
    let me = client.call("GET", "/Users/Me", &Value::Null).await;
    let user = me["Id"].as_str().expect("a user id").to_owned();
    let none = Value::Null;
    let season = id(ItemKey::Season {
        show: COASTLINE,
        season: 1,
    });
    let rating = json!({"IsFavorite": true});
    let transcode = json!({"DeviceProfile": {
        "MaxStreamingBitrate": 120_000_000,
        "DirectPlayProfiles": [],
        "TranscodingProfiles": [{
            "Container": "ts", "Type": "Video", "VideoCodec": "h264", "AudioCodec": "aac",
            "Protocol": "hls", "Context": "Streaming"
        }],
    }});
    let profile = json!({"DeviceProfile": {
        "MaxStreamingBitrate": 120_000_000,
        "DirectPlayProfiles": [{"Container": "mkv", "Type": "Video", "VideoCodec": "h264"}],
        "TranscodingProfiles": [{
            "Container": "ts", "Type": "Video", "VideoCodec": "h264", "AudioCodec": "aac",
            "Protocol": "hls", "Context": "Streaming"
        }],
        "SubtitleProfiles": [{"Format": "vtt", "Method": "External"}],
    }});
    let requests: Vec<(&str, String, &Value)> = vec![
        ("GET", "/System/Info/Public".to_owned(), &none),
        ("GET", "/System/Info".to_owned(), &none),
        ("GET", "/Users/Me".to_owned(), &none),
        ("GET", format!("/Users/{user}"), &none),
        ("GET", "/UserViews".to_owned(), &none),
        (
            "GET",
            format!("/Items?ParentId={movies}&Recursive=true&Fields=Overview,Genres"),
            &none,
        ),
        ("GET", format!("/Items?ParentId={shows}"), &none),
        ("GET", format!("/Items/{movie}"), &none),
        ("GET", format!("/Items/{show}"), &none),
        ("GET", format!("/Items/{episode}"), &none),
        ("GET", format!("/Items/{person}"), &none),
        ("GET", format!("/Items/Latest?ParentId={movies}"), &none),
        ("GET", format!("/Items/{movie}/Similar"), &none),
        ("GET", format!("/Shows/{show}/Seasons"), &none),
        ("GET", format!("/Shows/{show}/Episodes"), &none),
        ("GET", "/Shows/NextUp".to_owned(), &none),
        ("GET", "/UserItems/Resume".to_owned(), &none),
        ("GET", format!("/UserItems/{movie}/UserData"), &none),
        ("GET", format!("/Genres?ParentId={movies}"), &none),
        ("GET", "/Search/Hints?searchTerm=test".to_owned(), &none),
        ("GET", "/Branding/Configuration".to_owned(), &none),
        (
            "GET",
            "/DisplayPreferences/usersettings?client=emby".to_owned(),
            &none,
        ),
        ("GET", format!("/MediaSegments/{movie}"), &none),
        ("POST", format!("/Items/{movie}/PlaybackInfo"), &profile),
        ("POST", format!("/Items/{movie}/PlaybackInfo"), &transcode),
        ("GET", "/Users/Public".to_owned(), &none),
        ("GET", format!("/Items/{season}"), &none),
        ("GET", "/Persons?searchTerm=a".to_owned(), &none),
        (
            "GET",
            "/Items?searchTerm=arrival&Recursive=true".to_owned(),
            &none,
        ),
        ("GET", format!("/Items?Ids={movie},{episode}"), &none),
        ("POST", format!("/UserFavoriteItems/{movie}"), &none),
        ("POST", format!("/UserPlayedItems/{episode}"), &none),
        ("POST", format!("/UserItems/{movie}/UserData"), &rating),
    ];
    let progress = json!({"ItemId": episode, "PositionTicks": HALF_RUNTIME_TICKS});
    let reported = client
        .harness
        .send(signed(
            "POST",
            "/Sessions/Playing/Progress",
            &client.header,
            Body::from(progress.to_string()),
        ))
        .await;
    assert_eq!(reported.status(), StatusCode::NO_CONTENT);
    let resumed = client.call("GET", "/UserItems/Resume", &none).await;
    assert!(resumed["TotalRecordCount"].as_u64() > Some(0), "{resumed}");
    let mut errors = Vec::new();
    for (method, path, body) in &requests {
        errors.extend(client.errors(method, path, body).await);
    }
    assert_eq!(errors, Vec::<String>::new());

    let route = format!("/Items/{movie}/PlaybackInfo");
    let mut answer = client.call("POST", &route, &profile).await;
    answer["MediaSources"][0]["MediaStreams"][0]["Codec"] = json!(DEEP_WRONG_VALUE);
    answer["MediaSources"][0]["MediaStreams"][0]["Type"] = json!("Picture");
    let mut deep = Vec::new();
    check(
        response_schema(&route, "POST"),
        &answer,
        "answer",
        &mut deep,
    );
    assert_eq!(deep.len(), 2, "{deep:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn media_segments_answer_an_empty_list_until_they_are_known() {
    let client = Client::new().await;
    let movie = id(ItemKey::Movie(ARRIVAL));
    let segments = client
        .call("GET", &format!("/MediaSegments/{movie}"), &Value::Null)
        .await;
    assert_eq!(segments["Items"], json!([]));
    assert_eq!(segments["TotalRecordCount"], json!(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_login_answers_fit_the_openapi_document() {
    let harness = Harness::new().await;
    let unsigned = |method: &str, path: &str, body: Value| {
        axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("x-emby-authorization", CLIENT_HEADER)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .expect("a request")
    };
    let mut errors = Vec::new();
    let mut fetch = async |method: &str, path: &str, body: Value| {
        let response = harness.send(unsigned(method, path, body)).await;
        assert_eq!(response.status(), StatusCode::OK, "{method} {path}");
        let value = body_json(response).await;
        let route = path.split_once('?').map_or(path, |(route, _)| route);
        check(
            response_schema(route, method),
            &value,
            &format!("{method} {route}"),
            &mut errors,
        );
        value
    };
    let started = fetch("POST", "/QuickConnect/Initiate", Value::Null).await;
    let secret = started["Secret"].as_str().expect("a secret").to_owned();
    let code = started["Code"].as_str().expect("a code").to_owned();
    harness
        .auth
        .authorize(harness.user.id, &code, crate::web::now())
        .expect("authorized");
    fetch(
        "GET",
        &format!("/QuickConnect/Connect?secret={secret}"),
        Value::Null,
    )
    .await;
    fetch(
        "POST",
        "/Users/AuthenticateWithQuickConnect",
        json!({ "Secret": secret }),
    )
    .await;
    assert_eq!(errors, Vec::<String>::new());
}
