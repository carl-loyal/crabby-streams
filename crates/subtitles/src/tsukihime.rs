use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};

use crabby_config::subtitles::SEARCH_DEADLINE;
use crabby_config::{Language, SubtitleSource};
use crabby_egress::{Anonymous, Persona, Response, StatusCode, SubtitleHeaders, retry_after};
use crabby_regex::Regex;
use serde_json::Value;
use tokio::time::{Instant, timeout_at};

use crate::Error;
use crate::answers::{Answer, Answers};
use crate::decode::{LONGEST_TEXT_BYTES, Subtitle, is_xz};
use crate::guess::Release;
use crate::limits::Limits;
use crate::matches::{Match, Matches};
use crate::service::{BoxFuture, Candidate, Provider, Query, SourceName, join_all, read_download};
use crate::values::{is_falsy, is_set, text};
use crate::video::{Kind, Video};

const NATIVE_STORAGE_PATH: &str = "attach";
const ANIMETOSHO_STORAGE_PATH: &str = "tosho/attach";
const MOST_TORRENTS: usize = 20;
const DETAILS_SHARE_OF_DEADLINE: f64 = 0.8;
const ID_SEPARATOR: char = ':';
const ID_JOINER: char = '-';
const SUBTAG_SEPARATOR: char = '-';
const UNDERSCORE: char = '_';
const WORD_JOINER: char = '_';
const COUNTRY_LETTERS: usize = 2;
const SCRIPT_LETTERS: usize = 4;
const COMPLETED: &str = "completed";
const SUBTITLE_ATTACHMENT: u64 = 1;
const SUBTITLE_CODECS: [&str; 5] = ["ass", "srt", "ssa", "sub", "vtt"];
const ENGLISH_CODES: [&str; 2] = ["en", "eng"];
const GERMAN_CODES: [&str; 2] = ["de", "deu"];
const GERMAN_BIBLIOGRAPHIC: &str = "ger";
const ENGLISH_NAME: &str = "english";
const UNDETERMINED: &str = "und";
const ENGLISH_NAMES: [&str; 1] = [ENGLISH_NAME];
const GERMAN_NAMES: [&str; 2] = ["deutsch", "german"];
const VIDEO_EXTENSIONS: [&str; 8] = [
    ".mkv", ".mp4", ".avi", ".m2ts", ".ts", ".webm", ".mov", ".wmv",
];
const LONGEST_ANSWER_BYTES: u64 = 8 * 1024 * 1024;
const ANSWER_LIFETIME: Duration = Duration::from_secs(3600);
const LISTING_LIFETIME: Duration = Duration::from_secs(4 * 60);
const MOST_KEPT_ANSWER_BYTES: u64 = 2 * 1024 * 1024;
const FAILED_PAUSE: Duration = Duration::from_secs(10 * 60);
const MOVIE_MATCHES: [Match; 1] = [Match::Title];
const SPECIALS_SEASON: u32 = 0;
const EPISODE_MATCHES: [Match; 4] = [Match::Series, Match::Year, Match::Season, Match::Episode];
const INVALID_ANSWER: &str = "the answer of TsukiHime is not valid";
const INVALID_ID: &str = "the subtitle id is not valid";
const NO_STORAGE_ADDRESS: &str = "the storage address is not set";
const UNKNOWN_ARCHIVE: &str = "TsukiHime returned an unidentified archive type";
const HEARING_IMPAIRED_MARKER: &str =
    r"(?i)(?:^|[\s_.\-\[(])(?:cc|sdh|hearing[\s_.\-]*impaired)(?:$|[\s_.\-)\]])";
const SIGNS_MARKER: &str = r"(?i)\bsigns?\b";

static HEARING_IMPAIRED: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(HEARING_IMPAIRED_MARKER).ok());
static SIGNS: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(SIGNS_MARKER).ok());

struct Api {
    client: Anonymous,
    base: &'static str,
    storage_base: &'static str,
    limits: Limits,
}

pub struct TsukiHime {
    api: Arc<Api>,
    answers: Answers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Code {
    language: Language,
    plain: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Track {
    attachment: u64,
    hearing_impaired: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Torrent {
    id: String,
    storage: &'static str,
    name: String,
}

fn found(pattern: &LazyLock<Option<Regex>>, text: &str) -> bool {
    pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text).unwrap_or(false))
}

fn is_path_part(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || letter == ID_JOINER)
}

fn code_of(code: &str) -> Option<Code> {
    let normalized = code.trim().to_lowercase().replace(UNDERSCORE, "-");
    let named = match normalized.as_str() {
        GERMAN_BIBLIOGRAPHIC => Some(Language::De),
        ENGLISH_NAME => Some(Language::En),
        _ => None,
    };
    if let Some(language) = named {
        return Some(Code {
            language,
            plain: true,
        });
    }
    let mut subtags = normalized.split(SUBTAG_SEPARATOR);
    let primary = subtags.next()?;
    let rest: Vec<&str> = subtags.collect();
    let valid_rest = rest.iter().all(|subtag| {
        matches!(subtag.len(), COUNTRY_LETTERS | SCRIPT_LETTERS)
            && subtag.bytes().all(|byte| byte.is_ascii_alphabetic())
    });
    if !valid_rest {
        return None;
    }
    let language = if ENGLISH_CODES.contains(&primary) {
        Language::En
    } else if GERMAN_CODES.contains(&primary) {
        Language::De
    } else {
        return None;
    };
    Some(Code {
        language,
        plain: rest.is_empty(),
    })
}

fn has_language(entry: &Value, language: Language) -> bool {
    entry
        .get("sublangs")
        .and_then(Value::as_array)
        .is_some_and(|codes| {
            codes
                .iter()
                .filter_map(Value::as_str)
                .any(|code| code_of(code).is_some_and(|code| code.language == language))
        })
}

fn number(value: &Value, field: &str) -> Option<u64> {
    let found = value.get(field);
    found.and_then(Value::as_u64).or_else(|| {
        found
            .and_then(Value::as_str)
            .and_then(|text| text.trim().parse().ok())
    })
}

