use std::io;
use std::process::ExitCode;

use axum::Router;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

const NAME: &str = env!("CARGO_PKG_NAME");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const USAGE_ERROR: u8 = 2;
const HELP: &str = "\
Usage: crabby-streams [--help | --version]

crabby-streams is a media server with a Jellyfin API.

The build settings set all values. Systemd gives the secrets in the
credentials directory.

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
        .and_then(|runtime| runtime.block_on(serve()));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{NAME}: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn serve() -> io::Result<()> {
    let listener = TcpListener::bind(crabby_config::LISTEN).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    let application = Router::new().route("/health", get(health));
    axum::serve(listener, application)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        })
        .await
}

async fn health() -> &'static str {
    "Healthy"
}
