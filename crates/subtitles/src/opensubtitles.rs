use std::sync::Arc;
use std::time::{Duration, Instant};

use crabby_config::credentials::{OpenSubtitlesLogin, Secret};
use crabby_config::{Language, SubtitleSource};
use crabby_egress::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use crabby_egress::{
    Credentialed, Method, Placement, Request, Response, StatusCode, SubtitleHeaders,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::Error;
use crate::decode::{LONGEST_TEXT_BYTES, Subtitle};
use crate::limits::Limits;
use crate::matches::{Match, Matches};
use crate::service::{BoxFuture, Candidate, Provider, Query, SourceName, read_download};
use crate::video::{Kind, Video};

const KEY_HEADER: &str = "Api-Key";
const VIP_BASE: &str = "https://vip-api.opensubtitles.com/api/v1";
const VIP_PREFIX: &str = "vip";
const DOWNLOAD_BASE: &str = "https://www.opensubtitles.com/download/";
const SCHEME_END: &str = "://";
const JSON: &str = "application/json";
const SUBTITLE_FORMAT: &str = "srt";
const AI_TRANSLATED: &str = "ai_translated";
const EXCLUDE: &str = "exclude";
const IMDB_PREFIX: char = 't';
const IMDB_PADDING: char = '0';
const TOKEN_LIFETIME: Duration = Duration::from_secs(12 * 3600);
const QUOTA_PAUSE: Duration = Duration::from_secs(6 * 3600);
const ERROR_PAUSE: Duration = Duration::from_secs(60);
const LOGIN_FAILED_PAUSE: Duration = Duration::from_secs(12 * 3600);
const REFUSED_PAUSE: Duration = Duration::from_secs(12 * 3600);
const THROTTLED_PAUSE: Duration = Duration::from_secs(10 * 60);
const LOGIN_INVALID: &str = "the login answer is not valid";
const SEARCH_INVALID: &str = "the search answer is not valid";
const DOWNLOAD_INVALID: &str = "the download answer is not valid";
const ANSWER_ERRORS: [&str; 3] = [LOGIN_INVALID, SEARCH_INVALID, DOWNLOAD_INVALID];
const MESSAGE: &str = "message";
const REFUSAL_INVALID: &str = "the refusal is not valid";
const MALFORMED_REFUSAL_PAUSE: Duration = Duration::from_secs(10 * 60);
const LONGEST_ANSWER_BYTES: u64 = 4 * 1024 * 1024;
const LOGIN_ATTEMPTS: usize = 2;

#[derive(Serialize)]
struct LoginBody<'a> {
    username: &'a str,
    password: &'a str,
}

#[derive(Serialize)]
struct DownloadBody<'a> {
    file_id: u64,
    sub_format: &'a str,
}

#[derive(Deserialize)]
struct LoginAnswer {
    token: String,
    #[serde(default)]
    base_url: String,
}

#[derive(Deserialize)]
struct DownloadAnswer {
    link: String,
    #[serde(default)]
    remaining: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) struct SearchAnswer {
    #[serde(default)]
    data: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    attributes: Attributes,
}

#[derive(Deserialize)]
struct Attributes {
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    hearing_impaired: bool,
    #[serde(default)]
    foreign_parts_only: bool,
    #[serde(default)]
    ai_translated: bool,
    #[serde(default)]
    machine_translated: bool,
    #[serde(default)]
    moviehash_match: bool,
    #[serde(default)]
    release: Option<String>,
    #[serde(default)]
    feature_details: Features,
    #[serde(default)]
    files: Vec<File>,
}

#[derive(Default, Deserialize)]
struct Features {
    #[serde(default)]
    year: Value,
    #[serde(default)]
    imdb_id: Option<u64>,
    #[serde(default)]
    parent_imdb_id: Option<u64>,
    #[serde(default)]
    season_number: Option<u32>,
    #[serde(default)]
    episode_number: Option<u32>,
}

