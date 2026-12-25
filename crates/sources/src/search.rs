use std::collections::HashMap;
use std::sync::Arc;

use crabby_config::{sources, torbox};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

use crate::Error;
use crate::http::{Http, Route};
use crate::model::{Found, Identity, InfoHash, Query, Sink, deliver, take, title_key};
use crate::stremio;
use crate::torznab::{self, Endpoint, Feed};

const NZB_SIZE_TOLERANCE_PERCENT: u64 = 2;
const PERCENT: u64 = 100;
const TORBOX_ORIGIN: &str = "torbox";
const TORZNAB_PATH: &str = "/torznab/api";
const NEWZNAB_PATH: &str = "/newznab/api";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Feed(Endpoint),
    Addon {
        url: &'static str,
        origin: &'static str,
    },
}

impl Source {
    pub fn origin(&self) -> &'static str {
        match self {
            Self::Feed(Endpoint { origin, .. }) | Self::Addon { origin, .. } => origin,
        }
    }
}

pub fn configured() -> Vec<Source> {
    let mut list = Vec::new();
    let feeds = sources::TORZNAB
        .iter()
        .map(|indexer| (Feed::Torznab, indexer))
        .chain(
            sources::NEWZNAB
                .iter()
                .map(|indexer| (Feed::Newznab, indexer)),
        );
    for (position, (feed, indexer)) in feeds.enumerate() {
        list.push(Source::Feed(Endpoint {
            feed,
            route: Route::Indexer(position),
            url: indexer.url.to_owned(),
            origin: indexer.name,
        }));
    }
    if sources::INCLUDE_TORBOX_SEARCH {
        let base = torbox::SEARCH_URL.trim_end_matches('/');
        for (feed, path) in [(Feed::Torznab, TORZNAB_PATH), (Feed::Newznab, NEWZNAB_PATH)] {
            list.push(Source::Feed(Endpoint {
                feed,
                route: Route::TorBoxSearch,
                url: format!("{base}{path}"),
                origin: TORBOX_ORIGIN,
            }));
        }
    }
    for addon in sources::STREMIO {
        list.push(Source::Addon {
            url: addon.url,
            origin: addon.name,
        });
    }
    list
}

#[derive(Debug, Default)]
pub struct Report {
    pub found: Vec<Found>,
    pub failed: Vec<(&'static str, Error)>,
}

impl Report {
    pub fn complete(&self) -> bool {
        self.failed.is_empty()
    }
}

async fn run<H: Http>(
    http: &Arc<H>,
    source: &Source,
    query: &Query,
    now: i64,
    sink: &Sink,
) -> Result<(), Error> {
    match source {
        Source::Feed(endpoint) => torznab::search(http, endpoint, query, now, sink).await,
        Source::Addon { url, origin } => {
            let items = stremio::search(http.as_ref(), url, origin, query).await?;
            deliver(sink, items);
            Ok(())
        }
    }
}

pub async fn search<H: Http>(http: &Arc<H>, list: Vec<Source>, query: &Query, now: i64) -> Report {
    let start = Instant::now();
    let deadline = start + sources::DEADLINE;
    let until = deadline.min(start + sources::SOURCE_TIMEOUT);
    let mut tasks = JoinSet::new();
    let mut sinks = Vec::with_capacity(list.len());
    for source in list {
        let sink = Sink::default();
        sinks.push(Arc::clone(&sink));
        let http = Arc::clone(http);
        let query = query.clone();
        tasks.spawn(async move {
            let origin = source.origin();
            let result = timeout_at(until, run(&http, &source, &query, now, &sink))
                .await
                .unwrap_or(Err(Error::Timeout));
            (origin, result)
        });
    }
    let mut report = Report::default();
    loop {
        match timeout_at(deadline, tasks.join_next()).await {
            Ok(Some(Ok((_, Ok(()))))) => {}
            Ok(Some(Ok((origin, Err(error))))) => report.failed.push((origin, error)),
            Ok(Some(Err(_))) => report.failed.push(("task", Error::Timeout)),
            Ok(None) => break,
            Err(_) => {
                tasks.abort_all();
                report.failed.push(("deadline", Error::Timeout));
                break;
            }
        }
    }
    report.found = dedupe(sinks.iter().flat_map(take).collect());
    report
}

fn close_sizes(left: u64, right: u64) -> bool {
    let larger = u128::from(left.max(right));
    larger == 0
        || u128::from(left.abs_diff(right)) * u128::from(PERCENT)
            <= larger * u128::from(NZB_SIZE_TOLERANCE_PERCENT)
}

fn merge(kept: &mut Found, other: Found) {
    kept.seeders = kept.seeders.max(other.seeders);
    kept.peers = kept.peers.max(other.peers);
    if kept.size == 0 {
        kept.size = other.size;
    }
    if kept.age_hours.is_none() {
        kept.age_hours = other.age_hours;
    }
    if kept.file_index.is_none() {
        kept.file_index = other.file_index;
    }
    if kept.filename.is_none() {
        kept.filename = other.filename;
    }
    if kept.nzb.is_none() {
        kept.nzb = other.nzb;
    }
    kept.cached |= other.cached;
    for origin in other.origins {
        if !kept.origins.contains(&origin) {
            kept.origins.push(origin);
        }
    }
}

pub fn dedupe(found: Vec<Found>) -> Vec<Found> {
    let mut kept: Vec<Found> = Vec::with_capacity(found.len());
    let mut torrents: HashMap<InfoHash, usize> = HashMap::new();
    let mut nzbs: HashMap<String, usize> = HashMap::new();
    let mut titles: HashMap<String, Vec<usize>> = HashMap::new();
    for item in found {
        let title = match item.identity {
            Identity::Nzb(_) => title_key(&item.title),
            Identity::Torrent(_) => None,
        };
        let existing = match &item.identity {
            Identity::Torrent(hash) => torrents.get(hash).copied(),
            Identity::Nzb(key) => nzbs.get(key).copied().or_else(|| {
                titles.get(title.as_ref()?).and_then(|positions| {
                    positions
                        .iter()
                        .copied()
                        .find(|position| close_sizes(kept[*position].size, item.size))
                })
            }),
        };
        if let Some(position) = existing {
            merge(&mut kept[position], item);
            continue;
        }
        let position = kept.len();
        match &item.identity {
            Identity::Torrent(hash) => {
                torrents.insert(*hash, position);
            }
            Identity::Nzb(key) => {
                nzbs.insert(key.clone(), position);
                if let Some(title) = title {
                    titles.entry(title).or_default().push(position);
                }
            }
        }
        kept.push(item);
    }
    kept
}
