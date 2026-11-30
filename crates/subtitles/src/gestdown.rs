use std::time::{Duration, SystemTime};

use crabby_config::{Language, SubtitleSource};
use crabby_egress::{Anonymous, Persona, Response, StatusCode, SubtitleHeaders, retry_after};
use serde_json::Value;

use crate::Error;
use crate::decode::{LONGEST_TEXT_BYTES, Subtitle};
use crate::limits::Limits;
use crate::matches::{Match, Matches};
use crate::service::{BoxFuture, Candidate, Provider, Query, SourceName, read_download};
use crate::values::{is_set, text};
use crate::video::{Kind, Video};

const LONGEST_ANSWER_BYTES: u64 = 4 * 1024 * 1024;
const LOCKED_PAUSE: Duration = Duration::from_secs(30);
const FAILED_PAUSE: Duration = Duration::from_secs(10 * 60);
const RELEASE_SEPARATOR: char = ',';
const PATH_START: char = '/';
const ID_JOINER: char = '-';
const RESOLUTION_SUFFIX: char = 'p';
const KNOWN_MATCHES: [Match; 5] = [
    Match::Title,
    Match::Series,
    Match::Season,
    Match::Episode,
    Match::TvdbId,
];

pub struct Gestdown {
    client: Anonymous,
    base: &'static str,
    limits: Limits,
}

const fn language_name(language: Language) -> &'static str {
    match language {
        Language::En => "English",
        Language::De => "German",
    }
}

fn is_path_part(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || letter == ID_JOINER)
}

fn is_own_path(uri: &str) -> bool {
    uri.starts_with(PATH_START) && !uri[PATH_START.len_utf8()..].starts_with(PATH_START)
}