#[derive(Deserialize)]
struct File {
    file_id: u64,
}

struct Session {
    token: Secret,
    server: &'static str,
    vip: bool,
    started: Instant,
}

struct QuotaEnd<'a> {
    limits: &'a Limits,
    spent: bool,
}

impl Drop for QuotaEnd<'_> {
    fn drop(&mut self) {
        if self.spent {
            self.limits.end_downloads_for(QUOTA_PAUSE);
        }
    }
}

pub struct OpenSubtitles {
    client: Credentialed,
    username: Secret,
    password: Secret,
    base: &'static str,
    limits: Limits,
    session: Mutex<Option<Arc<Session>>>,
}

async fn read_json<T: serde::de::DeserializeOwned>(
    response: Response,
    invalid: &'static str,
) -> Result<T, Error> {
    let bytes = response.bytes_limited(LONGEST_ANSWER_BYTES).await?;
    serde_json::from_slice(&bytes).map_err(|_| Error::Response(invalid))
}

fn host(url: &str) -> &str {
    let rest = url.split_once(SCHEME_END).map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or_default()
}

pub(crate) fn imdb_number(id: &str) -> Option<u64> {
    let lower = id.to_ascii_lowercase();
    lower
        .trim_start_matches(IMDB_PREFIX)
        .trim_start_matches(IMDB_PADDING)
        .parse()
        .ok()
        .filter(|number| *number > 0)
}

pub(crate) fn search_parameters(
    video: &Video,
    language: Language,
) -> Option<Vec<(&'static str, String)>> {
    let mut parameters = vec![
        (AI_TRANSLATED, EXCLUDE.to_owned()),
        ("languages", language.code().to_owned()),
    ];
    let imdb = video.ids.imdb.as_deref().and_then(imdb_number);
    if let Some(imdb) = imdb {
        parameters.push(("imdb_id", imdb.to_string()));
    }
    match video.kind {
        Kind::Episode => {
            let series = video.ids.series_imdb.as_deref().and_then(imdb_number);
            let tmdb = video.ids.tmdb.filter(|_| series.is_none());
            if imdb.is_none() && series.is_none() && tmdb.is_none() {
                return None;
            }
            if let Some(episode) = video.episode.filter(|episode| *episode > 0) {
                parameters.push(("episode_number", episode.to_string()));
            }
            if let Some(season) = video.season.filter(|season| *season > 0) {
                parameters.push(("season_number", season.to_string()));
            }
            if let Some(series) = series {
                parameters.push(("parent_imdb_id", series.to_string()));
            } else if let Some(tmdb) = tmdb {
                parameters.push(("parent_tmdb_id", tmdb.to_string()));
            }
        }
        Kind::Movie => {
            if imdb.is_none() {
                parameters.push(("tmdb_id", video.ids.tmdb?.to_string()));
            }
        }
    }
    parameters.sort_by_key(|(name, _)| *name);
    Some(parameters)
}

fn year(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|year| u32::try_from(year).ok())
        .or_else(|| value.as_str().and_then(|year| year.trim().parse().ok()))
}

fn language(code: &str) -> Option<Language> {
    Language::ALL
        .iter()
        .find(|known| known.code().eq_ignore_ascii_case(code))
        .copied()
}

