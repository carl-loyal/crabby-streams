#![recursion_limit = "256"]

mod app;
mod browse;
mod browser;
mod cors;
mod external;
mod ids;
mod images;
mod items;
mod jellyfin;
mod link;
mod listen;
mod listeners;
mod marks;
mod media_cache;
mod picked;
mod play;
mod playback;
mod probes;
mod report;
mod routes;
mod saved;
mod socket;
mod stream;
mod system;
mod upstream;
mod userdata;
mod web;
mod webui;

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use crabby_auth::{Auth, Egress, Refreshed, Transport};
use crabby_config::{Encoder, anime, cache, credentials, library, media, oidc, usenet};
use crabby_media::Hardware;
use crabby_meta::{
    FetchedMapping, ImageStore, Live, Meta, Restored, SavedMapping, Source, StoredUsage,
    WarmedReleases, save_mapping,
};
use crabby_sources::Resolver;
use crabby_sources::seadex::{self, Index, SeaDex};
use crabby_store::Store;
use crabby_usenet::{NewsServer, Pool};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::app::{App, Backend};
use crate::listeners::Listeners;
use crate::media_cache::MediaCache;
use crate::routes::Routes;

const NAME: &str = env!("CARGO_PKG_NAME");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const USAGE_ERROR: u8 = 2;
const STATE_VARIABLE: &str = "STATE_DIRECTORY";
const CACHE_VARIABLE: &str = "CACHE_DIRECTORY";
const IMAGE_FOLDER: &str = "images";
const MEDIA_FOLDER: &str = "media";
const BYTES_PER_MEGABYTE: u64 = 1024 * 1024;
const DATABASE_FILE: &str = "state.sqlite";
const METADATA_CACHE_FILE: &str = "metadata-cache.json";
const MAPPING_FILE: &str = "anime-mapping.json";
const SEADEX_FILE: &str = "seadex.json";
const SHUTDOWN_GRACE: Duration = Duration::from_secs(20);
const FIRST_METADATA_RETRY: Duration = Duration::from_secs(30);
const FIRST_UNREACHABLE_RETRY: Duration = Duration::from_secs(5);
const UNREACHABLE_RETRY_LIMIT: Duration = Duration::from_secs(60);
const UNREACHABLE_RETRIES: u32 = 10;
const CLEANUP_INTERVAL: Duration = Duration::from_secs(600);
const CACHE_RETENTION_SECONDS: i64 = 30 * 24 * 60 * 60;
const HELP: &str = "\
Usage: crabby-streams [--help | --version]

crabby-streams is a media server with a Jellyfin API.

The build settings set all values. Systemd gives the secrets in the
credentials directory, keeps the database in the state directory and
keeps the images in the cache directory. Systemd can also give the
sockets for the connections.

Options:
  --help     Show this help text.
  --version  Show the version.
";

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    match (arguments.next(), arguments.next()) {
        (None, _) => run(),
        (Some(argument), None) if argument == "--help" => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        (Some(argument), None) if argument == "--version" => {
            println!("{NAME} {VERSION}");
            ExitCode::SUCCESS
        }
        _ => {
            eprint!("{HELP}");
            ExitCode::from(USAGE_ERROR)
        }
    }
}

fn run() -> ExitCode {
    let result = listeners::passed()
        .map_err(Box::<dyn Error>::from)
        .and_then(|passed| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(serve(passed))
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{NAME}: {error}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug)]
struct NoStateDirectory;

impl std::fmt::Display for NoStateDirectory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the variable {STATE_VARIABLE} is not set")
    }
}

impl Error for NoStateDirectory {}

fn first_directory(variable: &str) -> Option<PathBuf> {
    let directories = std::env::var_os(variable)?;
    std::env::split_paths(&directories)
        .next()
        .filter(|path| path.is_absolute())
}

fn state_directory() -> Result<PathBuf, NoStateDirectory> {
    first_directory(STATE_VARIABLE).ok_or(NoStateDirectory)
}

