use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crabby_config::Language;
use crabby_config::library::{ANIME, ITEM_CAP, MOVIES, SHOWS};
use crabby_egress::Bytes;
use crabby_store::WatchState;
use serde_json::{Value, json};

use crate::cache::Cache;
use crate::*;

const NOW: i64 = 1_800_000_000;
const POPULAR_PAGES: u32 = 100;
const PAGE_SIZE: u32 = 20;
const FIRST_POPULAR_ID: u32 = 10_000;

type Handler = Box<dyn Fn(&str, &HashMap<String, String>) -> Option<Value> + Send + Sync>;

struct Mock {
    handler: Handler,
    mapping: Vec<u8>,
    requests: Mutex<Vec<String>>,
    broken: Vec<&'static str>,
    pausing: bool,
    unreachable: AtomicBool,
    pages_in_flight: AtomicUsize,
    most_pages_in_flight: AtomicUsize,
}

impl Mock {
    fn new(
        handler: impl Fn(&str, &HashMap<String, String>) -> Option<Value> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            handler: Box::new(handler),
            mapping: Vec::new(),
            requests: Mutex::new(Vec::new()),
            broken: Vec::new(),
            pausing: false,
            unreachable: AtomicBool::new(false),
            pages_in_flight: AtomicUsize::new(0),
            most_pages_in_flight: AtomicUsize::new(0),
        })
    }

    fn with_broken(
        handler: impl Fn(&str, &HashMap<String, String>) -> Option<Value> + Send + Sync + 'static,
        broken: Vec<&'static str>,
    ) -> Arc<Self> {
        Arc::new(Self {
            handler: Box::new(handler),
            mapping: Vec::new(),
            requests: Mutex::new(Vec::new()),
            broken,
            pausing: false,
            unreachable: AtomicBool::new(false),
            pages_in_flight: AtomicUsize::new(0),
            most_pages_in_flight: AtomicUsize::new(0),
        })
    }

    fn pausing(
        handler: impl Fn(&str, &HashMap<String, String>) -> Option<Value> + Send + Sync + 'static,
        broken: Vec<&'static str>,
    ) -> Arc<Self> {
        Arc::new(Self {
            handler: Box::new(handler),
            mapping: Vec::new(),
            requests: Mutex::new(Vec::new()),
            broken,
            pausing: true,
            unreachable: AtomicBool::new(false),
            pages_in_flight: AtomicUsize::new(0),
            most_pages_in_flight: AtomicUsize::new(0),
        })
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("the requests").clone()
    }

    fn count(&self, prefix: &str) -> usize {
        self.requests()
            .iter()
            .filter(|request| request.starts_with(prefix))
            .count()
    }
}

impl Source for Mock {
    async fn tmdb(&self, path: &str, query: &[(&str, &str)]) -> Result<Option<Value>, Error> {
        let query: HashMap<String, String> = query
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let language = query.get("language").cloned().unwrap_or_default();
        self.requests
            .lock()
            .expect("the requests")
            .push(format!("{path} {language}"));
        let paged = query.contains_key("page");
        if paged {
            let current = self.pages_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.most_pages_in_flight
                .fetch_max(current, Ordering::SeqCst);
        }
        if self.pausing {
            tokio::task::yield_now().await;
        }
        if paged {
            self.pages_in_flight.fetch_sub(1, Ordering::SeqCst);
        }
        if self.broken.contains(&path) {
            return Err(Error::Transport("the test source is broken".to_owned()));
        }
        if self.unreachable.load(Ordering::SeqCst) {
            return Err(Error::Unreachable("the test network is down".to_owned()));
        }
        Ok((self.handler)(path, &query))
    }

    async fn mapping(&self) -> Result<Bytes, Error> {
        Ok(Bytes::from(self.mapping.clone()))
    }

    async fn image(&self, size: &str, file: &str) -> Result<Option<Bytes>, Error> {
        self.requests
            .lock()
            .expect("the requests")
            .push(format!("image {size} {file}"));
        Ok(Some(jpeg(&format!("{size}/{file}"))))
    }

    async fn segments(&self, query: &[(&'static str, String)]) -> Result<Option<Value>, Error> {
        let mut listed: Vec<String> = query
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        listed.sort();
        self.requests
            .lock()
            .expect("the requests")
            .push(format!("segments {}", listed.join("&")));
        tokio::task::yield_now().await;
        let query: HashMap<String, String> = query
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect();
        match (self.handler)("segments/media", &query) {
            Some(Value::String(answer)) if answer == LIMITED_ANSWER => Err(Error::Limited(None)),
            Some(Value::String(answer)) if answer == SHORT_LIMIT_ANSWER => {
                Err(Error::Limited(Some(SHORT_LIMIT)))
            }
            Some(Value::String(answer)) if answer == DOWN_ANSWER => {
                Err(Error::Unavailable("the test service is down".to_owned()))
            }
            Some(Value::String(answer)) if answer == UNREACHABLE_ANSWER => Err(Error::Unreachable(
                "the test service cannot be reached".to_owned(),
            )),
            answer => Ok(answer),
        }
    }
}

const LIMITED_ANSWER: &str = "limited";
const SHORT_LIMIT_ANSWER: &str = "short limit";
const SHORT_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);
const DOWN_ANSWER: &str = "down";
const UNREACHABLE_ANSWER: &str = "unreachable";

fn german(query: &HashMap<String, String>) -> bool {
    query.get("language").map(String::as_str) == Some("de-DE")
}

fn page(query: &HashMap<String, String>) -> u32 {
    query
        .get("page")
        .and_then(|page| page.parse().ok())
        .unwrap_or(1)
}

#[test]
fn guids_round_trip() {
    let keys = [
        ItemKey::Movie(603),
        ItemKey::Show(1399),
        ItemKey::Season {
            show: 1399,
            season: 0,
        },
        ItemKey::Episode {
            show: 1399,
            season: 1,
            episode: 1,
        },
        ItemKey::Person(6384),
        ItemKey::Genre {
            kind: Kind::Show,
            id: 16,
        },
        ItemKey::Library(LibraryKind::Anime),
        ItemKey::Movie(u32::MAX),
    ];
    let mut texts = Vec::new();
    for key in keys {
        let text = key.guid().to_string();
        assert_eq!(text.len(), 32);
        assert_eq!(
            ItemKey::from_guid(Guid::parse(&text).expect("a GUID")),
            Some(key)
        );
        texts.push(text);
    }
    texts.sort();
    texts.dedup();
    assert_eq!(texts.len(), keys.len());
    let dashed = format!(
        "{}-{}-{}-{}-{}",
        &texts[0][..8],
        &texts[0][8..12],
        &texts[0][12..16],
        &texts[0][16..20],
        &texts[0][20..]
    );
    assert_eq!(Guid::parse(&dashed), Guid::parse(&texts[0]));
    assert_eq!(
        ItemKey::from_guid(Guid::parse("00000000000000000000000000000000").expect("a GUID")),
        None
    );
    assert!(Guid::parse("xyz").is_none());
    let mut broken = ItemKey::Movie(1).guid().to_string();
    broken.replace_range(20..22, "01");
    assert_eq!(
        ItemKey::from_guid(Guid::parse(&broken).expect("a GUID")),
        None
    );
}

#[test]
fn the_anime_rule_needs_animation() {
    assert_eq!(verdict(&[16, 10_759], "ja", None), Verdict::Anime);
    assert_eq!(verdict(&[18], "ja", None), Verdict::NotAnime);
    assert_eq!(verdict(&[16], "en", None), Verdict::NeedKeywords);
    assert_eq!(verdict(&[16], "en", Some(&[210_024])), Verdict::Anime);
    assert_eq!(verdict(&[16], "en", Some(&[1])), Verdict::NotAnime);
    assert_eq!(verdict(&[28], "en", Some(&[210_024])), Verdict::NotAnime);
}

const MAPPING: &str = r#"[
  {"type": "TV", "anidb_id": 1, "anilist_id": 10, "themoviedb_id": {"tv": 100},
   "tvdb_id": "bad", "imdb_id": ["tt1"], "season": {"tvdb": 1, "tmdb": 1}},
  {"type": "TV", "anidb_id": 2, "themoviedb_id": {"tv": 100},
   "season": {"tmdb": 1}, "episode_offset": {"tmdb": 12}},
  {"type": "OVA", "anidb_id": 6, "themoviedb_id": {"tv": 100}, "season": {"tmdb": 0}},
  {"type": "MOVIE", "anidb_id": 3, "themoviedb_id": {"movie": [200, 201]}},
  {"type": "TV", "anidb_id": 4, "themoviedb_id": {"tv": 300}},
  "garbage",
  {"type": "OVA", "anidb_id": 5},
  {"type": 7, "anidb_id": 8, "themoviedb_id": {"tv": "x"}}
]"#;

#[test]
fn the_mapping_gives_ids_and_episodes() {
    let mapping = Mapping::parse(MAPPING.as_bytes()).expect("a mapping");
    assert_eq!(mapping.len(), 4);
    let show = mapping.show(100).expect("a show");
    assert_eq!(show.anidb, Some(1));
    assert_eq!(show.anilist, Some(10));
    assert_eq!(show.tvdb, None);
    assert_eq!(show.imdb.as_deref(), Some("tt1"));
    let early = mapping.episode(100, 1, 5).expect("an episode");
    assert_eq!(early.ids.anidb, Some(1));
    assert_eq!(early.numbering, Numbering::Relative(5));
    let late = mapping.episode(100, 1, 13).expect("an episode");
    assert_eq!(late.ids.anidb, Some(2));
    assert_eq!(late.numbering, Numbering::Relative(1));
    assert_eq!(
        mapping.episode(100, 0, 1).expect("a special").ids.anidb,
        Some(6)
    );
    assert_eq!(mapping.movie(201).expect("a movie").anidb, Some(3));
    let absolute = mapping.episode(300, 2, 7).expect("an episode");
    assert_eq!(absolute.ids.anidb, Some(4));
    assert_eq!(absolute.numbering, Numbering::Absolute);
    assert!(mapping.episode(100, 2, 1).is_none());
    assert!(mapping.show(999).is_none());
    assert!(Mapping::parse(b"{}").is_err());
    assert!(Mapping::parse(b"[] []").is_err());
}

const UNCLEAR_MAPPING: &str = r#"[
  {"type": "TV", "anidb_id": 20, "themoviedb_id": {"tv": 400}, "season": {"tvdb": 2}},
  {"type": "TV", "anidb_id": 21, "themoviedb_id": {"tv": 400}, "season": {"tmdb": 1}},
  {"type": "MOVIE", "anidb_id": 22, "themoviedb_id": {"tv": 410}},
  {"type": "TV", "anidb_id": 23, "themoviedb_id": {"tv": 420}, "season": {"tmdb": 1}},
  {"type": "TV", "anidb_id": 24, "themoviedb_id": {"tv": 420}, "season": {"tmdb": 1}},
  {"type": "OVA", "anidb_id": 25, "themoviedb_id": {"tv": 430},
   "season": {"tmdb": 0}, "episode_offset": {"tvdb": 4}},
  {"type": "TV", "anidb_id": 26, "themoviedb_id": {"tv": 430}}
]"#;

#[test]
fn unclear_mapping_entries_give_no_episode() {
    let mapping = Mapping::parse(UNCLEAR_MAPPING.as_bytes()).expect("a mapping");
    assert_eq!(
        mapping.episode(400, 1, 3).map(|found| found.ids.anidb),
        Some(Some(21))
    );
    assert!(mapping.episode(400, 2, 3).is_none());
    assert!(mapping.episode(410, 1, 1).is_none());
    assert!(mapping.episode(420, 1, 1).is_none());
    assert!(mapping.episode(430, 0, 1).is_none());
    let absolute = mapping.episode(430, 3, 9).expect("an episode");
    assert_eq!(absolute.ids.anidb, Some(26));
    assert_eq!(absolute.numbering, Numbering::Absolute);
    assert_eq!(mapping.show(430).and_then(|ids| ids.anidb), Some(26));
}