pub(crate) fn candidates(video: &Video, answer: SearchAnswer) -> Vec<Candidate> {
    let series = video.ids.series_imdb.as_deref().and_then(imdb_number);
    let imdb = video.ids.imdb.as_deref().and_then(imdb_number);
    answer
        .data
        .into_iter()
        .filter_map(|item| {
            let attributes = item.attributes;
            let forced = attributes.foreign_parts_only && !attributes.hearing_impaired;
            if forced || attributes.ai_translated || attributes.machine_translated {
                return None;
            }
            let language = language(attributes.language.as_deref()?)?;
            let file = attributes.files.first()?;
            let features = &attributes.feature_details;
            let imdb_match = (series.is_some() && features.parent_imdb_id == series)
                || (imdb.is_some() && features.imdb_id == imdb);
            let release = attributes.release.unwrap_or_default();
            let mut matches = Matches::EMPTY;
            match video.kind {
                Kind::Episode => {
                    matches.insert(Match::Series);
                    if video.season == features.season_number {
                        matches.insert(Match::Season);
                    }
                    if video.episode == features.episode_number {
                        matches.insert(Match::Episode);
                    }
                    if imdb_match {
                        matches.insert(Match::SeriesImdbId);
                    }
                }
                Kind::Movie => {
                    matches.insert(Match::Title);
                    if imdb_match {
                        matches.insert(Match::ImdbId);
                    }
                }
            }
            if imdb_match || video.year == year(&features.year) {
                matches.insert(Match::Year);
            }
            if attributes.moviehash_match {
                matches.insert(Match::Hash);
            }
            Some(Candidate {
                source: SourceName::OpenSubtitles,
                id: file.file_id.to_string(),
                language,
                hearing_impaired: attributes.hearing_impaired,
                forced,
                releases: vec![release],
                matches,
                resolutions: Vec::new(),
                hash_verifiable: true,
            })
        })
        .collect()
}

impl OpenSubtitles {
    pub fn new(settings: &SubtitleSource, login: OpenSubtitlesLogin) -> Result<Self, Error> {
        let OpenSubtitlesLogin {
            api_key,
            username,
            password,
        } = login;
        let client = Credentialed::subtitles(
            &[settings.url, VIP_BASE, DOWNLOAD_BASE],
            api_key,
            Placement::Header(KEY_HEADER),
            SubtitleHeaders::Replaced,
        )?;
        Ok(Self {
            client,
            username,
            password,
            base: settings.url,
            limits: Limits::new(settings.limits),
            session: Mutex::new(None),
        })
    }