async fn open_media_cache() -> Option<Arc<MediaCache>> {
    let Some(cache) = first_directory(CACHE_VARIABLE) else {
        eprintln!("{NAME}: the variable {CACHE_VARIABLE} is not set, so media is not stored");
        return None;
    };
    let root = cache.join(MEDIA_FOLDER);
    let opened =
        tokio::task::spawn_blocking(move || MediaCache::open(root, cache::MEDIA_DISK_BYTES)).await;
    match opened {
        Ok(Ok(media)) => {
            let usage = media.usage();
            eprintln!(
                "{NAME}: the media store has {} releases with {} MB",
                usage.folders,
                usage.bytes / BYTES_PER_MEGABYTE
            );
            Some(Arc::new(media))
        }
        Ok(Err(error)) => {
            eprintln!("{NAME}: the media store cannot be used: {error}");
            None
        }
        Err(error) => {
            eprintln!("{NAME}: the media store open stopped: {error}");
            None
        }
    }
}

async fn open_image_store<S: Source + Send + Sync + 'static>(meta: Arc<Meta<S>>) {
    let Some(cache) = first_directory(CACHE_VARIABLE) else {
        eprintln!("{NAME}: the variable {CACHE_VARIABLE} is not set, so images are not stored");
        return;
    };
    let root = cache.join(IMAGE_FOLDER);
    let opened =
        tokio::task::spawn_blocking(move || ImageStore::open(root, cache::IMAGE_DISK_BYTES)).await;
    match opened {
        Ok(Ok(store)) => {
            let StoredUsage {
                files,
                bytes,
                skipped,
            } = store.usage();
            meta.store_images(store);
            eprintln!(
                "{NAME}: the image store has {files} files with {} MB, {skipped} entries were skipped",
                bytes / BYTES_PER_MEGABYTE
            );
        }
        Ok(Err(error)) => eprintln!("{NAME}: the image store cannot be used: {error}"),
        Err(error) => eprintln!("{NAME}: the image store open stopped: {error}"),
    }
}

async fn load_metadata<S: Source + Send + Sync + 'static>(meta: Arc<Meta<S>>, path: PathBuf) {
    let loaded = tokio::task::spawn_blocking(move || meta.load(&path, web::now())).await;
    match loaded {
        Ok(Ok(Restored { entries, titles })) => eprintln!(
            "{NAME}: loaded {entries} cached metadata entries and {titles} library titles"
        ),
        Ok(Err(error)) if error.missing() => {}
        Ok(Err(error)) => eprintln!("{NAME}: the metadata cache cannot be loaded: {error}"),
        Err(error) => eprintln!("{NAME}: the metadata cache load stopped: {error}"),
    }
}

async fn save_metadata<S: Source + Send + Sync + 'static>(meta: Arc<Meta<S>>, path: PathBuf) {
    let saved = tokio::task::spawn_blocking(move || meta.save(&path, web::now())).await;
    match saved {
        Ok(Ok(Restored { entries, titles })) => {
            eprintln!(
                "{NAME}: saved {entries} cached metadata entries and {titles} library titles"
            );
        }
        Ok(Err(error)) => eprintln!("{NAME}: the metadata cache cannot be saved: {error}"),
        Err(error) => eprintln!("{NAME}: the metadata cache save stopped: {error}"),
    }
}

struct Production;

impl Backend for Production {
    type Transport = Egress;
    type Source = Live;
    type Releases = play::Live<crabby_sources::Live, NewsServer>;
}