#[tokio::test]
async fn a_mapping_refresh_replaces_the_mapping() {
    let mock = Arc::new(Mock {
        handler: Box::new(|_, _| None),
        mapping: MAPPING.as_bytes().to_vec(),
        requests: Mutex::new(Vec::new()),
        broken: Vec::new(),
        pausing: false,
        unreachable: AtomicBool::new(false),
        pages_in_flight: AtomicUsize::new(0),
        most_pages_in_flight: AtomicUsize::new(0),
    });
    let meta = Meta::new(Arc::clone(&mock));
    assert_eq!(
        meta.refresh_mapping().await,
        Ok(FetchedMapping {
            entries: 4,
            bytes: Bytes::from(MAPPING.as_bytes())
        })
    );
    assert_eq!(
        meta.anime_episode(100, 1, 14)
            .map(|(ids, numbering)| (ids.anidb, numbering)),
        Some((Some(2), Numbering::Relative(2)))
    );
    let empty = Meta::new(Arc::new(Mock {
        handler: Box::new(|_, _| None),
        mapping: b"[]".to_vec(),
        requests: Mutex::new(Vec::new()),
        broken: Vec::new(),
        pausing: false,
        unreachable: AtomicBool::new(false),
        pages_in_flight: AtomicUsize::new(0),
        most_pages_in_flight: AtomicUsize::new(0),
    }));
    assert!(empty.refresh_mapping().await.is_err());
}

#[test]
fn a_saved_mapping_is_used_after_a_restart() {
    let path =
        std::env::temp_dir().join(format!("crabby-meta-{}-mapping.json", std::process::id()));
    save_mapping(&path, MAPPING.as_bytes()).expect("the saved mapping");
    assert!(!path.with_extension("partial").exists());
    let mode = std::fs::metadata(&path)
        .expect("the mapping file")
        .permissions();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
        0o600
    );
    let meta = Meta::new(Mock::new(|_, _| None));
    let saved = meta.load_mapping(&path).expect("the loaded mapping");
    assert_eq!(saved.entries, 4);
    let written = std::fs::metadata(&path)
        .and_then(|file| file.modified())
        .expect("the modification time")
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a time after 1970")
        .as_secs();
    assert_eq!(u64::try_from(saved.modified).ok(), Some(written));
    assert_eq!(
        meta.anime_episode(100, 1, 14)
            .map(|(ids, numbering)| (ids.anidb, numbering)),
        Some((Some(2), Numbering::Relative(2)))
    );
    save_mapping(&path, b"[]").expect("an empty mapping");
    assert_eq!(
        meta.load_mapping(&path).expect("the empty mapping").entries,
        0
    );
    assert!(meta.anime_episode(100, 1, 14).is_some());
    save_mapping(&path, b"not json").expect("a broken mapping");
    assert!(matches!(
        meta.load_mapping(&path),
        Err(SnapshotError::Format(_))
    ));
    let large = std::fs::File::create(&path).expect("a large mapping");
    large
        .set_len(crate::tmdb::MAX_MAPPING_BYTES + 1)
        .expect("the large size");
    assert!(matches!(
        meta.load_mapping(&path),
        Err(SnapshotError::TooLarge(_))
    ));
    std::fs::remove_file(&path).expect("the removed mapping");
    assert!(
        meta.load_mapping(&path)
            .expect_err("no mapping file")
            .missing()
    );
}

fn matrix(path: &str, query: &HashMap<String, String>) -> Option<Value> {
    match path {
        "movie/603" if german(query) => Some(json!({
            "id": 603,
            "title": "Matrix",
            "original_title": "The Matrix",
            "overview": "",
            "tagline": "",
            "release_date": "1999-03-30",
            "poster_path": "/de-poster.jpg",
            "genres": [{"id": 28, "name": "Action"}],
            "original_language": "en",
            "runtime": 136,
            "vote_average": 8.2,
            "keywords": {"keywords": [{"id": 1}]},
            "release_dates": {"results": [
                {"iso_3166_1": "US", "release_dates": [{"certification": "R"}]},
                {"iso_3166_1": "DE", "release_dates": [{"certification": ""}, {"certification": "16"}]}
            ]},
            "images": {"logos": [
                {"iso_639_1": "en", "file_path": "/en.png"},
                {"iso_639_1": "de", "file_path": "/de.png"}
            ]},
            "credits": {
                "cast": [{"id": 6384, "name": "Keanu Reeves", "character": "Neo"}],
                "crew": [
                    {"id": 9339, "name": "Lana Wachowski", "job": "Director"},
                    {"id": 9339, "name": "Lana Wachowski", "job": "Director"},
                    {"id": 1, "name": "Someone", "job": "Gaffer"}
                ]
            },
            "external_ids": {"imdb_id": "tt0133093"},
            "videos": {"results": [
                {"site": "YouTube", "type": "Trailer", "key": "abc"},
                {"site": "Vimeo", "type": "Trailer", "key": "nope"}
            ]},
            "recommendations": {"results": [
                {"id": 604, "title": "Reloaded", "genre_ids": [28], "original_language": "en"},
                {"id": 700, "title": "Animated", "genre_ids": [16], "original_language": "en"},
                {"id": 701, "title": "Tagged", "genre_ids": [16], "original_language": "ko"}
            ]},
            "similar": {"results": [
                {"id": 604, "title": "Reloaded", "genre_ids": [28], "original_language": "en"}
            ]}
        })),
        "movie/603" => Some(json!({
            "id": 603,
            "title": "The Matrix",
            "overview": "A hacker learns the truth.",
            "tagline": "Free your mind.",
            "poster_path": "/en-poster.jpg"
        })),
        "movie/700/keywords" => Some(json!({"id": 700, "keywords": []})),
        "movie/701/keywords" => Some(json!({"id": 701, "keywords": [{"id": 210_024}]})),
        _ => None,
    }
}