fn source_date(entry: &Value) -> u64 {
    number(entry, "source_date").unwrap_or_default()
}

#[derive(Clone, Copy, Debug)]
struct AnimeEntry {
    matches: Matches,
    episodes: Option<u32>,
}

fn anime_entry(video: &Video, anime: &Value) -> AnimeEntry {
    AnimeEntry {
        matches: verified_matches(video, anime),
        episodes: number(anime, "total_episodes")
            .and_then(|count| u32::try_from(count).ok())
            .filter(|count| *count > 0),
    }
}

fn verified_matches(video: &Video, anime: &Value) -> Matches {
    let mut matches = match video.kind {
        Kind::Movie => Matches::of(&MOVIE_MATCHES),
        Kind::Episode => Matches::of(&EPISODE_MATCHES),
    };
    let released = anime.get("release_year").and_then(Value::as_u64);
    if video
        .year
        .filter(|year| *year > 0)
        .is_some_and(|year| released == Some(u64::from(year)))
    {
        matches.insert(Match::Year);
    }
    matches
}

fn lists_no_language(entry: &Value) -> bool {
    entry
        .get("sublangs")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
}

fn torrents(language: Language, entries: &[Value]) -> Vec<Torrent> {
    let (mut listed, mut unlisted): (Vec<&Value>, Vec<&Value>) = entries
        .iter()
        .filter(|entry| {
            entry.get("state").and_then(Value::as_str) == Some(COMPLETED)
                && (has_language(entry, language) || lists_no_language(entry))
        })
        .partition(|entry| has_language(entry, language));
    listed.sort_by_key(|entry| Reverse(source_date(entry)));
    unlisted.sort_by_key(|entry| Reverse(source_date(entry)));
    listed
        .iter()
        .chain(&unlisted)
        .take(MOST_TORRENTS)
        .filter_map(|entry| {
            let id = text(entry.get("id"));
            is_path_part(&id).then(|| Torrent {
                id,
                storage: if is_set(entry.get("animetosho")) {
                    ANIMETOSHO_STORAGE_PATH
                } else {
                    NATIVE_STORAGE_PATH
                },
                name: text(entry.get("name")),
            })
        })
        .collect()
}

fn is_word(letter: char) -> bool {
    letter.is_alphanumeric() || letter == WORD_JOINER
}

fn tokens(text: &str) -> HashSet<&str> {
    let parts: Vec<&str> = text.split(|letter: char| !is_word(letter)).collect();
    let last = parts.len().saturating_sub(1);
    parts
        .iter()
        .enumerate()
        .filter(|(index, part)| !part.is_empty() || *index == 0 || *index == last)
        .map(|(_, part)| *part)
        .collect()
}

#[allow(clippy::cast_precision_loss)]
fn overlap(candidate: &str, reference: &str) -> f64 {
    let candidate = tokens(candidate);
    let reference = tokens(reference);
    let shared = candidate.intersection(&reference).count();
    shared as f64 / candidate.len() as f64
}

fn without_extension(name: &str) -> &str {
    VIDEO_EXTENSIONS
        .iter()
        .find_map(|extension| {
            let start = name.len().checked_sub(extension.len())?;
            let ending = name.get(start..)?;
            ending
                .eq_ignore_ascii_case(extension)
                .then(|| &name[..start])
        })
        .unwrap_or(name)
}

fn filename(file: &Value) -> String {
    text(file.get("filename"))
}

fn matching_files<'a>(
    video: &Video,
    files: &'a [Value],
    reference: &str,
    episodes: Option<u32>,
) -> Vec<&'a Value> {
    if files.len() <= 1 {
        return files.iter().collect();
    }
    if video.kind == Kind::Movie {
        let reference = without_extension(reference).to_lowercase();
        let mut best: Option<(&Value, f64)> = None;
        for file in files {
            let score = overlap(&filename(file).to_lowercase(), &reference);
            if best.is_none_or(|(_, known)| score > known) {
                best = Some((file, score));
            }
        }
        return best.map(|(file, _)| file).into_iter().collect();
    }
    let guessed: Vec<(&Value, Release)> = files
        .iter()
        .map(|file| (file, Release::guess(&filename(file), Kind::Episode)))
        .collect();
    let in_season = |release: &Release| {
        release.seasons.is_empty()
            || video
                .season
                .is_none_or(|season| release.seasons.contains(&season))
    };
    let strict: Vec<&(&Value, Release)> = guessed
        .iter()
        .filter(|(_, release)| in_season(release))
        .collect();
    let matched = numbered_files(video, &strict, episodes, Numbering::Wanted);
    if !matched.is_empty() || video.season == Some(SPECIALS_SEASON) {
        return matched;
    }
    let mut named = guessed
        .iter()
        .map(|(_, release)| release)
        .filter(|release| !release.episodes.is_empty())
        .map(|release| release.seasons.as_slice());
    let one_season = match named.next() {
        Some(&[season]) if named.all(|seasons| seasons == [season]) => Some(season),
        _ => None,
    };
    let Some(season) = one_season else {
        return matched;
    };
    let numbering = if video.season.is_some_and(|wanted| season < wanted) {
        Numbering::Joined
    } else {
        Numbering::Split
    };
    let all: Vec<&(&Value, Release)> = guessed.iter().collect();
    numbered_files(video, &all, episodes, numbering)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Numbering {
    Wanted,
    Joined,
    Split,
}

