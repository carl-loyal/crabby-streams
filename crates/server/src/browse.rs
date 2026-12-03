use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::str::FromStr;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use crabby_config::Language;
use crabby_meta::{
    Episode, Genre, ItemKey, Kind, LibraryKind, Meta, Page, Query, SearchHit, Sort, Source, Summary,
};
use serde_json::{Value, json};

use crate::app::{App, Backend, Viewer};
use crate::items::{self, Dto, Marks, Names};
use crate::play::Keep;
use crate::web;

const LATEST_LIMIT: usize = 20;
const NEXT_UP_LIMIT: usize = 20;
const SIMILAR_LIMIT: usize = 12;
const SEARCH_LIMIT: usize = 20;
const RECOMMENDATION_ROWS: usize = 5;
const RECOMMENDATION_ITEMS: usize = 8;
const DESCENDING: &str = "descending";
const VIDEO: &str = "video";
const ADDED_SORTS: [&str; 2] = ["datecreated", "datelastcontentadded"];
const MAX_FANOUT: usize = 100;
const MAX_RECOMMENDATION_ROWS: usize = 10;
const MAX_RESUME_KEYS: usize = 200;

struct Params(HashMap<String, Vec<String>>);

impl Params {
    fn new(uri: &Uri) -> Self {
        Self(web::repeated(uri))
    }

    fn values(&self, name: &str) -> impl Iterator<Item = &str> {
        self.0
            .get(name)
            .into_iter()
            .flatten()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    }

    fn text(&self, name: &str) -> Option<&str> {
        self.values(name).last()
    }

    fn list(&self, name: &str) -> Vec<&str> {
        self.values(name)
            .flat_map(|value| value.split([',', '|']))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .collect()
    }

    fn name(&self, name: &str) -> Option<String> {
        self.text(name).map(crabby_meta::name_key)
    }

    fn number<T: FromStr>(&self, name: &str) -> Option<T> {
        self.text(name)?.parse().ok()
    }

    fn flag(&self, name: &str) -> Option<bool> {
        self.text(name)
            .map(|value| value.eq_ignore_ascii_case("true"))
    }

    fn key(&self, name: &str) -> Option<ItemKey> {
        items::key(self.text(name)?)
    }

    fn start(&self) -> usize {
        self.number("startindex").unwrap_or(0)
    }

    fn limit(&self) -> Option<usize> {
        self.number("limit")
    }

    fn window<T>(&self, items: Vec<T>) -> (Vec<T>, usize) {
        let total = items.len();
        let shown = items
            .into_iter()
            .skip(self.start())
            .take(self.limit().unwrap_or(usize::MAX))
            .collect();
        (shown, total)
    }

    fn types(&self) -> Types {
        let lower = |name: &str| -> HashSet<String> {
            self.list(name)
                .into_iter()
                .map(str::to_ascii_lowercase)
                .collect()
        };
        Types {
            included: lower("includeitemtypes"),
            excluded: lower("excludeitemtypes"),
            media: lower("mediatypes"),
        }
    }

    fn sorts_by_added(&self) -> bool {
        self.list("sortby")
            .first()
            .is_some_and(|name| ADDED_SORTS.contains(&name.to_ascii_lowercase().as_str()))
    }

    fn sort(&self, now: i64) -> (Sort, bool) {
        let sort = self
            .list("sortby")
            .into_iter()
            .find_map(|name| match name.to_ascii_lowercase().as_str() {
                "sortname" | "name" => Some(Sort::Name),
                "premieredate" | "productionyear" | "datecreated" | "datelastcontentadded" => {
                    Some(Sort::Date)
                }
                "communityrating" | "criticrating" => Some(Sort::Rating),
                "random" => Some(Sort::Random(RandomState::new().hash_one(now))),
                _ => None,
            })
            .unwrap_or_default();
        let descending = self
            .list("sortorder")
            .first()
            .is_some_and(|order| order.eq_ignore_ascii_case(DESCENDING));
        (sort, descending)
    }
}

struct Types {
    included: HashSet<String>,
    excluded: HashSet<String>,
    media: HashSet<String>,
}

fn media_type(name: &str) -> Option<&'static str> {
    matches!(name, "movie" | "episode" | "video").then_some(VIDEO)
}

impl Types {
    fn any_media(self) -> Self {
        Self {
            media: HashSet::new(),
            ..self
        }
    }

    fn has_media(&self, name: &str) -> bool {
        self.media.is_empty() || media_type(name).is_some_and(|media| self.media.contains(media))
    }

    fn wants(&self, name: &str) -> bool {
        (self.included.is_empty() || self.included.contains(name))
            && !self.excluded.contains(name)
            && self.has_media(name)
    }