#[tokio::test]
async fn german_details_fall_back_to_english() {
    let mock = Mock::new(matrix);
    let meta = Meta::new(Arc::clone(&mock));
    let details = meta
        .details(ItemKey::Movie(603), Language::De, NOW)
        .await
        .expect("the details");
    assert_eq!(details.summary.title, "Matrix");
    assert_eq!(details.summary.overview, "A hacker learns the truth.");
    assert_eq!(details.tagline, "Free your mind.");
    assert_eq!(
        details.summary.images.poster.as_deref(),
        Some("/de-poster.jpg")
    );
    assert_eq!(details.summary.images.logo.as_deref(), Some("/de.png"));
    assert_eq!(details.official_rating.as_deref(), Some("16"));
    assert_eq!(details.summary.year(), Some(1999));
    assert_eq!(details.runtime_minutes, Some(136));
    assert_eq!(details.external.imdb.as_deref(), Some("tt0133093"));
    assert_eq!(details.trailers, vec!["abc".to_owned()]);
    assert!(!details.summary.anime);
    let roles: Vec<Role> = details.credits.iter().map(|credit| credit.role).collect();
    assert_eq!(roles, vec![Role::Actor, Role::Director]);
    let recommended: Vec<u32> = details.recommendations.iter().map(Summary::id).collect();
    assert_eq!(recommended, vec![604, 700, 701]);
    assert_eq!(mock.count("movie/700/keywords"), 0);
    let similar = meta
        .similar(ItemKey::Movie(603), Language::De, false, NOW)
        .await
        .expect("similar titles");
    let ids: Vec<u32> = similar.iter().map(Summary::id).collect();
    assert_eq!(ids, vec![604, 700]);
    let before = mock.requests().len();
    meta.details(ItemKey::Movie(603), Language::De, NOW + 60)
        .await
        .expect("cached details");
    assert_eq!(mock.requests().len(), before);
    assert_eq!(mock.count("movie/700/keywords"), 1);
    assert_eq!(
        meta.details(ItemKey::Movie(1), Language::En, NOW).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        meta.details(ItemKey::Person(1), Language::En, NOW).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn english_details_need_one_request() {
    let mock = Mock::new(matrix);
    let meta = Meta::new(Arc::clone(&mock));
    let details = meta
        .details(ItemKey::Movie(603), Language::En, NOW)
        .await
        .expect("the details");
    assert_eq!(details.summary.title, "The Matrix");
    assert_eq!(mock.count("movie/603 "), 1);
}

fn thrones(path: &str, query: &HashMap<String, String>) -> Option<Value> {
    match path {
        "tv/1399/season/1" if german(query) => Some(json!({
            "season_number": 1,
            "name": "Staffel 1",
            "overview": "",
            "episodes": [
                {"episode_number": 1, "name": "Folge 1", "overview": "", "air_date": "2011-04-17"},
                {"episode_number": 2, "name": "Der Koenigsweg", "overview": "Deutsch."}
            ]
        })),
        "tv/1399/season/1" => Some(json!({
            "season_number": 1,
            "name": "Season 1",
            "overview": "The first season.",
            "episodes": [
                {"episode_number": 1, "name": "Winter Is Coming", "overview": "English."},
                {"episode_number": 2, "name": "The Kingsroad", "overview": "English 2."}
            ]
        })),
        _ => None,
    }
}

#[tokio::test]
async fn placeholder_episode_names_use_english() {
    let meta = Meta::new(Mock::new(thrones));
    let season = meta
        .season(1399, 1, Language::De, NOW)
        .await
        .expect("a season");
    assert_eq!(season.name, "Staffel 1");
    assert_eq!(season.overview, "The first season.");
    assert_eq!(season.episodes[0].name, "Winter Is Coming");
    assert_eq!(season.episodes[0].overview, "English.");
    assert_eq!(season.episodes[1].name, "Der Koenigsweg");
    assert_eq!(season.episodes[1].overview, "Deutsch.");
    let episode = meta
        .episode(1399, 1, 2, Language::De, NOW)
        .await
        .expect("an episode");
    assert_eq!(
        episode.key(),
        ItemKey::Episode {
            show: 1399,
            season: 1,
            episode: 2
        }
    );
    assert_eq!(
        meta.episode(1399, 1, 3, Language::De, NOW).await,
        Err(Error::NotFound)
    );
}

fn listed(id: u32, kind: Kind, genres: &[u32], language: &str, german: bool) -> Value {
    let title = if german {
        format!("Titel {id}")
    } else {
        format!("Title {id}")
    };
    let mut item = json!({
        "id": id,
        "genre_ids": genres,
        "original_language": language,
        "overview": if german { "" } else { "English overview." },
        "popularity": f64::from(id),
    });
    let name = match kind {
        Kind::Movie => "title",
        Kind::Show => "name",
    };
    item[name] = json!(title);
    item
}

fn lists(path: &str, query: &HashMap<String, String>) -> Option<Value> {
    let german = german(query);
    let page = page(query);
    let results: Vec<Value> = match path {
        "movie/popular" => {
            let start = FIRST_POPULAR_ID + (page - 1) * PAGE_SIZE;
            let mut items: Vec<Value> = (start..start + PAGE_SIZE)
                .map(|id| listed(id, Kind::Movie, &[28], "en", german))
                .collect();
            if page == 1 {
                items.push(listed(99, Kind::Movie, &[16], "ja", german));
            }
            return Some(json!({"page": page, "results": items, "total_pages": POPULAR_PAGES}));
        }
        "trending/movie/week" => vec![
            listed(FIRST_POPULAR_ID, Kind::Movie, &[28], "en", german),
            listed(30_000, Kind::Movie, &[16], "en", german),
        ],
        "tv/popular" => vec![listed(500, Kind::Show, &[18], "en", german)],
        "discover/tv?with_keywords=210024&sort_by=popularity.desc" => {
            vec![listed(600, Kind::Show, &[16], "ja", german)]
        }
        "movie/30000/keywords" => return Some(json!({"keywords": [{"id": 210_024}]})),
        _ => return None,
    };
    Some(json!({"page": page, "results": results, "total_pages": 1}))
}

fn complete_lists(path: &str, query: &HashMap<String, String>) -> Option<Value> {
    lists(path, query).or_else(|| Some(json!({"page": 1, "results": [], "total_pages": 1})))
}

#[tokio::test]
async fn libraries_come_from_the_lists() {
    let mock = Mock::new(lists);
    let meta = Meta::new(Arc::clone(&mock));
    let counts = meta.refresh_libraries(NOW).await.expect("the libraries");
    assert_eq!(counts.movies, ITEM_CAP);
    assert_eq!(counts.shows, 1);
    assert_eq!(counts.anime, 3);
    assert_eq!(counts.failed_pages, 3);
    let pages = mock
        .requests()
        .iter()
        .filter(|request| request.starts_with("movie/popular en"))
        .count();
    assert!(pages <= ITEM_CAP / PAGE_SIZE as usize + 1, "{pages}");
    let anime = meta.library(LibraryKind::Anime, Language::En, &Query::default());
    let keys: Vec<ItemKey> = anime.items.iter().map(|item| item.key).collect();
    assert_eq!(
        keys,
        vec![
            ItemKey::Movie(99),
            ItemKey::Movie(30_000),
            ItemKey::Show(600)
        ]
    );
    let movies = meta.library(LibraryKind::Movies, Language::De, &Query::default());
    assert_eq!(movies.items[0].title, "Titel 10000");
    assert_eq!(movies.items[0].overview, "English overview.");
    assert!(movies.items.iter().all(|item| !item.anime));
    assert_eq!(
        meta.indexed(ItemKey::Show(500))
            .expect("an indexed show")
            .get(Language::En)
            .title,
        "Title 500"
    );
}

#[tokio::test]
async fn a_failed_refresh_keeps_the_libraries() {
    let meta = Meta::new(Mock::new(lists));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    let broken = Meta::new(Mock::new(|_, _| None));
    assert!(broken.refresh_libraries(NOW).await.is_err());
    assert_eq!(broken.libraries().movies.items.len(), 0);
    assert_eq!(meta.libraries().movies.items.len(), ITEM_CAP);
}

#[tokio::test]
async fn a_failed_group_keeps_its_previous_library() {
    let failing = Arc::new(AtomicBool::new(false));
    let switch = Arc::clone(&failing);
    let meta = Meta::new(Mock::new(move |path, query| {
        if path == "tv/popular" && switch.load(Ordering::SeqCst) {
            return None;
        }
        complete_lists(path, query)
    }));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    assert_eq!(meta.libraries().shows.items.len(), 1);
    failing.store(true, Ordering::SeqCst);
    let counts = meta
        .refresh_libraries(NOW + 1)
        .await
        .expect("the libraries");
    assert!(counts.failed_pages > 0);
    assert_eq!(counts.shows, 1);
    let libraries = meta.libraries();
    assert_eq!(libraries.shows.refreshed, Some(NOW));
    assert!(libraries.shows.complete);
    assert_eq!(libraries.movies.refreshed, Some(NOW + 1));
    assert!(libraries.movies.complete);
    assert!(meta.indexed(ItemKey::Show(500)).is_some());
}

#[tokio::test]
async fn a_restored_library_does_not_repeat_moved_items() {
    let failing = Arc::new(AtomicBool::new(false));
    let switch = Arc::clone(&failing);
    let anime_path = "discover/tv?with_keywords=210024&sort_by=popularity.desc";
    let meta = Meta::new(Mock::new(move |path, query| {
        let moved = switch.load(Ordering::SeqCst);
        if moved && path == "tv/popular" {
            return None;
        }
        if moved && path == anime_path {
            let german = german(query);
            let items = vec![
                listed(500, Kind::Show, &[16], "ja", german),
                listed(600, Kind::Show, &[16], "ja", german),
            ];
            return Some(json!({"page": 1, "results": items, "total_pages": 1}));
        }
        lists(path, query)
    }));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    assert_eq!(meta.libraries().shows.items.len(), 1);
    failing.store(true, Ordering::SeqCst);
    meta.refresh_libraries(NOW + 1)
        .await
        .expect("the libraries");
    let libraries = meta.libraries();
    let holders: Vec<LibraryKind> = LibraryKind::ALL
        .into_iter()
        .filter(|kind| {
            libraries
                .get(*kind)
                .items
                .iter()
                .any(|item| item.english().key == ItemKey::Show(500))
        })
        .collect();
    assert_eq!(holders, vec![LibraryKind::Anime]);
}

#[tokio::test]
async fn a_list_that_adds_nothing_stops_early() {
    let anime_path = "discover/tv?with_keywords=210024&sort_by=popularity.desc";
    let mock = Mock::pausing(
        move |path, query| {
            if path != anime_path {
                return lists(path, query);
            }
            let page = page(query);
            let items: Vec<Value> = (0..PAGE_SIZE)
                .map(|offset| {
                    listed(
                        40_000 + page * PAGE_SIZE + offset,
                        Kind::Show,
                        &[18],
                        "en",
                        false,
                    )
                })
                .collect();
            Some(json!({"page": page, "results": items, "total_pages": POPULAR_PAGES}))
        },
        Vec::new(),
    );
    let meta = Meta::new(Arc::clone(&mock));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    assert_eq!(
        mock.most_pages_in_flight.load(Ordering::SeqCst),
        LIST_REQUESTS_IN_FLIGHT
    );
    let pages = mock.count(&format!("{anime_path} en"));
    let window = usize::try_from(pages_ahead(ANIME.len())).expect("a small window");
    assert!(pages >= MAX_IDLE_PAGES, "{pages}");
    assert!(pages < MAX_IDLE_PAGES + window, "{pages}");
}

#[tokio::test]
async fn no_page_after_the_last_page_of_a_list_is_requested() {
    let anime_path = "discover/tv?with_keywords=210024&sort_by=popularity.desc";
    let mock = Mock::new(complete_lists);
    let meta = Meta::new(Arc::clone(&mock));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    assert_eq!(mock.count(&format!("{anime_path} en")), 1);
    let broken = Mock::with_broken(complete_lists, vec![anime_path]);
    let meta = Meta::new(Arc::clone(&broken));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    assert_eq!(broken.count(&format!("{anime_path} en")), PAGE_ATTEMPTS);
}

#[tokio::test]
async fn list_pages_are_fetched_together_within_the_bound() {
    let mock = Mock::pausing(complete_lists, Vec::new());
    let meta = Meta::new(Arc::clone(&mock));
    let counts = meta.refresh_libraries(NOW).await.expect("the libraries");
    let most = mock.most_pages_in_flight.load(Ordering::SeqCst);
    let widest = [MOVIES.len(), SHOWS.len(), ANIME.len()]
        .into_iter()
        .max()
        .expect("the groups");
    assert!(most > Language::ALL.len(), "{most}");
    assert!(
        most <= LIST_REQUESTS_IN_FLIGHT.max(widest * Language::ALL.len()),
        "{most}"
    );
    let sequential = Meta::new(Mock::new(complete_lists));
    assert_eq!(
        sequential
            .refresh_libraries(NOW)
            .await
            .expect("the libraries"),
        counts
    );
    for kind in LibraryKind::ALL {
        assert_eq!(
            meta.library(kind, Language::De, &Query::default()),
            sequential.library(kind, Language::De, &Query::default())
        );
    }
}

#[tokio::test]
async fn keyword_errors_hide_titles_for_a_short_time() {
    let mock = Mock::with_broken(
        |path, _| match path {
            "search/multi" => Some(json!({"results": [
                {"media_type": "movie", "id": 1, "title": "Unknown", "genre_ids": [16], "original_language": "en"},
                {"media_type": "movie", "id": 2, "title": "Cartoon", "genre_ids": [16], "original_language": "en"}
            ]})),
            _ => None,
        },
        vec!["movie/1/keywords"],
    );
    let meta = Meta::new(Arc::clone(&mock));
    let titles = |hits: Vec<SearchHit>| -> Vec<u32> {
        hits.iter()
            .filter_map(|hit| match hit {
                SearchHit::Title(summary) => Some(summary.id()),
                SearchHit::Person { .. } => None,
            })
            .collect()
    };
    let first = meta
        .search("x", Language::En, false, NOW)
        .await
        .expect("hits");
    assert_eq!(titles(first), vec![2]);
    let again = meta
        .search("x", Language::En, false, NOW + 60)
        .await
        .expect("hits");
    assert_eq!(titles(again), vec![2]);
    assert_eq!(mock.count("movie/1/keywords"), 1);
    assert_eq!(mock.count("movie/2/keywords"), 1);
    meta.search("x", Language::En, false, NOW + ERROR_LIFETIME_SECONDS)
        .await
        .expect("hits");
    assert_eq!(mock.count("movie/1/keywords"), 2);
    let visible = meta
        .search("x", Language::En, true, NOW)
        .await
        .expect("hits");
    let flags: Vec<(u32, bool)> = visible
        .iter()
        .filter_map(|hit| match hit {
            SearchHit::Title(summary) => Some((summary.id(), summary.anime)),
            SearchHit::Person { .. } => None,
        })
        .collect();
    assert_eq!(flags, vec![(1, true), (2, false)]);
    assert_eq!(titles(visible), vec![1, 2]);
}

#[tokio::test]
async fn german_titles_in_another_script_use_english() {
    let meta = Meta::new(Mock::new(|path, query| {
        (path == "movie/129").then(|| {
            let title = if german(query) {
                "Sen to Chihiro"
            } else {
                "Spirited Away"
            };
            json!({
                "id": 129,
                "title": title,
                "original_title": "Sen to Chihiro",
                "original_language": "ja",
                "genres": [{"id": 16, "name": "Animation"}]
            })
        })
    }));
    let details = meta
        .details(ItemKey::Movie(129), Language::De, NOW)
        .await
        .expect("the details");
    assert_eq!(details.summary.title, "Spirited Away");
}

#[tokio::test]
async fn a_user_library_adds_favourites_and_played_items() {
    let meta = Meta::new(Mock::new(|path, query| match path {
        "movie/popular" => lists(path, query),
        "movie/603" => matrix(path, query),
        _ => None,
    }));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    let query = Query {
        search: Some("matrix".into()),
        ..Query::default()
    };
    let page = meta
        .user_library(
            LibraryKind::Movies,
            Language::En,
            &[
                ItemKey::Movie(603),
                ItemKey::Show(1),
                ItemKey::Movie(10_001),
            ],
            &query,
            NOW,
        )
        .await;
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].key, ItemKey::Movie(603));
}

#[tokio::test]
async fn libraries_are_joined_and_filtered_by_keys_and_kind() {
    let meta = Meta::new(Mock::new(lists));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    let kinds = [LibraryKind::Movies, LibraryKind::Shows];
    let all = meta
        .user_libraries(&kinds, Language::En, &[], &Query::default(), NOW)
        .await;
    assert!(all.items.iter().any(|item| item.key == ItemKey::Show(500)));
    assert!(
        all.items
            .iter()
            .any(|item| item.key == ItemKey::Movie(FIRST_POPULAR_ID))
    );
    let shows = meta
        .user_libraries(
            &kinds,
            Language::En,
            &[],
            &Query {
                kind: Some(Kind::Show),
                ..Query::default()
            },
            NOW,
        )
        .await;
    assert_eq!(shows.total, 1);
    let only = Query {
        only: Some([ItemKey::Show(500), ItemKey::Movie(FIRST_POPULAR_ID)].into()),
        except: [ItemKey::Show(500)].into(),
        ..Query::default()
    };
    let page = meta
        .user_libraries(&kinds, Language::En, &[], &only, NOW)
        .await;
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].key, ItemKey::Movie(FIRST_POPULAR_ID));
}

fn item(id: u32, title: &str, date: &str, genres: &[u32], rating: f32) -> Summary {
    Summary {
        key: ItemKey::Movie(id),
        title: title.to_owned(),
        sort_name: sort_name(title),
        original_title: title.to_owned(),
        overview: String::new(),
        date: Some(date.to_owned()),
        images: Images::default(),
        genres: genres.to_vec(),
        rating: Some(rating),
        votes: 1,
        popularity: f32::from(u16::try_from(id).unwrap_or(0)),
        original_language: "en".into(),
        anime: false,
    }
}

#[test]
fn name_filters_use_the_sort_name() {
    let items = [
        item(1, "The Zebra", "2001-01-01", &[18], 5.0),
        item(2, "Apple", "1999-01-01", &[28], 9.0),
        item(3, "9 Lives", "2010-01-01", &[18], 7.0),
        item(4, "banana", "2001-06-01", &[35], 6.0),
        item(5, "Tomato", "2002-06-01", &[35], 6.0),
        item(6, "\u{c4}rger im \u{dc}berfluss", "2003-06-01", &[35], 6.0),
        item(
            7,
            "\u{423}\u{43b}\u{438}\u{446}\u{430}",
            "2004-06-01",
            &[35],
            6.0,
        ),
    ];
    let ids = |query: Query| -> Vec<u32> {
        library::run(
            items.iter().collect(),
            &Query {
                sort: Sort::Name,
                ..query
            },
        )
        .items
        .iter()
        .map(Summary::id)
        .collect()
    };
    let prefix = |text: &str| Query {
        name_prefix: Some(text.into()),
        ..Query::default()
    };
    assert_eq!(ids(prefix("z")), vec![1]);
    assert_eq!(ids(prefix("t")), vec![5]);
    assert_eq!(ids(prefix("b")), vec![4]);
    assert_eq!(ids(prefix("a")), vec![2, 6]);
    assert_eq!(
        ids(Query {
            name_before: Some("a".into()),
            ..Query::default()
        }),
        vec![7, 3]
    );
    assert_eq!(ids(Query::default()), vec![7, 3, 2, 6, 4, 5, 1]);
    assert_eq!(name_key(" \u{c9}t\u{e9} \u{17d}"), "ete z");
    assert_eq!(
        ids(Query {
            name_from: Some("t".into()),
            ..Query::default()
        }),
        vec![5, 1]
    );
}