fn numbered_files<'a>(
    video: &Video,
    usable: &[&(&'a Value, Release)],
    episodes: Option<u32>,
    numbering: Numbering,
) -> Vec<&'a Value> {
    let numbers: Vec<u32> = usable
        .iter()
        .flat_map(|(_, release)| release.episodes.iter().copied())
        .collect();
    let count = |wanted: u32| numbers.iter().filter(|number| **number == wanted).count();
    let beyond_entry = episodes.is_some_and(|total| numbers.iter().any(|number| *number > total));
    let entry_number = match numbering {
        Numbering::Wanted => video.anidb_episode,
        Numbering::Joined | Numbering::Split => video.anidb_episode.or(video.episode),
    };
    let continuous = beyond_entry
        && matches!(
            (entry_number, video.absolute_episode),
            (Some(anidb), Some(absolute))
                if anidb != absolute && count(absolute) > 0 && count(anidb) <= count(absolute)
        );
    let both_present = matches!(
        (entry_number, video.absolute_episode),
        (Some(anidb), Some(absolute)) if anidb != absolute && count(anidb) > 0 && count(absolute) > 0
    );
    if numbering == Numbering::Joined && episodes.is_none() && both_present {
        return Vec::new();
    }
    let relative = video.episode.filter(|_| numbering == Numbering::Wanted);
    let joined = numbering == Numbering::Joined && beyond_entry;
    let order = if continuous || joined {
        [video.absolute_episode, entry_number, relative]
    } else {
        [entry_number, video.absolute_episode, relative]
    };
    order
        .into_iter()
        .flatten()
        .find_map(|number| {
            let files: Vec<&Value> = usable
                .iter()
                .filter(|(_, release)| release.episodes.contains(&number))
                .map(|(file, _)| *file)
                .collect();
            (!files.is_empty()).then_some(files)
        })
        .unwrap_or_default()
}

fn is_uncached(info: &Value) -> bool {
    match info.get("cached") {
        Some(Value::Bool(cached)) => !cached,
        Some(cached) => cached.as_f64() == Some(0.0),
        None => false,
    }
}

fn attachment_id(attachment: &Value) -> Option<u64> {
    let id = attachment.get("id")?;
    id.as_u64()
        .or_else(|| id.as_str().and_then(|text| text.trim().parse().ok()))
        .filter(|id| *id > 0)
}

fn named_code(name: &str) -> Option<Code> {
    let name = name.trim().to_lowercase();
    let language = if ENGLISH_NAMES.contains(&name.as_str()) {
        Language::En
    } else if GERMAN_NAMES.contains(&name.as_str()) {
        Language::De
    } else {
        return None;
    };
    Some(Code {
        language,
        plain: true,
    })
}

fn track_code(code: Option<&str>, name: &str) -> Option<Code> {
    match code.map(str::trim) {
        Some(code) if !code.is_empty() && !code.eq_ignore_ascii_case(UNDETERMINED) => code_of(code),
        _ => named_code(name),
    }
}

fn track_of(attachment: &Value, language: Language) -> Option<Track> {
    if attachment.get("type").and_then(Value::as_u64) != Some(SUBTITLE_ATTACHMENT) {
        return None;
    }
    let empty = Value::Null;
    let info = attachment
        .get("info")
        .filter(|info| !is_falsy(info))
        .unwrap_or(&empty);
    if is_uncached(info) {
        return None;
    }
    let name = info.get("name").and_then(Value::as_str).unwrap_or_default();
    let code = track_code(info.get("lang").and_then(Value::as_str), name)?;
    if is_set(info.get("forced")) || found(&SIGNS, name) {
        return None;
    }
    if !code.plain || code.language != language {
        return None;
    }
    let codec = info
        .get("codec")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    if !SUBTITLE_CODECS.contains(&codec.as_str()) {
        return None;
    }
    Some(Track {
        attachment: attachment_id(attachment)?,
        hearing_impaired: found(&HEARING_IMPAIRED, name),
    })
}

fn candidates_of(
    query: &Query<'_>,
    torrent: &Torrent,
    detail: &Value,
    entry: AnimeEntry,
    seen: &mut HashSet<String>,
) -> Vec<Candidate> {
    let files = detail
        .get("files")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut found = Vec::new();
    for file in matching_files(query.video, files, &torrent.name, entry.episodes) {
        let release = if torrent.name.is_empty() {
            filename(file)
        } else {
            torrent.name.clone()
        };
        let attachments = file
            .get("attachments")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for track in attachments
            .iter()
            .filter_map(|attachment| track_of(attachment, query.language))
        {
            let id = format!(
                "{}{ID_SEPARATOR}{}{ID_SEPARATOR}{}",
                torrent.id, torrent.storage, track.attachment
            );
            if !seen.insert(id.clone()) {
                continue;
            }
            found.push(Candidate {
                source: SourceName::TsukiHime,
                id,
                language: query.language,
                hearing_impaired: track.hearing_impaired,
                forced: false,
                releases: Some(release.clone())
                    .filter(|release| !release.is_empty())
                    .into_iter()
                    .collect(),
                resolutions: Vec::new(),
                matches: entry.matches,
                hash_verifiable: false,
            });
        }
    }
    found
}

fn storage_url(base: &str, id: &str) -> Option<String> {
    let mut parts = id.splitn(3, ID_SEPARATOR);
    let (torrent, storage, attachment) = (parts.next()?, parts.next()?, parts.next()?);
    let storage = [NATIVE_STORAGE_PATH, ANIMETOSHO_STORAGE_PATH]
        .into_iter()
        .find(|known| *known == storage)?;
    if !is_path_part(torrent) || !attachment.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let attachment: u64 = attachment.parse().ok()?;
    Some(format!("{base}/{storage}/{attachment:08X}/{attachment}.xz"))
}

fn refusal_pause(status: StatusCode, header: Option<Duration>) -> Option<Duration> {
    (status != StatusCode::OK).then(|| header.map_or(FAILED_PAUSE, |wait| wait.max(FAILED_PAUSE)))
}

impl Api {
    fn noticed<T>(&self, result: Result<T, Error>) -> Result<T, Error> {
        if let Err(error) = &result
            && error.is_source_failure()
        {
            self.limits.pause(FAILED_PAUSE);
        }
        result
    }

    async fn send(&self, counted: bool, url: &str) -> Result<Response, Error> {
        let request = || self.client.get(url);
        let sent = if counted {
            self.limits.download_once(request).await
        } else {
            self.limits.request_once(request).await
        };
        let response = self.noticed(sent)?;
        let status = response.status();
        if !counted && status == StatusCode::NOT_FOUND {
            return Ok(response);
        }
        let header = retry_after(response.headers(), SystemTime::now());
        if let Some(pause) = refusal_pause(status, header) {
            self.limits.pause(pause);
            return Err(Error::Status(status));
        }
        Ok(response)
    }

