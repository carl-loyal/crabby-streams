use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::StatusCode;
use crabby_meta::{ItemKey, Kind, LibraryKind};
use serde_json::{Value, json};

use super::catalog::{ANIME_SHOW, ARRIVAL, ARRIVAL_MINUTES, BRAVE, COASTLINE, PERSON};
use super::{Harness, body_json, signed, web_header};
use crate::items::{TICKS_PER_SECOND, id};
use crate::web;

const SECONDS_PER_MINUTE: i64 = 60;
const TEN_MINUTES: i64 = 10 * SECONDS_PER_MINUTE * TICKS_PER_SECOND;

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

    async fn call(&self, method: &str, path: &str, body: Body) -> (StatusCode, Value) {
        let response = self
            .harness
            .send(signed(method, path, &self.header, body))
            .await;
        let status = response.status();
        let value = if status == StatusCode::OK {
            body_json(response).await
        } else {
            Value::Null
        };
        (status, value)
    }

    async fn get(&self, path: &str) -> Value {
        let (status, value) = self.call("GET", path, Body::empty()).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        value
    }

    async fn names(&self, path: &str) -> Vec<String> {
        let value = self.get(path).await;
        let items = value
            .get("Items")
            .or_else(|| value.get("SearchHints"))
            .unwrap_or(&value);
        items
            .as_array()
            .expect("a list")
            .iter()
            .map(|item| item["Name"].as_str().unwrap_or_default().to_owned())
            .collect()
    }
}

fn library(kind: LibraryKind) -> String {
    id(ItemKey::Library(kind))
}

fn episode(number: u16) -> String {
    id(ItemKey::Episode {
        show: COASTLINE,
        season: 1,
        episode: number,
    })
}

#[tokio::test]
async fn the_views_hide_anime_unless_the_user_enables_it() {
    let client = Client::new().await;
    let views = client.get("/UserViews").await;
    assert_eq!(views["TotalRecordCount"], json!(2));
    assert_eq!(views["Items"][0]["Type"], json!("CollectionFolder"));
    assert_eq!(views["Items"][0]["CollectionType"], json!("movies"));
    assert_eq!(views["Items"][1]["CollectionType"], json!("tvshows"));
    let anime = library(LibraryKind::Anime);
    assert!(
        client
            .names(&format!("/Items?ParentId={anime}"))
            .await
            .is_empty()
    );
    let anime_show = id(ItemKey::Show(ANIME_SHOW));
    let (status, _) = client
        .call("GET", &format!("/Items/{anime_show}"), Body::empty())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        !client
            .names("/Search/Hints?searchTerm=anime")
            .await
            .contains(&"Anime Show".to_owned())
    );
    assert!(
        client
            .names("/Items?searchTerm=anime&IncludeItemTypes=Series&Recursive=true")
            .await
            .is_empty()
    );
    client
        .harness
        .auth
        .store()
        .upsert_user(
            "subject-1",
            "Alice <i>",
            r#"{"categories":["anime"]}"#,
            web::now(),
        )
        .await
        .expect("the user");
    let views = client.get("/UserViews").await;
    assert_eq!(views["TotalRecordCount"], json!(3));
    assert_eq!(
        client.names(&format!("/Items?ParentId={anime}")).await,
        ["Anime Show"]
    );
    let show = client.get(&format!("/Items/{anime_show}")).await;
    assert_eq!(show["Type"], json!("Series"));
}