fn router<B: Backend>(app: App<B>) -> Router {
    type Transport<B> = <B as Backend>::Transport;
    Routes::<App<B>>::new()
        .get("/health", health::<B>)
        .get("/", webui::root)
        .get("/web", webui::root)
        .get("/web/", webui::index::<Transport<B>>)
        .get("/web/{*path}", webui::file::<Transport<B>>)
        .get("/socket", socket::socket::<B>)
        .get("/System/Info/Public", system::info_public)
        .get("/System/Info", system::info)
        .get("/System/Ping", system::ping)
        .post("/System/Ping", system::ping)
        .get("/Branding/Configuration", system::branding)
        .get("/Branding/Css", system::branding_css)
        .get("/Branding/Css.css", system::branding_css)
        .get("/Users/Me", system::me)
        .get("/Users/{s2}", system::user)
        .get("/DisplayPreferences/{s2}", system::display_preferences::<B>)
        .post(
            "/DisplayPreferences/{s2}",
            system::set_display_preferences::<B>,
        )
        .get("/UserViews", browse::views::<B>)
        .get("/Items", browse::items::<B>)
        .get("/Items/Latest", browse::latest::<B>)
        .get("/Items/{s2}", browse::item::<B>)
        .get("/Items/{s2}/Similar", browse::similar::<B>)
        .get("/Items/{s2}/Images", browse::image_list::<B>)
        .get("/Items/{s2}/Images/{s4}", images::primary::<B>)
        .get("/Items/{s2}/Images/{s4}/{s5}", images::indexed::<B>)
        .get(
            "/Items/{s2}/Images/{s4}/{s5}/{s6}/{s7}/{s8}/{s9}/{s10}/{s11}",
            images::long::<B>,
        )
        .get("/Items/{s2}/PlaybackInfo", playback::playback_info::<B>)
        .post("/Items/{s2}/PlaybackInfo", playback::playback_info::<B>)
        .post("/Sessions/Playing", report::started::<B>)
        .post("/Sessions/Playing/Progress", report::progress::<B>)
        .post("/Sessions/Playing/Stopped", report::stopped::<B>)
        .post("/Sessions/Playing/Ping", report::ping::<B>)
        .delete("/Videos/ActiveEncodings", report::stop_encoding::<B>)
        .get("/MediaSegments/{s2}", marks::media_segments::<B>)
        .get("/Playback/BitrateTest", stream::bitrate_test)
        .get("/Videos/{s2}/stream", stream::direct::<B>)
        .get("/Videos/{s2}/stream.{s3}", stream::direct::<B>)
        .get("/Videos/{s2}/master.m3u8", stream::master::<B>)
        .get("/Videos/{s2}/main.m3u8", stream::main_playlist::<B>)
        .get("/Videos/{s2}/hls1/{s4}/{s5}", stream::segment::<B>)
        .get(
            "/Videos/{s2}/{s3}/Subtitles/{s5}/Stream.{s6}",
            stream::subtitle::<B>,
        )
        .get(
            "/Videos/{s2}/{s3}/Subtitles/{s5}/{s6}/Stream.{s7}",
            stream::subtitle::<B>,
        )
        .get(
            "/Videos/{s2}/{s3}/Attachments/{s5}",
            stream::attachment::<B>,
        )
        .get("/UserItems/Resume", browse::resume::<B>)
        .get("/Shows/NextUp", browse::next_up::<B>)
        .get("/Shows/{s2}/Seasons", browse::seasons::<B>)
        .get("/Shows/{s2}/Episodes", browse::episodes::<B>)
        .get("/Search/Hints", browse::search_hints::<B>)
        .get("/Genres", browse::genres::<B>)
        .get("/Genres/{s2}", browse::genre::<B>)
        .get("/Persons", browse::persons::<B>)
        .get("/Persons/{s2}", browse::person::<B>)
        .get("/Movies/Recommendations", browse::recommendations::<B>)
        .post("/UserPlayedItems/{s2}", userdata::played::<B>)
        .delete("/UserPlayedItems/{s2}", userdata::unplayed::<B>)
        .post("/UserFavoriteItems/{s2}", userdata::favourite::<B>)
        .delete("/UserFavoriteItems/{s2}", userdata::unfavourite::<B>)
        .get("/UserItems/{s2}/UserData", userdata::get::<B>)
        .post("/UserItems/{s2}/UserData", userdata::set::<B>)
        .get("/QuickConnect/Enabled", jellyfin::enabled)
        .get("/QuickConnect/Initiate", jellyfin::initiate::<Transport<B>>)
        .post("/QuickConnect/Initiate", jellyfin::initiate::<Transport<B>>)
        .get("/QuickConnect/Connect", jellyfin::connect::<Transport<B>>)
        .post(
            "/QuickConnect/Authorize",
            jellyfin::authorize::<Transport<B>>,
        )
        .post(
            "/Users/AuthenticateWithQuickConnect",
            jellyfin::authenticate_with_quick_connect::<Transport<B>>,
        )
        .post("/Users/AuthenticateByName", jellyfin::authenticate_by_name)
        .get("/Users/Public", jellyfin::public_users)
        .post("/Sessions/Logout", jellyfin::logout::<Transport<B>>)
        .get("/link", link::home::<Transport<B>>)
        .get("/link/style.css", link::style)
        .get("/link/login", link::login::<Transport<B>>)
        .get("/link/callback", link::callback::<Transport<B>>)
        .get("/link/web", link::web_login::<Transport<B>>)
        .get("/link/web.js", link::web_script)
        .post("/link/web/token", link::web_token::<Transport<B>>)
        .post("/link/revoke", link::revoke::<Transport<B>>)
        .post("/link/logout", link::logout::<Transport<B>>)
        .finish(app)
        .layer(axum::middleware::from_fn(cors::cors))
}