    async fn fetch_json(self: Arc<Self>, path: String) -> Result<(Option<Value>, u64), Error> {
        let path = path.as_str();
        let url = format!("{}{path}", self.base);
        let response = self.send(false, &url).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok((None, 0));
        }
        let bytes = self.noticed(
            response
                .bytes_limited(LONGEST_ANSWER_BYTES)
                .await
                .map_err(Error::from),
        )?;
        match serde_json::from_slice(&bytes) {
            Ok(value) => Ok((Some(value), bytes.len() as u64)),
            Err(_) => {
                self.limits.pause(FAILED_PAUSE);
                Err(Error::Response(INVALID_ANSWER))
            }
        }
    }
}

impl TsukiHime {
    pub fn new(settings: &SubtitleSource) -> Result<Self, Error> {
        Ok(Self {
            api: Arc::new(Api {
                client: Anonymous::new(Persona::SubtitleManager(SubtitleHeaders::ProductOnly))?,
                base: settings.url,
                storage_base: settings
                    .storage_url
                    .ok_or(Error::Response(NO_STORAGE_ADDRESS))?,
                limits: Limits::new(settings.limits),
            }),
            answers: Answers::new(MOST_KEPT_ANSWER_BYTES),
        })
    }

    async fn json(&self, path: &str, lifetime: Duration) -> Result<Answer, Error> {
        let fetching = Arc::clone(&self.api).fetch_json(path.to_owned());
        self.answers.get_or_fetch(path, lifetime, fetching).await
    }

    async fn find(&self, query: &Query<'_>) -> Result<Vec<Candidate>, Error> {
        let started = Instant::now();
        let video = query.video;
        let lookup = match video.kind {
            Kind::Episode => video
                .ids
                .anidb
                .map(|anidb| format!("/animes/anidb/{anidb}")),
            Kind::Movie => video
                .ids
                .anilist
                .map(|anilist| format!("/animes/anilist/{anilist}")),
        };
        let Some(lookup) = lookup else {
            return Ok(Vec::new());
        };
        let found_anime = self.json(&lookup, ANSWER_LIFETIME).await?;
        let Some(anime) = found_anime
            .as_ref()
            .as_ref()
            .filter(|anime| !is_falsy(anime))
        else {
            return Ok(Vec::new());
        };
        let id = text(anime.get("id"));
        if !is_path_part(&id) {
            return Ok(Vec::new());
        }
        let path = match video.kind {
            Kind::Episode => {
                let Some(episode) = video.anidb_episode.or(video.episode) else {
                    return Ok(Vec::new());
                };
                format!("/animes/{id}/episodes/{episode}")
            }
            Kind::Movie => format!("/animes/{id}"),
        };
        let listing = self.json(&path, LISTING_LIFETIME).await?;
        let entries = match listing.as_ref() {
            Some(Value::Object(map)) => match map.get("results") {
                Some(Value::Array(entries)) => entries.as_slice(),
                _ => &[],
            },
            _ => &[],
        };
        let torrents = torrents(query.language, entries);
        let ends = started + SEARCH_DEADLINE.mul_f64(DETAILS_SHARE_OF_DEADLINE);
        let details = join_all(
            torrents
                .iter()
                .map(|torrent| {
                    let path = format!("/torrents/{}", torrent.id);
                    let detail: BoxFuture<'_, Option<Result<Answer, Error>>> =
                        Box::pin(async move {
                            timeout_at(ends, self.json(&path, ANSWER_LIFETIME))
                                .await
                                .ok()
                        });
                    detail
                })
                .collect(),
        )
        .await;
        let entry = anime_entry(video, anime);
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        let mut failure = None;
        let mut cut = false;
        for (torrent, detail) in torrents.iter().zip(details) {
            match detail {
                Some(Ok(answer)) => {
                    if let Some(detail) = answer.as_ref() {
                        found.extend(candidates_of(query, torrent, detail, entry, &mut seen));
                    }
                }
                Some(Err(error)) => {
                    failure.get_or_insert(error);
                }
                None => cut = true,
            }
        }
        match failure {
            Some(error) if found.is_empty() => Err(error),
            None if cut && found.is_empty() => Err(Error::TimedOut),
            _ => Ok(found),
        }
    }

    async fn fetch(&self, candidate: &Candidate, video: &Video) -> Result<Subtitle, Error> {
        let url =
            storage_url(self.api.storage_base, &candidate.id).ok_or(Error::Response(INVALID_ID))?;
        let response = self.api.send(true, &url).await?;
        let bytes = self.api.noticed(
            response
                .bytes_limited(u64::try_from(LONGEST_TEXT_BYTES).unwrap_or(u64::MAX))
                .await
                .map_err(Error::from),
        )?;
        if !is_xz(&bytes) {
            self.api.limits.pause(FAILED_PAUSE);
            return Err(Error::Archive(UNKNOWN_ARCHIVE));
        }
        read_download(&bytes, video).inspect_err(|error| {
            if matches!(error, Error::Archive(_)) {
                self.api.limits.pause(FAILED_PAUSE);
            }
        })
    }
}

impl Provider for TsukiHime {
    fn name(&self) -> SourceName {
        SourceName::TsukiHime
    }

    fn paused_for(&self) -> Duration {
        self.api.limits.paused_for()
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
    use crate::video::Ids;

    fn episode() -> Video {
        Video {
            kind: Kind::Episode,
            series: "Sintel Stories".to_owned(),
            year: Some(2015),
            season: Some(2),
            episode: Some(3),
            anidb_episode: Some(15),
            ids: Ids {
                anidb: Some(101),
                ..Ids::default()
            },
            ..Video::default()
        }
    }

    fn query(video: &Video, language: Language) -> Query<'_> {
        Query {
            video,
            language,
            hearing_impaired: false,
        }
    }

    fn torrent(name: &str) -> Torrent {
        Torrent {
            id: "7".to_owned(),
            storage: NATIVE_STORAGE_PATH,
            name: name.to_owned(),
        }
    }