    fn named(&self, name: &str) -> bool {
        self.included.contains(name) && !self.excluded.contains(name) && self.has_media(name)
    }

    fn title_kind(&self) -> Option<Option<Kind>> {
        match (self.wants("movie"), self.wants("series")) {
            (true, true) => Some(None),
            (true, false) => Some(Some(Kind::Movie)),
            (false, true) => Some(Some(Kind::Show)),
            (false, false) => None,
        }
    }

    fn wants_title(&self, kind: Kind) -> bool {
        match kind {
            Kind::Movie => self.wants("movie"),
            Kind::Show => self.wants("series"),
        }
    }

    fn wants_search(&self) -> bool {
        self.wants("movie") || self.wants("series") || self.named("person")
    }
}

fn library_kind(library: LibraryKind, kind: Option<Kind>) -> Option<Kind> {
    match (library, kind) {
        (LibraryKind::Anime, Some(Kind::Show)) => None,
        _ => kind,
    }
}

fn in_library(parent: Option<ItemKey>, library: LibraryKind) -> bool {
    match parent {
        None => true,
        Some(ItemKey::Library(wanted)) => wanted == library,
        Some(_) => false,
    }
}

fn visible_libraries(viewer: &Viewer) -> Vec<LibraryKind> {
    LibraryKind::ALL
        .into_iter()
        .filter(|kind| *kind != LibraryKind::Anime || viewer.anime)
        .collect()
}

fn libraries_for(viewer: &Viewer, kind: Option<Kind>) -> Vec<LibraryKind> {
    visible_libraries(viewer)
        .into_iter()
        .filter(|library| {
            !matches!(
                (kind, library),
                (Some(Kind::Movie), LibraryKind::Shows) | (Some(Kind::Show), LibraryKind::Movies)
            )
        })
        .collect()
}

fn hidden(viewer: &Viewer, summary: &Summary) -> bool {
    summary.anime && !viewer.anime
}

fn page(items: Vec<Value>, total: usize, start: usize) -> Response {
    Json(json!({
        "Items": items,
        "TotalRecordCount": total,
        "StartIndex": start,
    }))
    .into_response()
}

fn shown_page(params: &Params, (items, total): (Vec<Value>, usize)) -> Response {
    page(items, total, params.start())
}

async fn names<S: Source>(meta: &Meta<S>, language: Language, now: i64) -> Names {
    let movies = meta.genres(Kind::Movie, language, now).await.ok();
    let shows = meta.genres(Kind::Show, language, now).await.ok();
    Names::new(&[
        (Kind::Movie, movies.as_deref().unwrap_or_default()),
        (Kind::Show, shows.as_deref().unwrap_or_default()),
    ])
}

struct Context<'a, B: Backend> {
    app: &'a App<B>,
    viewer: &'a Viewer,
    marks: Marks,
    names: Names,
    now: i64,
}

impl<'a, B: Backend> Context<'a, B> {
    async fn load(app: &'a App<B>, viewer: &'a Viewer) -> Self {
        let now = web::now();
        Self {
            app,
            viewer,
            marks: Marks::load(app.store(), viewer.user.id),
            names: names(&app.meta, viewer.language, now).await,
            now,
        }
    }

    fn meta(&self) -> &Meta<B::Source> {
        &self.app.meta
    }

    fn language(&self) -> Language {
        self.viewer.language
    }