    fn server_for(&self, base_url: &str) -> &'static str {
        if base_url == host(VIP_BASE) {
            VIP_BASE
        } else {
            self.base
        }
    }

    async fn checked(&self, response: Response) -> Result<Option<Response>, Error> {
        match response.status() {
            StatusCode::OK => Ok(Some(response)),
            StatusCode::UNAUTHORIZED => Ok(None),
            StatusCode::NOT_ACCEPTABLE => {
                self.limits.end_downloads_for(QUOTA_PAUSE);
                Err(Error::QuotaReached)
            }
            StatusCode::BAD_REQUEST => {
                let answer: Result<Value, Error> = read_json(response, REFUSAL_INVALID).await;
                self.limits.pause(match answer {
                    Ok(answer) if answer.get(MESSAGE).is_some() => REFUSED_PAUSE,
                    Ok(_) => MALFORMED_REFUSAL_PAUSE,
                    Err(_) => ERROR_PAUSE,
                });
                Err(Error::Status(StatusCode::BAD_REQUEST))
            }
            StatusCode::BAD_GATEWAY => {
                self.limits.pause(THROTTLED_PAUSE);
                Err(Error::Status(StatusCode::BAD_GATEWAY))
            }
            status => {
                self.limits.pause(ERROR_PAUSE);
                Err(Error::Status(status))
            }
        }
    }

    async fn login(&self) -> Result<Session, Error> {
        let url = format!("{}/login", self.base);
        let body = LoginBody {
            username: self.username.expose(),
            password: self.password.expose(),
        };
        let response = self
            .limits
            .request(|| self.client.post(&url)?.python_json(&body))
            .await?;
        let Some(response) = self.checked(response).await? else {
            self.limits.pause(LOGIN_FAILED_PAUSE);
            return Err(Error::Status(StatusCode::UNAUTHORIZED));
        };
        let answer: LoginAnswer = read_json(response, LOGIN_INVALID).await?;
        Ok(Session {
            vip: answer.base_url.starts_with(VIP_PREFIX),
            server: self.server_for(&answer.base_url),
            token: Secret::from(answer.token),
            started: Instant::now(),
        })
    }

    async fn session(&self) -> Result<Arc<Session>, Error> {
        let mut current = self.session.lock().await;
        if let Some(session) = current.as_ref()
            && session.started.elapsed() < TOKEN_LIFETIME
        {
            return Ok(Arc::clone(session));
        }
        let session = Arc::new(self.login().await?);
        *current = Some(Arc::clone(&session));
        Ok(session)
    }

    async fn forget(&self, used: &Arc<Session>) {
        let mut current = self.session.lock().await;
        if current
            .as_ref()
            .is_some_and(|session| Arc::ptr_eq(session, used))
        {
            *current = None;
        }
    }

    fn tokened<'a>(
        &'a self,
        session: &'a Session,
        method: Method,
        url: &str,
    ) -> Result<Request<'a>, crabby_egress::Error> {
        if session.vip {
            self.client.with_session(method, url, &session.token)
        } else {
            self.client.with_token(method, url, &session.token)
        }
    }

    fn plain<'a>(
        &'a self,
        session: &'a Session,
        method: Method,
        url: &str,
    ) -> Result<Request<'a>, crabby_egress::Error> {
        let request = if session.vip {
            self.client.with_session(method, url, &session.token)?
        } else {
            self.client.request(method, url)?
        };
        request.header(CONTENT_TYPE, HeaderValue::from_static(JSON))
    }

    async fn find(&self, query: &Query<'_>) -> Result<Vec<Candidate>, Error> {
        let Some(parameters) = search_parameters(query.video, query.language) else {
            return Ok(Vec::new());
        };
        for _ in 0..LOGIN_ATTEMPTS {
            let session = self.session().await?;
            let url = format!("{}/subtitles", session.server);
            let response = self
                .limits
                .request(|| {
                    Ok(parameters.iter().fold(
                        self.plain(&session, Method::GET, &url)?,
                        |request, (name, value)| request.query(name, value),
                    ))
                })
                .await?;
            match self.checked(response).await? {
                Some(response) => {
                    let answer: SearchAnswer = read_json(response, SEARCH_INVALID).await?;
                    return Ok(candidates(query.video, answer));
                }
                None => self.forget(&session).await,
            }
        }
        self.limits.pause(LOGIN_FAILED_PAUSE);
        Err(Error::Status(StatusCode::UNAUTHORIZED))
    }

    async fn link(&self, file_id: u64) -> Result<(Arc<Session>, String, bool), Error> {
        let body = DownloadBody {
            file_id,
            sub_format: SUBTITLE_FORMAT,
        };
        let mut taken = false;
        for _ in 0..LOGIN_ATTEMPTS {
            let session = self.session().await?;
            if !taken {
                self.limits.take_download()?;
                taken = true;
            }
            let url = format!("{}/download", session.server);
            let response = self
                .limits
                .request(|| {
                    self.tokened(&session, Method::POST, &url)?
                        .header(ACCEPT, HeaderValue::from_static(JSON))?
                        .python_json(&body)
                })
                .await?;
            match self.checked(response).await? {
                Some(response) => {
                    let answer: DownloadAnswer = read_json(response, DOWNLOAD_INVALID).await?;
                    let spent = answer.remaining.is_some_and(|remaining| remaining <= 0);
                    return Ok((session, answer.link, spent));
                }
                None => self.forget(&session).await,
            }
        }
        self.limits.pause(LOGIN_FAILED_PAUSE);
        Err(Error::Status(StatusCode::UNAUTHORIZED))
    }

    async fn fetch(&self, candidate: &Candidate, video: &Video) -> Result<Subtitle, Error> {
        let file_id = candidate
            .id
            .parse()
            .map_err(|_| Error::Response("the file id is not a number"))?;
        let (session, link, spent) = self.link(file_id).await?;
        let _quota = QuotaEnd {
            limits: &self.limits,
            spent,
        };
        let response = self
            .limits
            .request(|| self.plain(&session, Method::GET, &link))
            .await?;
        let Some(response) = self.checked(response).await? else {
            self.forget(&session).await;
            return Err(Error::Status(StatusCode::UNAUTHORIZED));
        };
        let bytes = response
            .bytes_limited(u64::try_from(LONGEST_TEXT_BYTES).unwrap_or(u64::MAX))
            .await?;
        if bytes.is_empty() {
            return Err(Error::Response("the download is empty"));
        }
        read_download(&bytes, video)
    }

    fn noticed(&self, error: &Error) {
        let from_source = match error {
            Error::Response(reason) => ANSWER_ERRORS.contains(reason),
            Error::Egress(error) => matches!(
                error,
                crabby_egress::Error::Transport(_)
                    | crabby_egress::Error::TooLarge(_)
                    | crabby_egress::Error::Truncated
                    | crabby_egress::Error::Status(_)
            ),
            _ => false,
        };
        if from_source {
            self.limits.pause(ERROR_PAUSE);
        }
    }
}

