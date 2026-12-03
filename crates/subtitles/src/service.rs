use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use crabby_config::Language;
use tokio::time::{Instant, timeout};

use crate::Error;
use crate::decode::{self, Subtitle};
use crate::guess::{
    Guessed, Release, group_inside, guessed_lines, guessed_matches, guessed_names,
    updated_guessed_matches,
};
use crate::matches::{Match, Matches};
use crate::score::{Score, compute, minimum};
use crate::video::{Kind, Video};

const FORCED_MARK: &str = "forced";
const MAC_FOLDER: &str = "__MACOSX/";
const MAC_RESOURCE_PREFIX: &str = "._";
const DOWNLOAD_TRIES: usize = 4;
const DOWNLOAD_DEADLINES: u32 = 2;
const SHORTEST_TRY_PARTS: u32 = 2;
const EPISODE_NEEDS: Matches = Matches::of(&[Match::Season, Match::Episode]);
const IDENTIFYING: Matches = Matches::of(&[
    Match::Year,
    Match::ImdbId,
    Match::SeriesImdbId,
    Match::TvdbId,
    Match::SeriesTvdbId,
]);
const YEAR_TOLERANCE: u32 = 1;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceName {
    OpenSubtitles,
    Subdl,
    SubSource,
    Gestdown,
    TsukiHime,
}

impl SourceName {
    pub const ALL: [Self; 5] = [
        Self::OpenSubtitles,
        Self::Subdl,
        Self::SubSource,
        Self::Gestdown,
        Self::TsukiHime,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::OpenSubtitles => "OpenSubtitles.com",
            Self::Subdl => "SubDL",
            Self::SubSource => "SubSource",
            Self::Gestdown => "Gestdown",
            Self::TsukiHime => "TsukiHime",
        }
    }

    const fn updates_matches(self) -> bool {
        matches!(self, Self::Subdl | Self::SubSource | Self::Gestdown)
    }

    const fn finds_groups_inside(self) -> bool {
        matches!(self, Self::Gestdown)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Query<'a> {
    pub video: &'a Video,
    pub language: Language,
    pub hearing_impaired: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub source: SourceName,
    pub id: String,
    pub language: Language,
    pub hearing_impaired: bool,
    pub forced: bool,
    pub releases: Vec<String>,
    pub resolutions: Vec<u32>,
    pub matches: Matches,
    pub hash_verifiable: bool,
}

pub trait Provider: Send + Sync {
    fn name(&self) -> SourceName;

    fn paused_for(&self) -> Duration;

    fn search<'a>(&'a self, query: &'a Query<'a>) -> BoxFuture<'a, Result<Vec<Candidate>, Error>>;

    fn download<'a>(
        &'a self,
        candidate: &'a Candidate,
        video: &'a Video,
    ) -> BoxFuture<'a, Result<Subtitle, Error>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub candidate: Candidate,
    kind: Kind,
    guessed: Vec<Guessed>,
}

impl Prepared {
    pub fn new(candidate: Candidate, kind: Kind) -> Self {
        let guessed = guessed_of(&candidate, kind);
        Self {
            candidate,
            kind,
            guessed,
        }
    }
}

fn guessed_of(candidate: &Candidate, kind: Kind) -> Vec<Guessed> {
    if candidate.source.updates_matches() {
        guessed_lines(&candidate.releases, kind)
    } else {
        guessed_names(&candidate.releases, kind)
    }
}