async fn stopped(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopping| *stopping).await;
}

async fn refresh_all<T: Transport>(auth: &Auth<T>, stop: &watch::Receiver<bool>) {
    let users = match auth.store().users() {
        Ok(users) => users,
        Err(error) => {
            eprintln!("{NAME}: the users cannot be read: {error}");
            return;
        }
    };
    for user in users {
        if *stop.borrow() {
            return;
        }
        match auth.refresh(user.id, web::now()).await {
            Ok(Refreshed::Updated { warnings }) => {
                for warning in warnings {
                    eprintln!("{NAME}: user {}: {warning}", user.id.0);
                }
            }
            Ok(Refreshed::Revoked) => eprintln!(
                "{NAME}: the identity provider revoked user {}. The server revoked all \
                 devices of the user.",
                user.id.0
            ),
            Ok(Refreshed::NoToken) => {}
            Err(error) => eprintln!("{NAME}: the refresh of user {} failed: {error}", user.id.0),
        }
    }
}

async fn refresh_loop<T: Transport>(auth: Arc<Auth<T>>, stop: watch::Receiver<bool>) {
    let mut ticker = tokio::time::interval(oidc::REFRESH_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => refresh_all(&auth, &stop).await,
            () = stopped(stop.clone()) => return,
        }
    }
}

fn seconds_until(due: i64, now: i64, limit: Duration) -> Duration {
    Duration::from_secs(u64::try_from(due.saturating_sub(now)).unwrap_or(0)).min(limit)
}

