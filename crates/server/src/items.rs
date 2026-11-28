use std::collections::{HashMap, HashSet};

use crabby_config::Language;
use crabby_meta::{
    Credit, Details, Episode, Genre, Guid, ItemKey, Kind, LibraryKind, Person, Role, SeasonSummary,
    Summary, sort_name,
};
use crabby_store::{Store, UserId, WatchState};
use serde_json::{Map, Value, json};

use crate::ids;
use crate::web::iso8601;

pub const TICKS_PER_SECOND: i64 = 10_000_000;
const SECONDS_PER_MINUTE: i64 = 60;
const POSTER_RATIO: f64 = 2.0 / 3.0;
const STILL_RATIO: f64 = 16.0 / 9.0;
const PERCENT: f64 = 100.0;
const RATING_STEPS: f64 = 10.0;
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const NO_ID: &str = "00000000000000000000000000000000";
const ENDED_STATES: [&str; 2] = ["Ended", "Canceled"];
const TMDB_SITE: &str = "https://www.themoviedb.org";
const IMDB_SITE: &str = "https://www.imdb.com/title";
const YOUTUBE_WATCH: &str = "https://www.youtube.com/watch?v=";

pub fn id(key: ItemKey) -> String {
    key.guid().to_string()
}

pub fn key(text: &str) -> Option<ItemKey> {
    ItemKey::from_guid(Guid::parse(text)?)
}

pub fn tag(path: &str) -> String {
    let digest = path.bytes().fold(FNV_OFFSET, |state, byte| {
        (state ^ u64::from(byte)).wrapping_mul(FNV_PRIME)
    });
    format!("{digest:016x}")
}

pub fn ticks(minutes: u32) -> i64 {
    i64::from(minutes) * SECONDS_PER_MINUTE * TICKS_PER_SECOND
}

fn rating(value: f32) -> f64 {
    (f64::from(value) * RATING_STEPS).round() / RATING_STEPS
}

fn premiere(date: &str) -> String {
    format!("{date}T00:00:00.0000000Z")
}

pub const fn library_name(kind: LibraryKind, language: Language) -> &'static str {
    match (kind, language) {
        (LibraryKind::Movies, Language::En) => "Movies",
        (LibraryKind::Movies, Language::De) => "Filme",
        (LibraryKind::Shows, Language::En) => "Shows",
        (LibraryKind::Shows, Language::De) => "Serien",
        (LibraryKind::Anime, _) => "Anime",
    }
}

const fn collection_type(kind: LibraryKind) -> &'static str {
    match kind {
        LibraryKind::Movies => "movies",
        LibraryKind::Shows | LibraryKind::Anime => "tvshows",
    }
}

const fn person_kind(role: Role) -> &'static str {
    match role {
        Role::Actor => "Actor",
        Role::Director => "Director",
        Role::Writer => "Writer",
        Role::Producer => "Producer",
        Role::Composer => "Composer",
        Role::Creator => "Creator",
    }
}

#[derive(Default)]
pub struct Marks {
    states: HashMap<ItemKey, WatchState>,
    order: Vec<ItemKey>,
    favourites: Vec<ItemKey>,
    favourite_set: HashSet<ItemKey>,
}

impl Marks {
    pub fn load(store: &Store, user: UserId) -> Self {
        let states = store.watch_states(user).unwrap_or_else(|error| {
            eprintln!("{}: the watch states cannot be read: {error}", crate::NAME);
            Vec::new()
        });
        let favourites: Vec<ItemKey> = store
            .favourites(user)
            .unwrap_or_else(|error| {
                eprintln!("{}: the favourites cannot be read: {error}", crate::NAME);
                Vec::new()
            })
            .iter()
            .filter_map(|text| key(text))
            .collect();
        let mut marks = Self {
            favourite_set: favourites.iter().copied().collect(),
            favourites,
            ..Self::default()
        };
        for (text, state) in states {
            if let Some(item) = key(&text) {
                marks.order.push(item);
                marks.states.insert(item, state);
            }
        }
        marks
    }

    pub fn state(&self, item: ItemKey) -> Option<WatchState> {
        self.states.get(&item).copied()
    }

    pub fn favourite(&self, item: ItemKey) -> bool {
        self.favourite_set.contains(&item)
    }

    pub fn favourites(&self) -> &[ItemKey] {
        &self.favourites
    }

    pub fn watched(&self) -> Vec<(ItemKey, WatchState)> {
        self.order
            .iter()
            .filter_map(|item| Some((*item, self.state(*item)?)))
            .collect()
    }

    pub fn played(&self) -> Vec<ItemKey> {
        self.order
            .iter()
            .copied()
            .filter(|item| self.state(*item).is_some_and(|state| state.played))
            .collect()
    }