    #[test]
    fn language_codes_are_read_like_babelfish() {
        let plain = |language| {
            Some(Code {
                language,
                plain: true,
            })
        };
        let regional = |language| {
            Some(Code {
                language,
                plain: false,
            })
        };
        assert_eq!(code_of("en"), plain(Language::En));
        assert_eq!(code_of(" ENG "), plain(Language::En));
        assert_eq!(code_of("ger"), plain(Language::De));
        assert_eq!(code_of("deu"), plain(Language::De));
        assert_eq!(code_of("en_US"), regional(Language::En));
        assert_eq!(code_of("de-Latn"), regional(Language::De));
        assert_eq!(code_of("ger-de"), None);
        assert_eq!(code_of("en-419"), None);
        assert_eq!(code_of("pt-br"), None);
        assert_eq!(code_of("English"), plain(Language::En));
        assert_eq!(code_of("german"), None);
        assert_eq!(code_of(""), None);
    }

    #[test]
    fn completed_torrents_with_the_language_are_kept_newest_first() {
        let entries = vec![
            json!({"id": 1, "state": "completed", "sublangs": ["eng"], "name": "[Old] A - 15",
                "source_date": 10}),
            json!({"id": 2, "state": "pending", "sublangs": ["eng"], "name": "[New] A - 15"}),
            json!({"id": 3, "state": "completed", "sublangs": ["de"], "name": "[De] A - 15"}),
            json!({"id": 4, "state": "completed", "sublangs": ["en-US", "ja"],
                "name": "[New] A - 15", "source_date": "20", "animetosho": true}),
            json!({"id": "../5", "state": "completed", "sublangs": ["en"]}),
        ];
        let kept = torrents(Language::En, &entries);
        assert_eq!(
            kept,
            [
                Torrent {
                    id: "4".to_owned(),
                    storage: ANIMETOSHO_STORAGE_PATH,
                    name: "[New] A - 15".to_owned(),
                },
                Torrent {
                    id: "1".to_owned(),
                    storage: NATIVE_STORAGE_PATH,
                    name: "[Old] A - 15".to_owned(),
                },
            ]
        );
        let many: Vec<Value> = (1..30)
            .map(|id| json!({"id": id, "state": "completed", "sublangs": ["en"]}))
            .collect();
        assert_eq!(torrents(Language::En, &many).len(), MOST_TORRENTS);
        let unnamed_first = [
            vec![json!({"id": 0, "state": "completed", "sublangs": ["en"]})],
            many,
        ]
        .concat();
        assert_eq!(
            torrents(Language::En, &unnamed_first).len(),
            MOST_TORRENTS - 1
        );
    }

    #[test]
    fn entries_without_listed_languages_follow_the_listed_ones() {
        let entries = vec![
            json!({"id": 11, "state": "completed", "sublangs": [], "name": "[Erai] A - 15",
                "source_date": 50}),
            json!({"id": 12, "state": "completed", "sublangs": ["en", "de"],
                "name": "[Erai] A - 01~24", "source_date": 40}),
            json!({"id": 13, "state": "completed", "name": "[Other] A - 15", "source_date": 60}),
            json!({"id": 14, "state": "completed", "sublangs": ["en"], "name": "[En] A - 15",
                "source_date": 70}),
            json!({"id": 15, "state": "pending", "sublangs": [], "name": "[Late] A - 15"}),
            json!({"id": 16, "state": "completed", "sublangs": ["de"], "name": "[De] A - 15",
                "source_date": 10}),
        ];
        let ids = |language| -> Vec<String> {
            torrents(language, &entries)
                .into_iter()
                .map(|torrent| torrent.id)
                .collect()
        };
        assert_eq!(ids(Language::De), ["12", "16", "13", "11"]);
        assert_eq!(ids(Language::En), ["14", "12", "13", "11"]);
        let listed: Vec<Value> = (100..130)
            .map(|id| json!({"id": id, "state": "completed", "sublangs": ["de"]}))
            .collect();
        let crowded = torrents(Language::De, &[entries.clone(), listed].concat());
        assert_eq!(crowded.len(), MOST_TORRENTS);
        assert!(
            crowded
                .iter()
                .all(|torrent| torrent.id != "11" && torrent.id != "13")
        );
    }

    #[test]
    fn each_usable_track_becomes_a_candidate() {
        let video = episode();
        let detail = json!({"files": [
            {"filename": "[Group] Sintel Stories - 14 (1080p).mkv", "attachments": [
                {"type": 1, "id": 900, "info": {"lang": "eng", "codec": "ASS", "name": "English"}}]},
            {"filename": "[Group] Sintel Stories - 15 (1080p).mkv", "attachments": [
                {"type": 2, "id": 901, "info": {"lang": "eng", "codec": "ass"}},
                {"type": 1, "id": 902, "info": {"lang": "eng", "codec": "ass", "name": "Signs & Songs"}},
                {"type": 1, "id": 903, "info": {"lang": "eng", "codec": "ass", "cached": 0}},
                {"type": 1, "id": 904, "info": {"lang": "eng", "codec": "pgs", "name": "English"}},
                {"type": 1, "id": 905, "info": {"lang": "eng", "codec": "ass", "name": "English [SDH]"}},
                {"type": 1, "id": 906, "info": {"lang": "en-US", "codec": "ass", "name": "English"}},
                {"type": 1, "id": 907, "info": {"lang": "eng", "codec": "ass", "forced": 1}},
                {"type": 1, "id": "908", "info": {"lang": "en", "codec": "srt", "name": "English",
                    "forced": 0, "cached": 1}}]}
        ]});
        let entry = AnimeEntry {
            matches: verified_matches(&video, &json!({"release_year": 2015})),
            episodes: None,
        };
        let mut seen = HashSet::new();
        let found = candidates_of(
            &query(&video, Language::En),
            &torrent("[Group] Sintel Stories - 15"),
            &detail,
            entry,
            &mut seen,
        );
        let ids: Vec<&str> = found
            .iter()
            .map(|candidate| candidate.id.as_str())
            .collect();
        assert_eq!(ids, ["7:attach:905", "7:attach:908"]);
        assert!(found[0].hearing_impaired && !found[1].hearing_impaired);
        assert_eq!(found[1].releases, ["[Group] Sintel Stories - 15"]);
        assert_eq!(
            found[1].matches,
            Matches::of(&[Match::Series, Match::Season, Match::Episode, Match::Year])
        );
        let again = candidates_of(
            &query(&video, Language::En),
            &torrent(""),
            &detail,
            entry,
            &mut seen,
        );
        assert!(again.is_empty());
        let unnamed = candidates_of(
            &query(&video, Language::En),
            &torrent(""),
            &detail,
            entry,
            &mut HashSet::new(),
        );
        assert_eq!(
            unnamed[0].releases,
            ["[Group] Sintel Stories - 15 (1080p).mkv"]
        );
        assert!(
            candidates_of(
                &query(&video, Language::De),
                &torrent(""),
                &detail,
                entry,
                &mut HashSet::new()
            )
            .is_empty()
        );
    }