    fn dto(&self) -> Dto<'_> {
        Dto {
            marks: &self.marks,
            names: &self.names,
        }
    }

    async fn show(&self, show: u32) -> Option<Summary> {
        let summary = self
            .meta()
            .summary(ItemKey::Show(show), self.language(), self.now)
            .await
            .ok()?;
        (!hidden(self.viewer, &summary)).then_some(summary)
    }

    async fn episode_dto(&self, episode: &Episode) -> Option<Value> {
        let show = self.show(episode.show).await?;
        Some(self.dto().episode(&show, episode))
    }

    async fn resolve(&self, key: ItemKey, full: bool) -> Option<Value> {
        let meta = self.meta();
        let language = self.language();
        match key {
            ItemKey::Movie(_) | ItemKey::Show(_) => {
                if full && let Ok(details) = meta.details(key, language, self.now).await {
                    return (!hidden(self.viewer, &details.summary))
                        .then(|| self.dto().details(&details));
                }
                let summary = meta.summary(key, language, self.now).await.ok()?;
                (!hidden(self.viewer, &summary)).then(|| self.dto().title(&summary))
            }
            ItemKey::Season { show, season } => {
                let details = meta
                    .details(ItemKey::Show(show), language, self.now)
                    .await
                    .ok()?;
                if hidden(self.viewer, &details.summary) {
                    return None;
                }
                let found = details
                    .seasons
                    .iter()
                    .find(|candidate| candidate.number == season)?;
                Some(self.dto().season(&details.summary, found))
            }
            ItemKey::Episode {
                show,
                season,
                episode,
            } => {
                let found = meta
                    .episode(show, season, episode, language, self.now)
                    .await
                    .ok()?;
                self.episode_dto(&found).await
            }
            ItemKey::Person(id) => {
                let person = meta.person(id, language, self.now).await.ok()?;
                Some(self.dto().person(&person))
            }
            ItemKey::Genre { kind, id } => {
                let name = self.names.genre(kind, id)?.to_owned();
                Some(items::genre(kind, &Genre { id, name }))
            }
            ItemKey::Library(library) => visible_libraries(self.viewer)
                .contains(&library)
                .then(|| self.library(library)),
        }
    }

    async fn resolve_all(&self, keys: &[ItemKey], full: bool) -> Vec<Value> {
        crabby_meta::join::all(keys.iter().map(|key| self.resolve(*key, full)).collect())
            .await
            .into_iter()
            .flatten()
            .collect()
    }

    async fn library_of(&self, key: ItemKey) -> Option<LibraryKind> {
        let title = match key {
            ItemKey::Movie(_) | ItemKey::Show(_) => key,
            ItemKey::Season { show, .. } | ItemKey::Episode { show, .. } => ItemKey::Show(show),
            _ => return None,
        };
        let summary = self
            .meta()
            .summary(title, self.language(), self.now)
            .await
            .ok()?;
        (!hidden(self.viewer, &summary)).then(|| crabby_meta::library_for(&summary))
    }

    fn library(&self, kind: LibraryKind) -> Value {
        let count = self.meta().libraries().get(kind).items.len();
        items::library(kind, self.language(), count)
    }

    fn query(&self, params: &Params) -> Query {
        let mut genres: Vec<u32> = params
            .list("genreids")
            .into_iter()
            .filter_map(|text| match items::key(text)? {
                ItemKey::Genre { id, .. } => Some(id),
                _ => None,
            })
            .collect();
        for name in params.list("genres") {
            genres.extend(self.names.find(name));
        }
        let (sort, descending) = params.sort(self.now);
        let mut query = Query {
            search: params.text("searchterm").map(str::to_owned),
            genres,
            years: params
                .list("years")
                .into_iter()
                .filter_map(|year| year.parse().ok())
                .collect(),
            sort,
            descending,
            start: params.start(),
            limit: params.limit(),
            dated_until: params.sorts_by_added().then(|| crabby_meta::date(self.now)),
            name_prefix: params.name("namestartswith"),
            name_from: params.name("namestartswithorgreater"),
            name_before: params.name("namelessthan"),
            ..Query::default()
        };
        let mut filters: Vec<String> = params
            .list("filters")
            .into_iter()
            .map(str::to_ascii_lowercase)
            .collect();
        if params.flag("isfavorite") == Some(true) {
            filters.push("isfavorite".to_owned());
        }
        match params.flag("isplayed") {
            Some(true) => filters.push("isplayed".to_owned()),
            Some(false) => filters.push("isunplayed".to_owned()),
            None => {}
        }
        let mut restrict = |keys: Vec<ItemKey>| {
            let keys: HashSet<ItemKey> = keys.into_iter().collect();
            query.only = Some(match query.only.take() {
                Some(only) => only.intersection(&keys).copied().collect(),
                None => keys,
            });
        };
        for filter in &filters {
            match filter.as_str() {
                "isfavorite" => restrict(self.marks.favourites().to_vec()),
                "isplayed" => restrict(self.marks.played()),
                "isresumable" => restrict(self.marks.resumable()),
                _ => {}
            }
        }
        if filters.iter().any(|filter| filter == "isunplayed") {
            query.except = self.marks.played().into_iter().collect();
        }
        query
    }

    fn marked_titles(&self) -> Vec<ItemKey> {
        self.marks
            .favourites()
            .iter()
            .copied()
            .chain(self.marks.played())
            .filter_map(|key| match key {
                ItemKey::Movie(_) | ItemKey::Show(_) => Some(key),
                ItemKey::Season { show, .. } | ItemKey::Episode { show, .. } => {
                    Some(ItemKey::Show(show))
                }
                _ => None,
            })
            .collect()
    }

    async fn titles(
        &self,
        params: &Params,
        libraries: &[LibraryKind],
        kind: Option<Kind>,
        genre: Option<u32>,
    ) -> (Vec<Value>, usize) {
        let mut query = self.query(params);
        query.kind = kind;
        if let Some(genre) = genre {
            query.genres = vec![genre];
        }
        let extra = self.marked_titles();
        let found = self
            .meta()
            .user_libraries(libraries, self.language(), &extra, &query, self.now)
            .await;
        let dto = self.dto();
        (
            found
                .items
                .iter()
                .map(|summary| dto.title(summary))
                .collect(),
            found.total,
        )
    }

    async fn seasons(&self, show: u32) -> Option<Vec<Value>> {
        let details = self
            .meta()
            .details(ItemKey::Show(show), self.language(), self.now)
            .await
            .ok()?;
        if hidden(self.viewer, &details.summary) {
            return None;
        }
        let dto = self.dto();
        Some(
            details
                .seasons
                .iter()
                .filter(|season| season.episode_count > 0)
                .map(|season| dto.season(&details.summary, season))
                .collect(),
        )
    }

    async fn episodes(&self, show: u32, only: Option<u16>) -> Option<Vec<Value>> {
        let details = self
            .meta()
            .details(ItemKey::Show(show), self.language(), self.now)
            .await
            .ok()?;
        if hidden(self.viewer, &details.summary) {
            return None;
        }
        let numbers: Vec<u16> = match only {
            Some(number) => vec![number],
            None => details
                .seasons
                .iter()
                .map(|season| season.number)
                .filter(|number| *number > 0)
                .collect(),
        };
        let dto = self.dto();
        let seasons = crabby_meta::join::all(
            numbers
                .iter()
                .map(|number| self.meta().season(show, *number, self.language(), self.now))
                .collect(),
        )
        .await;
        Some(
            seasons
                .into_iter()
                .flatten()
                .flat_map(|season| {
                    season
                        .episodes
                        .iter()
                        .map(|episode| dto.episode(&details.summary, episode))
                        .collect::<Vec<_>>()
                })
                .collect(),
        )
    }

    async fn filmography(&self, person: u32, types: &Types) -> Vec<Value> {
        let Ok(found) = self.meta().person(person, self.language(), self.now).await else {
            return Vec::new();
        };
        let titles: Vec<Summary> = found
            .known_for
            .iter()
            .filter(|summary| types.wants_title(summary.kind()))
            .cloned()
            .collect();
        let dto = self.dto();
        self.meta()
            .visible(titles, self.viewer.anime, self.now)
            .await
            .iter()
            .map(|summary| dto.title(summary))
            .collect()
    }

    async fn search(&self, term: &str) -> Vec<SearchHit> {
        self.meta()
            .search(term, self.language(), self.viewer.anime, self.now)
            .await
            .unwrap_or_else(|error| {
                eprintln!("{}: the search failed: {error}", crate::NAME);
                Vec::new()
            })
    }

    async fn found(&self, term: &str, types: &Types) -> Vec<Value> {
        let dto = self.dto();
        self.search(term)
            .await
            .into_iter()
            .filter_map(|hit| match hit {
                SearchHit::Title(summary) if types.wants_title(summary.kind()) => {
                    Some(dto.title(&summary))
                }
                SearchHit::Person { id, name, profile } if types.named("person") => {
                    Some(dto.person_hit(id, &name, profile.as_deref()))
                }
                _ => None,
            })
            .collect()
    }

    async fn library_search(
        &self,
        params: &Params,
        term: &str,
        library: LibraryKind,
        kind: Option<Kind>,
    ) -> Page {
        let fits = |summary: &Summary| {
            kind.is_none_or(|kind| kind == summary.kind())
                && crabby_meta::library_for(summary) == library
        };
        let remote: Vec<Summary> = self
            .search(term)
            .await
            .into_iter()
            .filter_map(|hit| match hit {
                SearchHit::Title(summary) if fits(&summary) => Some(*summary),
                _ => None,
            })
            .collect();
        let query = Query {
            search: Some(term.to_owned()),
            kind,
            ..self.query(params)
        };
        let unpaged = Query {
            start: 0,
            limit: None,
            ..query.clone()
        };
        let local = self
            .meta()
            .user_libraries(
                &[library],
                self.language(),
                &self.marked_titles(),
                &unpaged,
                self.now,
            )
            .await
            .items;
        let mut seen = HashSet::new();
        let merged: Vec<&Summary> = remote
            .iter()
            .chain(&local)
            .filter(|summary| seen.insert(summary.key))
            .collect();
        crabby_meta::filter_page(
            merged,
            &Query {
                search: None,
                ..query
            },
        )
    }

    async fn listing(&self, params: &Params) -> (Vec<Value>, usize) {
        let types = params.types();
        let mut seen = HashSet::new();
        let ids: Vec<ItemKey> = params
            .list("ids")
            .into_iter()
            .filter_map(items::key)
            .filter(|key| seen.insert(*key))
            .take(MAX_FANOUT)
            .collect();
        if !ids.is_empty() {
            return params.window(self.resolve_all(&ids, false).await);
        }
        if let Some(parent) = params.text("parentid") {
            return match items::key(parent) {
                Some(ItemKey::Library(library)) => {
                    if !visible_libraries(self.viewer).contains(&library) {
                        return (Vec::new(), 0);
                    }
                    let Some(kind) = types.title_kind() else {
                        return (Vec::new(), 0);
                    };
                    let kind = library_kind(library, kind);
                    if let Some(term) = params.text("searchterm") {
                        let found = self.library_search(params, term, library, kind).await;
                        let dto = self.dto();
                        return (
                            found
                                .items
                                .iter()
                                .map(|summary| dto.title(summary))
                                .collect(),
                            found.total,
                        );
                    }
                    self.titles(params, &[library], kind, None).await
                }
                Some(ItemKey::Show(show)) => {
                    let found = if types.named("episode") {
                        self.episodes(show, None).await
                    } else {
                        self.seasons(show).await
                    };
                    params.window(found.unwrap_or_default())
                }
                Some(ItemKey::Season { show, season }) => {
                    params.window(self.episodes(show, Some(season)).await.unwrap_or_default())
                }
                Some(ItemKey::Person(person)) => {
                    params.window(self.filmography(person, &types).await)
                }
                Some(ItemKey::Genre { kind, id }) => {
                    let libraries = libraries_for(self.viewer, Some(kind));
                    self.titles(params, &libraries, Some(kind), Some(id)).await
                }
                _ => (Vec::new(), 0),
            };
        }
        if let Some(ItemKey::Person(person)) = params
            .list("personids")
            .first()
            .and_then(|text| items::key(text))
        {
            return params.window(self.filmography(person, &types).await);
        }
        if let Some(term) = params.text("searchterm") {
            if !types.wants_search() {
                return (Vec::new(), 0);
            }
            return params.window(self.found(term, &types).await);
        }
        let Some(kind) = types.title_kind() else {
            return self.marked(params, &types).await;
        };
        let libraries = libraries_for(self.viewer, kind);
        self.titles(params, &libraries, kind, None).await
    }

    async fn marked(&self, params: &Params, types: &Types) -> (Vec<Value>, usize) {
        let query = self.query(params);
        let Some(only) = &query.only else {
            return (Vec::new(), 0);
        };
        let wanted = |key: &ItemKey| match key {
            ItemKey::Episode { .. } => types.named("episode"),
            ItemKey::Season { .. } => types.named("season"),
            ItemKey::Person(_) => types.named("person"),
            _ => false,
        };
        let mut keys: Vec<ItemKey> = self.marks.favourites().to_vec();
        keys.extend(self.marks.played());
        keys.extend(self.marks.resumable());
        let mut seen = HashSet::new();
        keys.retain(|key| only.contains(key) && wanted(key) && seen.insert(*key));
        params.window(self.resolve_all(&keys, false).await)
    }
}