#[tokio::test]
async fn a_library_lists_its_titles_with_sort_filters_and_pages() {
    let client = Client::new().await;
    let movies = library(LibraryKind::Movies);
    let base = format!("/Items?ParentId={movies}&IncludeItemTypes=Movie&Recursive=true");
    let first = client
        .get(&format!(
            "{base}&SortBy=SortName&SortOrder=Ascending&StartIndex=0&Limit=1"
        ))
        .await;
    assert_eq!(first["TotalRecordCount"], json!(2));
    assert_eq!(first["StartIndex"], json!(0));
    let item = &first["Items"][0];
    assert_eq!(item["Name"], json!("Arrival Test"));
    assert_eq!(item["Type"], json!("Movie"));
    assert_eq!(item["Id"], json!(id(ItemKey::Movie(ARRIVAL))));
    assert_eq!(item["Genres"], json!(["Science Fiction"]));
    assert_eq!(item["ProductionYear"], json!(2016));
    assert_eq!(item["PremiereDate"], json!("2016-11-11T00:00:00.0000000Z"));
    assert_eq!(item["ProviderIds"]["Tmdb"], json!("101"));
    assert!(item["ImageTags"]["Primary"].is_string());
    assert_eq!(item["BackdropImageTags"].as_array().map(Vec::len), Some(1));
    assert_eq!(item["UserData"]["Played"], json!(false));
    assert_eq!(
        client
            .names(&format!("{base}&SortBy=SortName&StartIndex=1&Limit=1"))
            .await,
        ["Brave Test"]
    );
    assert_eq!(
        client
            .names(&format!("{base}&SortBy=PremiereDate&SortOrder=Descending"))
            .await,
        ["Arrival Test", "Brave Test"]
    );
    let animation = id(ItemKey::Genre {
        kind: Kind::Movie,
        id: 16,
    });
    assert_eq!(
        client.names(&format!("{base}&GenreIds={animation}")).await,
        ["Brave Test"]
    );
    assert_eq!(
        client
            .names(&format!("{base}&Genres=Science%20Fiction"))
            .await,
        ["Arrival Test"]
    );
    assert_eq!(
        client.names(&format!("{base}&Years=2012")).await,
        ["Brave Test"]
    );
    assert_eq!(
        client.names(&format!("{base}&SearchTerm=brave")).await,
        ["Brave Test"]
    );
    assert_eq!(
        client
            .names("/Items?IncludeItemTypes=Series&Recursive=true")
            .await,
        ["Coastline"]
    );
    let both = format!(
        "/Items?Ids={},{}",
        id(ItemKey::Movie(BRAVE)),
        id(ItemKey::Show(COASTLINE))
    );
    assert_eq!(client.names(&both).await, ["Brave Test", "Coastline"]);
    assert_eq!(
        client
            .names(&format!("/Items/Latest?ParentId={movies}"))
            .await,
        ["Arrival Test"]
    );
    assert!(
        client
            .names(&format!("/Items/Latest?ParentId={movies}&Limit=0"))
            .await
            .is_empty()
    );
    assert_eq!(
        client.names(&format!("/Genres?ParentId={movies}")).await,
        ["Adventure", "Animation", "Science Fiction"]
    );
    let genre = client.get("/Genres/animation").await;
    assert_eq!(genre["Type"], json!("Genre"));
}

#[tokio::test]
async fn the_letter_picker_filters_a_library_by_the_first_letter() {
    let client = Client::new().await;
    let movies = library(LibraryKind::Movies);
    let base = format!("/Items?ParentId={movies}&IncludeItemTypes=Movie&Recursive=true");
    let names = |filter: &str| format!("{base}&SortBy=SortName&{filter}");
    assert_eq!(
        client.names(&names("NameStartsWith=B")).await,
        ["Brave Test"]
    );
    assert_eq!(
        client.names(&names("NameStartsWith=a")).await,
        ["Arrival Test"]
    );
    assert!(client.names(&names("NameStartsWith=C")).await.is_empty());
    assert!(client.names(&names("NameLessThan=A")).await.is_empty());
    assert_eq!(
        client.names(&names("NameLessThan=B")).await,
        ["Arrival Test"]
    );
    assert_eq!(
        client.names(&names("NameStartsWithOrGreater=B")).await,
        ["Brave Test"]
    );
    assert_eq!(
        client.names(&names("NameStartsWith=")).await,
        ["Arrival Test", "Brave Test"]
    );
}