    #[test]
    fn an_undetermined_track_is_known_by_its_name() {
        let video = episode();
        let detail = json!({"files": [
            {"filename": "[Group] Sintel Stories - 15 [1080p][Multiple Subtitle].mkv", "attachments": [
                {"type": 1, "id": 910, "info": {"lang": "und", "codec": "ASS", "name": "Deutsch"}},
                {"type": 1, "id": 911, "info": {"lang": "und", "codec": "ASS", "name": "English"}},
                {"type": 1, "id": 912, "info": {"lang": "und", "codec": "ASS", "name": "Espa\u{f1}ol (Espa\u{f1}a)"}},
                {"type": 1, "id": 913, "info": {"lang": " UND ", "codec": "ass", "name": " german "}},
                {"type": 1, "id": 914, "info": {"codec": "ass", "name": "German"}},
                {"type": 1, "id": 915, "info": {"lang": "", "codec": "ass", "name": "Deutsch"}},
                {"type": 1, "id": 916, "info": {"lang": "jpn", "codec": "ass", "name": "Deutsch"}},
                {"type": 1, "id": 917, "info": {"lang": "und", "codec": "ass", "name": "Deutsch (Deutschland)"}},
                {"type": 1, "id": 918, "info": {"lang": "und", "codec": "ass", "name": "Deutsch [Forced]"}},
                {"type": 1, "id": 919, "info": {"lang": "und", "codec": "ass"}},
                {"type": 1, "id": 920, "info": {"lang": "und", "codec": "ass", "name": "Deutsch", "forced": 1}}]}
        ]});
        let entry = AnimeEntry {
            matches: verified_matches(&video, &json!({})),
            episodes: None,
        };
        let ids = |language| -> Vec<String> {
            candidates_of(
                &query(&video, language),
                &torrent("[Group] Sintel Stories - 01~24"),
                &detail,
                entry,
                &mut HashSet::new(),
            )
            .into_iter()
            .map(|candidate| candidate.id)
            .collect()
        };
        assert_eq!(
            ids(Language::De),
            [
                "7:attach:910",
                "7:attach:913",
                "7:attach:914",
                "7:attach:915"
            ]
        );
        assert_eq!(ids(Language::En), ["7:attach:911"]);
    }

    #[test]
    fn an_episode_always_has_the_year_and_a_movie_only_the_same_year() {
        let video = episode();
        let episode_matches = verified_matches(&video, &json!({"release_year": 2014}));
        assert!(episode_matches.contains(Match::Year));
        let movie = Video {
            kind: Kind::Movie,
            year: Some(2015),
            ..Video::default()
        };
        assert!(!verified_matches(&movie, &json!({"release_year": 2014})).contains(Match::Year));
        assert!(verified_matches(&movie, &json!({"release_year": 2015})).contains(Match::Year));
        assert_eq!(
            anime_entry(&movie, &json!({"total_episodes": 0})).episodes,
            None
        );
        assert_eq!(
            anime_entry(&movie, &json!({"total_episodes": "12"})).episodes,
            Some(12)
        );
    }

    #[test]
    fn a_continuous_batch_uses_the_absolute_number() {
        let video = Video {
            season: Some(2),
            episode: Some(3),
            anidb_episode: Some(3),
            absolute_episode: Some(15),
            ..episode()
        };
        let mut files: Vec<Value> = (1..=24)
            .map(|number| json!({"filename": format!("[Group] Sintel Stories - {number:02}.mkv")}))
            .collect();
        files.push(json!({"filename": "[Group] Sintel Stories - 15v2.mkv"}));
        let chosen = |episodes| -> Vec<String> {
            matching_files(&video, &files, "", episodes)
                .into_iter()
                .map(filename)
                .collect()
        };
        assert_eq!(
            chosen(Some(12)),
            [
                "[Group] Sintel Stories - 15.mkv",
                "[Group] Sintel Stories - 15v2.mkv"
            ]
        );
        assert_eq!(chosen(Some(24)), ["[Group] Sintel Stories - 03.mkv"]);
        assert_eq!(chosen(None), ["[Group] Sintel Stories - 03.mkv"]);
    }

    #[test]
    fn a_split_season_is_found_by_the_anidb_number_without_extras() {
        let video = Video {
            season: Some(1),
            episode: Some(13),
            anidb_episode: Some(1),
            absolute_episode: Some(13),
            ..episode()
        };
        let files = vec![
            json!({"filename": "Sintel.Stories.S02E01.mkv"}),
            json!({"filename": "Sintel.Stories.S02E02.mkv"}),
            json!({"filename": "Sintel.Stories.S01.NCOP.mkv"}),
        ];
        let chosen: Vec<String> = matching_files(&video, &files, "", None)
            .into_iter()
            .map(filename)
            .collect();
        assert_eq!(chosen, ["Sintel.Stories.S02E01.mkv"]);
    }

