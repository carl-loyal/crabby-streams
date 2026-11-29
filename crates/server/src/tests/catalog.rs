use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::body::Bytes;
use crabby_config::library::{ANIME, MOVIES, SHOWS};
use crabby_meta::{Error, Source};
use serde_json::{Value, json};

pub const ARRIVAL: u32 = 101;
pub const BRAVE: u32 = 102;
pub const COASTLINE: u32 = 201;
pub const ANIME_SHOW: u32 = 301;
pub const PERSON: u32 = 9;
pub const ARRIVAL_MINUTES: i64 = 116;
const BRAVE_HOME_RELEASE: &str = "2999-01-01T00:00:00.000Z";
pub const JPEG_SIGNATURE: &[u8] = &[0xFF, 0xD8, 0xFF];
pub const PNG_SIGNATURE: &[u8] = b"\x89PNG";
pub const SVG_START: &[u8] = b"<sv";

pub struct Catalog {
    pub skipme_down: Arc<AtomicBool>,
    pub skipme_calls: Arc<AtomicUsize>,
}

impl Source for Catalog {
    async fn tmdb(&self, path: &str, _: &[(&str, &str)]) -> Result<Option<Value>, Error> {
        Ok(catalog(path))
    }

    async fn mapping(&self) -> Result<Bytes, Error> {
        Err(Error::Transport(
            "the test catalog has no mapping".to_owned(),
        ))
    }

    async fn image(&self, size: &str, file: &str) -> Result<Option<Bytes>, Error> {
        if file.starts_with("missing") {
            return Ok(None);
        }
        let signature = if file.ends_with(".svg") && !file.starts_with("raster") {
            SVG_START
        } else if file.ends_with(".jpg") {
            JPEG_SIGNATURE
        } else {
            PNG_SIGNATURE
        };
        let mut body = signature.to_vec();
        body.extend_from_slice(format!("{size}/{file}").as_bytes());
        Ok(Some(Bytes::from(body)))
    }

    async fn skipme(&self, path: &'static str, body: Value) -> Result<Value, Error> {
        self.skipme_calls.fetch_add(1, Ordering::SeqCst);
        if self.skipme_down.load(Ordering::SeqCst) {
            return Err(Error::Transport("the test lookup fails".to_owned()));
        }
        Ok(skipme(path, &body))
    }
}

fn movie(id: u32, title: &str, genres: &[u32], date: &str) -> Value {
    json!({
        "id": id,
        "media_type": "movie",
        "title": title,
        "original_title": title,
        "overview": format!("{title} overview."),
        "release_date": date,
        "genre_ids": genres,
        "original_language": "en",
        "poster_path": format!("/{id}poster.jpg"),
        "backdrop_path": format!("/{id}backdrop.jpg"),
        "vote_average": 7.5,
        "vote_count": 100,
        "popularity": f64::from(id),
    })
}

fn show(id: u32, name: &str, genres: &[u32], language: &str, date: &str) -> Value {
    json!({
        "id": id,
        "media_type": "tv",
        "name": name,
        "original_name": name,
        "overview": format!("{name} overview."),
        "first_air_date": date,
        "genre_ids": genres,
        "original_language": language,
        "poster_path": format!("/{id}poster.jpg"),
        "popularity": f64::from(id),
    })
}

fn list(results: Vec<Value>) -> Value {
    json!({ "page": 1, "results": results, "total_pages": 1 })
}

fn with_genres(mut item: Value, genres: Value) -> Value {
    item["genres"] = genres;
    item
}