#[test]
fn queries_filter_sort_and_page() {
    let items = [
        item(1, "The Zebra", "2001-01-01", &[18], 5.0),
        item(2, "Apple", "1999-01-01", &[28], 9.0),
        item(3, "Der Mango", "2010-01-01", &[18, 28], 7.0),
        item(4, "banana", "2001-06-01", &[35], 6.0),
    ];
    let ids = |page: &Page| -> Vec<u32> { page.items.iter().map(Summary::id).collect() };
    let names = library::run(
        items.iter().collect(),
        &Query {
            sort: Sort::Name,
            ..Query::default()
        },
    );
    assert_eq!(ids(&names), vec![2, 4, 3, 1]);
    let rated = library::run(
        items.iter().collect(),
        &Query {
            sort: Sort::Rating,
            descending: true,
            start: 1,
            limit: Some(2),
            ..Query::default()
        },
    );
    assert_eq!(rated.total, 4);
    assert_eq!(ids(&rated), vec![3, 4]);
    let filtered = library::run(
        items.iter().collect(),
        &Query {
            genres: vec![28],
            years: vec![2010],
            ..Query::default()
        },
    );
    assert_eq!(ids(&filtered), vec![3]);
    let searched = library::run(
        items.iter().collect(),
        &Query {
            search: Some(" ZEB ".into()),
            ..Query::default()
        },
    );
    assert_eq!(ids(&searched), vec![1]);
    let first = library::run(
        items.iter().collect(),
        &Query {
            sort: Sort::Random(7),
            ..Query::default()
        },
    );
    let second = library::run(
        items.iter().collect(),
        &Query {
            sort: Sort::Random(7),
            ..Query::default()
        },
    );
    assert_eq!(ids(&first), ids(&second));
    let mut undated = item(5, "Undated", "", &[18], 5.0);
    undated.date = None;
    let with_undated: Vec<&Summary> = items.iter().chain([&undated]).collect();
    let dated = library::run(
        with_undated,
        &Query {
            dated_until: Some("2001-01-01".into()),
            sort: Sort::Date,
            ..Query::default()
        },
    );
    assert_eq!(ids(&dated), vec![2, 1]);
    assert_eq!(sort_name("The Zebra"), "zebra");
}

#[tokio::test]
async fn search_hides_anime_when_it_is_not_enabled() {
    let meta = Meta::new(Mock::new(|path, query| {
        (path == "search/multi" && query.get("query").map(String::as_str) == Some("x")).then(|| {
            json!({"results": [
                {"media_type": "movie", "id": 1, "title": "A", "genre_ids": [16], "original_language": "ja"},
                {"media_type": "tv", "id": 2, "name": "B", "genre_ids": [18], "original_language": "en"},
                {"media_type": "person", "id": 3, "name": "P", "profile_path": "/p.jpg"},
                {"media_type": "collection", "id": 4, "name": "C"}
            ]})
        })
    }));
    let hidden = meta
        .search("x", Language::En, false, NOW)
        .await
        .expect("hits");
    assert_eq!(hidden.len(), 2);
    assert!(matches!(&hidden[1], SearchHit::Person { id: 3, .. }));
    let shown = meta
        .search("x", Language::En, true, NOW)
        .await
        .expect("hits");
    assert_eq!(shown.len(), 3);
    assert!(
        meta.search("  ", Language::En, true, NOW)
            .await
            .expect("hits")
            .is_empty()
    );
}

fn show(path: &str, _: &HashMap<String, String>) -> Option<Value> {
    match path {
        "tv/10" => Some(json!({
            "id": 10,
            "name": "Show",
            "genres": [{"id": 18, "name": "Drama"}],
            "original_language": "en",
            "seasons": [
                {"season_number": 0, "episode_count": 1},
                {"season_number": 1, "episode_count": 3},
                {"season_number": 2, "episode_count": 2}
            ]
        })),
        "tv/10/season/1" => Some(json!({
            "season_number": 1,
            "episodes": [
                {"episode_number": 1, "name": "One", "air_date": "2020-01-01"},
                {"episode_number": 2, "name": "Two", "air_date": "2020-01-08"},
                {"episode_number": 3, "name": "Three", "air_date": "2020-01-15"}
            ]
        })),
        "tv/10/season/2" => Some(json!({
            "season_number": 2,
            "episodes": [
                {"episode_number": 1, "name": "Four", "air_date": "2020-02-01"},
                {"episode_number": 2, "name": "Five", "air_date": "2999-01-01"}
            ]
        })),
        _ => None,
    }
}

fn played(season: u16, episode: u16, last_played: i64) -> (ItemKey, WatchState) {
    (
        ItemKey::Episode {
            show: 10,
            season,
            episode,
        },
        WatchState {
            position_ticks: 0,
            played: true,
            play_count: 1,
            last_played: Some(last_played),
            runtime_ticks: None,
        },
    )
}

fn started(season: u16, episode: u16) -> (ItemKey, WatchState) {
    let (key, state) = played(season, episode, 300);
    (
        key,
        WatchState {
            position_ticks: 1,
            played: false,
            play_count: 0,
            ..state
        },
    )
}

#[tokio::test]
async fn next_up_leaves_a_started_episode_to_continue_watching() {
    let meta = Meta::new(Mock::new(show));
    let next = meta
        .next_up(
            &[played(1, 1, 100), started(1, 2)],
            Language::En,
            true,
            10,
            NOW,
        )
        .await;
    assert!(next.is_empty());
    let later = meta
        .next_up(
            &[played(1, 1, 100), started(1, 3)],
            Language::En,
            true,
            10,
            NOW,
        )
        .await;
    assert_eq!(later.len(), 1);
    assert_eq!((later[0].season, later[0].number), (1, 2));
}

#[tokio::test]
async fn next_up_gives_the_next_aired_episode() {
    let meta = Meta::new(Mock::new(show));
    let next = meta
        .next_up(&[played(1, 3, 100)], Language::En, true, 10, NOW)
        .await;
    assert_eq!(next.len(), 1);
    assert_eq!((next[0].season, next[0].number), (2, 1));
    let skipped = meta
        .next_up(
            &[played(1, 1, 100), played(1, 2, 50)],
            Language::En,
            true,
            10,
            NOW,
        )
        .await;
    assert_eq!((skipped[0].season, skipped[0].number), (1, 3));
    let rewatched = meta
        .next_up(
            &[played(1, 3, 50), played(1, 1, 100)],
            Language::En,
            true,
            10,
            NOW,
        )
        .await;
    assert_eq!((rewatched[0].season, rewatched[0].number), (2, 1));
    let future = meta
        .next_up(
            &[played(1, 3, 100), played(2, 1, 200)],
            Language::En,
            true,
            10,
            NOW,
        )
        .await;
    assert!(future.is_empty());
    let rows = meta
        .because_you_watched(
            &[ItemKey::Episode {
                show: 10,
                season: 1,
                episode: 1,
            }],
            Language::En,
            true,
            3,
            NOW,
        )
        .await;
    assert!(rows.is_empty());
}

#[test]
fn the_cache_is_bounded_and_expires() {
    let cache: Cache<u32, u32> = Cache::new(2, 10);
    cache.insert(1, 1, 0);
    cache.insert(2, 2, 0);
    cache.insert(1, 11, 1);
    cache.insert(3, 3, 2);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.get(&1, 5), Some(11));
    assert_eq!(cache.get(&2, 5), None);
    assert_eq!(cache.get(&3, 5), Some(3));
    for round in 0..100 {
        cache.insert(1, round, 3);
    }
    assert_eq!(cache.get(&3, 5), Some(3));
    assert_eq!(cache.get(&3, 12), None);
    assert_eq!(cache.len(), 1);

    let recent: Cache<u32, u32> = Cache::new(2, 100);
    recent.insert(1, 1, 0);
    recent.insert(2, 2, 0);
    assert_eq!(recent.get(&1, 1), Some(1));
    recent.insert(3, 3, 2);
    assert_eq!(recent.get(&2, 3), None);
    assert_eq!(recent.get(&1, 3), Some(1));
    assert_eq!(recent.get(&3, 3), Some(3));
}

#[test]
fn the_metadata_caches_hold_the_configured_number_of_entries() {
    let meta = Meta::new(Mock::new(|_, _| None));
    let value = json!({"id": 1, "title": "Title 1"});
    let details =
        Arc::new(tmdb::details(&value, Kind::Movie, None, Language::En).expect("the details"));
    let season = Arc::new(
        tmdb::season(&json!({"season_number": 1, "episodes": []}), 1, None).expect("the season"),
    );
    let person =
        Arc::new(tmdb::person(&json!({"id": 9, "name": "Pat"}), None).expect("the person"));
    let entries = u32::try_from(crabby_config::cache::METADATA_ENTRIES).expect("a small capacity");
    for id in 0..=entries {
        meta.details.insert(
            (ItemKey::Movie(id), Language::En),
            Arc::clone(&details),
            NOW,
        );
        meta.anime_flags.insert(ItemKey::Movie(id), false, NOW);
        meta.releases
            .insert(ItemKey::Movie(id), Release::default(), NOW);
        meta.seasons
            .insert((id, 1, Language::En), Arc::clone(&season), NOW);
        meta.people
            .insert((id, Language::En), Arc::clone(&person), NOW);
    }
    assert_eq!(meta.seasons.len(), crabby_config::cache::METADATA_ENTRIES);
    assert_eq!(meta.releases.len(), crabby_config::cache::METADATA_ENTRIES);
    assert_eq!(meta.people.len(), crabby_config::cache::METADATA_ENTRIES);
    assert_eq!(meta.details.len(), crabby_config::cache::METADATA_ENTRIES);
    assert_eq!(
        meta.anime_flags.len(),
        crabby_config::cache::METADATA_ENTRIES
    );
    assert!(
        meta.details
            .get(&(ItemKey::Movie(entries), Language::En), NOW)
            .is_some()
    );
    assert!(
        meta.details
            .get(&(ItemKey::Movie(0), Language::En), NOW)
            .is_none()
    );
}

fn single(path: &str, _: &HashMap<String, String>) -> Option<Value> {
    match path {
        "movie/603" => Some(json!({"id": 603, "title": "The Matrix"})),
        "tv/1/season/1" => Some(json!({"season_number": 1, "episodes": []})),
        "person/9" => Some(json!({"id": 9, "name": "Pat Person"})),
        _ => None,
    }
}

const WAITERS: usize = 4;
const MATRIX: ItemKey = ItemKey::Movie(603);

#[tokio::test]
async fn concurrent_lookups_share_one_request() {
    let mock = Mock::pausing(single, Vec::new());
    let meta = Meta::new(Arc::clone(&mock));
    let details = join::all(
        (0..WAITERS)
            .map(|_| meta.details(MATRIX, Language::En, NOW))
            .collect(),
    )
    .await;
    let first = details[0].as_ref().expect("the details");
    assert!(
        details
            .iter()
            .all(|other| Arc::ptr_eq(first, other.as_ref().expect("the details")))
    );
    let seasons = join::all(
        (0..WAITERS)
            .map(|_| meta.season(1, 1, Language::En, NOW))
            .collect(),
    )
    .await;
    assert!(seasons.iter().all(Result::is_ok));
    let people = join::all(
        (0..WAITERS)
            .map(|_| meta.person(9, Language::En, NOW))
            .collect(),
    )
    .await;
    assert!(people.iter().all(Result::is_ok));
    for path in ["movie/603 ", "tv/1/season/1 ", "person/9 "] {
        assert_eq!(mock.count(path), 1, "{path}");
    }
    assert_eq!(meta.details_flights.running(), 0);
    assert_eq!(meta.season_flights.running(), 0);
    assert_eq!(meta.person_flights.running(), 0);
}

#[tokio::test]
async fn a_failed_lookup_answers_every_waiter_once() {
    let mock = Mock::pausing(single, vec!["movie/603", "person/9"]);
    let meta = Meta::new(Arc::clone(&mock));
    let details = join::all(
        (0..WAITERS)
            .map(|_| meta.details(MATRIX, Language::En, NOW))
            .collect(),
    )
    .await;
    assert!(
        details
            .iter()
            .all(|result| matches!(result, Err(Error::Transport(_))))
    );
    let people = join::all(
        (0..WAITERS)
            .map(|_| meta.person(9, Language::En, NOW))
            .collect(),
    )
    .await;
    assert!(people.iter().all(Result::is_err));
    assert_eq!(mock.count("movie/603 "), 1);
    assert_eq!(mock.count("person/9 "), 1);
    assert_eq!(
        meta.details(MATRIX, Language::En, NOW).await,
        Err(Error::RecentlyFailed)
    );
    assert_eq!(meta.person_flights.running(), 0);
}

