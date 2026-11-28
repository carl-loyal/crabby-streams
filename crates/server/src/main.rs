mod ids;
mod jellyfin;
mod link;
mod web;

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::routing::{get, post};
use crabby_auth::{Auth, Egress, Refreshed, Transport};
use crabby_config::{anime, credentials, library, oidc, usenet};
use crabby_meta::{Live, Meta, Source};
use crabby_sources::Resolver;
use crabby_store::Store;
use crabby_usenet::{NewsServer, Pool};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

const NAME: &str = env!("CARGO_PKG_NAME");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const USAGE_ERROR: u8 = 2;
const STATE_VARIABLE: &str = "STATE_DIRECTORY";
const DATABASE_FILE: &str = "state.sqlite";
const SHUTDOWN_GRACE: Duration = Duration::from_secs(20);
const METADATA_RETRY: Duration = Duration::from_secs(600);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(600);
const HELP: &str = "\
Usage: crabby-streams [--help | --version]

crabby-streams is a media server with a Jellyfin API.

The build settings set all values. Systemd gives the secrets in the
credentials directory and keeps the database in the state directory.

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
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(Box::<dyn Error>::from)
        .and_then(|runtime| runtime.block_on(serve()));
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

fn database_path() -> Result<PathBuf, NoStateDirectory> {
    let directories = std::env::var_os(STATE_VARIABLE).ok_or(NoStateDirectory)?;
    let first = std::env::split_paths(&directories)
        .next()
        .filter(|path| path.is_absolute())
        .ok_or(NoStateDirectory)?;
    Ok(first.join(DATABASE_FILE))
}

fn router<T: Transport + 'static>(auth: Arc<Auth<T>>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/QuickConnect/Enabled", get(jellyfin::enabled))
        .route(
            "/QuickConnect/Initiate",
            get(jellyfin::initiate::<T>).post(jellyfin::initiate::<T>),
        )
        .route("/QuickConnect/Connect", get(jellyfin::connect::<T>))
        .route("/QuickConnect/Authorize", post(jellyfin::authorize::<T>))
        .route(
            "/Users/AuthenticateWithQuickConnect",
            post(jellyfin::authenticate_with_quick_connect::<T>),
        )
        .route(
            "/Users/AuthenticateByName",
            post(jellyfin::authenticate_by_name),
        )
        .route("/Users/Public", get(jellyfin::public_users))
        .route("/Sessions/Logout", post(jellyfin::logout::<T>))
        .route("/link", get(link::home::<T>))
        .route("/link/style.css", get(link::style))
        .route("/link/login", get(link::login::<T>))
        .route("/link/callback", get(link::callback::<T>))
        .route("/link/authorize", post(link::authorize::<T>))
        .route("/link/revoke", post(link::revoke::<T>))
        .route("/link/logout", post(link::logout::<T>))
        .with_state(auth)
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

async fn refresh_mapping<S: Source>(meta: &Meta<S>) -> bool {
    match meta.refresh_mapping().await {
        Ok(count) => {
            eprintln!("{NAME}: the anime mapping has {count} entries");
            true
        }
        Err(error) => {
            eprintln!("{NAME}: the anime mapping refresh failed: {error}");
            false
        }
    }
}

async fn refresh_libraries<S: Source>(meta: &Meta<S>, store: &Store) -> bool {
    let now = web::now();
    let complete = match meta.refresh_libraries(now).await {
        Ok(counts) => {
            eprintln!(
                "{NAME}: the libraries have {} movies, {} shows and {} anime titles \
                 ({} pages failed)",
                counts.movies, counts.shows, counts.anime, counts.failed_pages
            );
            counts.failed_pages == 0
        }
        Err(error) => {
            eprintln!("{NAME}: the library refresh failed: {error}");
            false
        }
    };
    if let Err(error) = store.prune_failures(now).await {
        eprintln!("{NAME}: the failure marks cannot be pruned: {error}");
    }
    complete
}