fn resolution(quality: &str) -> Option<u32> {
    let digits = quality.strip_suffix(RESOLUTION_SUFFIX)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn releases_of(item: &Value) -> Vec<String> {
    item.get("version")
        .and_then(Value::as_str)
        .map(|version| {
            version
                .split(RELEASE_SEPARATOR)
                .map(str::trim)
                .filter(|release| !release.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn resolutions_of(item: &Value) -> Vec<u32> {
    item.get("qualities")
        .and_then(Value::as_array)
        .map(|qualities| {
            qualities
                .iter()
                .filter_map(Value::as_str)
                .filter_map(resolution)
                .collect()
        })
        .unwrap_or_default()
}

fn candidates(language: Language, items: &[Value], same_tvdb: bool) -> Vec<Candidate> {
    items
        .iter()
        .filter_map(|item| {
            if !is_set(item.get("completed")) {
                return None;
            }
            let uri = item.get("downloadUri")?.as_str()?;
            if !is_own_path(uri) {
                return None;
            }
            let mut matches = Matches::of(&KNOWN_MATCHES);
            if same_tvdb {
                matches.insert(Match::Year);
            }
            Some(Candidate {
                source: SourceName::Gestdown,
                id: uri.to_owned(),
                language,
                hearing_impaired: is_set(item.get("hearingImpaired")),
                forced: false,
                releases: releases_of(item),
                resolutions: resolutions_of(item),
                matches,
                hash_verifiable: false,
            })
        })
        .collect()
}

fn listed(answer: Option<Value>, field: &str) -> Option<Vec<Value>> {
    match answer? {
        Value::Object(mut map) => match map.remove(field)? {
            Value::Array(items) => Some(items),
            _ => None,
        },
        _ => None,
    }
}

fn refusal_pause(status: StatusCode, header: Option<Duration>) -> Option<Duration> {
    match status {
        StatusCode::LOCKED => Some(LOCKED_PAUSE),
        StatusCode::TOO_MANY_REQUESTS => {
            Some(header.map_or(FAILED_PAUSE, |wait| wait.max(FAILED_PAUSE)))
        }
        status if status.is_client_error() || status.is_server_error() => Some(FAILED_PAUSE),
        _ => None,
    }
}

fn is_source_failure(error: &Error) -> bool {
    match error {
        Error::Egress(error) => {
            matches!(
                error,
                crabby_egress::Error::Transport(_)
                    | crabby_egress::Error::TooLarge(_)
                    | crabby_egress::Error::Truncated
            ) && !error.is_timeout()
        }
        _ => false,
    }
}

async fn read_json(response: Response) -> Option<Value> {
    let bytes = response.bytes_limited(LONGEST_ANSWER_BYTES).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

impl Gestdown {
    pub fn new(settings: &SubtitleSource) -> Result<Self, Error> {
        Ok(Self {
            client: Anonymous::new(Persona::SubtitleManager(SubtitleHeaders::ProductOnly))?,
            base: settings.url,
            limits: Limits::new(settings.limits),
        })
    }

    async fn send(&self, counted: bool, url: &str, found: bool) -> Result<Option<Response>, Error> {
        let request = || self.client.get(url);
        let sent = if counted {
            self.limits.download_once(request).await
        } else {
            self.limits.request_once(request).await
        };
        let response = sent.inspect_err(|error| {
            if is_source_failure(error) {
                self.limits.pause(FAILED_PAUSE);
            }
        })?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND && !found {
            return Ok(None);
        }
        let header = retry_after(response.headers(), SystemTime::now());
        match refusal_pause(status, header) {
            Some(pause) => {
                self.limits.pause(pause);
                Err(if status == StatusCode::LOCKED {
                    Error::Paused(pause)
                } else {
                    Error::Status(status)
                })
            }
            None => Ok(Some(response)),
        }
    }

    async fn find(&self, query: &Query<'_>) -> Result<Vec<Candidate>, Error> {
        let video = query.video;
        if video.kind != Kind::Episode {
            return Ok(Vec::new());
        }
        let (Some(tvdb), Some(season), Some(episode)) = (
            video.ids.series_tvdb.filter(|tvdb| *tvdb > 0),
            video.season,
            video.episode,
        ) else {
            return Ok(Vec::new());
        };
        let url = format!("{}/shows/external/tvdb/{tvdb}", self.base);
        let Some(response) = self.send(false, &url, false).await? else {
            return Ok(Vec::new());
        };
        let Some(shows) = listed(read_json(response).await, "shows") else {
            return Ok(Vec::new());
        };
        let language = language_name(query.language);
        let mut found = Vec::new();
        for show in &shows {
            let id = text(show.get("id"));
            if !is_path_part(&id) {
                continue;
            }
            let same_tvdb = show.get("tvDbId").and_then(Value::as_u64) == Some(tvdb);
            let url = format!(
                "{}/subtitles/get/{id}/{season}/{episode}/{language}",
                self.base
            );
            let Some(response) = self.send(false, &url, false).await? else {
                return Ok(Vec::new());
            };
            if let Some(items) = listed(read_json(response).await, "matchingSubtitles") {
                found.extend(candidates(query.language, &items, same_tvdb));
            }
        }
        Ok(found)
    }

    async fn fetch(&self, candidate: &Candidate, video: &Video) -> Result<Subtitle, Error> {
        if !is_own_path(&candidate.id) {
            return Err(Error::Response("the download path is not valid"));
        }
        let url = format!("{}{}", self.base, candidate.id);
        let response = self
            .send(true, &url, true)
            .await?
            .ok_or(Error::Status(StatusCode::NOT_FOUND))?;
        let bytes = response
            .bytes_limited(u64::try_from(LONGEST_TEXT_BYTES).unwrap_or(u64::MAX))
            .await
            .map_err(Error::from)
            .inspect_err(|error| {
                if is_source_failure(error) {
                    self.limits.pause(FAILED_PAUSE);
                }
            })?;
        read_download(&bytes, video)
    }
}

impl Provider for Gestdown {
    fn name(&self) -> SourceName {
        SourceName::Gestdown
    }

    fn paused_for(&self) -> Duration {
        self.limits.paused_for()
    }

    fn search<'a>(&'a self, query: &'a Query<'a>) -> BoxFuture<'a, Result<Vec<Candidate>, Error>> {
        Box::pin(self.find(query))
    }

    fn download<'a>(
        &'a self,
        candidate: &'a Candidate,
        video: &'a Video,
    ) -> BoxFuture<'a, Result<Subtitle, Error>> {
        Box::pin(self.fetch(candidate, video))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_answer_gives_candidates_with_their_matches() {
        let items = vec![
            json!({"subtitleId": "a", "completed": true, "hearingImpaired": false,
                "downloadUri": "/subtitles/download/a",
                "version": "WEB-GROUP, 720p.HDTV-OTHER ,", "qualities": ["720p", "1080p", "HD"]}),
            json!({"subtitleId": "b", "completed": false, "hearingImpaired": false,
                "downloadUri": "/subtitles/download/b", "version": "GROUP"}),
            json!({"subtitleId": "c", "completed": true, "hearingImpaired": true,
                "downloadUri": "//elsewhere.example/c", "version": "GROUP"}),
            json!({"subtitleId": "d", "completed": 1, "hearingImpaired": 1,
                "downloadUri": "/subtitles/download/d"}),
        ];
        let found = candidates(Language::De, &items, true);
        let ids: Vec<&str> = found
            .iter()
            .map(|candidate| candidate.id.as_str())
            .collect();
        assert_eq!(ids, ["/subtitles/download/a", "/subtitles/download/d"]);
        assert_eq!(found[0].releases, ["WEB-GROUP", "720p.HDTV-OTHER"]);
        assert_eq!(found[0].resolutions, [720, 1080]);
        assert!(!found[0].hearing_impaired && found[1].hearing_impaired);
        assert!(found[1].releases.is_empty());
        assert_eq!(
            found[0].matches,
            Matches::of(&KNOWN_MATCHES).union(Matches::of(&[Match::Year]))
        );
        let other = candidates(Language::De, &items[..1], false);
        assert_eq!(other[0].matches, Matches::of(&KNOWN_MATCHES));
    }

    #[test]
    fn refusals_pause_like_bazarr() {
        let long = Some(Duration::from_secs(3600));
        let short = Some(Duration::from_secs(5));
        assert_eq!(refusal_pause(StatusCode::OK, None), None);
        assert_eq!(refusal_pause(StatusCode::FOUND, None), None);
        assert_eq!(refusal_pause(StatusCode::LOCKED, None), Some(LOCKED_PAUSE));
        assert_eq!(
            refusal_pause(StatusCode::TOO_MANY_REQUESTS, short),
            Some(FAILED_PAUSE)
        );
        assert_eq!(
            refusal_pause(StatusCode::TOO_MANY_REQUESTS, long),
            Some(Duration::from_secs(3600))
        );
        assert_eq!(
            refusal_pause(StatusCode::INTERNAL_SERVER_ERROR, None),
            Some(FAILED_PAUSE)
        );
        assert_eq!(
            refusal_pause(StatusCode::NOT_FOUND, None),
            Some(FAILED_PAUSE)
        );
    }

    #[test]
    fn paths_and_qualities_are_checked() {
        assert!(is_path_part("3f2a-11ee-b961"));
        assert!(!is_path_part("../x"));
        assert!(!is_path_part(""));
        assert!(is_own_path("/subtitles/download/a"));
        assert!(!is_own_path("//host/a"));
        assert!(!is_own_path("@host/a"));
        assert_eq!(resolution("2160p"), Some(2160));
        assert_eq!(resolution("HD"), None);
        assert_eq!(resolution("p"), None);
        assert_eq!(language_name(Language::En), "English");
        assert!(listed(Some(json!({"shows": null})), "shows").is_none());
        assert_eq!(
            listed(Some(json!({"shows": [{"id": "a"}]})), "shows").map(|shows| shows.len()),
            Some(1)
        );
    }
}