fn catalog(path: &str) -> Option<Value> {
    let arrival = || movie(ARRIVAL, "Arrival Test", &[878], "2016-11-11");
    let brave = || movie(BRAVE, "Brave Test", &[16, 12], "2012-06-22");
    let coastline = || show(COASTLINE, "Coastline", &[18], "en", "2019-03-01");
    let anime = || show(ANIME_SHOW, "Anime Show", &[16], "ja", "2021-04-01");
    let value = match path {
        "movie/popular" => list(vec![arrival(), brave()]),
        "tv/popular" => list(vec![coastline()]),
        _ if ANIME.first() == Some(&path) => list(vec![anime()]),
        _ if MOVIES.contains(&path) || SHOWS.contains(&path) || ANIME.contains(&path) => {
            list(Vec::new())
        }
        "genre/movie/list" => json!({ "genres": [
            {"id": 878, "name": "Science Fiction"},
            {"id": 16, "name": "Animation"},
            {"id": 12, "name": "Adventure"},
        ]}),
        "genre/tv/list" => json!({ "genres": [
            {"id": 18, "name": "Drama"},
            {"id": 16, "name": "Animation"},
        ]}),
        "movie/101" => {
            let mut details =
                with_genres(arrival(), json!([{"id": 878, "name": "Science Fiction"}]));
            details["runtime"] = json!(ARRIVAL_MINUTES);
            details["tagline"] = json!("Why are they here?");
            details["imdb_id"] = json!("tt0000101");
            details["credits"] = json!({
                "cast": [{"id": PERSON, "name": "Pat Person", "character": "Louise", "profile_path": "/pat.jpg"}],
                "crew": [],
            });
            details["recommendations"] = json!({ "results": [brave()] });
            details["similar"] = json!({ "results": [] });
            details["videos"] =
                json!({ "results": [{"site": "YouTube", "type": "Trailer", "key": "trailer-1"}] });
            details
        }
        "movie/102" => {
            let mut details = with_genres(
                brave(),
                json!([{"id": 16, "name": "Animation"}, {"id": 12, "name": "Adventure"}]),
            );
            details["release_dates"] = json!({ "results": [{
                "iso_3166_1": "US",
                "release_dates": [
                    {"type": 3, "release_date": "2012-06-22T00:00:00.000Z"},
                    {"type": 4, "release_date": BRAVE_HOME_RELEASE},
                ],
            }]});
            details
        }
        "tv/201" => {
            let mut details = with_genres(coastline(), json!([{"id": 18, "name": "Drama"}]));
            details["status"] = json!("Ended");
            details["last_air_date"] = json!("2020-01-08");
            details["seasons"] = json!([
                {"season_number": 1, "episode_count": 2, "name": "Season 1", "air_date": "2020-01-01"},
            ]);
            details
        }
        "tv/201/season/1" => json!({
            "season_number": 1,
            "name": "Season 1",
            "episodes": [
                {"episode_number": 1, "name": "Pilot", "air_date": "2020-01-01", "runtime": 50},
                {"episode_number": 2, "name": "Second", "air_date": "2020-01-08", "runtime": 50},
            ],
        }),
        "tv/301" => {
            let mut details = with_genres(anime(), json!([{"id": 16, "name": "Animation"}]));
            details["seasons"] =
                json!([{"season_number": 1, "episode_count": 1, "name": "Season 1"}]);
            details
        }
        "search/multi" => list(vec![
            arrival(),
            anime(),
            json!({"media_type": "person", "id": PERSON, "name": "Pat Person", "profile_path": "/pat.jpg"}),
        ]),
        "person/9" => json!({
            "id": PERSON,
            "name": "Pat Person",
            "biography": "An actor.",
            "combined_credits": { "cast": [arrival()] },
        }),
        _ => return None,
    };
    Some(value)
}

pub const SKIP_SOURCE_MILLISECONDS: i64 = 6_000;
pub const SKIP_INTRO: (i64, i64) = (1_500, 2_500);
pub const SKIP_CREDITS: (i64, i64) = (4_500, 6_500);

fn skipme(path: &str, body: &Value) -> Value {
    let lookups = body.as_array().cloned().unwrap_or_default();
    let answers = lookups.iter().map(|lookup| match path {
        "movies" if lookup["tmdb_id"] == json!(ARRIVAL) => json!({
            "tmdb_id": ARRIVAL,
            "intro": [
                {"start_ms": 0, "end_ms": null, "duration_ms": SKIP_SOURCE_MILLISECONDS},
                {"start_ms": SKIP_INTRO.0, "end_ms": SKIP_INTRO.1,
                 "duration_ms": SKIP_SOURCE_MILLISECONDS, "submissions": 3},
            ],
            "credits": [{"start_ms": SKIP_CREDITS.0, "end_ms": SKIP_CREDITS.1,
                         "duration_ms": SKIP_SOURCE_MILLISECONDS}],
            "recap": [{"start_ms": 0, "end_ms": 500, "duration_ms": 60_000}],
        }),
        "shows" if lookup["tmdb_id"] == json!(COASTLINE) => json!({
            "tmdb_id": COASTLINE,
            "segments": [
                {"season": 1, "episode": 2, "segment": "intro", "start_ms": 0, "end_ms": 900,
                 "duration_ms": SKIP_SOURCE_MILLISECONDS},
                {"season": 1, "episode": 1, "segment": "commercial", "start_ms": 0,
                 "end_ms": 900, "duration_ms": SKIP_SOURCE_MILLISECONDS},
                {"season": 1, "episode": 1, "segment": "intro", "start_ms": SKIP_INTRO.0,
                 "end_ms": SKIP_INTRO.1, "duration_ms": SKIP_SOURCE_MILLISECONDS},
                {"season": 1, "episode": 1, "segment": "intro", "start_ms": 0, "end_ms": 300,
                 "duration_ms": SKIP_SOURCE_MILLISECONDS},
            ],
        }),
        _ => Value::Null,
    });
    Value::Array(answers.collect())
}