pub async fn views<B: Backend>(State(app): State<App<B>>, viewer: Viewer) -> Response {
    let context = Context::load(&app, &viewer).await;
    let views: Vec<Value> = visible_libraries(&viewer)
        .into_iter()
        .map(|kind| context.library(kind))
        .collect();
    let total = views.len();
    page(views, total, 0)
}

pub async fn items<B: Backend>(State(app): State<App<B>>, viewer: Viewer, uri: Uri) -> Response {
    let params = Params::new(&uri);
    let context = Context::load(&app, &viewer).await;
    shown_page(&params, context.listing(&params).await)
}

pub(crate) fn resume_position(item: &Value) -> Option<Duration> {
    item.get("UserData")?
        .get("PlaybackPositionTicks")?
        .as_u64()
        .filter(|ticks| *ticks > 0)
        .map(|ticks| Duration::from_micros(ticks / crate::stream::TICKS_PER_MICROSECOND))
}

pub async fn item<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
) -> Response {
    let context = Context::load(&app, &viewer).await;
    let Some(key) = items::key(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match context.resolve(key, true).await {
        Some(item) => {
            if matches!(key, ItemKey::Movie(_) | ItemKey::Episode { .. }) {
                drop(app.play.preload(
                    &app.meta,
                    key,
                    viewer.taste(),
                    Keep::Memory(resume_position(&item)),
                ));
                let now = crate::web::now();
                let saved = app
                    .play
                    .saved_release(key, viewer.taste(), now)
                    .filter(|identity| app.subtitles.has_saved(key, viewer.language, identity));
                if saved.is_none() {
                    app.subtitles
                        .begin_while_browsing(&app.meta, key, viewer.language, now);
                }
            }
            Json(item).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

const IMAGE_SLOTS: [(&str, &str); 2] = [("Primary", "Primary"), ("Logo", "Logo")];

pub async fn image_list<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
) -> Response {
    let context = Context::load(&app, &viewer).await;
    let Some(item) = items::key(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(found) = context.resolve(item, true).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let info = |kind: &str, index: Option<usize>, tag: &Value| {
        json!({
            "ImageType": kind,
            "ImageIndex": index,
            "ImageTag": tag,
            "Path": null,
            "BlurHash": null,
            "Height": null,
            "Width": null,
            "Size": 0,
        })
    };
    let mut images: Vec<Value> = IMAGE_SLOTS
        .iter()
        .filter_map(|(field, kind)| {
            let tag = found["ImageTags"].get(field)?;
            Some(info(kind, None, tag))
        })
        .collect();
    if let Some(backdrops) = found["BackdropImageTags"].as_array() {
        images.extend(
            backdrops
                .iter()
                .enumerate()
                .map(|(index, tag)| info("Backdrop", Some(index), tag)),
        );
    }
    Json(images).into_response()
}

pub async fn latest<B: Backend>(State(app): State<App<B>>, viewer: Viewer, uri: Uri) -> Response {
    let params = Params::new(&uri);
    let context = Context::load(&app, &viewer).await;
    let Some(kind) = params.types().any_media().title_kind() else {
        return Json(Vec::<Value>::new()).into_response();
    };
    let (libraries, kind) = match params.key("parentid") {
        Some(ItemKey::Library(library)) if visible_libraries(&viewer).contains(&library) => {
            (vec![library], library_kind(library, kind))
        }
        Some(_) => (Vec::new(), kind),
        None => (libraries_for(&viewer, kind), kind),
    };
    let query = Query {
        sort: Sort::Date,
        descending: true,
        limit: Some(params.limit().unwrap_or(LATEST_LIMIT).min(MAX_FANOUT)),
        kind,
        ..Query::default()
    };
    let found = app
        .meta
        .latest(&libraries, viewer.language, &query, context.now)
        .await;
    let dto = context.dto();
    Json(
        found
            .iter()
            .map(|summary| dto.title(summary))
            .collect::<Vec<_>>(),
    )
    .into_response()
}

pub async fn resume<B: Backend>(State(app): State<App<B>>, viewer: Viewer, uri: Uri) -> Response {
    let params = Params::new(&uri);
    let types = params.types();
    if !types.wants("movie") && !types.wants("episode") {
        return page(Vec::new(), 0, params.start());
    }
    let context = Context::load(&app, &viewer).await;
    let parent = params.key("parentid");
    let keys: Vec<ItemKey> = context
        .marks
        .resumable()
        .into_iter()
        .filter(|key| match key {
            ItemKey::Movie(_) => types.wants("movie"),
            ItemKey::Episode { .. } => types.wants("episode"),
            _ => false,
        })
        .take(MAX_RESUME_KEYS)
        .collect();
    let libraries =
        crabby_meta::join::all(keys.iter().map(|key| context.library_of(*key)).collect()).await;
    let kept: Vec<ItemKey> = keys
        .into_iter()
        .zip(libraries)
        .filter_map(|(key, library)| in_library(parent, library?).then_some(key))
        .collect();
    let found = context.resolve_all(&kept, true).await;
    shown_page(&params, params.window(found))
}

pub async fn next_up<B: Backend>(State(app): State<App<B>>, viewer: Viewer, uri: Uri) -> Response {
    let params = Params::new(&uri);
    let context = Context::load(&app, &viewer).await;
    let mut watched = context.marks.watched();
    if let Some(series) = params.key("seriesid") {
        watched.retain(|(key, _)| key.show().is_some() && key.show() == series.show());
    }
    let wanted = params
        .start()
        .saturating_add(params.limit().unwrap_or(NEXT_UP_LIMIT).min(MAX_FANOUT));
    let episodes = app
        .meta
        .next_up(&watched, viewer.language, viewer.anime, wanted, context.now)
        .await;
    let mut found = Vec::new();
    for episode in &episodes {
        if let Some(item) = context.episode_dto(episode).await {
            found.push(item);
        }
    }
    shown_page(&params, params.window(found))
}

pub async fn similar<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    let params = Params::new(&uri);
    let context = Context::load(&app, &viewer).await;
    let key = match items::key(&id) {
        Some(key @ ItemKey::Movie(_)) => key,
        Some(other) => match other.show() {
            Some(show) => ItemKey::Show(show),
            None => return page(Vec::new(), 0, 0),
        },
        None => return page(Vec::new(), 0, 0),
    };
    let found = app
        .meta
        .similar(key, viewer.language, viewer.anime, context.now)
        .await
        .unwrap_or_default();
    let dto = context.dto();
    let shown: Vec<Value> = found
        .iter()
        .take(params.limit().unwrap_or(SIMILAR_LIMIT))
        .map(|summary| dto.title(summary))
        .collect();
    let total = shown.len();
    page(shown, total, 0)
}

fn show_id(id: &str) -> Option<u32> {
    items::key(id)?.show()
}

pub async fn seasons<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
) -> Response {
    let context = Context::load(&app, &viewer).await;
    let found = match show_id(&id) {
        Some(show) => context.seasons(show).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let total = found.len();
    page(found, total, 0)
}

pub async fn episodes<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    let params = Params::new(&uri);
    let context = Context::load(&app, &viewer).await;
    let Some(show) = show_id(&id) else {
        return page(Vec::new(), 0, 0);
    };
    let season = match params.key("seasonid") {
        Some(ItemKey::Season { season, .. }) => Some(season),
        _ => params.number("season"),
    };
    let mut found = context.episodes(show, season).await.unwrap_or_default();
    if let Some(start) = params.text("startitemid").map(str::to_ascii_lowercase) {
        let start = start.replace('-', "");
        if let Some(position) = found
            .iter()
            .position(|item| item["Id"].as_str() == Some(start.as_str()))
        {
            found.drain(..position);
        }
    }
    shown_page(&params, params.window(found))
}

pub async fn search_hints<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    uri: Uri,
) -> Response {
    let params = Params::new(&uri);
    let context = Context::load(&app, &viewer).await;
    let types = params.types();
    let library = match params.key("parentid") {
        Some(ItemKey::Library(library)) => Some(library),
        _ => None,
    };
    let people = params.flag("includepeople").unwrap_or(true) && library.is_none();
    let media = params.flag("includemedia").unwrap_or(true);
    let found = match (params.text("searchterm"), library) {
        (None, _) => Vec::new(),
        (Some(term), None) => context.search(term).await,
        (Some(term), Some(library)) => match types.title_kind() {
            Some(kind) if media && visible_libraries(&viewer).contains(&library) => context
                .library_search(&params, term, library, library_kind(library, kind))
                .await
                .items
                .into_iter()
                .map(|summary| SearchHit::Title(Box::new(summary)))
                .collect(),
            _ => Vec::new(),
        },
    };
    let hints: Vec<Value> = found
        .iter()
        .filter_map(|hit| match hit {
            SearchHit::Title(summary)
                if media && (library.is_some() || types.wants_title(summary.kind())) =>
            {
                let (type_name, folder) = match summary.kind() {
                    Kind::Movie => ("Movie", false),
                    Kind::Show => ("Series", true),
                };
                Some(json!({
                    "ItemId": items::id(summary.key),
                    "Id": items::id(summary.key),
                    "Name": summary.title,
                    "ProductionYear": summary.year(),
                    "PrimaryImageTag": summary.images.poster.as_deref().map(items::tag),
                    "Type": type_name,
                    "IsFolder": folder,
                    "Artists": [],
                    "MediaType": if folder { "Unknown" } else { "Video" },
                }))
            }
            SearchHit::Person { id, name, profile } if people && types.wants("person") => {
                let key = ItemKey::Person(*id);
                Some(json!({
                    "ItemId": items::id(key),
                    "Id": items::id(key),
                    "Name": name,
                    "PrimaryImageTag": profile.as_deref().map(items::tag),
                    "Type": "Person",
                    "IsFolder": true,
                    "Artists": [],
                    "MediaType": "Unknown",
                }))
            }
            _ => None,
        })
        .take(params.limit().unwrap_or(SEARCH_LIMIT))
        .collect();
    Json(json!({
        "SearchHints": hints,
        "TotalRecordCount": hints.len(),
    }))
    .into_response()
}

async fn genre_list<B: Backend>(context: &Context<'_, B>, kinds: &[Kind]) -> Vec<(Kind, Genre)> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for kind in kinds {
        let Ok(genres) = context
            .meta()
            .genres(*kind, context.language(), context.now)
            .await
        else {
            continue;
        };
        for genre in genres.iter() {
            if seen.insert(genre.name.to_lowercase()) {
                found.push((*kind, genre.clone()));
            }
        }
    }
    found.sort_by_key(|(_, genre)| genre.name.to_lowercase());
    found
}