#[tokio::test]
async fn an_unreachable_network_is_not_remembered_for_an_item() {
    let mock = Mock::new(single);
    mock.unreachable.store(true, Ordering::SeqCst);
    let meta = Meta::new(Arc::clone(&mock));
    assert!(matches!(
        meta.details(MATRIX, Language::En, NOW).await,
        Err(Error::Unreachable(_))
    ));
    assert!(matches!(
        meta.refresh_libraries(NOW).await,
        Err(Error::Unreachable(_))
    ));
    mock.unreachable.store(false, Ordering::SeqCst);
    assert!(meta.details(MATRIX, Language::En, NOW + 1).await.is_ok());
}

#[tokio::test]
async fn a_cancelled_lookup_leaves_no_flight_behind() {
    let mock = Mock::pausing(single, Vec::new());
    let meta = Meta::new(Arc::clone(&mock));
    {
        let first = meta.details(MATRIX, Language::En, NOW);
        tokio::pin!(first);
        let pending = std::future::poll_fn(|context| {
            std::task::Poll::Ready(first.as_mut().poll(context).is_pending())
        })
        .await;
        assert!(pending);
        assert_eq!(meta.details_flights.running(), 1);
    }
    assert_eq!(meta.details_flights.running(), 0);
    assert!(meta.details(MATRIX, Language::En, NOW).await.is_ok());
    assert_eq!(mock.count("movie/603 "), 2);
}

#[tokio::test]
async fn a_waiter_takes_over_a_cancelled_lookup() {
    let mock = Mock::pausing(single, Vec::new());
    let meta = Meta::new(Arc::clone(&mock));
    let mut first = Box::pin(meta.details(MATRIX, Language::En, NOW));
    let mut second = Box::pin(meta.details(MATRIX, Language::En, NOW));
    let both_pending = std::future::poll_fn(|context| {
        let first_pending = first.as_mut().poll(context).is_pending();
        let second_pending = second.as_mut().poll(context).is_pending();
        std::task::Poll::Ready(first_pending && second_pending)
    })
    .await;
    assert!(both_pending);
    drop(first);
    let third = Box::pin(meta.details(MATRIX, Language::En, NOW));
    let after = join::all(vec![second, third]).await;
    assert!(after.iter().all(Result::is_ok));
    assert_eq!(mock.count("movie/603 "), 2);
    assert_eq!(meta.details_flights.running(), 0);
}

fn cached(path: &str, query: &HashMap<String, String>) -> Option<Value> {
    match path {
        "genre/movie/list" => Some(json!({"genres": [{"id": 28, "name": "Action"}]})),
        "movie/603" => Some(json!({
            "id": 603,
            "title": "The Matrix",
            "popularity": 1e39,
            "release_date": "1999-03-31",
            "release_dates": {"results": [{"iso_3166_1": "US", "release_dates": [
                {"type": 4, "release_date": "1999-09-21T00:00:00.000Z"},
            ]}]},
        })),
        _ => single(path, query),
    }
}

fn snapshot_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("crabby-meta-{}-{name}.json", std::process::id()))
}

async fn filled_meta() -> Meta<Arc<Mock>> {
    let meta = Meta::new(Mock::new(cached));
    meta.details(MATRIX, Language::En, NOW)
        .await
        .expect("the details");
    meta.season(1, 1, Language::De, NOW)
        .await
        .expect("the season");
    meta.person(9, Language::En, NOW).await.expect("the person");
    meta.genres(Kind::Movie, Language::En, NOW)
        .await
        .expect("the genres");
    meta
}

#[tokio::test]
async fn a_restored_cache_folds_the_sort_names_again() {
    let path = snapshot_path("sort-names");
    filled_meta()
        .await
        .save(&path, NOW)
        .expect("the saved cache");
    let written = std::fs::read_to_string(&path).expect("the cache file");
    let fresh = format!("\"sort_name\":\"{}\"", sort_name("The Matrix"));
    assert!(written.contains(&fresh), "{written}");
    std::fs::write(&path, written.replace(&fresh, "\"sort_name\":\"stale\""))
        .expect("a stale cache");
    let restarted = Meta::new(Mock::new(|_, _| None));
    restarted.load(&path, NOW + 1).expect("the loaded cache");
    let details = restarted
        .details(MATRIX, Language::En, NOW + 1)
        .await
        .expect("the cached details");
    assert_eq!(details.summary.sort_name, sort_name("The Matrix"));
    std::fs::remove_file(&path).expect("the removed cache");
}

#[tokio::test]
async fn a_saved_cache_answers_after_a_restart_without_requests() {
    let path = snapshot_path("restart");
    let saved = filled_meta()
        .await
        .save(&path, NOW)
        .expect("the saved cache")
        .entries;
    let mode = std::fs::metadata(&path)
        .expect("the cache file")
        .permissions();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
        0o600
    );
    assert!(!path.with_extension("partial").exists());
    let mock = Mock::new(|_, _| None);
    let restarted = Meta::new(Arc::clone(&mock));
    assert_eq!(
        restarted
            .load(&path, NOW + 1)
            .expect("the loaded cache")
            .entries,
        saved
    );
    let details = restarted
        .details(MATRIX, Language::En, NOW + 1)
        .await
        .expect("the cached details");
    assert_eq!(details.summary.title, "The Matrix");
    assert_eq!(details.release.home.as_deref(), Some("1999-09-21"));
    assert!(restarted.season(1, 1, Language::De, NOW + 1).await.is_ok());
    assert!(restarted.person(9, Language::En, NOW + 1).await.is_ok());
    assert!(
        restarted
            .genres(Kind::Movie, Language::En, NOW + 1)
            .await
            .is_ok()
    );
    assert!(restarted.releases.get(&MATRIX, NOW + 1).is_some());
    assert!(restarted.anime_flags.get(&MATRIX, NOW + 1).is_some());
    assert!(mock.requests().is_empty(), "{:?}", mock.requests());
    let later = Meta::new(Mock::new(|_, _| None));
    let only_the_release = 1;
    assert_eq!(
        later
            .load(&path, NOW + lifetime())
            .expect("the loaded cache")
            .entries,
        only_the_release
    );
    assert!(later.releases.get(&MATRIX, NOW + lifetime()).is_some());
    let expired = Meta::new(Mock::new(|_, _| None));
    assert_eq!(
        expired
            .load(&path, NOW + 2 * lifetime())
            .expect("the loaded cache"),
        Restored::default()
    );
    std::fs::remove_file(&path).expect("the removed cache file");
}

#[tokio::test]
async fn a_missing_or_broken_cache_file_is_reported() {
    let meta = Meta::new(Mock::new(|_, _| None));
    let missing = snapshot_path("missing");
    assert!(
        meta.load(&missing, NOW)
            .expect_err("no cache file")
            .missing()
    );
    let broken = snapshot_path("broken");
    std::fs::write(&broken, "not json").expect("the broken file");
    let error = meta.load(&broken, NOW).expect_err("a broken cache file");
    assert!(matches!(error, SnapshotError::Format(_)) && !error.missing());
    let other = snapshot_path("other");
    filled_meta()
        .await
        .save(&other, NOW)
        .expect("the saved cache");
    let text = std::fs::read_to_string(&other).expect("the cache file");
    std::fs::write(&other, text.replacen("\"format\":2", "\"format\":3", 1)).expect("the file");
    assert!(matches!(
        meta.load(&other, NOW),
        Err(SnapshotError::Version(3))
    ));
    assert!(meta.details.get(&(MATRIX, Language::En), NOW).is_none());
    for path in [broken, other] {
        std::fs::remove_file(path).expect("the removed file");
    }
}

#[tokio::test]
async fn saved_libraries_answer_after_a_restart_without_requests() {
    let path = snapshot_path("libraries");
    let meta = Meta::new(Mock::new(complete_lists));
    let counts = meta.refresh_libraries(NOW).await.expect("the libraries");
    let saved = meta.save(&path, NOW).expect("the saved cache");
    assert_eq!(saved.titles, counts.movies + counts.shows + counts.anime);
    let written = std::fs::read_to_string(&path).expect("the cache file");
    let fresh = format!("\"sort_name\":\"{}\"", sort_name("Title 500"));
    assert!(written.contains(&fresh), "{written}");
    std::fs::write(&path, written.replace(&fresh, "\"sort_name\":\"stale\""))
        .expect("a stale cache");
    let mock = Mock::new(|_, _| None);
    let restarted = Meta::new(Arc::clone(&mock));
    assert_eq!(restarted.libraries_due(NOW + 1), NOW + 1);
    let restored = restarted.load(&path, NOW + 1).expect("the loaded cache");
    assert_eq!(restored.titles, counts.movies + counts.shows + counts.anime);
    assert_eq!(restarted.libraries_due(NOW + 1), NOW + lifetime());
    for (kind, language) in [
        (LibraryKind::Movies, Language::De),
        (LibraryKind::Shows, Language::En),
        (LibraryKind::Anime, Language::De),
    ] {
        assert_eq!(
            restarted.library(kind, language, &Query::default()),
            meta.library(kind, language, &Query::default())
        );
    }
    let show = restarted
        .indexed(ItemKey::Show(500))
        .expect("an indexed show");
    assert_eq!(show.get(Language::En).sort_name, sort_name("Title 500"));
    assert!(mock.requests().is_empty(), "{:?}", mock.requests());
    std::fs::remove_file(&path).expect("the removed cache file");
}

#[tokio::test]
async fn old_saved_libraries_are_shown_until_a_refresh_at_once() {
    let path = snapshot_path("old-libraries");
    let meta = Meta::new(Mock::new(complete_lists));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    meta.save(&path, NOW).expect("the saved cache");
    let later = NOW + 3 * lifetime();
    let restarted = Meta::new(Mock::new(|_, _| None));
    let restored = restarted.load(&path, later).expect("the loaded cache");
    assert!(restored.titles > 0);
    assert!(restarted.libraries_due(later) < later);
    let earlier = NOW - lifetime();
    let moved_back = Meta::new(Mock::new(|_, _| None));
    moved_back.load(&path, earlier).expect("the loaded cache");
    assert_eq!(moved_back.libraries_due(earlier), earlier + lifetime());
    assert_eq!(meta.load(&path, NOW + 1).expect("the cache").titles, 0);
    std::fs::remove_file(&path).expect("the removed cache file");
}

fn edited_libraries(path: &std::path::Path, edit: impl FnOnce(&mut Vec<Value>)) {
    let text = std::fs::read_to_string(path).expect("the cache file");
    let mut snapshot: Value = serde_json::from_str(&text).expect("the cache JSON");
    let libraries = snapshot["libraries"]
        .as_array_mut()
        .expect("the saved libraries");
    edit(libraries);
    std::fs::write(path, snapshot.to_string()).expect("the edited cache");
}

#[tokio::test]
async fn a_saved_set_without_one_library_is_refreshed_at_once() {
    let path = snapshot_path("missing-kind");
    let meta = Meta::new(Mock::new(complete_lists));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    meta.save(&path, NOW).expect("the saved cache");
    edited_libraries(&path, |libraries| {
        libraries.retain(|library| library["kind"] != "Shows");
    });
    let restarted = Meta::new(Mock::new(|_, _| None));
    restarted.load(&path, NOW + 1).expect("the loaded cache");
    assert_eq!(restarted.libraries_due(NOW + 1), NOW + 1);
    assert!(restarted.libraries().shows.items.is_empty());
    assert!(!restarted.libraries().movies.items.is_empty());
    std::fs::remove_file(&path).expect("the removed cache file");
}

#[tokio::test]
async fn saved_items_need_english_first_and_skip_unknown_languages() {
    let path = snapshot_path("item-languages");
    let meta = Meta::new(Mock::new(lists));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    meta.save(&path, NOW).expect("the saved cache");
    edited_libraries(&path, |libraries| {
        let shows = libraries
            .iter_mut()
            .find(|library| library["kind"] == "Shows")
            .expect("the saved shows");
        let items = shows["items"].as_array_mut().expect("the show items");
        let english = items[0].clone();
        let mut unknown = english.clone();
        unknown[1][0] = json!("xx");
        let mut german_first = english.clone();
        german_first.as_array_mut().expect("the entries").reverse();
        items.clear();
        items.push(german_first);
        let mut with_unknown = english;
        with_unknown
            .as_array_mut()
            .expect("the entries")
            .push(unknown[1].clone());
        items.push(with_unknown);
    });
    let restarted = Meta::new(Mock::new(|_, _| None));
    let restored = restarted.load(&path, NOW + 1).expect("the loaded cache");
    let shows = &restarted.libraries().shows;
    assert_eq!(shows.items.len(), 1);
    assert_eq!(
        shows.items[0].entries().len(),
        meta.libraries().shows.items[0].entries().len()
    );
    assert_eq!(
        restored.titles,
        restarted.libraries().movies.items.len() + 1 + restarted.libraries().anime.items.len()
    );
    std::fs::remove_file(&path).expect("the removed cache file");
}