pub fn prepare(candidates: Vec<Candidate>, kind: Kind) -> Vec<Prepared> {
    candidates
        .into_iter()
        .map(|candidate| Prepared::new(candidate, kind))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scored {
    pub candidate: Candidate,
    pub matches: Matches,
    pub score: Score,
}

#[derive(Debug, Default)]
pub struct Found {
    pub scored: Vec<Scored>,
    pub failures: Vec<(SourceName, Error)>,
}

#[derive(Debug, Default)]
pub struct Collected {
    pub candidates: Vec<Candidate>,
    pub failures: Vec<(SourceName, Error)>,
}

#[derive(Debug)]
pub struct Downloaded {
    pub scored: Scored,
    pub subtitle: Subtitle,
    pub failures: Vec<(SourceName, Error)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thresholds {
    pub deadline: Duration,
    pub minimum_episode_percent: u32,
    pub minimum_movie_percent: u32,
}

impl Thresholds {
    pub fn from_settings() -> Self {
        Self {
            deadline: crabby_config::subtitles::SEARCH_DEADLINE,
            minimum_episode_percent: crabby_config::subtitles::MINIMUM_SCORE_EPISODE,
            minimum_movie_percent: crabby_config::subtitles::MINIMUM_SCORE_MOVIE,
        }
    }

    pub fn minimum(self, kind: Kind) -> u32 {
        let percent = match kind {
            Kind::Episode => self.minimum_episode_percent,
            Kind::Movie => self.minimum_movie_percent,
        };
        minimum(kind, percent)
    }
}

pub struct Service {
    providers: Vec<Box<dyn Provider>>,
    thresholds: Thresholds,
}

pub(crate) async fn join_all<'a, T>(mut futures: Vec<BoxFuture<'a, T>>) -> Vec<T> {
    let mut results: Vec<Option<T>> = futures.iter().map(|_| None).collect();
    poll_fn(|context| {
        let mut waiting = false;
        for (future, result) in futures.iter_mut().zip(results.iter_mut()) {
            if result.is_some() {
                continue;
            }
            match future.as_mut().poll(context) {
                Poll::Ready(value) => *result = Some(value),
                Poll::Pending => waiting = true,
            }
        }
        if waiting {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    results.into_iter().flatten().collect()
}

fn evaluate(query: &Query<'_>, prepared: &Prepared) -> (Matches, Score) {
    let video = query.video;
    let candidate = &prepared.candidate;
    let fresh;
    let guessed = if prepared.kind == video.kind {
        &prepared.guessed
    } else {
        fresh = guessed_of(candidate, video.kind);
        &fresh
    };
    let releases = if candidate.source.updates_matches() {
        updated_guessed_matches(video, guessed)
    } else {
        guessed_matches(video, guessed, false)
    };
    let mut matches = candidate.matches.union(releases);
    if candidate.source.finds_groups_inside()
        && !matches.contains(Match::ReleaseGroup)
        && group_inside(video, &candidate.releases)
    {
        matches.insert(Match::ReleaseGroup);
    }
    if video
        .release
        .resolution
        .is_some_and(|resolution| candidate.resolutions.contains(&resolution))
    {
        matches.insert(Match::Resolution);
    }
    let score = compute(
        matches,
        candidate.hash_verifiable,
        video,
        Some(query.hearing_impaired),
        candidate.hearing_impaired,
    );
    (matches, score)
}

fn matches_the_episode(matches: Matches, candidate: &Candidate) -> bool {
    let unverifiable_hash = matches.contains(Match::Hash) && !candidate.hash_verifiable;
    unverifiable_hash
        || (matches.contains_all(EPISODE_NEEDS)
            && (matches.contains(Match::Series) || matches.contains(Match::ImdbId)))
}

fn matches_the_movie(matches: Matches, candidate: &Candidate) -> bool {
    let unverifiable_hash = matches.contains(Match::Hash) && !candidate.hash_verifiable;
    unverifiable_hash || matches.contains(Match::Title) || matches.contains(Match::ImdbId)
}

fn of_another_year(video: &Video, prepared: &Prepared) -> bool {
    let Some(year) = video.year else {
        return false;
    };
    let identified = prepared.candidate.matches.intersection(IDENTIFYING) != Matches::EMPTY;
    let mut years = prepared
        .guessed
        .iter()
        .filter_map(|guessed| guessed.release().year);
    let fits = |found: u32| found.abs_diff(year) <= YEAR_TOLERANCE;
    !identified && years.clone().any(|found| !fits(found)) && !years.any(fits)
}

pub fn rank<'a>(
    query: &Query<'_>,
    candidates: impl IntoIterator<Item = &'a Prepared>,
    least: u32,
) -> Vec<Scored> {
    let episode = query.video.kind == Kind::Episode;
    let mut scored: Vec<Scored> = candidates
        .into_iter()
        .filter(|prepared| {
            prepared.candidate.language == query.language && !prepared.candidate.forced
        })
        .filter_map(|prepared| {
            let (matches, score) = evaluate(query, prepared);
            (score.total >= least
                && (!episode || matches_the_episode(matches, &prepared.candidate)))
            .then(|| Scored {
                candidate: prepared.candidate.clone(),
                matches,
                score,
            })
        })
        .collect();
    scored.sort_by(|left, right| {
        (right.score.total, right.score.without_hash)
            .cmp(&(left.score.total, left.score.without_hash))
    });
    scored
}

fn episode_entry(names: &[String], video: &Video) -> Option<usize> {
    let episode = video.episode?;
    let guesses: Vec<Release> = names
        .iter()
        .map(|name| Release::guess(name, Kind::Episode))
        .collect();
    let seasonless = |wanted: Option<u32>| {
        guesses.iter().position(|guess| {
            guess.seasons.is_empty()
                && wanted.is_some_and(|wanted| guess.episodes.contains(&wanted))
        })
    };
    guesses
        .iter()
        .position(|guess| {
            guess.episodes.contains(&episode)
                && video
                    .season
                    .is_some_and(|season| guess.seasons.contains(&season))
        })
        .or_else(|| seasonless(video.absolute_episode))
        .or_else(|| {
            (video.absolute_episode.is_none() || video.season == Some(1))
                .then(|| seasonless(Some(episode)))
                .flatten()
        })
}

fn is_forced_name(name: &str) -> bool {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    stem.to_ascii_lowercase()
        .trim_end_matches(|letter: char| !letter.is_alphanumeric())
        .strip_suffix(FORCED_MARK)
        .is_some_and(|before| {
            before
                .chars()
                .next_back()
                .is_none_or(|letter| !letter.is_alphanumeric())
        })
}

fn is_mac_resource(name: &str) -> bool {
    let base = name.rsplit_once('/').map_or(name, |(_, base)| base);
    name.starts_with(MAC_FOLDER)
        || name.contains(&format!("/{MAC_FOLDER}"))
        || base.starts_with(MAC_RESOURCE_PREFIX)
}

pub fn read_download(bytes: &[u8], video: &Video) -> Result<Subtitle, Error> {
    let bytes = decode::unpack(bytes)?;
    if !decode::is_zip(&bytes) {
        return decode::subtitle(&bytes);
    }
    let entries: Vec<_> = decode::zip_entries(&bytes)?
        .into_iter()
        .filter(|entry| {
            decode::is_subtitle_name(&entry.name)
                && !is_forced_name(&entry.name)
                && !is_mac_resource(&entry.name)
        })
        .collect();
    let chosen = match entries.as_slice() {
        [] => return Err(Error::Archive("the archive has no subtitle")),
        [only] => only,
        _ if video.kind == Kind::Episode => {
            let names: Vec<String> = entries.iter().map(|entry| entry.name.clone()).collect();
            let index = episode_entry(&names, video).ok_or(Error::Archive(
                "the archive has no subtitle for the episode",
            ))?;
            &entries[index]
        }
        [first, ..] => first,
    };
    decode::subtitle(&decode::zip_extract(&bytes, chosen)?)
}

impl Service {
    pub fn new(providers: Vec<Box<dyn Provider>>, thresholds: Thresholds) -> Self {
        Self {
            providers,
            thresholds,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    fn provider(&self, name: SourceName) -> Option<&dyn Provider> {
        self.providers
            .iter()
            .find(|provider| provider.name() == name)
            .map(AsRef::as_ref)
    }

    pub async fn collect(&self, query: &Query<'_>) -> Collected {
        let deadline = self.thresholds.deadline;
        let searches = self
            .providers
            .iter()
            .map(|provider| {
                let search: BoxFuture<'_, (SourceName, Result<Vec<Candidate>, Error>)> =
                    Box::pin(async move {
                        let name = provider.name();
                        let paused = provider.paused_for();
                        if paused >= deadline {
                            return (name, Err(Error::Paused(paused)));
                        }
                        let found = timeout(deadline, provider.search(query))
                            .await
                            .unwrap_or(Err(Error::TimedOut));
                        (name, found)
                    });
                search
            })
            .collect();
        let mut collected = Collected::default();
        for (name, result) in join_all(searches).await {
            match result {
                Ok(list) => collected.candidates.extend(list),
                Err(error) => collected.failures.push((name, error)),
            }
        }
        collected
    }

    pub fn is_paused(&self, source: SourceName) -> bool {
        self.provider(source)
            .is_none_or(|provider| provider.paused_for() >= self.thresholds.deadline)
    }

    pub fn rank<'a>(
        &self,
        query: &Query<'_>,
        candidates: impl IntoIterator<Item = &'a Prepared>,
    ) -> Vec<Scored> {
        rank(query, candidates, self.thresholds.minimum(query.video.kind))
    }

    pub fn rank_below<'a>(
        &self,
        query: &Query<'_>,
        candidates: impl IntoIterator<Item = &'a Prepared>,
    ) -> Vec<Scored> {
        let video = query.video;
        let same_work = candidates
            .into_iter()
            .filter(|prepared| !of_another_year(video, prepared));
        let mut ranked = rank(query, same_work, 0);
        if video.kind == Kind::Movie {
            ranked.retain(|scored| matches_the_movie(scored.matches, &scored.candidate));
        }
        ranked
    }

    pub async fn search(&self, query: &Query<'_>) -> Found {
        let collected = self.collect(query).await;
        let prepared = prepare(collected.candidates, query.video.kind);
        Found {
            scored: self.rank(query, &prepared),
            failures: collected.failures,
        }
    }

    pub async fn download(&self, scored: Vec<Scored>, video: &Video) -> Result<Downloaded, Found> {
        let deadline = self.thresholds.deadline;
        let ends = Instant::now() + deadline * DOWNLOAD_DEADLINES;
        let mut tries = 0;
        let mut failures = Vec::new();
        let mut stopped: Vec<SourceName> = Vec::new();
        for choice in scored {
            let source = choice.candidate.source;
            if stopped.contains(&source) {
                continue;
            }
            let Some(provider) = self.provider(source) else {
                stopped.push(source);
                failures.push((source, Error::UnknownSource));
                continue;
            };
            let left = ends.saturating_duration_since(Instant::now());
            if tries == DOWNLOAD_TRIES || left < deadline / SHORTEST_TRY_PARTS {
                break;
            }
            let paused = provider.paused_for();
            let result = if paused >= deadline {
                Err(Error::Paused(paused))
            } else {
                tries += 1;
                timeout(
                    deadline.min(left),
                    provider.download(&choice.candidate, video),
                )
                .await
                .unwrap_or(Err(Error::TimedOut))
            };
            match result {
                Ok(subtitle) => {
                    return Ok(Downloaded {
                        scored: choice,
                        subtitle,
                        failures,
                    });
                }
                Err(error) => {
                    if error.stops_source() {
                        stopped.push(source);
                    }
                    failures.push((source, error));
                }
            }
        }
        Err(Found {
            scored: Vec::new(),
            failures,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::decode::Format;

    const CUES: &str = "1\n00:00:01,000 --> 00:00:02,000\nHello\n";
    const ARCHIVE: &[u8] = include_bytes!("../tests/data/subtitles.zip");
    const BLOCKS_XZ: &[u8] = include_bytes!("../tests/data/blocks.srt.xz");
    const SEASONLESS: &[u8] = include_bytes!("../tests/data/seasonless.zip");

    struct Fake {
        name: SourceName,
        candidates: Vec<Candidate>,
        broken: Vec<String>,
        paused: Duration,
        delay: Duration,
        searches: AtomicUsize,
        downloads: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(name: SourceName, candidates: Vec<Candidate>) -> Self {
            Self {
                name,
                candidates,
                broken: Vec::new(),
                paused: Duration::ZERO,
                delay: Duration::ZERO,
                searches: AtomicUsize::new(0),
                downloads: Mutex::new(Vec::new()),
            }
        }
    }

    impl Provider for Fake {
        fn name(&self) -> SourceName {
            self.name
        }

        fn paused_for(&self) -> Duration {
            self.paused
        }

        fn search<'a>(
            &'a self,
            _query: &'a Query<'a>,
        ) -> BoxFuture<'a, Result<Vec<Candidate>, Error>> {
            Box::pin(async move {
                self.searches.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(self.delay).await;
                Ok(self.candidates.clone())
            })
        }

        fn download<'a>(
            &'a self,
            candidate: &'a Candidate,
            video: &'a Video,
        ) -> BoxFuture<'a, Result<Subtitle, Error>> {
            Box::pin(async move {
                self.downloads
                    .lock()
                    .expect("downloads")
                    .push(candidate.id.clone());
                if self.broken.contains(&candidate.id) {
                    return read_download(b"<html>limit</html>", video);
                }
                read_download(CUES.as_bytes(), video)
            })
        }
    }

    fn episode() -> Video {
        Video {
            kind: Kind::Episode,
            series: "Sintel Stories".to_owned(),
            season: Some(1),
            episode: Some(2),
            year: Some(2010),
            original_series: true,
            release: Release::guess(
                "Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP",
                Kind::Episode,
            ),
            ..Video::default()
        }
    }

    fn candidate(source: SourceName, id: &str, release: &str) -> Candidate {
        Candidate {
            source,
            id: id.to_owned(),
            language: Language::En,
            hearing_impaired: false,
            forced: false,
            releases: vec![release.to_owned()],
            resolutions: Vec::new(),
            matches: Matches::EMPTY,
            hash_verifiable: false,
        }
    }

    fn thresholds(deadline: Duration) -> Thresholds {
        Thresholds {
            deadline,
            minimum_episode_percent: 50,
            minimum_movie_percent: 50,
        }
    }

    fn rank_all(query: &Query<'_>, candidates: Vec<Candidate>, least: u32) -> Vec<Scored> {
        rank(query, &prepare(candidates, query.video.kind), least)
    }

    #[test]
    fn a_candidate_below_the_minimum_is_ranked_only_when_asked() {
        let service = Service::new(Vec::new(), Thresholds::from_settings());
        let video = Video {
            original_series: false,
            ..episode()
        };
        let query = query(&video);
        let mut dated = candidate(SourceName::Subdl, "dated", "Sintel.Stories.1999.S01E02");
        dated.releases.push("Sintel.Stories.S01E02.WEB".to_owned());
        let mut verified = candidate(
            SourceName::TsukiHime,
            "verified",
            "Sintel Stories (2013) - 02",
        );
        verified.matches = Matches::of(&[Match::Series, Match::Season, Match::Episode]);
        let found = prepare(
            vec![
                candidate(SourceName::TsukiHime, "weak", "Sintel.Stories.S01E02"),
                candidate(SourceName::TsukiHime, "wrong", "Sintel.Stories.S01E05"),
                candidate(SourceName::TsukiHime, "near", "Sintel.Stories.2011.S01E02"),
                dated,
            ],
            Kind::Episode,
        );
        assert!(service.rank(&query, &found).is_empty());
        let below = service.rank_below(&query, &found);
        let mut ids: Vec<&str> = below
            .iter()
            .map(|scored| scored.candidate.id.as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, ["near", "weak"]);
        let unverified = prepare(vec![verified.clone()], Kind::Episode);
        assert!(service.rank_below(&query, &unverified).is_empty());
        verified.matches.insert(Match::Year);
        let verified = prepare(vec![verified], Kind::Episode);
        assert_eq!(service.rank(&query, &verified).len(), 1);
        assert_eq!(service.rank_below(&query, &verified).len(), 1);
    }

    #[test]
    fn a_movie_below_the_minimum_must_have_the_title() {
        let service = Service::new(Vec::new(), Thresholds::from_settings());
        let video = Video {
            kind: Kind::Movie,
            title: "Sintel".to_owned(),
            year: Some(2010),
            release: Release::guess("Sintel.2010.1080p.BluRay.x264-GROUP", Kind::Movie),
            ..Video::default()
        };
        let query = query(&video);
        let titled = |id: &str, release: &str| {
            let mut found = candidate(SourceName::OpenSubtitles, id, release);
            found.matches = Matches::of(&[Match::Title]);
            found
        };
        let mut known = titled("known", "Sintel.1984.DVDRip");
        known.matches.insert(Match::ImdbId);
        let found = prepare(
            vec![
                titled("identified", "Other.Film.DVDRip"),
                titled("dated", "Sintel.1984.DVDRip"),
                candidate(SourceName::OpenSubtitles, "unknown", "Other.Film.DVDRip"),
            ],
            Kind::Movie,
        );
        assert!(service.rank(&query, &found).is_empty());
        let below = service.rank_below(&query, &found);
        let ids: Vec<&str> = below
            .iter()
            .map(|scored| scored.candidate.id.as_str())
            .collect();
        assert_eq!(ids, ["identified"]);
        let known = prepare(vec![known], Kind::Movie);
        assert_eq!(service.rank_below(&query, &known).len(), 1);
    }

    #[test]
    fn a_guess_for_another_kind_is_made_again() {
        let video = episode();
        let query = query(&video);
        let release = "Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP";
        let candidates = vec![
            candidate(SourceName::OpenSubtitles, "names", release),
            candidate(SourceName::Subdl, "lines", release),
        ];
        let fresh = rank_all(&query, candidates.clone(), 0);
        assert_eq!(rank(&query, &prepare(candidates, Kind::Movie), 0), fresh);
        assert_eq!(fresh.len(), 2);
    }

    fn query(video: &Video) -> Query<'_> {
        Query {
            video,
            language: Language::En,
            hearing_impaired: false,
        }
    }

    #[test]
    fn an_exact_episode_of_another_release_reaches_the_default_minimum() {
        let video = episode();
        let query = query(&video);
        let other = candidate(
            SourceName::TsukiHime,
            "other",
            "Sintel.Stories.S01E02.HDTV.x264-OTHER",
        );
        let default = Thresholds::from_settings().minimum(Kind::Episode);
        let ranked = rank_all(&query, vec![other.clone()], default);
        assert_eq!(ranked.len(), 1);
        let strict = Thresholds {
            minimum_episode_percent: 90,
            ..Thresholds::from_settings()
        };
        assert!(rank_all(&query, vec![other], strict.minimum(Kind::Episode)).is_empty());
    }

    #[test]
    fn ranking_follows_the_bazarr_score() {
        let video = episode();
        let query = query(&video);
        let exact = candidate(
            SourceName::Gestdown,
            "exact",
            "Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP",
        );
        let other_group = candidate(
            SourceName::Subdl,
            "group",
            "Sintel.Stories.S01E02.720p.HDTV.x264-OTHER",
        );
        let wrong_episode = candidate(
            SourceName::Subdl,
            "wrong",
            "Sintel.Stories.S01E03.1080p.WEB-DL.x264-GROUP",
        );
        let mut german = exact.clone();
        german.id = "german".to_owned();
        german.language = Language::De;
        let mut forced = exact.clone();
        forced.id = "forced".to_owned();
        forced.forced = true;
        let ranked = rank_all(
            &query,
            vec![other_group, wrong_episode, german, forced, exact],
            thresholds(Duration::from_secs(1)).minimum(Kind::Episode),
        );
        let ids: Vec<&str> = ranked
            .iter()
            .map(|scored| scored.candidate.id.as_str())
            .collect();
        assert_eq!(ids, ["exact", "group"]);
        assert_eq!(
            ranked[0].score.total,
            160 + 90 + 30 + 30 + 25 + 20 + 1 + 1 + 1 + 1
        );
        assert!(ranked[0].matches.contains(Match::ReleaseGroup));
    }

    #[test]
    fn equal_scores_keep_the_order_of_the_sources() {
        let video = episode();
        let query = query(&video);
        let release = "Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP";
        let first = candidate(SourceName::OpenSubtitles, "first", release);
        let second = candidate(SourceName::Subdl, "second", release);
        let ranked = rank_all(&query, vec![first, second], 0);
        let ids: Vec<&str> = ranked
            .iter()
            .map(|scored| scored.candidate.id.as_str())
            .collect();
        assert_eq!(ids, ["first", "second"]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_search_asks_each_source_and_skips_a_paused_one() {
        let video = episode();
        let query = query(&video);
        let release = "Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP";
        let mut slow = Fake::new(
            SourceName::Gestdown,
            vec![candidate(SourceName::Gestdown, "slow", release)],
        );
        slow.delay = Duration::from_secs(5);
        let mut late = Fake::new(
            SourceName::TsukiHime,
            vec![candidate(SourceName::TsukiHime, "late", release)],
        );
        late.delay = Duration::from_secs(20);
        let mut paused = Fake::new(
            SourceName::Subdl,
            vec![candidate(SourceName::Subdl, "paused", release)],
        );
        paused.paused = Duration::from_secs(60);
        let service = Service::new(
            vec![Box::new(slow), Box::new(late), Box::new(paused)],
            thresholds(Duration::from_secs(10)),
        );
        let start = tokio::time::Instant::now();
        let found = service.search(&query).await;
        assert_eq!(tokio::time::Instant::now() - start, Duration::from_secs(10));
        let ids: Vec<&str> = found
            .scored
            .iter()
            .map(|scored| scored.candidate.id.as_str())
            .collect();
        assert_eq!(ids, ["slow"]);
        let failed: Vec<SourceName> = found.failures.iter().map(|(name, _)| *name).collect();
        assert_eq!(failed, [SourceName::TsukiHime, SourceName::Subdl]);
        assert!(matches!(found.failures[0].1, Error::TimedOut));
        assert!(matches!(found.failures[1].1, Error::Paused(_)));
        assert!(service.is_paused(SourceName::Subdl));
        assert!(!service.is_paused(SourceName::Gestdown));
        assert!(service.is_paused(SourceName::OpenSubtitles));
    }

    #[tokio::test(start_paused = true)]
    async fn the_download_falls_back_to_the_next_candidate() {
        let video = episode();
        let query = query(&video);
        let release = "Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP";
        let mut fake = Fake::new(
            SourceName::Gestdown,
            vec![
                candidate(SourceName::Gestdown, "page", release),
                candidate(SourceName::Gestdown, "good", release),
            ],
        );
        fake.broken = vec!["page".to_owned()];
        let service = Service::new(vec![Box::new(fake)], thresholds(Duration::from_secs(10)));
        let found = service.search(&query).await;
        let downloaded = service
            .download(found.scored, &video)
            .await
            .expect("a subtitle");
        assert_eq!(downloaded.scored.candidate.id, "good");
        assert_eq!(downloaded.subtitle.format, Format::Srt);
        assert!(matches!(
            downloaded.failures.as_slice(),
            [(SourceName::Gestdown, Error::NotText)]
        ));
    }

    #[tokio::test]
    async fn a_download_without_candidates_fails() {
        let service = Service::new(Vec::new(), thresholds(Duration::from_secs(1)));
        assert!(service.is_empty());
        let video = episode();
        let failed = service
            .download(Vec::new(), &video)
            .await
            .expect_err("nothing");
        assert!(failed.failures.is_empty());
    }

    #[test]
    fn an_archive_gives_the_subtitle_of_the_episode() {
        let mut video = episode();
        let second = read_download(ARCHIVE, &video).expect("the second episode");
        assert!(second.text.contains("Second line 40"));
        video.episode = Some(1);
        let first = read_download(ARCHIVE, &video).expect("the first episode");
        assert!(first.text.contains("First line 3"));
        video.episode = Some(9);
        assert!(read_download(ARCHIVE, &video).is_err());
        video.kind = Kind::Movie;
        let any = read_download(ARCHIVE, &video).expect("the first subtitle");
        assert!(any.text.contains("First line 1"));
    }

    #[test]
    fn a_seasonless_archive_gives_the_episode_and_skips_forced_files() {
        let mut video = episode();
        let second = read_download(SEASONLESS, &video).expect("the second episode");
        assert!(second.text.contains("Episode two\r\n"), "{}", second.text);
        video.season = Some(3);
        video.absolute_episode = Some(27);
        let absolute = read_download(SEASONLESS, &video).expect("the absolute episode");
        assert!(
            absolute.text.contains("Episode twenty-seven"),
            "{}",
            absolute.text
        );
        video.kind = Kind::Movie;
        let first = read_download(SEASONLESS, &video).expect("the first file");
        assert!(first.text.contains("Episode one"), "{}", first.text);
    }

    #[tokio::test(start_paused = true)]
    async fn the_download_skips_a_stopped_source() {
        let video = episode();
        let release = "Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP";
        let mut paused = Fake::new(SourceName::Subdl, Vec::new());
        paused.paused = Duration::from_secs(60);
        let good = Fake::new(SourceName::Gestdown, Vec::new());
        let service = Service::new(
            vec![Box::new(paused), Box::new(good)],
            thresholds(Duration::from_secs(10)),
        );
        let query = query(&video);
        let ranked = rank_all(
            &query,
            vec![
                candidate(SourceName::Subdl, "first", release),
                candidate(SourceName::Subdl, "second", release),
                candidate(SourceName::Gestdown, "good", release),
            ],
            0,
        );
        let downloaded = service.download(ranked, &video).await.expect("a subtitle");
        assert_eq!(downloaded.scored.candidate.id, "good");
        assert!(matches!(
            downloaded.failures.as_slice(),
            [(SourceName::Subdl, Error::Paused(_))]
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn the_download_stops_after_a_few_tries() {
        let video = episode();
        let release = "Sintel.Stories.S01E02.1080p.WEB-DL.x264-GROUP";
        let ids: Vec<String> = (0..DOWNLOAD_TRIES + 2).map(|id| id.to_string()).collect();
        let mut broken = Fake::new(SourceName::Subdl, Vec::new());
        broken.broken.clone_from(&ids);
        let service = Service::new(vec![Box::new(broken)], thresholds(Duration::from_secs(10)));
        let query = query(&video);
        let ranked = rank_all(
            &query,
            ids.iter()
                .map(|id| candidate(SourceName::Subdl, id, release))
                .collect(),
            0,
        );
        let failed = service
            .download(ranked, &video)
            .await
            .expect_err("no subtitle");
        assert_eq!(failed.failures.len(), DOWNLOAD_TRIES);
        assert!(
            failed
                .failures
                .iter()
                .all(|(source, error)| *source == SourceName::Subdl
                    && matches!(error, Error::NotText))
        );
    }

    #[test]
    fn archive_names_of_forced_and_mac_files_are_skipped() {
        assert!(is_forced_name("Show.S01E01.forced.srt"));
        assert!(is_forced_name("Show.S01E01 [Forced].srt"));
        assert!(is_forced_name("forced.srt"));
        assert!(!is_forced_name("Enforced.srt"));
        assert!(!is_forced_name("Show.Unforced.srt"));
        assert!(is_mac_resource("__MACOSX/Show.S01E01.srt"));
        assert!(is_mac_resource("Pack/__MACOSX/Show.S01E01.srt"));
        assert!(is_mac_resource("Pack/._Show.S01E01.srt"));
        assert!(!is_mac_resource("Pack/Show.S01E01.srt"));
    }

    #[test]
    fn an_absolute_episode_not_in_the_archive_does_not_take_the_season_number() {
        let mut video = episode();
        video.season = Some(2);
        video.episode = Some(1);
        video.absolute_episode = Some(14);
        assert!(matches!(
            read_download(SEASONLESS, &video),
            Err(Error::Archive(_))
        ));
        video.season = Some(1);
        let first = read_download(SEASONLESS, &video).expect("the first episode");
        assert!(first.text.contains("Episode one"), "{}", first.text);
    }

    #[test]
    fn an_xz_download_is_unpacked() {
        let found = read_download(BLOCKS_XZ, &episode()).expect("unpack");
        assert_eq!(found.format, Format::Srt);
        assert!(found.text.contains("Synthetic line 600"));
    }
}