pub async fn genres<B: Backend>(State(app): State<App<B>>, viewer: Viewer, uri: Uri) -> Response {
    let params = Params::new(&uri);
    let context = Context::load(&app, &viewer).await;
    let kinds = match (
        params.key("parentid"),
        params.types().any_media().title_kind(),
    ) {
        (Some(ItemKey::Library(LibraryKind::Movies)), _) | (None, Some(Some(Kind::Movie))) => {
            vec![Kind::Movie]
        }
        (Some(ItemKey::Library(LibraryKind::Shows)), _) | (None, Some(Some(Kind::Show))) => {
            vec![Kind::Show]
        }
        (Some(ItemKey::Library(LibraryKind::Anime)), _) if viewer.anime => {
            vec![Kind::Show, Kind::Movie]
        }
        (None, Some(None)) => vec![Kind::Movie, Kind::Show],
        _ => Vec::new(),
    };
    let term = params.text("searchterm").map(str::to_lowercase);
    let found: Vec<Value> = genre_list(&context, &kinds)
        .await
        .iter()
        .filter(|(_, genre)| {
            term.as_ref()
                .is_none_or(|term| genre.name.to_lowercase().contains(term))
        })
        .map(|(kind, genre)| items::genre(*kind, genre))
        .collect();
    shown_page(&params, params.window(found))
}

