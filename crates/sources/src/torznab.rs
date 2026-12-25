use std::borrow::Cow;
use std::sync::Arc;

use crabby_config::sources;
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

use crate::Error;
use crate::date::rfc2822;
use crate::http::{Call, Http, Route};
use crate::model::{Found, Identity, InfoHash, NzbLink, Query, Sink, Wanted, deliver, without_key};
use crate::xml::{self, Attributes, Tag, Tags};

const MAX_FEED_BYTES: u64 = 8 * 1024 * 1024;
const RESULT_LIMIT: &str = "100";
const MOVIE_CATEGORY: &str = "2000";
const TV_CATEGORY: &str = "5000";
const IMDB_PREFIX: &str = "tt";
const SECONDS_PER_HOUR: f64 = 3600.0;
const HTTP_OK: u16 = 200;
const TOO_MANY_REQUESTS: u16 = 429;
const INDEXER_ERROR: &str = "indexer error ";
const FINAL_CODE_CLASSES: [char; 2] = ['1', '5'];
const ID_PHASE_SHARE: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    Torznab,
    Newznab,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub feed: Feed,
    pub route: Route,
    pub url: String,
    pub origin: &'static str,
}

type Parameters = Vec<(&'static str, String)>;

fn base(function: &str, category: &str) -> Parameters {
    vec![
        ("t", function.to_owned()),
        ("cat", category.to_owned()),
        ("limit", RESULT_LIMIT.to_owned()),
        ("extended", "1".to_owned()),
    ]
}

fn imdb_digits(query: &Query) -> Option<String> {
    let imdb = query.imdb.as_deref()?;
    let digits = imdb.strip_prefix(IMDB_PREFIX).unwrap_or(imdb);
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| digits.to_owned())
}

fn episode_requests(id: (&'static str, String), season: u16, episode: u16) -> Vec<Parameters> {
    let mut season_request = base("tvsearch", TV_CATEGORY);
    season_request.push(id);
    season_request.push(("season", season.to_string()));
    let mut episode_request = season_request.clone();
    episode_request.push(("ep", episode.to_string()));
    vec![episode_request, season_request]
}

pub fn id_phases(query: &Query) -> Vec<Vec<Parameters>> {
    let imdb = imdb_digits(query);
    match query.wanted {
        Wanted::Movie => imdb
            .map(|imdb| {
                let mut parameters = base("movie", MOVIE_CATEGORY);
                parameters.push(("imdbid", imdb));
                vec![vec![parameters]]
            })
            .unwrap_or_default(),
        Wanted::Episode {
            season, episode, ..
        } => {
            let tvdb = query.tvdb.filter(|tvdb| *tvdb > 0);
            let ids = tvdb
                .map(|tvdb| ("tvdbid", tvdb.to_string()))
                .into_iter()
                .chain(imdb.map(|imdb| ("imdbid", imdb)));
            ids.map(|id| episode_requests(id, season, episode))
                .collect()
        }
    }
}

pub fn text_requests(query: &Query) -> Vec<Parameters> {
    let title = query.title.trim();
    if title.is_empty() {
        return Vec::new();
    }
    match query.wanted {
        Wanted::Movie => {
            let mut parameters = base("search", MOVIE_CATEGORY);
            let text = match query.year {
                Some(year) => format!("{title} {year}"),
                None => title.to_owned(),
            };
            parameters.push(("q", text));
            vec![parameters]
        }
        Wanted::Episode {
            season, episode, ..
        } => {
            let mut episode_request = base("search", TV_CATEGORY);
            episode_request.push(("q", format!("{title} S{season:02}E{episode:02}")));
            let mut season_request = base("search", TV_CATEGORY);
            season_request.push(("q", format!("{title} S{season:02}")));
            vec![episode_request, season_request]
        }
    }
}

fn number<T: std::str::FromStr>(text: Option<&str>) -> Option<T> {
    text.and_then(|text| text.trim().parse().ok())
}

#[derive(Default)]
struct Fields<'a> {
    title: Option<Tag<'a>>,
    size: Option<Tag<'a>>,
    published: Option<Tag<'a>>,
    link: Option<Tag<'a>>,
    enclosure: Option<Tag<'a>>,
    attributes: Attributes<'a>,
}

impl<'a> Fields<'a> {
    fn of(text: &'a str) -> Self {
        let mut fields = Self::default();
        for tag in Tags::new(text) {
            if fields.attributes.add(tag) {
                continue;
            }
            let slot = [
                ("title", &mut fields.title),
                ("size", &mut fields.size),
                ("pubDate", &mut fields.published),
                ("link", &mut fields.link),
                ("enclosure", &mut fields.enclosure),
            ]
            .into_iter()
            .find(|(name, _)| tag.name.eq_ignore_ascii_case(name));
            if let Some((_, slot)) = slot {
                slot.get_or_insert(tag);
            }
        }
        fields
    }
}