async fn load_mapping<S: Source + Send + Sync + 'static>(
    meta: Arc<Meta<S>>,
    path: PathBuf,
) -> Option<Duration> {
    let loaded = tokio::task::spawn_blocking(move || meta.load_mapping(&path)).await;
    match loaded {
        Ok(Ok(SavedMapping { entries, modified })) if entries > 0 => {
            eprintln!("{NAME}: loaded the saved anime mapping with {entries} entries");
            let due = modified.saturating_add(
                i64::try_from(anime::MAPPING_REFRESH.as_secs()).unwrap_or(i64::MAX),
            );
            let wait = seconds_until(due, web::now(), anime::MAPPING_REFRESH);
            eprintln!(
                "{NAME}: the saved anime mapping is used until the refresh in {} seconds",
                wait.as_secs()
            );
            Some(wait)
        }
        Ok(Ok(_)) => None,
        Ok(Err(error)) if error.missing() => None,
        Ok(Err(error)) => {
            eprintln!("{NAME}: the saved anime mapping cannot be loaded: {error}");
            None
        }
        Err(error) => {
            eprintln!("{NAME}: the anime mapping load stopped: {error}");
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refresh {
    Done,
    Failed,
    Unreachable,
}

fn failed(error: &crabby_meta::Error) -> Refresh {
    if matches!(error, crabby_meta::Error::Unreachable(_)) {
        Refresh::Unreachable
    } else {
        Refresh::Failed
    }
}

async fn refresh_mapping<S: Source>(
    meta: &Meta<S>,
    path: &Path,
    attempted: &watch::Sender<bool>,
) -> Refresh {
    let refreshed = meta.refresh_mapping().await;
    attempted.send_replace(true);
    match refreshed {
        Ok(FetchedMapping { entries, bytes }) => {
            eprintln!("{NAME}: the anime mapping has {entries} entries");
            let path = path.to_owned();
            match tokio::task::spawn_blocking(move || save_mapping(&path, &bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    eprintln!("{NAME}: the anime mapping cannot be saved: {error}");
                }
                Err(error) => eprintln!("{NAME}: the anime mapping save stopped: {error}"),
            }
            Refresh::Done
        }
        Err(error) => {
            eprintln!("{NAME}: the anime mapping refresh failed: {error}");
            failed(&error)
        }
    }
}

fn read_seadex(path: &Path) -> io::Result<(Index, i64)> {
    let file = fs::metadata(path)?;
    if file.len() > seadex::MAX_SAVED_BYTES {
        return Err(io::Error::other(format!(
            "the file is too large: {} bytes",
            file.len()
        )));
    }
    let modified = file
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |age| i64::try_from(age.as_secs()).unwrap_or(i64::MAX));
    let index = Index::parse(&fs::read(path)?).map_err(io::Error::other)?;
    Ok((index, modified))
}

async fn load_seadex(picks: &SeaDex, path: PathBuf) -> Option<Duration> {
    let refresh = crabby_config::seadex::REFRESH;
    match tokio::task::spawn_blocking(move || read_seadex(&path)).await {
        Ok(Ok((index, modified))) if !index.is_empty() => {
            eprintln!(
                "{NAME}: loaded the saved SeaDex data with {} entries",
                index.len()
            );
            picks.replace(index);
            let due = modified.saturating_add(i64::try_from(refresh.as_secs()).unwrap_or(i64::MAX));
            let wait = seconds_until(due, web::now(), refresh);
            eprintln!(
                "{NAME}: the saved SeaDex data is used until the refresh in {} seconds",
                wait.as_secs()
            );
            Some(wait)
        }
        Ok(Ok(_)) => None,
        Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => None,
        Ok(Err(error)) => {
            eprintln!("{NAME}: the saved SeaDex data cannot be loaded: {error}");
            None
        }
        Err(error) => {
            eprintln!("{NAME}: the SeaDex load stopped: {error}");
            None
        }
    }
}

async fn refresh_seadex<H: crabby_sources::Http>(picks: &SeaDex, http: &H, path: &Path) -> Refresh {
    match picks.refresh(http).await {
        Ok(fetched) => {
            eprintln!(
                "{NAME}: SeaDex has {} entries with {} releases",
                fetched.entries, fetched.torrents
            );
            let path = path.to_owned();
            match tokio::task::spawn_blocking(move || save_mapping(&path, &fetched.bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => eprintln!("{NAME}: the SeaDex data cannot be saved: {error}"),
                Err(error) => eprintln!("{NAME}: the SeaDex save stopped: {error}"),
            }
            Refresh::Done
        }
        Err(error) => {
            eprintln!("{NAME}: the SeaDex refresh failed: {error}");
            if matches!(
                error,
                crabby_sources::Error::Transport(_) | crabby_sources::Error::Timeout
            ) {
                Refresh::Unreachable
            } else {
                Refresh::Failed
            }
        }
    }
}

async fn seadex_loop<H: crabby_sources::Http>(
    picks: Arc<SeaDex>,
    http: Arc<H>,
    path: PathBuf,
    first: Duration,
) {
    let refresh = crabby_config::seadex::REFRESH;
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + first, refresh);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut retry = Backoff::new(refresh);
    loop {
        interval.tick().await;
        let refreshed = refresh_seadex(&picks, http.as_ref(), &path).await;
        if let Some(wait) = retry.next(refreshed) {
            interval.reset_after(wait);
        }
    }
}

async fn refresh_libraries<S: Source>(
    meta: &Meta<S>,
    store: &Store,
    mapping: &mut watch::Receiver<bool>,
) -> Refresh {
    let now = web::now();
    let refreshed = match meta.refresh_libraries(now).await {
        Ok(counts) => {
            eprintln!(
                "{NAME}: the libraries have {} movies, {} shows and {} anime titles \
                 ({} pages failed, {} pages without all languages)",
                counts.movies,
                counts.shows,
                counts.anime,
                counts.failed_pages,
                counts.partial_pages
            );
            if counts.failed_pages == 0 {
                Refresh::Done
            } else {
                Refresh::Failed
            }
        }
        Err(error) => {
            eprintln!("{NAME}: the library refresh failed: {error}");
            failed(&error)
        }
    };
    if let Err(error) = store.prune_failures(now).await {
        eprintln!("{NAME}: the failure marks cannot be pruned: {error}");
    }
    if let Err(error) = store
        .prune_cache(now.saturating_sub(CACHE_RETENTION_SECONDS))
        .await
    {
        eprintln!("{NAME}: the saved probes cannot be pruned: {error}");
    }
    if refreshed != Refresh::Unreachable {
        warm_releases(meta, mapping).await;
    }
    refreshed
}

async fn warm_releases<S: Source>(
    meta: &Meta<S>,
    mapping: &mut watch::Receiver<bool>,
) -> WarmedReleases {
    let _ = mapping.wait_for(|attempted| *attempted).await;
    let warmed = meta.warm_releases(web::now()).await;
    eprintln!(
        "{NAME}: {} movies have release dates, {} of them were checked again and {} lookups could not reach TMDB",
        warmed.known, warmed.checked, warmed.unreachable
    );
    warmed
}

async fn first_warm_releases<S: Source>(meta: &Meta<S>, mapping: &mut watch::Receiver<bool>) {
    let mut retry = Backoff::new(library::REFRESH);
    for _ in 1..UNREACHABLE_RETRIES {
        if warm_releases(meta, mapping).await.unreachable == 0 {
            return;
        }
        if let Some(wait) = retry.next(Refresh::Unreachable) {
            tokio::time::sleep(wait).await;
        }
    }
    warm_releases(meta, mapping).await;
}

struct Backoff {
    failed: Duration,
    unreachable: Duration,
    unreachable_tries: u32,
    limit: Duration,
}

impl Backoff {
    fn new(limit: Duration) -> Self {
        Self {
            failed: FIRST_METADATA_RETRY.min(limit),
            unreachable: FIRST_UNREACHABLE_RETRY.min(limit),
            unreachable_tries: 0,
            limit,
        }
    }

    fn next(&mut self, refresh: Refresh) -> Option<Duration> {
        match refresh {
            Refresh::Done => {
                *self = Self::new(self.limit);
                None
            }
            Refresh::Unreachable if self.unreachable_tries >= UNREACHABLE_RETRIES => {
                self.next(Refresh::Failed)
            }
            Refresh::Failed => {
                let wait = self.failed;
                self.failed = self.failed.saturating_mul(2).min(self.limit);
                Some(wait)
            }
            Refresh::Unreachable => {
                self.unreachable_tries += 1;
                let wait = self.unreachable;
                self.unreachable = self
                    .unreachable
                    .saturating_mul(2)
                    .min(UNREACHABLE_RETRY_LIMIT.min(self.limit));
                Some(wait)
            }
        }
    }
}

fn first_library_refresh<S: Source>(meta: &Meta<S>) -> Duration {
    let now = web::now();
    let wait = seconds_until(meta.libraries_due(now), now, library::REFRESH);
    if !wait.is_zero() {
        eprintln!(
            "{NAME}: the saved libraries are used until the refresh in {} seconds",
            wait.as_secs()
        );
    }
    wait
}

async fn mapping_loop<S: Source>(
    meta: Arc<Meta<S>>,
    path: PathBuf,
    first: Duration,
    attempted: watch::Sender<bool>,
) {
    let mut mapping =
        tokio::time::interval_at(tokio::time::Instant::now() + first, anime::MAPPING_REFRESH);
    mapping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut retry = Backoff::new(anime::MAPPING_REFRESH);
    loop {
        mapping.tick().await;
        let refreshed = refresh_mapping(&meta, &path, &attempted).await;
        if let Some(wait) = retry.next(refreshed) {
            mapping.reset_after(wait);
        }
    }
}

async fn library_loop<S: Source + Send + Sync + 'static>(
    meta: Arc<Meta<S>>,
    store: Arc<Store>,
    cache: PathBuf,
    mut mapping: watch::Receiver<bool>,
) {
    let first = first_library_refresh(&meta);
    let mut libraries =
        tokio::time::interval_at(tokio::time::Instant::now() + first, library::REFRESH);
    libraries.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut retry = Backoff::new(library::REFRESH);
    if !first.is_zero() {
        first_warm_releases(&meta, &mut mapping).await;
    }
    loop {
        libraries.tick().await;
        let refreshed = refresh_libraries(&meta, &store, &mut mapping).await;
        match retry.next(refreshed) {
            None => save_metadata(Arc::clone(&meta), cache.clone()).await,
            Some(wait) => libraries.reset_after(wait),
        }
    }
}

async fn cleanup_loop<H: crabby_sources::Http>(resolver: Arc<Resolver<H>>) {
    let mut interval = tokio::time::interval(CLEANUP_INTERVAL);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match resolver.remove_idle(web::now()).await {
            Ok(0) => {}
            Ok(count) => eprintln!("{NAME}: removed {count} idle downloads from TorBox"),
            Err(error) => eprintln!("{NAME}: the idle downloads cannot be removed: {error}"),
        }
    }
}