impl Provider for OpenSubtitles {
    fn name(&self) -> SourceName {
        SourceName::OpenSubtitles
    }

    fn paused_for(&self) -> Duration {
        self.limits.paused_for()
    }

    fn search<'a>(&'a self, query: &'a Query<'a>) -> BoxFuture<'a, Result<Vec<Candidate>, Error>> {
        Box::pin(async move {
            self.find(query)
                .await
                .inspect_err(|error| self.noticed(error))
        })
    }

    fn download<'a>(
        &'a self,
        candidate: &'a Candidate,
        video: &'a Video,
    ) -> BoxFuture<'a, Result<Subtitle, Error>> {
        Box::pin(async move {
            self.fetch(candidate, video)
                .await
                .inspect_err(|error| self.noticed(error))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guess::Release;
    use crate::video::Ids;

    const SEARCH_ANSWER: &str = r#"{
        "total_count": 6,
        "data": [
            {"id": "1", "type": "subtitle", "attributes": {
                "language": "en", "hearing_impaired": false, "foreign_parts_only": false,
                "ai_translated": false, "machine_translated": false,
                "release": "Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP",
                "feature_details": {"year": 2010, "parent_imdb_id": 101, "imdb_id": 202,
                    "season_number": 1, "episode_number": 2},
                "files": [{"file_id": 11, "cd_number": 1, "file_name": "a.srt"}]}},
            {"id": "2", "type": "subtitle", "attributes": {
                "language": "en", "hearing_impaired": false, "foreign_parts_only": true,
                "release": "forced", "feature_details": {},
                "files": [{"file_id": 12}]}},
            {"id": "3", "type": "subtitle", "attributes": {
                "language": "en", "ai_translated": true, "release": "ai",
                "feature_details": {}, "files": [{"file_id": 13}]}},
            {"id": "4", "type": "subtitle", "attributes": {
                "language": "pt-BR", "release": "other language",
                "feature_details": {}, "files": [{"file_id": 14}]}},
            {"id": "5", "type": "subtitle", "attributes": {
                "language": "en", "release": "no file", "feature_details": {}, "files": []}},
            {"id": "6", "type": "subtitle", "attributes": {
                "language": "EN", "hearing_impaired": true, "foreign_parts_only": true,
                "release": "Sintel.Stories.S01E03.720p.HDTV-OTHER",
                "feature_details": {"year": "2011", "parent_imdb_id": 999,
                    "season_number": 1, "episode_number": 3},
                "files": [{"file_id": 16}]}}
        ]
    }"#;

    fn episode() -> Video {
        Video {
            kind: Kind::Episode,
            series: "Sintel Stories".to_owned(),
            season: Some(1),
            episode: Some(2),
            year: Some(2010),
            ids: Ids {
                series_imdb: Some("tt0000101".to_owned()),
                tmdb: Some(7),
                ..Ids::default()
            },
            release: Release::guess(
                "Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP",
                Kind::Episode,
            ),
            ..Video::default()
        }
    }

    fn names(parameters: &[(&'static str, String)]) -> Vec<String> {
        parameters
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect()
    }

    #[test]
    fn imdb_ids_lose_their_prefix_and_padding() {
        assert_eq!(imdb_number("tt0000101"), Some(101));
        assert_eq!(imdb_number("TT1234567"), Some(1_234_567));
        assert_eq!(imdb_number("tt0000000"), None);
        assert_eq!(imdb_number(""), None);
    }

    #[test]
    fn episode_parameters_are_sorted_like_bazarr() {
        let video = episode();
        let parameters = search_parameters(&video, Language::En).expect("parameters");
        assert_eq!(
            names(&parameters),
            [
                "ai_translated=exclude",
                "episode_number=2",
                "languages=en",
                "parent_imdb_id=101",
                "season_number=1",
            ]
        );
        let mut special = episode();
        special.season = Some(0);
        special.ids.series_imdb = None;
        let parameters = search_parameters(&special, Language::De).expect("parameters");
        assert_eq!(
            names(&parameters),
            [
                "ai_translated=exclude",
                "episode_number=2",
                "languages=de",
                "parent_tmdb_id=7",
            ]
        );
        special.ids.tmdb = None;
        assert!(search_parameters(&special, Language::De).is_none());
    }

    #[test]
    fn movie_parameters_use_the_imdb_id_or_the_tmdb_id() {
        let mut movie = Video {
            kind: Kind::Movie,
            title: "Sintel".to_owned(),
            ids: Ids {
                imdb: Some("tt1727587".to_owned()),
                tmdb: Some(45745),
                ..Ids::default()
            },
            ..Video::default()
        };
        let parameters = search_parameters(&movie, Language::En).expect("parameters");
        assert_eq!(
            names(&parameters),
            ["ai_translated=exclude", "imdb_id=1727587", "languages=en"]
        );
        movie.ids.imdb = None;
        let parameters = search_parameters(&movie, Language::En).expect("parameters");
        assert_eq!(
            names(&parameters),
            ["ai_translated=exclude", "languages=en", "tmdb_id=45745"]
        );
        movie.ids.tmdb = None;
        assert!(search_parameters(&movie, Language::En).is_none());
    }

    #[test]
    fn the_search_answer_gives_usable_candidates_with_their_matches() {
        let video = episode();
        let answer: SearchAnswer = serde_json::from_str(SEARCH_ANSWER).expect("an answer");
        let found = candidates(&video, answer);
        let ids: Vec<&str> = found
            .iter()
            .map(|candidate| candidate.id.as_str())
            .collect();
        assert_eq!(ids, ["11", "16"]);
        let exact = &found[0];
        assert_eq!(exact.language, Language::En);
        assert!(exact.hash_verifiable);
        assert_eq!(
            exact.matches,
            Matches::of(&[
                Match::Series,
                Match::Season,
                Match::Episode,
                Match::SeriesImdbId,
                Match::Year,
            ])
        );
        let other = &found[1];
        assert!(other.hearing_impaired);
        assert!(!other.forced);
        assert_eq!(other.matches, Matches::of(&[Match::Series, Match::Season]));
    }

    #[test]
    fn the_exact_episode_ranks_first() {
        let video = episode();
        let answer: SearchAnswer = serde_json::from_str(SEARCH_ANSWER).expect("an answer");
        let query = Query {
            video: &video,
            language: Language::En,
            hearing_impaired: false,
        };
        let prepared = crate::service::prepare(candidates(&video, answer), video.kind);
        let ranked = crate::service::rank(&query, &prepared, 0);
        assert_eq!(
            ranked.first().map(|scored| scored.candidate.id.as_str()),
            Some("11")
        );
    }
}