    #[test]
    fn files_without_a_season_win_and_a_mixed_pack_has_no_fallback() {
        let video = Video {
            season: Some(2),
            episode: Some(3),
            anidb_episode: Some(3),
            absolute_episode: Some(15),
            ..episode()
        };
        let files = vec![
            json!({"filename": "Sintel.Stories.S01E03.mkv"}),
            json!({"filename": "[Group] Sintel Stories 2nd Season - 03.mkv"}),
        ];
        let chosen: Vec<String> = matching_files(&video, &files, "", Some(12))
            .into_iter()
            .map(filename)
            .collect();
        assert_eq!(chosen, ["[Group] Sintel Stories 2nd Season - 03.mkv"]);
        let later = Video {
            episode: Some(10),
            anidb_episode: Some(10),
            absolute_episode: Some(22),
            ..video
        };
        let mut files: Vec<Value> = (1..=12)
            .map(|number| json!({"filename": format!("Sintel.Stories.S01E{number:02}.mkv")}))
            .collect();
        files.extend((1..=8).map(|number| {
            json!({"filename": format!("[Group] Sintel Stories 2nd Season - {number:02}.mkv")})
        }));
        assert!(matching_files(&later, &files, "", Some(12)).is_empty());
    }

    #[test]
    fn a_special_does_not_use_the_files_of_a_season() {
        let special = Video {
            season: Some(SPECIALS_SEASON),
            episode: Some(1),
            anidb_episode: Some(1),
            absolute_episode: None,
            ..episode()
        };
        let files = vec![
            json!({"filename": "Sintel.Stories.S01E01.mkv"}),
            json!({"filename": "Sintel.Stories.S01E02.mkv"}),
            json!({"filename": "[Group] Sintel Stories - OVA.mkv"}),
        ];
        assert!(matching_files(&special, &files, "", None).is_empty());
    }

    #[test]
    fn a_number_repeated_in_the_batch_is_not_taken_as_continuous() {
        let video = Video {
            season: Some(2),
            episode: Some(2),
            anidb_episode: Some(2),
            absolute_episode: Some(15),
            ..episode()
        };
        let files: Vec<Value> = [("A", 13), ("B", 13), ("C", 25)]
            .into_iter()
            .flat_map(|(group, count)| {
                (1..=count).map(move |number| {
                    json!({"filename": format!("[{group}] Sintel Stories - {number:02}.mkv")})
                })
            })
            .collect();
        let chosen: Vec<String> = matching_files(&video, &files, "", Some(13))
            .into_iter()
            .map(filename)
            .collect();
        assert_eq!(
            chosen,
            [
                "[A] Sintel Stories - 02.mkv",
                "[B] Sintel Stories - 02.mkv",
                "[C] Sintel Stories - 02.mkv"
            ]
        );
    }