async fn serve(passed: Vec<listeners::Passed>) -> Result<(), Box<dyn Error>> {
    crabby_media::init()?;
    if media::ENCODER == Encoder::Qsv {
        match crabby_media::hardware() {
            Hardware {
                h264: true,
                hevc: true,
            } => {}
            Hardware { h264: true, .. } => eprintln!(
                "{NAME}: the hardware encoder for hevc cannot be used, so transcodes use the hardware encoder for h264"
            ),
            _ => eprintln!(
                "{NAME}: the hardware encoder for h264 cannot be used, so transcodes use the software encoders"
            ),
        }
    }
    let credentials = credentials::load()?;
    let state = state_directory()?;
    let store = Arc::new(Store::open(
        &state.join(DATABASE_FILE),
        &credentials.storage_key,
    )?);
    crabby_egress::check_roots()?;
    let subtitle_sources = external::providers(credentials.subtitles)?;
    let client_secret = credentials.oidc_client_secret;
    let egress = Egress::new(credentials::Secret::from(client_secret.expose().to_owned()))?;
    let auth = Arc::new(Auth::new(Arc::clone(&store), egress, client_secret));
    let meta = Arc::new(Meta::new(Live::new(
        credentials.tmdb_read_token,
        credentials.theintrodb_api_key,
    )?));
    let metadata_cache = state.join(METADATA_CACHE_FILE);
    load_metadata(Arc::clone(&meta), metadata_cache.clone()).await;
    let mapping_file = state.join(MAPPING_FILE);
    let saved_mapping = load_mapping(Arc::clone(&meta), mapping_file.clone()).await;
    let (mapping_attempted, mapping_ready) = watch::channel(saved_mapping.is_some());
    let sources = Arc::new(crabby_sources::Live::new(
        credentials.torbox_api_key,
        credentials.indexer_keys,
    )?);
    let picks = Arc::new(SeaDex::default());
    let seadex_file = state.join(SEADEX_FILE);
    let saved_seadex = load_seadex(&picks, seadex_file.clone()).await;
    let curator = tokio::spawn(seadex_loop(
        Arc::clone(&picks),
        Arc::clone(&sources),
        seadex_file,
        saved_seadex.unwrap_or(Duration::ZERO),
    ));
    let resolver = Resolver::new(Arc::clone(&sources), Arc::clone(&store));
    let resolver = Arc::new(match credentials.nntp {
        Some(login) if usenet::DIRECT_STREAMING => resolver.with_direct(Arc::new(Pool::new(
            NewsServer,
            Some(login),
            usenet::CONNECTIONS,
        ))),
        _ => resolver,
    });
    let releases = play::Live::new(
        sources,
        Arc::clone(&resolver),
        Arc::new(crabby_egress::Lanes::new(
            crabby_egress::Persona::Browser,
            crabby_config::media::CDN_CONNECTIONS,
        )?),
        picks,
        open_media_cache().await,
    );
    let from_systemd = !passed.is_empty();
    let listeners = Listeners::open(passed, crabby_config::LISTEN).await?;
    if from_systemd {
        eprintln!("{NAME}: listens on the sockets from systemd: {listeners}");
    } else {
        eprintln!("{NAME}: listens on {listeners}");
    }
    let mut terminate = signal(SignalKind::terminate())?;
    let (stop, stop_receiver) = watch::channel(false);
    let app = App::<Production> {
        auth: Arc::clone(&auth),
        meta: Arc::clone(&meta),
        play: Arc::new(play::Playback::new(Arc::new(releases), Arc::clone(&store))),
        subtitles: Arc::new(
            external::External::new(crabby_subtitles::Service::new(
                subtitle_sources,
                crabby_subtitles::Thresholds::from_settings(),
            ))
            .stored(Arc::clone(&store)),
        ),
        stop: stop_receiver.clone(),
    };
    let mut refresher = tokio::spawn(refresh_loop(Arc::clone(&auth), stop_receiver.clone()));
    let stocker = tokio::spawn(open_image_store(Arc::clone(&meta)));
    let mapper = tokio::spawn(mapping_loop(
        Arc::clone(&meta),
        mapping_file,
        saved_mapping.unwrap_or(Duration::ZERO),
        mapping_attempted,
    ));
    let maintainer = tokio::spawn(library_loop(
        Arc::clone(&meta),
        Arc::clone(&store),
        metadata_cache.clone(),
        mapping_ready,
    ));
    let cleaner = tokio::spawn(cleanup_loop(Arc::clone(&resolver)));
    let signals = tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        let _ = stop.send(true);
    });
    let server = listen::serve(
        listeners,
        router(app),
        &listen::LIMITS,
        stop_receiver.clone(),
    );
    tokio::select! {
        () = server => {}
        () = async {
            stopped(stop_receiver).await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            eprintln!("{NAME}: the open connections did not close in time");
        }
    }
    signals.abort();
    mapper.abort();
    curator.abort();
    maintainer.abort();
    cleaner.abort();
    let (refreshed, settled) = tokio::join!(
        tokio::time::timeout(SHUTDOWN_GRACE, &mut refresher),
        tokio::time::timeout(SHUTDOWN_GRACE, meta.settle_image_writes()),
    );
    if refreshed.is_err() {
        refresher.abort();
        eprintln!("{NAME}: the refresh did not stop in time");
    }
    if settled.is_err() {
        eprintln!("{NAME}: the image writes did not stop in time");
    }
    let _ = stocker.await;
    let _ = mapper.await;
    let _ = curator.await;
    let _ = maintainer.await;
    let _ = cleaner.await;
    drop(resolver);
    save_metadata(meta, metadata_cache).await;
    drop(auth);
    tokio::task::spawn_blocking(move || drop(store)).await?;
    Ok(())
}

async fn health<B: Backend>(State(app): State<App<B>>) -> (StatusCode, &'static str) {
    let healthy = tokio::task::spawn_blocking(move || app.store().healthy())
        .await
        .unwrap_or(false);
    if healthy {
        (StatusCode::OK, "Healthy")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "Unhealthy")
    }
}

#[cfg(test)]
mod tests;