    pub fn resumable(&self) -> Vec<ItemKey> {
        self.order
            .iter()
            .copied()
            .filter(|item| {
                self.state(*item)
                    .is_some_and(|state| !state.played && state.position_ticks > 0)
            })
            .collect()
    }
}

pub fn user_data(
    item: ItemKey,
    state: Option<WatchState>,
    favourite: bool,
    runtime: Option<i64>,
) -> Value {
    let state = state.unwrap_or_default();
    let percentage = runtime
        .filter(|runtime| *runtime > 0 && state.position_ticks > 0)
        .map(|runtime| state.position_ticks as f64 * PERCENT / runtime as f64);
    json!({
        "PlayedPercentage": percentage,
        "PlaybackPositionTicks": state.position_ticks,
        "PlayCount": state.play_count,
        "IsFavorite": favourite,
        "LastPlayedDate": state.last_played.map(iso8601),
        "Played": state.played,
        "Key": id(item),
        "ItemId": id(item),
    })
}

#[derive(Default)]
pub struct Names {
    genres: HashMap<(Kind, u32), String>,
}

impl Names {
    pub fn new(lists: &[(Kind, &[Genre])]) -> Self {
        let genres = lists
            .iter()
            .flat_map(|(kind, genres)| {
                genres
                    .iter()
                    .map(|genre| ((*kind, genre.id), genre.name.clone()))
            })
            .collect();
        Self { genres }
    }

    pub fn genre(&self, kind: Kind, id: u32) -> Option<&str> {
        self.genres.get(&(kind, id)).map(String::as_str)
    }

    pub fn find(&self, name: &str) -> Vec<u32> {
        self.genres
            .iter()
            .filter(|(_, known)| known.eq_ignore_ascii_case(name.trim()))
            .map(|((_, id), _)| *id)
            .collect()
    }
}

pub struct Dto<'a> {
    pub marks: &'a Marks,
    pub names: &'a Names,
}

fn insert(map: &mut Map<String, Value>, name: &str, value: Value) {
    map.insert(name.to_owned(), value);
}