#[tokio::test]
async fn a_refresh_with_missing_pages_is_repeated_after_a_restart() {
    let path = snapshot_path("partial-refresh");
    let meta = Meta::new(Mock::new(|path, query| {
        if path == "tv/popular" && german(query) {
            return None;
        }
        complete_lists(path, query)
    }));
    let counts = meta.refresh_libraries(NOW).await.expect("the libraries");
    assert_eq!(counts.shows, 1);
    assert_eq!(counts.partial_pages, 1);
    assert_eq!(counts.failed_pages, 0);
    assert_eq!(meta.libraries_due(NOW), NOW);
    assert!(meta.libraries().movies.complete);
    assert!(!meta.libraries().shows.complete);
    meta.save(&path, NOW).expect("the saved cache");
    let restarted = Meta::new(Mock::new(|_, _| None));
    restarted.load(&path, NOW + 1).expect("the loaded cache");
    assert!(!restarted.libraries().shows.items.is_empty());
    assert_eq!(restarted.libraries_due(NOW + 1), NOW + 1);
    let failing = Meta::new(Mock::new(|path, query| {
        if path == "tv/popular" {
            return None;
        }
        complete_lists(path, query)
    }));
    let counts = failing.refresh_libraries(NOW).await.expect("the libraries");
    assert!(counts.failed_pages > 0);
    assert!(!failing.libraries().shows.complete);
    assert_eq!(failing.libraries_due(NOW), NOW);
    std::fs::remove_file(&path).expect("the removed cache file");
}

#[tokio::test]
async fn a_cache_file_without_libraries_still_loads() {
    let path = snapshot_path("first-format");
    let saved = filled_meta()
        .await
        .save(&path, NOW)
        .expect("the saved cache")
        .entries;
    let text = std::fs::read_to_string(&path).expect("the cache file");
    let first =
        text.replacen("\"format\":2", "\"format\":1", 1)
            .replacen(",\"libraries\":[]", "", 1);
    assert!(!first.contains("libraries"), "{first}");
    std::fs::write(&path, first).expect("the first format");
    let restarted = Meta::new(Mock::new(|_, _| None));
    assert_eq!(
        restarted.load(&path, NOW + 1).expect("the loaded cache"),
        Restored {
            entries: saved,
            titles: 0
        }
    );
    assert_eq!(restarted.libraries_due(NOW + 1), NOW + 1);
    std::fs::remove_file(&path).expect("the removed cache file");
}

#[test]
fn dates_are_civil_dates() {
    assert_eq!(date(0), "1970-01-01");
    assert_eq!(date(1_800_000_000), "2027-01-15");
    assert_eq!(date(951_782_400), "2000-02-29");
}

fn days_from_now(days: i64) -> String {
    time::days_before(NOW, -days)
}

fn release(kind: u64, days: i64) -> Value {
    json!({"type": kind, "release_date": format!("{}T00:00:00.000Z", days_from_now(days))})
}

fn released_movie(id: u32, days: i64, releases: &[Value]) -> Value {
    json!({
        "id": id,
        "title": format!("Title {id}"),
        "release_date": days_from_now(days),
        "genre_ids": [28],
        "original_language": "en",
        "release_dates": {"results": [
            {"iso_3166_1": "US", "release_dates": releases},
        ]},
    })
}

const THEATRICAL: u64 = 3;
const DIGITAL: u64 = 4;
const PHYSICAL: u64 = 5;

fn releases(path: &str, _: &HashMap<String, String>) -> Option<Value> {
    let movies = [
        released_movie(1, 30, &[release(THEATRICAL, 30)]),
        released_movie(2, -10, &[release(THEATRICAL, -10)]),
        released_movie(3, -20, &[release(THEATRICAL, -20), release(DIGITAL, -5)]),
        released_movie(4, -100, &[]),
        released_movie(5, -30, &[release(DIGITAL, 10), release(PHYSICAL, -1)]),
        released_movie(6, -40, &[release(THEATRICAL, -200), release(DIGITAL, 5)]),
    ];
    let shows = [
        json!({"id": 7, "name": "Show 7", "first_air_date": days_from_now(3), "genre_ids": [18]}),
        json!({"id": 8, "name": "Show 8", "first_air_date": days_from_now(-1), "genre_ids": [18]}),
    ];
    let list = |results: &[Value]| json!({"page": 1, "results": results, "total_pages": 1});
    match path {
        "movie/popular" => Some(list(&movies)),
        "tv/popular" => Some(list(&shows)),
        _ => movies
            .iter()
            .find(|movie| path == format!("movie/{}", movie["id"]))
            .cloned(),
    }
}

#[test]
fn a_movie_is_released_at_its_first_home_release_or_ninety_days_after_cinemas() {
    let details = |days: i64, releases: &[Value]| {
        tmdb::details(
            &released_movie(1, days, releases),
            Kind::Movie,
            None,
            Language::En,
        )
        .expect("the details")
    };
    let digital = details(-20, &[release(THEATRICAL, -20), release(DIGITAL, -5)]);
    assert_eq!(digital.release.home, Some(days_from_now(-5)));
    assert_eq!(digital.release.cinema, Some(days_from_now(-20)));
    assert!(digital.released(NOW));
    assert!(!details(-200, &[release(THEATRICAL, -200), release(DIGITAL, 1)]).released(NOW));
    assert!(details(-30, &[release(DIGITAL, 10), release(PHYSICAL, 0)]).released(NOW));
    assert!(details(-91, &[release(THEATRICAL, -91)]).released(NOW));
    assert!(!details(-89, &[release(THEATRICAL, -89)]).released(NOW));
    assert!(details(-91, &[]).released(NOW));
    assert!(details(-20, &[release(THEATRICAL, -200)]).released(NOW));
    let show = |days: i64| {
        let value = json!({"id": 7, "name": "Show 7", "first_air_date": days_from_now(days)});
        tmdb::details(&value, Kind::Show, None, Language::En).expect("the show details")
    };
    assert!(show(0).released(NOW));
    assert!(!show(1).released(NOW));
    assert!(!details(-200, &[release(THEATRICAL, -20)]).released(NOW));
}

#[tokio::test]
async fn the_latest_titles_are_only_released_titles() {
    let mock = Mock::new(releases);
    let meta = Meta::new(Arc::clone(&mock));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    let latest = |limit: usize| {
        let meta = &meta;
        async move {
            let query = Query {
                limit: Some(limit),
                ..Query::default()
            };
            meta.latest(
                &[LibraryKind::Movies, LibraryKind::Shows],
                Language::En,
                &query,
                NOW,
            )
            .await
            .into_iter()
            .map(|summary| summary.key)
            .collect::<Vec<_>>()
        }
    };
    assert_eq!(latest(2).await, [ItemKey::Show(8), ItemKey::Movie(3)]);
    for unchecked in ["movie/1 ", "movie/6 ", "movie/4 "] {
        assert_eq!(mock.count(unchecked), 0, "{unchecked}");
    }
    assert_eq!(
        latest(10).await,
        [
            ItemKey::Show(8),
            ItemKey::Movie(3),
            ItemKey::Movie(5),
            ItemKey::Movie(4)
        ]
    );
    assert_eq!(mock.count("movie/1 "), 0);
    assert!(latest(0).await.is_empty());
}

fn movie_lookups(mock: &Mock) -> usize {
    mock.requests()
        .iter()
        .filter(|request| request.starts_with("movie/") && !request.starts_with("movie/popular"))
        .count()
}

#[tokio::test]
async fn warmed_release_dates_serve_the_latest_titles_in_every_language() {
    let mock = Mock::new(releases);
    let meta = Meta::new(Arc::clone(&mock));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    let before = movie_lookups(&mock);
    assert_eq!(
        meta.warm_releases(NOW).await,
        WarmedReleases {
            known: 5,
            checked: 5,
            unreachable: 0
        }
    );
    assert_eq!(movie_lookups(&mock) - before, 5);
    assert_eq!(mock.count("movie/1 "), 0);
    let query = Query {
        limit: Some(10),
        ..Query::default()
    };
    let latest: Vec<ItemKey> = meta
        .latest(&[LibraryKind::Movies], Language::De, &query, NOW)
        .await
        .into_iter()
        .map(|summary| summary.key)
        .collect();
    assert_eq!(
        latest,
        [ItemKey::Movie(3), ItemKey::Movie(5), ItemKey::Movie(4)]
    );
    assert_eq!(meta.warm_releases(NOW + 1).await.known, 5);
    assert_eq!(movie_lookups(&mock) - before, 5);
    let late_refresh = NOW + lifetime() + 30;
    let latest: Vec<ItemKey> = meta
        .latest(&[LibraryKind::Movies], Language::De, &query, late_refresh)
        .await
        .into_iter()
        .map(|summary| summary.key)
        .collect();
    assert_eq!(
        latest,
        [ItemKey::Movie(3), ItemKey::Movie(5), ItemKey::Movie(4)]
    );
    assert_eq!(movie_lookups(&mock) - before, 5);
    let next_refresh = NOW + lifetime() + 60;
    assert_eq!(meta.warm_releases(next_refresh).await.known, 5);
    assert_eq!(movie_lookups(&mock) - before, 10);
    let after_first_expiry = NOW + 2 * lifetime() + 30;
    let latest: Vec<ItemKey> = meta
        .latest(
            &[LibraryKind::Movies],
            Language::De,
            &query,
            after_first_expiry,
        )
        .await
        .into_iter()
        .map(|summary| summary.key)
        .collect();
    assert_eq!(
        latest,
        [ItemKey::Movie(3), ItemKey::Movie(5), ItemKey::Movie(4)]
    );
    assert_eq!(movie_lookups(&mock) - before, 10);
}

#[tokio::test]
async fn a_warm_up_without_network_counts_the_unreachable_lookups() {
    let mock = Mock::new(releases);
    let meta = Meta::new(Arc::clone(&mock));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    mock.unreachable.store(true, Ordering::SeqCst);
    assert_eq!(
        meta.warm_releases(NOW).await,
        WarmedReleases {
            known: 0,
            checked: 0,
            unreachable: 5
        }
    );
    mock.unreachable.store(false, Ordering::SeqCst);
    assert_eq!(meta.warm_releases(NOW + 1).await.checked, 5);
}

#[tokio::test]
async fn recent_release_dates_are_not_looked_up_again() {
    let mock = Mock::new(releases);
    let meta = Meta::new(Arc::clone(&mock));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    let before = movie_lookups(&mock);
    assert_eq!(meta.warm_releases(NOW).await.known, 5);
    let rewarmed = NOW + lifetime() - 10;
    assert_eq!(meta.warm_releases(rewarmed).await.known, 5);
    assert_eq!(movie_lookups(&mock) - before, 5);
    let restarted = rewarmed + lifetime() / RECENT_RELEASE_SHARE - 10;
    assert!(
        meta.details
            .get(&(ItemKey::Movie(3), Language::En), restarted)
            .is_none()
    );
    assert_eq!(
        meta.warm_releases(restarted).await,
        WarmedReleases {
            known: 5,
            checked: 0,
            unreachable: 0
        }
    );
    assert_eq!(movie_lookups(&mock) - before, 5);
    let older = rewarmed + lifetime() / RECENT_RELEASE_SHARE;
    assert_eq!(meta.warm_releases(older).await.known, 5);
    assert_eq!(movie_lookups(&mock) - before, 10);
}

#[tokio::test]
async fn a_movie_without_details_is_released_ninety_days_after_its_list_date() {
    let meta = Meta::new(Mock::with_broken(releases, vec!["movie/3", "movie/4"]));
    meta.refresh_libraries(NOW).await.expect("the libraries");
    let query = Query {
        limit: Some(10),
        ..Query::default()
    };
    let latest: Vec<ItemKey> = meta
        .latest(&[LibraryKind::Movies], Language::En, &query, NOW)
        .await
        .into_iter()
        .map(|summary| summary.key)
        .collect();
    assert_eq!(latest, [ItemKey::Movie(5), ItemKey::Movie(4)]);
}

#[test]
fn image_sizes_follow_the_requested_width() {
    assert_eq!(ImageKind::Poster.size(None, true), "w500");
    assert_eq!(ImageKind::Poster.size(Some(300), true), "w342");
    assert_eq!(ImageKind::Poster.size(Some(342), true), "w342");
    assert_eq!(ImageKind::Poster.size(Some(2000), true), "original");
    assert_eq!(ImageKind::Backdrop.size(Some(1920), false), "w1280");
    assert_eq!(ImageKind::Still.size(Some(1), true), "w92");
    assert_eq!(ImageKind::Profile.size(Some(0), true), "w185");
    assert_eq!(ImageKind::Profile.size(Some(300), true), "h632");
}