    #[test]
    fn a_movie_uses_the_file_most_like_its_release() {
        let video = Video {
            kind: Kind::Movie,
            ..Video::default()
        };
        let files = vec![
            json!({"filename": "Extras.Making.Of.mkv"}),
            json!({"filename": "Sintel.2010.1080p.BluRay.x264-GROUP.mkv"}),
            json!({"filename": "Sintel.2010.1080p.BluRay.x264-GROUP.mkv"}),
        ];
        let chosen = matching_files(&video, &files, "Sintel.2010.1080p.BluRay.x264-GROUP", None);
        assert_eq!(chosen.len(), 1);
        assert!(std::ptr::eq(chosen[0], &files[1]));
        assert_eq!(
            without_extension("Sintel.2010.1080p.MKV"),
            "Sintel.2010.1080p"
        );
        assert_eq!(without_extension("x264-GROUP"), "x264-GROUP");
        assert_eq!(tokens("a..b."), HashSet::from(["a", "b", ""]));
        assert_eq!(tokens(""), HashSet::from([""]));
        assert_eq!(tokens("[a] b"), HashSet::from(["", "a", "b"]));
        assert_eq!(tokens("a..b"), HashSet::from(["a", "b"]));
        assert!((overlap("a.b", "b.c") - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn a_batch_gives_only_the_files_of_the_episode() {
        let names =
            |chosen: Vec<&Value>| -> Vec<String> { chosen.into_iter().map(filename).collect() };
        let mut video = episode();
        let files = vec![
            json!({"filename": "[Group] Other - 01.mkv"}),
            json!({"filename": "[Group] Other - 02.mkv"}),
        ];
        assert!(matching_files(&video, &files, "", None).is_empty());
        let single = vec![json!({"filename": "[Group] Sintel Stories.mkv"})];
        assert_eq!(matching_files(&video, &single, "", None).len(), 1);
        let files = vec![
            json!({"filename": "[Group] Sintel Stories - 03.mkv"}),
            json!({"filename": "[Group] Sintel Stories - 04.mkv"}),
        ];
        assert_eq!(
            names(matching_files(&video, &files, "", None)),
            ["[Group] Sintel Stories - 03.mkv"]
        );
        video.anidb_episode = None;
        video.episode = Some(1);
        video.absolute_episode = Some(4);
        assert_eq!(
            names(matching_files(&video, &files, "", None)),
            ["[Group] Sintel Stories - 04.mkv"]
        );
    }

    #[test]
    fn the_anidb_number_wins_over_the_other_numbers() {
        let video = Video {
            season: Some(2),
            episode: Some(1),
            anidb_episode: Some(62),
            absolute_episode: Some(62),
            ..episode()
        };
        let files = vec![
            json!({"filename": "[Group] Sintel Stories - 001.mkv"}),
            json!({"filename": "[Group] Sintel Stories - 062.mkv"}),
        ];
        let chosen: Vec<String> = matching_files(&video, &files, "", None)
            .into_iter()
            .map(filename)
            .collect();
        assert_eq!(chosen, ["[Group] Sintel Stories - 062.mkv"]);
    }

    #[test]
    fn a_joined_season_is_found_by_the_absolute_number() {
        let video = Video {
            season: Some(2),
            episode: Some(3),
            anidb_episode: Some(3),
            absolute_episode: Some(15),
            ..episode()
        };
        let mut files: Vec<Value> = (1..=24)
            .map(|number| json!({"filename": format!("Sintel.Stories.S01E{number:02}.mkv")}))
            .collect();
        files.push(json!({"filename": "Sintel.Stories.S01E03.REPACK.mkv"}));
        let chosen = |episodes| -> Vec<String> {
            matching_files(&video, &files, "", episodes)
                .into_iter()
                .map(filename)
                .collect()
        };
        assert_eq!(chosen(Some(12)), ["Sintel.Stories.S01E15.mkv"]);
        assert!(chosen(None).is_empty());
        let searched_by_episode = Video {
            anidb_episode: None,
            ..video.clone()
        };
        assert!(matching_files(&searched_by_episode, &files, "", None).is_empty());
        let only_absolute = Video {
            anidb_episode: None,
            episode: None,
            ..video.clone()
        };
        let chosen: Vec<String> = matching_files(&only_absolute, &files, "", None)
            .into_iter()
            .map(filename)
            .collect();
        assert_eq!(chosen, ["Sintel.Stories.S01E15.mkv"]);
    }

    #[test]
    fn a_split_season_of_unknown_size_uses_the_anidb_number() {
        let video = Video {
            season: Some(1),
            episode: Some(13),
            anidb_episode: Some(1),
            absolute_episode: Some(13),
            ..episode()
        };
        let files: Vec<Value> = (1..=13)
            .map(|number| json!({"filename": format!("Sintel.Stories.S02E{number:02}.mkv")}))
            .collect();
        let chosen: Vec<String> = matching_files(&video, &files, "", None)
            .into_iter()
            .map(filename)
            .collect();
        assert_eq!(chosen, ["Sintel.Stories.S02E01.mkv"]);
    }

    #[test]
    fn a_long_sequel_entry_named_as_its_first_season_uses_the_anidb_number() {
        let video = Video {
            season: Some(2),
            episode: Some(3),
            anidb_episode: Some(3),
            absolute_episode: Some(15),
            ..episode()
        };
        let files: Vec<Value> = (1..=24)
            .map(|number| json!({"filename": format!("Sintel.Stories.S01E{number:02}.mkv")}))
            .collect();
        let chosen: Vec<String> = matching_files(&video, &files, "", Some(24))
            .into_iter()
            .map(filename)
            .collect();
        assert_eq!(chosen, ["Sintel.Stories.S01E03.mkv"]);
    }

    #[test]
    fn copies_in_two_qualities_are_still_a_continuous_batch() {
        let video = Video {
            season: Some(2),
            episode: Some(3),
            anidb_episode: Some(3),
            absolute_episode: Some(15),
            ..episode()
        };
        let files: Vec<Value> = ["1080p", "720p"]
            .into_iter()
            .flat_map(|quality| {
                (1..=24).map(move |number| {
                    json!({"filename": format!("[Group] Sintel Stories - {number:02} [{quality}].mkv")})
                })
            })
            .collect();
        let chosen: Vec<String> = matching_files(&video, &files, "", Some(12))
            .into_iter()
            .map(filename)
            .collect();
        assert_eq!(
            chosen,
            [
                "[Group] Sintel Stories - 15 [1080p].mkv",
                "[Group] Sintel Stories - 15 [720p].mkv"
            ]
        );
    }

    #[test]
    fn a_season_without_the_entry_number_gives_no_file() {
        let video = Video {
            season: Some(2),
            episode: Some(1),
            anidb_episode: Some(62),
            absolute_episode: Some(62),
            ..episode()
        };
        let files: Vec<Value> = (1..=61)
            .map(|number| json!({"filename": format!("Sintel.Stories.S01E{number:02}.mkv")}))
            .collect();
        assert!(matching_files(&video, &files, "", None).is_empty());
    }

    #[test]
    fn a_file_of_another_season_is_not_used() {
        let video = Video {
            anidb_episode: None,
            ..episode()
        };
        let files = vec![
            json!({"filename": "Sintel.Stories.S01E03.mkv"}),
            json!({"filename": "Sintel.Stories.S02E03.mkv"}),
        ];
        let chosen: Vec<String> = matching_files(&video, &files, "", None)
            .into_iter()
            .map(filename)
            .collect();
        assert_eq!(chosen, ["Sintel.Stories.S02E03.mkv"]);
    }

    #[test]
    fn a_source_without_a_storage_address_is_refused() {
        let settings = crabby_config::SubtitleSource {
            storage_url: None,
            ..crabby_config::subtitles::TSUKIHIME
        };
        assert!(matches!(
            TsukiHime::new(&settings),
            Err(Error::Response(NO_STORAGE_ADDRESS))
        ));
    }

    #[test]
    fn the_storage_url_follows_the_attachment_id() {
        let base = "https://storage.tsukihime.org";
        assert_eq!(
            storage_url(base, "7:attach:906").as_deref(),
            Some("https://storage.tsukihime.org/attach/0000038A/906.xz")
        );
        assert_eq!(
            storage_url(base, "7:tosho/attach:16").as_deref(),
            Some("https://storage.tsukihime.org/tosho/attach/00000010/16.xz")
        );
        assert_eq!(storage_url(base, "7:other:16"), None);
        assert_eq!(storage_url(base, "7:attach:+16"), None);
        assert_eq!(storage_url(base, "../7:attach:16"), None);
        assert_eq!(storage_url(base, "7:attach"), None);
        assert_eq!(
            storage_url("https://mirror.example.org/tsuki", "7:attach:16").as_deref(),
            Some("https://mirror.example.org/tsuki/attach/00000010/16.xz")
        );
    }

    #[test]
    fn refusals_pause_like_bazarr() {
        assert_eq!(refusal_pause(StatusCode::OK, None), None);
        assert_eq!(
            refusal_pause(StatusCode::NOT_FOUND, None),
            Some(FAILED_PAUSE)
        );
        assert_eq!(refusal_pause(StatusCode::FOUND, None), Some(FAILED_PAUSE));
        assert_eq!(
            refusal_pause(
                StatusCode::SERVICE_UNAVAILABLE,
                Some(Duration::from_secs(7200))
            ),
            Some(Duration::from_secs(7200))
        );
        assert_eq!(
            refusal_pause(StatusCode::TOO_MANY_REQUESTS, Some(Duration::from_secs(5))),
            Some(FAILED_PAUSE)
        );
        assert_eq!(
            refusal_pause(
                StatusCode::TOO_MANY_REQUESTS,
                Some(Duration::from_secs(7200))
            ),
            Some(Duration::from_secs(7200))
        );
    }
}
