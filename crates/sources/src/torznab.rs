use std::collections::HashMap;

use crate::date::rfc2822;
use crate::http::{Call, Http, Route};
use crate::model::{Found, Identity, InfoHash, NzbLink, Query, Wanted};
use crate::{Error, xml};

const MAX_FEED_BYTES: u64 = 8 * 1024 * 1024;
const RESULT_LIMIT: &str = "100";
const MOVIE_CATEGORY: &str = "2000";
const TV_CATEGORY: &str = "5000";
const IMDB_PREFIX: &str = "tt";
const SECONDS_PER_HOUR: f64 = 3600.0;
const HTTP_OK: u16 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    Torznab,
    Newznab,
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

pub fn id_requests(query: &Query) -> Vec<Parameters> {
    let imdb = imdb_digits(query);
    match query.wanted {
        Wanted::Movie => imdb
            .map(|imdb| {
                let mut parameters = base("movie", MOVIE_CATEGORY);
                parameters.push(("imdbid", imdb));
                vec![parameters]
            })
            .unwrap_or_default(),
        Wanted::Episode {
            season, episode, ..
        } => {
            if imdb.is_none() && query.tvdb.is_none() {
                return Vec::new();
            }
            let mut season_request = base("tvsearch", TV_CATEGORY);
            if let Some(tvdb) = query.tvdb {
                season_request.push(("tvdbid", tvdb.to_string()));
            }
            if let Some(imdb) = imdb {
                season_request.push(("imdbid", imdb));
            }
            season_request.push(("season", season.to_string()));
            let mut episode_request = season_request.clone();
            episode_request.push(("ep", episode.to_string()));
            vec![episode_request, season_request]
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

fn number<T: std::str::FromStr>(text: Option<&String>) -> Option<T> {
    text.and_then(|text| text.trim().parse().ok())
}

fn item(text: &str, feed: Feed, route: Route, origin: &'static str, now: i64) -> Option<Found> {
    let title = xml::element(text, "title")?;
    let attributes: HashMap<String, String> = xml::attributes(text).into_iter().collect();
    let enclosure = xml::tags(text, "enclosure").first().copied();
    let enclosure_url = enclosure.and_then(|tag| xml::attribute(tag, "url"));
    let link = xml::element(text, "link");
    let size = number(attributes.get("size"))
        .or_else(|| number(xml::element(text, "size").as_ref()))
        .or_else(|| {
            number(
                enclosure
                    .and_then(|tag| xml::attribute(tag, "length"))
                    .as_ref(),
            )
        })
        .unwrap_or(0);
    let age_hours = xml::element(text, "pubDate")
        .as_deref()
        .and_then(rfc2822)
        .map(|published| ((now - published).max(0) as f64) / SECONDS_PER_HOUR);
    let (identity, nzb, seeders, peers) = match feed {
        Feed::Torznab => {
            let hash = attributes
                .get("infohash")
                .and_then(|hash| InfoHash::parse(hash))
                .or_else(|| {
                    attributes
                        .get("magneturl")
                        .and_then(|magnet| InfoHash::from_magnet(magnet))
                })
                .or_else(|| link.as_deref().and_then(InfoHash::from_magnet))
                .or_else(|| enclosure_url.as_deref().and_then(InfoHash::from_magnet))?;
            (
                Identity::Torrent(hash),
                None,
                number(attributes.get("seeders")),
                number(attributes.get("peers")),
            )
        }
        Feed::Newznab => {
            let url = enclosure_url.or(link)?;
            (
                Identity::nzb(&title),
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
    })
}

pub fn parse(
    text: &str,
    feed: Feed,
    route: Route,
    origin: &'static str,
    now: i64,
) -> Result<Vec<Found>, Error> {
    if let Some(tag) = xml::tags(text, "error").first() {
        let code = xml::attribute(tag, "code").unwrap_or_default();
        return Err(Error::Api(format!("indexer error {code}")));
    }
    if xml::blocks(text, "channel").is_empty() && xml::blocks(text, "item").is_empty() {
        return Err(Error::Malformed("the feed has no channel"));
    }
    Ok(xml::blocks(text, "item")
        .into_iter()
        .filter_map(|block| item(block, feed, route, origin, now))
        .collect())
}

async fn fetch<H: Http>(
    http: &H,
    route: Route,
    url: &str,
    parameters: Parameters,
    feed: Feed,
    origin: &'static str,
    now: i64,
) -> Result<Vec<Found>, Error> {
    let mut call = Call::get(route, url.to_owned(), MAX_FEED_BYTES);
    call.query = parameters;
    let reply = http.send(call).await?;
    if reply.status != HTTP_OK {
        return Err(Error::Status(reply.status));
    }
    let text =
        std::str::from_utf8(&reply.body).map_err(|_| Error::Malformed("the feed is not UTF-8"))?;
    parse(text, feed, route, origin, now)
}

pub async fn search<H: Http>(
    http: &H,
    route: Route,
    url: &str,
    feed: Feed,
    origin: &'static str,
    query: &Query,
    now: i64,
) -> Result<Vec<Found>, Error> {
    let mut found = Vec::new();
    let mut last_error = None;
    for requests in [id_requests(query), text_requests(query)] {
        for parameters in requests {
            match fetch(http, route, url, parameters, feed, origin, now).await {
                Ok(items) => found.extend(items),
                Err(error) => last_error = Some(error),
            }
        }
        if !found.is_empty() {
            return Ok(found);
        }
    }
    match last_error {
        Some(error) => Err(error),
        None => Ok(found),
    }
}