pub async fn genre<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(name): Path<String>,
) -> Response {
    let context = Context::load(&app, &viewer).await;
    genre_list(&context, &[Kind::Movie, Kind::Show])
        .await
        .iter()
        .find(|(_, genre)| genre.name.eq_ignore_ascii_case(name.trim()))
        .map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |(kind, genre)| Json(items::genre(*kind, genre)).into_response(),
        )
}

pub async fn persons<B: Backend>(State(app): State<App<B>>, viewer: Viewer, uri: Uri) -> Response {
    let params = Params::new(&uri);
    let context = Context::load(&app, &viewer).await;
    let dto = context.dto();
    let found: Vec<Value> = match params.text("searchterm") {
        Some(term) => context
            .search(term)
            .await
            .iter()
            .filter_map(|hit| match hit {
                SearchHit::Person { id, name, profile } => {
                    Some(dto.person_hit(*id, name, profile.as_deref()))
                }
                SearchHit::Title(_) => None,
            })
            .collect(),
        None if params.flag("isfavorite") == Some(true) => {
            let people: Vec<ItemKey> = context
                .marks
                .favourites()
                .iter()
                .copied()
                .filter(|key| matches!(key, ItemKey::Person(_)))
                .collect();
            context.resolve_all(&people, false).await
        }
        None => Vec::new(),
    };
    shown_page(&params, params.window(found))
}