#[tokio::test]
async fn the_details_of_a_title_have_people_trailers_and_providers() {
    let client = Client::new().await;
    let arrival = id(ItemKey::Movie(ARRIVAL));
    let item = client.get(&format!("/Items/{arrival}")).await;
    assert_eq!(item["Name"], json!("Arrival Test"));
    assert_eq!(
        item["RunTimeTicks"],
        json!(ARRIVAL_MINUTES * SECONDS_PER_MINUTE * TICKS_PER_SECOND)
    );
    assert_eq!(item["Taglines"], json!(["Why are they here?"]));
    assert_eq!(item["ProviderIds"]["Imdb"], json!("tt0000101"));
    assert_eq!(item["People"][0]["Name"], json!("Pat Person"));
    assert_eq!(item["People"][0]["Type"], json!("Actor"));
    assert_eq!(item["People"][0]["Role"], json!("Louise"));
    assert_eq!(item["People"][0]["Id"], json!(id(ItemKey::Person(PERSON))));
    assert_eq!(
        item["RemoteTrailers"][0]["Url"],
        json!("https://www.youtube.com/watch?v=trailer-1")
    );
    assert_eq!(
        client.names(&format!("/Items/{arrival}/Similar")).await,
        ["Brave Test"]
    );
    let dashed = format!(
        "{}-{}-{}-{}-{}",
        &arrival[..8],
        &arrival[8..12],
        &arrival[12..16],
        &arrival[16..20],
        &arrival[20..]
    );
    assert_eq!(
        client.get(&format!("/items/{dashed}")).await["Id"],
        json!(arrival)
    );
    let person = id(ItemKey::Person(PERSON));
    let found = client.get(&format!("/Items/{person}")).await;
    assert_eq!(found["Type"], json!("Person"));
    assert_eq!(found["Overview"], json!("An actor."));
    assert_eq!(
        client.names(&format!("/Items?PersonIds={person}")).await,
        ["Arrival Test"]
    );
    let (status, _) = client.call("GET", "/Items/abc", Body::empty()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_show_lists_its_seasons_and_episodes() {
    let client = Client::new().await;
    let show = id(ItemKey::Show(COASTLINE));
    let details = client.get(&format!("/Items/{show}")).await;
    assert_eq!(details["Status"], json!("Ended"));
    assert_eq!(details["ChildCount"], json!(1));
    let seasons = client.get(&format!("/Shows/{show}/Seasons")).await;
    assert_eq!(seasons["TotalRecordCount"], json!(1));
    let season = &seasons["Items"][0];
    assert_eq!(season["Type"], json!("Season"));
    assert_eq!(season["IndexNumber"], json!(1));
    assert_eq!(season["SeriesName"], json!("Coastline"));
    let season_id = season["Id"].as_str().expect("a season id").to_owned();
    let episodes = client
        .get(&format!("/Shows/{show}/Episodes?SeasonId={season_id}"))
        .await;
    assert_eq!(episodes["TotalRecordCount"], json!(2));
    let first = &episodes["Items"][0];
    assert_eq!(first["Type"], json!("Episode"));
    assert_eq!(first["Id"], json!(episode(1)));
    assert_eq!(first["SeriesId"], json!(show));
    assert_eq!(first["SeasonId"], json!(season_id));
    assert_eq!(first["ParentIndexNumber"], json!(1));
    assert_eq!(first["IndexNumber"], json!(1));
    assert_eq!(first["MediaType"], json!("Video"));
    assert_eq!(
        client
            .names(&format!(
                "/Shows/{show}/Episodes?StartItemId={}",
                episode(2)
            ))
            .await,
        ["Second"]
    );
    assert_eq!(
        client.names(&format!("/Items?ParentId={season_id}")).await,
        ["Pilot", "Second"]
    );
    assert_eq!(
        client
            .names(&format!(
                "/Items?ParentId={show}&IncludeItemTypes=Episode&Recursive=true"
            ))
            .await,
        ["Pilot", "Second"]
    );
    let found = client.get(&format!("/Items/{}", episode(2))).await;
    assert_eq!(found["Name"], json!("Second"));
    assert_eq!(found["SeriesName"], json!("Coastline"));
}

#[tokio::test]
async fn played_and_favourite_marks_change_the_lists() {
    let client = Client::new().await;
    let (status, data) = client
        .call(
            "POST",
            &format!("/UserPlayedItems/{}", episode(1)),
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(data["Played"], json!(true));
    assert_eq!(data["PlayCount"], json!(1));
    assert_eq!(client.names("/Shows/NextUp").await, ["Second"]);
    let item = client.get(&format!("/Items/{}", episode(1))).await;
    assert_eq!(item["UserData"]["Played"], json!(true));
    let show = id(ItemKey::Show(COASTLINE));
    client
        .call("POST", &format!("/UserPlayedItems/{show}"), Body::empty())
        .await;
    assert!(client.names("/Shows/NextUp").await.is_empty());
    let second = client
        .get(&format!("/UserItems/{}/UserData", episode(2)))
        .await;
    assert_eq!(second["Played"], json!(true));
    client
        .call("DELETE", &format!("/UserPlayedItems/{show}"), Body::empty())
        .await;
    let second = client
        .get(&format!("/UserItems/{}/UserData", episode(2)))
        .await;
    assert_eq!(second["Played"], json!(false));

    let brave = id(ItemKey::Movie(BRAVE));
    let favourites = "/Items?Filters=IsFavorite&IncludeItemTypes=Movie&Recursive=true";
    assert!(client.names(favourites).await.is_empty());
    let (_, data) = client
        .call(
            "POST",
            &format!("/UserFavoriteItems/{brave}"),
            Body::empty(),
        )
        .await;
    assert_eq!(data["IsFavorite"], json!(true));
    assert_eq!(client.names(favourites).await, ["Brave Test"]);
    assert_eq!(
        client
            .names("/Items?IsFavorite=true&IncludeItemTypes=Movie&Recursive=true")
            .await,
        ["Brave Test"]
    );
    client
        .call(
            "POST",
            &format!("/UserFavoriteItems/{}", episode(2)),
            Body::empty(),
        )
        .await;
    assert_eq!(
        client
            .names("/Items?Filters=IsFavorite&IncludeItemTypes=Episode&Recursive=true")
            .await,
        ["Second"]
    );
    client
        .call(
            "DELETE",
            &format!("/UserFavoriteItems/{brave}"),
            Body::empty(),
        )
        .await;
    assert!(client.names(favourites).await.is_empty());

    let arrival = id(ItemKey::Movie(ARRIVAL));
    let update = json!({ "PlaybackPositionTicks": TEN_MINUTES }).to_string();
    let (status, data) = client
        .call(
            "POST",
            &format!("/UserItems/{arrival}/UserData"),
            Body::from(update),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(data["PlaybackPositionTicks"], json!(TEN_MINUTES));
    for other in ["Audio", "Book"] {
        let resume = client
            .get(&format!("/UserItems/Resume?MediaTypes={other}"))
            .await;
        assert_eq!(resume["TotalRecordCount"], json!(0), "{other}");
    }
    for video in [
        "",
        "?MediaTypes=Audio,Video",
        "?MediaTypes=Book&MediaTypes=video",
    ] {
        let resume = client.get(&format!("/UserItems/Resume{video}")).await;
        assert_eq!(resume["TotalRecordCount"], json!(1), "{video}");
    }
    let resume = client.get("/UserItems/Resume?MediaTypes=Video").await;
    assert_eq!(resume["TotalRecordCount"], json!(1));
    assert_eq!(resume["Items"][0]["Id"], json!(arrival));
    let percentage = resume["Items"][0]["UserData"]["PlayedPercentage"]
        .as_f64()
        .expect("a percentage");
    let expected = 10.0 * 100.0 / ARRIVAL_MINUTES as f64;
    assert!((percentage - expected).abs() < 0.01, "{percentage}");
    let movies = library(LibraryKind::Movies);
    assert_eq!(
        client
            .names(&format!("/Items?ParentId={movies}&Filters=IsResumable"))
            .await,
        ["Arrival Test"]
    );
    let (status, _) = client
        .call("POST", "/UserPlayedItems/abc", Body::empty())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = client
        .call(
            "POST",
            &format!("/UserItems/{arrival}/UserData"),
            Body::from("[]"),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn search_covers_titles_and_people() {
    let client = Client::new().await;
    let hints = client.get("/Search/Hints?searchTerm=test").await;
    let found: Vec<(&str, &str)> = hints["SearchHints"]
        .as_array()
        .expect("hints")
        .iter()
        .map(|hint| {
            (
                hint["Name"].as_str().unwrap_or_default(),
                hint["Type"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(found, [("Arrival Test", "Movie"), ("Pat Person", "Person")]);
    assert_eq!(hints["TotalRecordCount"], json!(2));
    assert_eq!(
        client
            .names("/Items?searchTerm=test&IncludeItemTypes=Movie&Recursive=true")
            .await,
        ["Arrival Test"]
    );
    assert!(
        client
            .names("/Items?searchTerm=test&IncludeItemTypes=Series&Recursive=true")
            .await
            .is_empty()
    );
    assert_eq!(
        client.names("/Persons?searchTerm=pat").await,
        ["Pat Person"]
    );
    let person = client.get("/Persons/Pat%20Person").await;
    assert_eq!(person["Id"], json!(id(ItemKey::Person(PERSON))));
}

#[tokio::test]
async fn search_puts_a_series_only_in_the_shows_section() {
    let client = Client::new().await;
    let search = "/Items?searchTerm=faraway&Recursive=true";
    assert_eq!(
        client
            .names(&format!("{search}&IncludeItemTypes=Movie"))
            .await,
        ["Faraway Film"]
    );
    assert_eq!(
        client
            .names(&format!("{search}&IncludeItemTypes=Series"))
            .await,
        ["Faraway Series"]
    );
    assert!(
        client
            .names(&format!(
                "{search}&MediaTypes=Video&ExcludeItemTypes=Movie,Episode,TvChannel"
            ))
            .await
            .is_empty()
    );
    assert_eq!(
        client.names(&format!("{search}&MediaTypes=Video")).await,
        ["Faraway Film"]
    );
    assert_eq!(
        client
            .names("/Search/Hints?searchTerm=faraway&IncludePeople=false&MediaTypes=Video")
            .await,
        ["Faraway Film"]
    );
    assert_eq!(
        client.names(search).await,
        ["Faraway Film", "Faraway Series"]
    );
}

#[tokio::test]
async fn a_library_search_finds_titles_of_its_kind_that_no_list_has() {
    let client = Client::new().await;
    let movies = library(LibraryKind::Movies);
    let shows = library(LibraryKind::Shows);
    let anime = library(LibraryKind::Anime);
    for (parent, expected) in [(&movies, "Faraway Film"), (&shows, "Faraway Series")] {
        assert_eq!(
            client
                .names(&format!(
                    "/Items?ParentId={parent}&searchTerm=faraway&Recursive=true"
                ))
                .await,
            [expected]
        );
        assert_eq!(
            client
                .names(&format!(
                    "/Search/Hints?ParentId={parent}&searchTerm=faraway"
                ))
                .await,
            [expected]
        );
    }
    assert!(
        client
            .names(&format!(
                "/Items?ParentId={movies}&searchTerm=faraway&IncludeItemTypes=Series"
            ))
            .await
            .is_empty()
    );
    let search = format!("/Items?ParentId={movies}&searchTerm=faraway");
    assert_eq!(
        client.names(&format!("{search}&Years=2018")).await,
        ["Faraway Film"]
    );
    assert!(
        client
            .names(&format!("{search}&Years=2017"))
            .await
            .is_empty()
    );
    let paged = client
        .get(&format!(
            "/Items?ParentId={movies}&searchTerm=t&SortBy=SortName&StartIndex=1&Limit=1"
        ))
        .await;
    assert_eq!(paged["TotalRecordCount"], json!(2));
    assert_eq!(paged["Items"][0]["Name"], json!("Brave Test"));
    client
        .harness
        .auth
        .store()
        .upsert_user(
            "subject-1",
            "Alice <i>",
            r#"{"categories":["anime"]}"#,
            web::now(),
        )
        .await
        .expect("the user");
    let anime_search = "searchTerm=anime&IncludeItemTypes=Series,Episode&Recursive=true";
    assert_eq!(
        client
            .names(&format!("/Items?ParentId={anime}&{anime_search}"))
            .await,
        ["Anime Film", "Anime Show"]
    );
    assert_eq!(
        client
            .names(&format!("/Search/Hints?ParentId={anime}&{anime_search}"))
            .await,
        ["Anime Film", "Anime Show"]
    );
    for parent in [&movies, &shows] {
        assert!(
            client
                .names(&format!("/Items?ParentId={parent}&searchTerm=anime"))
                .await
                .is_empty()
        );
    }
    assert_eq!(
        client.names("/Items?searchTerm=anime").await,
        ["Anime Film", "Anime Show"]
    );
}

#[tokio::test]
async fn a_started_episode_is_only_in_continue_watching() {
    let client = Client::new().await;
    client
        .call(
            "POST",
            &format!("/UserPlayedItems/{}", episode(1)),
            Body::empty(),
        )
        .await;
    assert_eq!(client.names("/Shows/NextUp").await, ["Second"]);
    let update = json!({ "PlaybackPositionTicks": TEN_MINUTES }).to_string();
    let (status, _) = client
        .call(
            "POST",
            &format!("/UserItems/{}/UserData", episode(2)),
            Body::from(update),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(client.names("/Shows/NextUp").await.is_empty());
    assert_eq!(client.names("/UserItems/Resume").await, ["Second"]);
}

#[tokio::test]
async fn browse_needs_a_signed_in_device() {
    let client = Client::new().await;
    for path in ["/UserViews", "/Items", "/Shows/NextUp", "/UserItems/Resume"] {
        let response = client.harness.send(super::get(path)).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn item_types_repeat_and_played_shows_mark_their_seasons() {
    let client = Client::new().await;
    let both = client
        .names("/Items?IncludeItemTypes=Movie&IncludeItemTypes=Series&Recursive=true")
        .await;
    assert!(both.iter().any(|name| name == "Coastline"), "{both:?}");
    assert!(both.iter().any(|name| name == "Arrival Test"), "{both:?}");
    let movies = library(LibraryKind::Movies);
    assert!(
        client
            .names(&format!("/Items?ParentId={movies}&IncludeItemTypes=BoxSet"))
            .await
            .is_empty()
    );
    let unknown = id(ItemKey::Show(COASTLINE + 1000));
    let (status, _) = client
        .call(
            "POST",
            &format!("/UserPlayedItems/{unknown}"),
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let show = id(ItemKey::Show(COASTLINE));
    let (status, _) = client
        .call("POST", &format!("/UserPlayedItems/{show}"), Body::empty())
        .await;
    assert_eq!(status, StatusCode::OK);
    let season = id(ItemKey::Season {
        show: COASTLINE,
        season: 1,
    });
    let data = client.get(&format!("/UserItems/{season}/UserData")).await;
    assert_eq!(data["Played"], json!(true));
}

#[tokio::test]
async fn the_legacy_user_paths_of_jellyfin_web_reach_the_same_items() {
    let client = Client::new().await;
    let me = client.get("/Users/Me").await;
    let user = me["Id"].as_str().expect("an id").to_owned();
    let arrival = id(ItemKey::Movie(ARRIVAL));
    let modern = client.get(&format!("/Items/{arrival}")).await;
    let legacy = client.get(&format!("/users/{user}/items/{arrival}")).await;
    assert_eq!(legacy["Name"], modern["Name"]);
    let views = client.get("/UserViews").await;
    assert!(!views["Items"].as_array().expect("views").is_empty());
    assert_eq!(client.get(&format!("/Users/{user}/Views")).await, views);
    let (status, _) = client
        .call(
            "POST",
            &format!("/Users/{user}/PlayedItems/{arrival}"),
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let data = client.get(&format!("/UserItems/{arrival}/UserData")).await;
    assert_eq!(data["Played"], json!(true));
    assert_eq!(
        client
            .get(&format!("/Users/{user}/Items/{arrival}/SpecialFeatures"))
            .await,
        json!([])
    );
    let other = "0123456789abcdef0123456789abcdef";
    for path in [
        format!("/Users/{other}/Items/{arrival}"),
        format!("/Users/{other}/Views"),
        format!("/Items/{arrival}?userId={other}"),
        format!("/Users/{other}/Items/{arrival}?userId={user}"),
        format!("/Items/{arrival}?userId={other}&userId={user}"),
        format!("/Items/{arrival}?userId={other}&USERID={user}"),
        format!("/Items/{arrival}?userId={other}&userId="),
        format!("/Users/{user}/Items/{arrival}?userId={other}"),
    ] {
        let (status, _) = client.call("GET", &path, Body::empty()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    let (status, _) = client
        .call(
            "GET",
            &format!("/Items/{arrival}?UserId={user}"),
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn the_legacy_settings_rating_and_intro_paths_of_jellyfin_web_answer() {
    let client = Client::new().await;
    let me = client.get("/Users/Me").await;
    let user = me["Id"].as_str().expect("an id").to_owned();
    let arrival = id(ItemKey::Movie(ARRIVAL));
    for (method, path, body) in [
        ("POST", format!("/Users/{user}/Configuration"), "{}"),
        ("GET", format!("/Users/{user}/GroupingOptions"), ""),
        ("GET", format!("/Users/{user}/Items/{arrival}/Intros"), ""),
        ("POST", format!("/Users/{user}/Items/{arrival}/Rating"), ""),
        (
            "DELETE",
            format!("/Users/{user}/Items/{arrival}/Rating"),
            "",
        ),
    ] {
        let (status, _) = client.call(method, &path, Body::from(body)).await;
        assert!(status.is_success(), "{method} {path} {status}");
    }
}

#[tokio::test]
async fn the_bitrate_test_sends_the_asked_number_of_zero_bytes() {
    let client = Client::new().await;
    let response = client
        .harness
        .send(signed(
            "GET",
            "/Playback/BitrateTest?Size=200000",
            &client.header,
            Body::empty(),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body");
    assert_eq!(bytes.len(), 200_000);
    assert!(bytes.iter().all(|byte| *byte == 0));
    for size in ["0", "100000001", "many"] {
        let path = format!("/Playback/BitrateTest?size={size}");
        let (status, _) = client.call("GET", &path, Body::empty()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
    }
    let anonymous = client
        .harness
        .send(super::get("/Playback/BitrateTest"))
        .await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}

struct StalledBody {
    started: bool,
}

impl futures_core::Stream for StalledBody {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.started {
            return Poll::Ready(Some(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "a slow body",
            ))));
        }
        self.started = true;
        Poll::Ready(Some(Ok(Bytes::from_static(b"{"))))
    }
}

#[tokio::test]
async fn each_route_that_reads_a_body_answers_a_slow_body_with_a_request_timeout() {
    let client = Client::new().await;
    let arrival = id(ItemKey::Movie(ARRIVAL));
    for path in [
        format!("/UserItems/{arrival}/UserData"),
        "/DisplayPreferences/usersettings?client=emby".to_owned(),
        "/Users/AuthenticateWithQuickConnect".to_owned(),
        format!("/Items/{arrival}/PlaybackInfo"),
        "/Sessions/Playing".to_owned(),
        "/link/web/token".to_owned(),
        "/link/revoke".to_owned(),
        "/link/logout".to_owned(),
    ] {
        let body = Body::from_stream(StalledBody { started: false });
        let (status, _) = client.call("POST", &path, body).await;
        assert_eq!(status, StatusCode::REQUEST_TIMEOUT, "{path}");
    }
}