fn item(text: &str, feed: Feed, route: Route, origin: &'static str, now: i64) -> Option<Found> {
    let fields = Fields::of(text);
    let field = |tag: Option<Tag<'_>>| tag.and_then(|tag| xml::value(text, tag));
    let title = field(fields.title)?;
    let attributes = &fields.attributes;
    let enclosure = fields.enclosure.map(|tag| tag.body);
    let enclosure_url = enclosure.and_then(|tag| xml::attribute(tag, "url"));
    let size = number(attributes.get("size"))
        .or_else(|| number(field(fields.size).as_deref()))
        .or_else(|| {
            number(
                enclosure
                    .and_then(|tag| xml::attribute(tag, "length"))
                    .as_deref(),
            )
        })
        .unwrap_or(0);
    let age_hours = field(fields.published)
        .as_deref()
        .and_then(rfc2822)
        .map(|published| ((now - published).max(0) as f64) / SECONDS_PER_HOUR);
    let (identity, nzb, seeders, peers) = match feed {
        Feed::Torznab => {
            let hash = attributes
                .get("infohash")
                .and_then(InfoHash::parse)
                .or_else(|| attributes.get("magneturl").and_then(InfoHash::from_magnet))
                .or_else(|| {
                    field(fields.link)
                        .as_deref()
                        .and_then(InfoHash::from_magnet)
                })
                .or_else(|| enclosure_url.as_deref().and_then(InfoHash::from_magnet))?;
            (
                Identity::Torrent(hash),
                None,
                number(attributes.get("seeders")),
                number(attributes.get("peers")),
            )
        }
        Feed::Newznab => {
            let url = without_key(
                &enclosure_url
                    .map(Cow::into_owned)
                    .or_else(|| field(fields.link))?,
            );
            (
                Identity::nzb(&url),
                Some(NzbLink { route, url }),
                None,
                None,
            )
        }
    };
    Some(Found {
        title,
        identity,
        size,
        seeders,
        peers,
        age_hours,
        file_index: None,
        filename: None,
        nzb,
        origins: vec![origin],
        cached: false,
        preparing: false,
        immediate: false,
        format_score: 0,
    })
}

pub fn parse(
    text: &str,
    feed: Feed,
    route: Route,
    origin: &'static str,
    now: i64,
) -> Result<Vec<Found>, Error> {
    let mut tags = Tags::new(text);
    let mut channel = false;
    let mut found = Vec::new();
    let mut items = 0;
    while let Some(tag) = tags.next() {
        if tag.name.eq_ignore_ascii_case("error") {
            let code = xml::attribute(tag.body, "code").unwrap_or_default();
            return Err(Error::Api(format!("{INDEXER_ERROR}{code}")));
        }
        if tag.name.eq_ignore_ascii_case("channel") {
            channel = true;
        } else if tag.name.eq_ignore_ascii_case("item") {
            let Some(block) = tags.inner(tag) else {
                break;
            };
            items += 1;
            found.extend(item(block, feed, route, origin, now));
        }
    }
    if !channel && items == 0 {
        return Err(Error::Malformed("the feed has no channel"));
    }
    Ok(found)
}

async fn fetch<H: Http>(
    http: &H,
    endpoint: &Endpoint,
    parameters: Parameters,
    now: i64,
) -> Result<Vec<Found>, Error> {
    let mut call = Call::get(endpoint.route, endpoint.url.clone(), MAX_FEED_BYTES);
    call.query = parameters;
    let reply = http.send(call).await?;
    if reply.status != HTTP_OK {
        return Err(Error::Status(reply.status));
    }
    let Endpoint {
        feed,
        route,
        origin,
        ..
    } = *endpoint;
    tokio::task::spawn_blocking(move || {
        let text = std::str::from_utf8(&reply.body)
            .map_err(|_| Error::Malformed("the feed is not UTF-8"))?;
        parse(text, feed, route, origin, now)
    })
    .await
    .map_err(|_| Error::Malformed("the feed parser stopped"))?
}

fn ends_search(error: &Error) -> bool {
    match error {
        Error::Status(TOO_MANY_REQUESTS) | Error::RateLimited | Error::Quota => true,
        Error::Api(text) => text
            .strip_prefix(INDEXER_ERROR)
            .and_then(|code| code.chars().next())
            .is_some_and(|class| FINAL_CODE_CLASSES.contains(&class)),
        _ => false,
    }
}

pub async fn search<H: Http>(
    http: &Arc<H>,
    endpoint: &Endpoint,
    query: &Query,
    now: i64,
    sink: &Sink,
) -> Result<(), Error> {
    let started = Instant::now();
    let id_budget = sources::SOURCE_TIMEOUT / ID_PHASE_SHARE;
    let id_end = started + sources::SOURCE_TIMEOUT - id_budget;
    let mut last_error = None;
    let phases = id_phases(query);
    let id_count = phases.len();
    for (index, requests) in phases.into_iter().chain([text_requests(query)]).enumerate() {
        let later_id_phase = index > 0 && index < id_count;
        if later_id_phase && started.elapsed() >= id_budget {
            continue;
        }
        let mut phase = JoinSet::new();
        for parameters in requests {
            let http = Arc::clone(http);
            let endpoint = endpoint.clone();
            let sink = Arc::clone(sink);
            phase.spawn(async move {
                let items = fetch(http.as_ref(), &endpoint, parameters, now).await?;
                let count = items.len();
                deliver(&sink, items);
                Ok::<usize, Error>(count)
            });
        }
        let end = later_id_phase.then_some(id_end);
        let mut found = false;
        let mut stop = false;
        loop {
            let next = match end {
                Some(end) => match timeout_at(end, phase.join_next()).await {
                    Ok(next) => next,
                    Err(_) => {
                        last_error = Some(Error::Timeout);
                        break;
                    }
                },
                None => phase.join_next().await,
            };
            let Some(joined) = next else {
                break;
            };
            match joined {
                Ok(Ok(count)) => found |= count > 0,
                Ok(Err(error)) => {
                    stop |= ends_search(&error);
                    last_error = Some(error);
                }
                Err(_) => last_error = Some(Error::Malformed("the feed request stopped")),
            }
        }
        if found {
            return Ok(());
        }
        if stop {
            break;
        }
    }
    last_error.map_or(Ok(()), Err)
}