#[test]
fn image_files_are_checked() {
    assert_eq!(content_type("abcXYZ09.jpg"), Some("image/jpeg"));
    assert_eq!(content_type("logo.svg"), Some("image/svg+xml"));
    for bad in ["../x.jpg", "a/b.jpg", "x.gif", ".jpg", "x.jpg?y", "", "x"] {
        assert_eq!(content_type(bad), None, "{bad}");
    }
}

#[tokio::test]
async fn small_images_are_cached() {
    let mock = Mock::new(|_, _| None);
    let meta = Meta::new(Arc::clone(&mock));
    let first = meta
        .image(ImageKind::Poster, "abc.jpg", Some(200), false, NOW)
        .await
        .expect("an image");
    assert_eq!(first, Some(jpeg("w342/abc.jpg")));
    meta.image(ImageKind::Poster, "abc.jpg", Some(250), false, NOW)
        .await
        .expect("an image");
    assert_eq!(mock.count("image"), 1);
    assert_eq!(
        meta.image(ImageKind::Poster, "../abc.jpg", None, false, NOW)
            .await
            .expect("no image"),
        None
    );
    assert_eq!(mock.count("image"), 1);
}

fn jpeg(text: &str) -> Bytes {
    let mut bytes = vec![0xFF, 0xD8, 0xFF];
    bytes.extend_from_slice(text.as_bytes());
    Bytes::from(bytes)
}

fn image_folder(name: &str) -> std::path::PathBuf {
    let folder =
        std::env::temp_dir().join(format!("crabby-meta-{}-images-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    folder
}

fn mode(path: &std::path::Path) -> u32 {
    std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(path).expect("the file").permissions(),
    ) & 0o777
}

#[test]
fn stored_images_survive_a_reopen_and_the_oldest_leave_first() {
    let root = image_folder("store");
    let budget = 10;
    let store = ImageStore::open(root.clone(), budget).expect("the store");
    assert_eq!(mode(&root), 0o700);
    store
        .write("w92", "a.jpg", b"aaaa")
        .expect("the first image");
    store
        .write("w92", "b.jpg", b"bbbb")
        .expect("the second image");
    store.write("w92", "a.jpg", b"zzzz").expect("a known image");
    assert_eq!(store.read("w92", "a.jpg"), Some(Bytes::from("aaaa")));
    assert_eq!(mode(&root.join("w92")), 0o700);
    assert_eq!(mode(&root.join("w92").join("a.jpg")), 0o600);
    store
        .write("w92", "c.jpg", b"cccc")
        .expect("the third image");
    assert_eq!(store.read("w92", "a.jpg"), None);
    assert!(!root.join("w92").join("a.jpg").exists());
    assert_eq!(
        store.usage(),
        StoredUsage {
            files: 2,
            bytes: 8,
            skipped: 0
        }
    );
    store
        .write("w92", "big.jpg", &[0; 11])
        .expect("a skipped image");
    assert_eq!(store.read("w92", "big.jpg"), None);
    std::fs::write(root.join("w92").join("d.7.partial"), b"dd").expect("a partial file");
    drop(store);
    for (name, age) in [("b.jpg", 20), ("c.jpg", 10)] {
        std::fs::File::options()
            .write(true)
            .open(root.join("w92").join(name))
            .expect("a stored file")
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age))
            .expect("a file time");
    }
    let reopened = ImageStore::open(root.clone(), budget).expect("the reopened store");
    assert_eq!(reopened.usage().files, 2);
    assert_eq!(reopened.read("w92", "b.jpg"), Some(Bytes::from("bbbb")));
    assert!(!root.join("w92").join("d.7.partial").exists());
    let smaller = ImageStore::open(root.clone(), 4).expect("a smaller store");
    assert_eq!(smaller.usage().files, 1);
    assert_eq!(smaller.read("w92", "c.jpg"), Some(Bytes::from("cccc")));
    std::fs::remove_dir_all(&root).expect("the removed store");
}

#[tokio::test]
async fn stored_images_answer_after_a_restart_without_requests() {
    let root = image_folder("restart");
    let mock = Mock::new(|_, _| None);
    let meta = Meta::new(Arc::clone(&mock));
    assert!(meta.store_images(ImageStore::open(root.clone(), 1024).expect("the store")));
    meta.image(ImageKind::Backdrop, "wide.jpg", None, false, NOW)
        .await
        .expect("an image");
    meta.settle_image_writes().await;
    assert_eq!(mock.count("image"), 1);
    let restarted_mock = Mock::new(|_, _| None);
    let restarted = Meta::new(Arc::clone(&restarted_mock));
    restarted.store_images(ImageStore::open(root.clone(), 1024).expect("the store"));
    assert_eq!(
        restarted
            .image(ImageKind::Backdrop, "wide.jpg", None, false, NOW)
            .await
            .expect("an image"),
        Some(jpeg("w1280/wide.jpg"))
    );
    assert_eq!(restarted_mock.count("image"), 0);
    std::fs::remove_dir_all(&root).expect("the removed store");
}

#[tokio::test]
async fn a_stored_image_that_is_not_an_image_is_fetched_again() {
    let root = image_folder("broken");
    let stored = root.join("w1280").join("wide.jpg");
    std::fs::create_dir_all(stored.parent().expect("the folder")).expect("the folder");
    std::fs::write(&stored, b"<html>").expect("a broken file");
    let mock = Mock::new(|_, _| None);
    let meta = Meta::new(Arc::clone(&mock));
    meta.store_images(ImageStore::open(root.clone(), 1024).expect("the store"));
    assert_eq!(
        meta.image(ImageKind::Backdrop, "wide.jpg", None, false, NOW)
            .await
            .expect("an image"),
        Some(jpeg("w1280/wide.jpg"))
    );
    meta.settle_image_writes().await;
    assert_eq!(mock.count("image"), 1);
    assert_eq!(
        std::fs::read(&stored).expect("the replaced file"),
        jpeg("w1280/wide.jpg")
    );
    std::fs::remove_dir_all(&root).expect("the removed store");
}

#[tokio::test]
async fn a_full_write_queue_still_answers_and_stores_the_image_later() {
    let root = image_folder("queue");
    let stored = root.join("w1280").join("wide.jpg");
    let mock = Mock::new(|_, _| None);
    let meta = Meta::new(Arc::clone(&mock));
    meta.store_images(ImageStore::open(root.clone(), 1024).expect("the store"));
    let queue = Arc::clone(&meta.pending_image_writes)
        .try_acquire_many_owned(PENDING_IMAGE_KIBIBYTES)
        .expect("the whole queue");
    assert_eq!(
        meta.image(ImageKind::Backdrop, "wide.jpg", None, false, NOW)
            .await
            .expect("an image"),
        Some(jpeg("w1280/wide.jpg"))
    );
    drop(queue);
    meta.settle_image_writes().await;
    assert!(!stored.exists());
    meta.image(
        ImageKind::Backdrop,
        "wide.jpg",
        None,
        false,
        NOW + 1_000_000,
    )
    .await
    .expect("an image");
    meta.settle_image_writes().await;
    assert_eq!(
        std::fs::read(&stored).expect("the stored file"),
        jpeg("w1280/wide.jpg")
    );
    std::fs::remove_dir_all(&root).expect("the removed store");
}

#[test]
fn a_missing_or_empty_stored_image_is_forgotten() {
    let root = image_folder("missing");
    let folder = root.join("w92");
    std::fs::create_dir_all(&folder).expect("the folder");
    std::fs::write(folder.join("empty.jpg"), b"").expect("an empty file");
    std::fs::write(folder.join("gone.jpg"), b"gone").expect("a file");
    let store = ImageStore::open(root.clone(), 1024).expect("the store");
    assert!(!folder.join("empty.jpg").exists());
    assert_eq!(store.usage().files, 1);
    std::fs::remove_file(folder.join("gone.jpg")).expect("a removed file");
    assert_eq!(store.read("w92", "gone.jpg"), None);
    assert_eq!(store.usage().files, 0);
    store.write("w92", "gone.jpg", b"back").expect("a new file");
    assert_eq!(store.read("w92", "gone.jpg"), Some(Bytes::from("back")));
    std::fs::remove_dir_all(&root).expect("the removed store");
}

const LOCAL_MILLISECONDS: u64 = 60_000;
const QUEUE_WAIT: std::time::Duration = std::time::Duration::from_millis(20);
const LIMIT_PAUSE_SECONDS: i64 = 60 * 60;
const OUTAGE_PAUSE_SECONDS: i64 = 5 * 60;

fn local() -> std::time::Duration {
    std::time::Duration::from_millis(LOCAL_MILLISECONDS)
}

fn segment_answers(path: &str, query: &HashMap<String, String>) -> Option<Value> {
    if path != "segments/media" {
        return None;
    }
    let asked = |name: &str| query.get(name).map(String::as_str);
    match (asked("tmdb_id"), asked("season"), asked("episode")) {
        (Some("5"), None, None) => Some(json!({
            "type": "movie",
            "group_duration_ms": 60_500,
            "intro": [{"start_ms": null, "end_ms": 2000}, {"start_ms": 3000, "end_ms": 4000}],
            "recap": [{"start_ms": null, "end_ms": 0}],
            "credits": [{"start_ms": 55_000, "end_ms": null}],
            "preview": [{"start_ms": 0, "end_ms": 3000}],
        })),
        (Some("6"), None, None) => Some(json!({
            "group_duration_ms": 70_000,
            "intro": [{"start_ms": 1000, "end_ms": 2000}],
        })),
        (Some("8"), None, None) => Some(json!({
            "intro": [{"start_ms": 1000, "end_ms": 2000}],
        })),
        (Some("9"), None, None) => Some(json!("not an answer")),
        (Some("10"), None, None) => Some(json!({
            "group_duration_ms": 65_000,
            "intro": [{"start_ms": 5000, "end_ms": 1000}, {"start_ms": 1000, "end_ms": 90_000}],
            "recap": [{"start_ms": 1000, "end_ms": null}],
            "credits": [{"start_ms": null, "end_ms": 59_000}],
        })),
        (Some("11"), None, None) => Some(json!({
            "group_duration_ms": 65_001,
            "intro": [{"start_ms": 1000, "end_ms": 2000}],
        })),
        (Some("7"), Some("1"), Some("1")) => Some(json!({
            "type": "tv",
            "group_duration_ms": LOCAL_MILLISECONDS,
            "intro": null,
            "recap": [{"start_ms": 1000, "end_ms": 9000}],
            "credits": [{"start_ms": 50_000, "end_ms": 70_000}],
        })),
        _ => None,
    }
}

fn mark(kind: Skip, start: u64, end: u64) -> Timestamp {
    Timestamp {
        kind,
        start: std::time::Duration::from_millis(start),
        end: std::time::Duration::from_millis(end),
    }
}

#[tokio::test]
async fn movie_marks_follow_the_theintrodb_rules_for_empty_and_open_ends() {
    let source = Mock::new(segment_answers);
    let meta = Meta::new(Arc::clone(&source));
    let marks = meta
        .skips(ItemKey::Movie(5), local(), NOW)
        .await
        .expect("the marks");
    assert_eq!(
        marks,
        vec![
            mark(Skip::Intro, 0, 2000),
            mark(Skip::Intro, 3000, 4000),
            mark(Skip::Credits, 55_000, LOCAL_MILLISECONDS),
        ]
    );
    assert_eq!(
        source.requests(),
        ["segments details=true&duration_ms=60000&merge_unknown=false&tmdb_id=5"]
    );
}

#[tokio::test]
async fn invalid_entries_are_skipped_and_the_length_check_includes_its_limit() {
    let source = Mock::new(segment_answers);
    let meta = Meta::new(Arc::clone(&source));
    let marks = meta
        .skips(ItemKey::Movie(10), local(), NOW)
        .await
        .expect("the marks");
    assert_eq!(marks, vec![mark(Skip::Intro, 1000, LOCAL_MILLISECONDS)]);
    let beyond = meta
        .skips(ItemKey::Movie(11), local(), NOW)
        .await
        .expect("an answer");
    assert!(beyond.is_empty(), "{beyond:?}");
}