fn base(key: ItemKey, name: &str, kind: &str, folder: bool) -> Map<String, Value> {
    let value = json!({
        "Name": name,
        "ServerId": ids::server(),
        "Id": id(key),
        "Type": kind,
        "IsFolder": folder,
        "SortName": sort_name(name),
        "CanDelete": false,
        "CanDownload": false,
        "PlayAccess": "Full",
        "LocationType": "FileSystem",
        "MediaType": if folder { "Unknown" } else { "Video" },
        "ImageTags": {},
        "BackdropImageTags": [],
        "ChannelId": null,
    });
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn images(map: &mut Map<String, Value>, primary: Option<&str>, ratio: f64, backdrop: Option<&str>) {
    let mut tags = Map::new();
    if let Some(primary) = primary {
        tags.insert("Primary".to_owned(), json!(tag(primary)));
        insert(map, "PrimaryImageAspectRatio", json!(ratio));
    }
    insert(map, "ImageTags", Value::Object(tags));
    insert(
        map,
        "BackdropImageTags",
        json!(backdrop.map(tag).into_iter().collect::<Vec<_>>()),
    );
}

impl Dto<'_> {
    fn user_data(&self, key: ItemKey, runtime: Option<i64>) -> Value {
        user_data(
            key,
            self.marks.state(key),
            self.marks.favourite(key),
            runtime,
        )
    }

    fn genres(&self, kind: Kind, ids: &[u32]) -> (Vec<String>, Vec<Value>) {
        let mut names = Vec::new();
        let mut items = Vec::new();
        for genre in ids {
            if let Some(name) = self.names.genre(kind, *genre) {
                names.push(name.to_owned());
                items.push(json!({
                    "Name": name,
                    "Id": id(ItemKey::Genre { kind, id: *genre }),
                }));
            }
        }
        (names, items)
    }

    fn title_map(&self, summary: &Summary, runtime: Option<i64>) -> Map<String, Value> {
        let kind = summary.kind();
        let (type_name, folder) = match kind {
            Kind::Movie => ("Movie", false),
            Kind::Show => ("Series", true),
        };
        let mut map = base(summary.key, &summary.title, type_name, folder);
        let (genres, genre_items) = self.genres(kind, &summary.genres);
        insert(&mut map, "OriginalTitle", json!(summary.original_title));
        insert(&mut map, "Overview", json!(summary.overview));
        insert(
            &mut map,
            "PremiereDate",
            json!(summary.date.as_deref().map(premiere)),
        );
        insert(&mut map, "ProductionYear", json!(summary.year()));
        insert(
            &mut map,
            "CommunityRating",
            json!(summary.rating.map(rating)),
        );
        insert(&mut map, "Genres", json!(genres));
        insert(&mut map, "GenreItems", json!(genre_items));
        insert(
            &mut map,
            "OriginalLanguage",
            json!(summary.original_language),
        );
        insert(
            &mut map,
            "ProviderIds",
            json!({ "Tmdb": summary.id().to_string() }),
        );
        insert(&mut map, "RunTimeTicks", json!(runtime));
        images(
            &mut map,
            summary.images.poster.as_deref(),
            POSTER_RATIO,
            summary.images.backdrop.as_deref(),
        );
        if let Some(logo) = &summary.images.logo
            && let Some(Value::Object(tags)) = map.get_mut("ImageTags")
        {
            tags.insert("Logo".to_owned(), json!(tag(logo)));
        }
        insert(&mut map, "UserData", self.user_data(summary.key, runtime));
        map
    }

    pub fn title(&self, summary: &Summary) -> Value {
        Value::Object(self.title_map(summary, None))
    }

    pub fn details(&self, details: &Details) -> Value {
        let summary = &details.summary;
        let runtime = details.runtime_minutes.map(ticks);
        let mut map = self.title_map(summary, runtime);
        let genres: Vec<&str> = details
            .genres
            .iter()
            .map(|genre| genre.name.as_str())
            .collect();
        let genre_items: Vec<Value> = details
            .genres
            .iter()
            .map(|genre| {
                json!({
                    "Name": genre.name,
                    "Id": id(ItemKey::Genre { kind: summary.kind(), id: genre.id }),
                })
            })
            .collect();
        insert(&mut map, "Genres", json!(genres));
        insert(&mut map, "GenreItems", json!(genre_items));
        insert(
            &mut map,
            "Taglines",
            json!(
                Some(&details.tagline)
                    .filter(|tagline| !tagline.is_empty())
                    .into_iter()
                    .collect::<Vec<_>>()
            ),
        );
        insert(&mut map, "OfficialRating", json!(details.official_rating));
        insert(
            &mut map,
            "Studios",
            json!(
                details
                    .studios
                    .iter()
                    .map(|name| json!({ "Name": name, "Id": NO_ID }))
                    .collect::<Vec<_>>()
            ),
        );
        insert(
            &mut map,
            "People",
            json!(details.credits.iter().map(credit).collect::<Vec<_>>()),
        );
        insert(
            &mut map,
            "RemoteTrailers",
            json!(
                details
                    .trailers
                    .iter()
                    .map(|video| json!({ "Url": format!("{YOUTUBE_WATCH}{video}"), "Name": "Trailer" }))
                    .collect::<Vec<_>>()
            ),
        );
        let path = summary.kind().path();
        let mut providers = Map::new();
        providers.insert("Tmdb".to_owned(), json!(summary.id().to_string()));
        let mut links = vec![json!({
            "Name": "TheMovieDb",
            "Url": format!("{TMDB_SITE}/{path}/{}", summary.id()),
        })];
        if let Some(imdb) = &details.external.imdb {
            providers.insert("Imdb".to_owned(), json!(imdb));
            links.push(json!({ "Name": "IMDb", "Url": format!("{IMDB_SITE}/{imdb}") }));
        }
        if let Some(tvdb) = details.external.tvdb {
            providers.insert("Tvdb".to_owned(), json!(tvdb.to_string()));
        }
        insert(&mut map, "ProviderIds", Value::Object(providers));
        insert(&mut map, "ExternalUrls", json!(links));
        if summary.kind() == Kind::Show {
            let seasons = details
                .seasons
                .iter()
                .filter(|season| season.number > 0)
                .count();
            let ended = ENDED_STATES.contains(&details.status.as_str());
            insert(
                &mut map,
                "Status",
                json!(if ended { "Ended" } else { "Continuing" }),
            );
            insert(
                &mut map,
                "EndDate",
                json!(details.end_date.as_deref().map(premiere)),
            );
            insert(&mut map, "ChildCount", json!(seasons));
        }
        Value::Object(map)
    }

    fn series_fields(map: &mut Map<String, Value>, show: &Summary) {
        insert(map, "SeriesName", json!(show.title));
        insert(map, "SeriesId", json!(id(show.key)));
        if let Some(poster) = &show.images.poster {
            insert(map, "SeriesPrimaryImageTag", json!(tag(poster)));
        }
        if let Some(backdrop) = &show.images.backdrop {
            insert(map, "ParentBackdropItemId", json!(id(show.key)));
            insert(map, "ParentBackdropImageTags", json!([tag(backdrop)]));
        }
        if let Some(logo) = &show.images.logo {
            insert(map, "ParentLogoItemId", json!(id(show.key)));
            insert(map, "ParentLogoImageTag", json!(tag(logo)));
        }
    }

    pub fn season(&self, show: &Summary, season: &SeasonSummary) -> Value {
        let key = ItemKey::Season {
            show: show.id(),
            season: season.number,
        };
        let mut map = base(key, &season.name, "Season", true);
        Self::series_fields(&mut map, show);
        insert(&mut map, "ParentId", json!(id(show.key)));
        insert(&mut map, "IndexNumber", json!(season.number));
        insert(&mut map, "Overview", json!(season.overview));
        insert(
            &mut map,
            "PremiereDate",
            json!(season.date.as_deref().map(premiere)),
        );
        insert(
            &mut map,
            "ProductionYear",
            json!(
                season
                    .date
                    .as_deref()
                    .and_then(|date| date.get(..4)?.parse::<u16>().ok())
            ),
        );
        insert(&mut map, "ChildCount", json!(season.episode_count));
        images(&mut map, season.poster.as_deref(), POSTER_RATIO, None);
        insert(&mut map, "UserData", self.user_data(key, None));
        Value::Object(map)
    }

    pub fn episode(&self, show: &Summary, episode: &Episode) -> Value {
        let key = episode.key();
        let season = ItemKey::Season {
            show: episode.show,
            season: episode.season,
        };
        let runtime = episode.runtime_minutes.map(ticks);
        let mut map = base(key, &episode.name, "Episode", false);
        Self::series_fields(&mut map, show);
        insert(&mut map, "SeasonId", json!(id(season)));
        insert(&mut map, "ParentId", json!(id(season)));
        insert(&mut map, "IndexNumber", json!(episode.number));
        insert(&mut map, "ParentIndexNumber", json!(episode.season));
        insert(&mut map, "Overview", json!(episode.overview));
        insert(
            &mut map,
            "PremiereDate",
            json!(episode.date.as_deref().map(premiere)),
        );
        insert(
            &mut map,
            "ProductionYear",
            json!(
                episode
                    .date
                    .as_deref()
                    .and_then(|date| date.get(..4)?.parse::<u16>().ok())
            ),
        );
        insert(
            &mut map,
            "CommunityRating",
            json!(episode.rating.map(rating)),
        );
        insert(&mut map, "RunTimeTicks", json!(runtime));
        images(&mut map, episode.still.as_deref(), STILL_RATIO, None);
        insert(&mut map, "UserData", self.user_data(key, runtime));
        Value::Object(map)
    }

    pub fn person(&self, person: &Person) -> Value {
        let key = ItemKey::Person(person.id);
        let mut map = base(key, &person.name, "Person", true);
        insert(&mut map, "Overview", json!(person.biography));
        insert(
            &mut map,
            "PremiereDate",
            json!(person.birthday.as_deref().map(premiere)),
        );
        insert(
            &mut map,
            "EndDate",
            json!(person.deathday.as_deref().map(premiere)),
        );
        insert(
            &mut map,
            "ProductionLocations",
            json!(person.birthplace.iter().collect::<Vec<_>>()),
        );
        let mut providers = Map::new();
        providers.insert("Tmdb".to_owned(), json!(person.id.to_string()));
        if let Some(imdb) = &person.imdb {
            providers.insert("Imdb".to_owned(), json!(imdb));
        }
        insert(&mut map, "ProviderIds", Value::Object(providers));
        images(&mut map, person.profile.as_deref(), POSTER_RATIO, None);
        insert(&mut map, "UserData", self.user_data(key, None));
        Value::Object(map)
    }

    pub fn person_hit(&self, person: u32, name: &str, profile: Option<&str>) -> Value {
        let key = ItemKey::Person(person);
        let mut map = base(key, name, "Person", true);
        images(&mut map, profile, POSTER_RATIO, None);
        insert(&mut map, "UserData", self.user_data(key, None));
        Value::Object(map)
    }
}

fn credit(credit: &Credit) -> Value {
    let role = match credit.role {
        Role::Actor => credit.character.as_str(),
        other => person_kind(other),
    };
    json!({
        "Name": credit.name,
        "Id": id(ItemKey::Person(credit.person)),
        "Role": role,
        "Type": person_kind(credit.role),
        "PrimaryImageTag": credit.profile.as_deref().map(tag),
    })
}

pub fn genre(kind: Kind, genre: &Genre) -> Value {
    Value::Object(base(
        ItemKey::Genre { kind, id: genre.id },
        &genre.name,
        "Genre",
        true,
    ))
}

pub fn library(kind: LibraryKind, language: Language, count: usize) -> Value {
    let key = ItemKey::Library(kind);
    let mut map = base(key, library_name(kind, language), "CollectionFolder", true);
    insert(&mut map, "CollectionType", json!(collection_type(kind)));
    insert(&mut map, "ChildCount", json!(count));
    insert(&mut map, "DisplayPreferencesId", json!(id(key)));
    Value::Object(map)
}