pub async fn person<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(name): Path<String>,
) -> Response {
    let context = Context::load(&app, &viewer).await;
    let found = context
        .search(&name)
        .await
        .into_iter()
        .find_map(|hit| match hit {
            SearchHit::Person {
                id, name: found, ..
            } if found.eq_ignore_ascii_case(name.trim()) => Some(id),
            _ => None,
        });
    match found {
        Some(id) => match context.resolve(ItemKey::Person(id), true).await {
            Some(item) => Json(item).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn recommendations<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    uri: Uri,
) -> Response {
    let params = Params::new(&uri);
    let context = Context::load(&app, &viewer).await;
    let rows = params
        .number("categorylimit")
        .unwrap_or(RECOMMENDATION_ROWS)
        .min(MAX_RECOMMENDATION_ROWS);
    let per_row = params
        .number("itemlimit")
        .unwrap_or(RECOMMENDATION_ITEMS)
        .min(MAX_FANOUT);
    let recent: Vec<ItemKey> = context
        .marks
        .watched()
        .into_iter()
        .map(|(key, _)| key)
        .filter(|key| matches!(key, ItemKey::Movie(_)))
        .collect();
    let found = app
        .meta
        .because_you_watched(&recent, viewer.language, viewer.anime, rows, context.now)
        .await;
    let dto = context.dto();
    let rows: Vec<Value> = found
        .iter()
        .map(|(base, similar)| {
            json!({
                "BaselineItemName": base.title,
                "CategoryId": items::id(base.key),
                "RecommendationType": "SimilarToRecentlyPlayed",
                "Items": similar
                    .iter()
                    .filter(|summary| summary.kind() == Kind::Movie)
                    .take(per_row)
                    .map(|summary| dto.title(summary))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    Json(rows).into_response()
}