#[tokio::test]
async fn an_episode_is_asked_by_the_show_and_its_numbers() {
    let source = Mock::new(segment_answers);
    let meta = Meta::new(Arc::clone(&source));
    let episode = |number: u16| ItemKey::Episode {
        show: 7,
        season: 1,
        episode: number,
    };
    let marks = meta
        .skips(episode(1), local(), NOW)
        .await
        .expect("the marks");
    assert_eq!(
        marks,
        vec![
            mark(Skip::Recap, 1000, 9000),
            mark(Skip::Credits, 50_000, LOCAL_MILLISECONDS),
        ]
    );
    let unknown = meta
        .skips(episode(2), local(), NOW)
        .await
        .expect("no marks");
    assert!(unknown.is_empty());
    let special = ItemKey::Episode {
        show: 7,
        season: 0,
        episode: 3,
    };
    let special = meta.skips(special, local(), NOW).await.expect("no marks");
    assert!(special.is_empty());
    assert_eq!(
        source.requests(),
        [
            "segments details=true&duration_ms=60000&episode=1&merge_unknown=false&season=1&tmdb_id=7",
            "segments details=true&duration_ms=60000&episode=2&merge_unknown=false&season=1&tmdb_id=7",
            "segments details=true&duration_ms=60000&episode=3&merge_unknown=false&season=0&tmdb_id=7",
        ]
    );
}

#[tokio::test]
async fn marks_of_another_or_an_unknown_release_length_are_not_used() {
    let source = Mock::new(segment_answers);
    let meta = Meta::new(Arc::clone(&source));
    for id in [6, 8] {
        let marks = meta
            .skips(ItemKey::Movie(id), local(), NOW)
            .await
            .expect("an answer");
        assert!(marks.is_empty(), "{id}: {marks:?}");
    }
}

#[tokio::test]
async fn a_bad_answer_is_kept_only_for_its_item() {
    let source = Mock::new(segment_answers);
    let meta = Meta::new(Arc::clone(&source));
    let bad = meta.skips(ItemKey::Movie(9), local(), NOW).await;
    assert_eq!(
        bad,
        Err(Error::Malformed("the segment answer is not valid"))
    );
    let again = meta.skips(ItemKey::Movie(9), local(), NOW + 1).await;
    assert_eq!(again, Err(Error::RecentlyFailed));
    assert!(
        meta.skips(ItemKey::Movie(5), local(), NOW + 1)
            .await
            .is_ok()
    );
    assert_eq!(source.count("segments"), 2);
}

#[tokio::test]
async fn a_limit_pauses_the_lookups_of_all_items_quietly() {
    let source = Mock::new(|_, _| Some(json!(LIMITED_ANSWER)));
    let meta = Meta::new(Arc::clone(&source));
    let first = meta.skips(ItemKey::Movie(5), local(), NOW).await;
    assert_eq!(first, Err(Error::Limited(None)));
    let other = meta.skips(ItemKey::Movie(6), local(), NOW + 1).await;
    assert_eq!(other, Err(Error::Paused));
    let late = meta
        .skips(ItemKey::Movie(6), local(), NOW + LIMIT_PAUSE_SECONDS - 1)
        .await;
    assert_eq!(late, Err(Error::Paused));
    assert_eq!(source.count("segments"), 1);
    let after = meta
        .skips(ItemKey::Movie(6), local(), NOW + LIMIT_PAUSE_SECONDS)
        .await;
    assert_eq!(after, Err(Error::Limited(None)));
    assert_eq!(source.count("segments"), 2);
}

#[tokio::test]
async fn a_limit_with_a_reset_pauses_for_exactly_that_time() {
    let source = Mock::new(|_, _| Some(json!(SHORT_LIMIT_ANSWER)));
    let meta = Meta::new(Arc::clone(&source));
    let reset = i64::try_from(SHORT_LIMIT.as_secs()).expect("a short limit");
    let first = meta.skips(ItemKey::Movie(5), local(), NOW).await;
    assert_eq!(first, Err(Error::Limited(Some(SHORT_LIMIT))));
    let paused = meta
        .skips(ItemKey::Movie(6), local(), NOW + reset - 1)
        .await;
    assert_eq!(paused, Err(Error::Paused));
    assert_eq!(source.count("segments"), 1);
    let after = meta.skips(ItemKey::Movie(6), local(), NOW + reset).await;
    assert_eq!(after, Err(Error::Limited(Some(SHORT_LIMIT))));
    assert_eq!(source.count("segments"), 2);
}

#[tokio::test]
async fn an_outage_pauses_the_lookups_for_a_short_time() {
    for answer in [DOWN_ANSWER, UNREACHABLE_ANSWER] {
        let source = Mock::new(move |_, _| Some(json!(answer)));
        let meta = Meta::new(Arc::clone(&source));
        let first = meta.skips(ItemKey::Movie(5), local(), NOW).await;
        assert!(
            matches!(first, Err(Error::Unavailable(_) | Error::Unreachable(_))),
            "{first:?}"
        );
        let paused = meta
            .skips(ItemKey::Movie(5), local(), NOW + OUTAGE_PAUSE_SECONDS - 1)
            .await;
        assert_eq!(paused, Err(Error::Paused));
        let after = meta
            .skips(ItemKey::Movie(5), local(), NOW + OUTAGE_PAUSE_SECONDS)
            .await;
        assert_eq!(after, first);
        assert_eq!(source.count("segments"), 2);
    }
}

#[test]
fn the_answer_of_theintrodb_maps_each_status() {
    use crabby_egress::StatusCode;
    use crabby_egress::header::{HeaderMap, HeaderName, HeaderValue};
    let now = std::time::SystemTime::now();
    let headers = |pairs: &[(&str, &str)]| {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).expect("a header name"),
                HeaderValue::from_str(value).expect("a header value"),
            );
        }
        headers
    };
    let answer = |status: StatusCode, pairs: &[(&str, &str)], body: &[u8]| {
        crate::tmdb::segment_answer(status, &headers(pairs), body, now)
    };
    let wait = |seconds: u64| {
        Err(Error::Limited(Some(std::time::Duration::from_secs(
            seconds,
        ))))
    };
    let both = [
        ("X-UsageLimit-Reset", "30000"),
        ("X-RateLimit-Reset", "6.2"),
    ];
    let usage = br#"{"error":"Usage limit exceeded","code":"usage_limit_exceeded"}"#;
    assert_eq!(answer(StatusCode::NOT_FOUND, &[], b"{}"), Ok(None));
    assert_eq!(answer(StatusCode::BAD_REQUEST, &[], b"{}"), Ok(None));
    assert_eq!(
        answer(StatusCode::TOO_MANY_REQUESTS, &both, usage),
        wait(30_000)
    );
    assert_eq!(answer(StatusCode::TOO_MANY_REQUESTS, &both, b"{}"), wait(7));
    assert_eq!(
        answer(
            StatusCode::TOO_MANY_REQUESTS,
            &[("X-RateLimit-Reset", "-3"), ("Retry-After", "4")],
            b""
        ),
        wait(4)
    );
    assert_eq!(
        answer(
            StatusCode::TOO_MANY_REQUESTS,
            &[("X-RateLimit-Reset", "soon")],
            b""
        ),
        wait(60)
    );
    for status in [500, 503, 520] {
        let status = StatusCode::from_u16(status).expect("a status");
        assert!(
            matches!(answer(status, &[], b""), Err(Error::Unavailable(_))),
            "{status}"
        );
    }
    assert!(matches!(
        answer(StatusCode::FORBIDDEN, &[], b""),
        Err(Error::Transport(_))
    ));
    assert_eq!(
        answer(StatusCode::OK, &[], br#"{"intro":[]}"#),
        Ok(Some(json!({"intro": []})))
    );
    assert_eq!(
        answer(StatusCode::OK, &[], b"<html>"),
        Err(Error::Malformed("the answer is not JSON"))
    );
}

#[test]
fn a_limit_answer_picks_the_reset_of_its_own_kind() {
    use crate::skips::{LimitHeaders, limited};
    const SECOND: std::time::Duration = std::time::Duration::from_secs(1);
    let headers = |usage: u64, rate: u64, retry: Option<u64>| LimitHeaders {
        usage_reset: Some(SECOND * u32::try_from(usage).expect("a small number")),
        rate_reset: Some(SECOND * u32::try_from(rate).expect("a small number")),
        retry_after: retry.map(std::time::Duration::from_secs),
    };
    let none = LimitHeaders {
        usage_reset: None,
        rate_reset: None,
        retry_after: None,
    };
    let usage = br#"{"error":"Usage limit exceeded","code":"usage_limit_exceeded"}"#;
    let rate = br#"{"error":"Too Many Requests"}"#;
    let media = br#"{"error":"x","code":"specific_media_usage_limit_exceeded"}"#;
    let wait = |seconds: u64| Error::Limited(Some(std::time::Duration::from_secs(seconds)));
    assert_eq!(limited(usage, &headers(30_000, 7, None)), wait(30_000));
    assert_eq!(
        limited(usage, &headers(200_000, 7, None)),
        wait(24 * 60 * 60)
    );
    assert_eq!(limited(usage, &none), wait(60 * 60));
    assert_eq!(limited(rate, &headers(30_000, 7, Some(3))), wait(7));
    assert_eq!(limited(rate, &headers(30_000, 900, None)), wait(5 * 60));
    assert_eq!(limited(b"", &none), wait(60));
    let retry_only = LimitHeaders {
        retry_after: Some(std::time::Duration::from_secs(3)),
        ..none
    };
    assert_eq!(limited(b"", &retry_only), wait(3));
    assert!(matches!(
        limited(media, &headers(30_000, 7, None)),
        Error::Transport(_)
    ));
}

#[test]
fn a_zero_or_huge_wait_gives_a_short_or_bounded_pause() {
    const ONE_SECOND: i64 = 1;
    const ONE_DAY: i64 = 24 * 60 * 60;
    let zero = crate::skips::Pause::default();
    zero.start(NOW, std::time::Duration::ZERO);
    assert!(zero.active(NOW));
    assert!(!zero.active(NOW + ONE_SECOND));
    let huge = crate::skips::Pause::default();
    huge.start(NOW, std::time::Duration::MAX);
    assert!(huge.active(NOW + ONE_DAY - 1));
    assert!(!huge.active(NOW + ONE_DAY));
}

#[tokio::test]
async fn a_second_lookup_of_an_item_waits_until_the_first_ends() {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(5);
    let claims = Claims::default();
    let key = ItemKey::Movie(5);
    let running = Running::claim(&claims, key).expect("the first claim");
    assert!(Running::claim(&claims, key).is_none());
    assert!(Running::claim(&claims, ItemKey::Movie(6)).is_some());
    let early = tokio::time::timeout(QUEUE_WAIT, claims.released(key)).await;
    assert!(early.is_err());
    let ((), waited) = tokio::join!(
        async {
            tokio::time::sleep(QUEUE_WAIT).await;
            drop(running);
        },
        tokio::time::timeout(WAIT, claims.released(key))
    );
    assert!(waited.is_ok());
    assert!(Running::claim(&claims, key).is_some());
}

#[test]
fn a_rewritten_title_sorts_by_its_new_name() {
    let mut original = item(1, "Zzz Original", "2001-01-01", &[16], 5.0);
    original.original_language = "ja".into();
    super::readable_title(&mut original, "Apple English", Language::De);
    assert_eq!(original.title, "Apple English");
    assert_eq!(original.sort_name, sort_name("Apple English"));
    let mut empty = item(2, "", "2001-01-01", &[16], 5.0);
    empty.set_title("Banana");
    assert_eq!(empty.sort_name, sort_name("Banana"));
}

#[tokio::test]
async fn an_empty_localized_title_sorts_by_the_english_title() {
    let mock = Mock::new(|path, query| {
        let german = german(query);
        let results = if path == "tv/popular" {
            let mut zebra = listed(700, Kind::Show, &[18], "en", german);
            let mut mango = listed(701, Kind::Show, &[18], "en", german);
            zebra["name"] = json!(if german { "" } else { "Zebra" });
            mango["name"] = json!("Mango");
            vec![zebra, mango]
        } else {
            Vec::new()
        };
        Some(json!({"page": 1, "results": results, "total_pages": 1}))
    });
    let meta = Meta::new(mock);
    meta.refresh_libraries(NOW).await.expect("the libraries");
    let shows = meta.library(
        LibraryKind::Shows,
        Language::De,
        &Query {
            sort: Sort::Name,
            ..Query::default()
        },
    );
    let names: Vec<(&str, &str)> = shows
        .items
        .iter()
        .map(|item| (item.title.as_str(), item.sort_name.as_str()))
        .collect();
    assert_eq!(names, vec![("Mango", "mango"), ("Zebra", "zebra")]);
}

#[test]
fn the_mapping_falls_back_to_the_earliest_season_of_a_show() {
    let mapping = Mapping::parse(
        br#"[
          {"type": "OVA", "anidb_id": 33, "themoviedb_id": {"tv": 400}, "season": {"tmdb": 3}},
          {"type": "OVA", "anidb_id": 22, "themoviedb_id": {"tv": 400}, "season": {"tmdb": 2}}
        ]"#,
    )
    .expect("a mapping");
    assert_eq!(mapping.show(400).and_then(|ids| ids.anidb), Some(22));
}