struct Backoff {
    current: Duration,
    limit: Duration,
}

impl Backoff {
    fn new(limit: Duration) -> Self {
        Self {
            current: METADATA_RETRY.min(limit),
            limit,
        }
    }

    fn next(&mut self) -> Duration {
        let wait = self.current;
        self.current = self.current.saturating_mul(2).min(self.limit);
        wait
    }

    fn reset(&mut self) {
        self.current = METADATA_RETRY.min(self.limit);
    }
}

async fn metadata_loop<S: Source>(meta: Arc<Meta<S>>, store: Arc<Store>) {
    let mut mapping = tokio::time::interval(anime::MAPPING_REFRESH);
    mapping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut libraries = tokio::time::interval(library::REFRESH);
    libraries.set_missed_tick_behavior(MissedTickBehavior::Delay);
    mapping.tick().await;
    let mut mapping_retry = Backoff::new(anime::MAPPING_REFRESH);
    let mut library_retry = Backoff::new(library::REFRESH);
    if !refresh_mapping(&meta).await {
        mapping.reset_after(mapping_retry.next());
    }
    loop {
        tokio::select! {
            _ = libraries.tick() => {
                if refresh_libraries(&meta, &store).await {
                    library_retry.reset();
                } else {
                    libraries.reset_after(library_retry.next());
                }
            }
            _ = mapping.tick() => {
                if refresh_mapping(&meta).await {
                    mapping_retry.reset();
                } else {
                    mapping.reset_after(mapping_retry.next());
                }
            }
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

async fn serve() -> Result<(), Box<dyn Error>> {
    crabby_media::init()?;
    let credentials = credentials::load()?;
    let store = Arc::new(Store::open(&database_path()?, &credentials.storage_key)?);
    let egress = Egress::new(credentials.oidc_client_secret)?;
    let auth = Arc::new(Auth::new(Arc::clone(&store), egress));
    let meta = Arc::new(Meta::new(Live::new(credentials.tmdb_read_token)?));
    let sources = Arc::new(crabby_sources::Live::new(
        credentials.torbox_api_key,
        credentials.indexer_keys,
    )?);
    let resolver = Resolver::new(sources, Arc::clone(&store));
    let resolver = Arc::new(match credentials.nntp {
        Some(login) if usenet::DIRECT_STREAMING => resolver.with_direct(Arc::new(Pool::new(
            NewsServer,
            Some(login),
            usenet::CONNECTIONS,
        ))),
        _ => resolver,
    });
    let listener = TcpListener::bind(crabby_config::LISTEN).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    let (stop, stop_receiver) = watch::channel(false);
    let mut refresher = tokio::spawn(refresh_loop(Arc::clone(&auth), stop_receiver.clone()));
    let maintainer = tokio::spawn(metadata_loop(Arc::clone(&meta), Arc::clone(&store)));
    let cleaner = tokio::spawn(cleanup_loop(Arc::clone(&resolver)));
    let server =
        axum::serve(listener, router(Arc::clone(&auth))).with_graceful_shutdown(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            let _ = stop.send(true);
        });
    let served = tokio::select! {
        served = async { server.await } => served,
        () = async {
            stopped(stop_receiver).await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            eprintln!("{NAME}: the open connections did not close in time");
            Ok(())
        }
    };
    maintainer.abort();
    cleaner.abort();
    if tokio::time::timeout(SHUTDOWN_GRACE, &mut refresher)
        .await
        .is_err()
    {
        refresher.abort();
        eprintln!("{NAME}: the refresh did not stop in time");
    }
    let _ = maintainer.await;
    let _ = cleaner.await;
    drop(resolver);
    drop(meta);
    drop(auth);
    tokio::task::spawn_blocking(move || drop(store)).await?;
    Ok(served?)
}

async fn health() -> &'static str {
    "Healthy"
}

#[cfg(test)]
mod tests;
