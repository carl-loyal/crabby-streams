use std::cmp::Ordering;

use crabby_parse::{Flavor, Language, Revision};

use crate::format::{CustomFormat, Release, known_language};
use crate::profile::Profile;

const BYTES_PER_MEGABYTE: f64 = 1024.0 * 1024.0;
const SIZE_STEP: i64 = 200 * 1024 * 1024;
const DEFAULT_MOVIE_RUNTIME: u32 = 110;
const ANY_LANGUAGE: &str = "Any";
const ORIGINAL_LANGUAGE: &str = "Original";
const HOURS_PER_DAY: f64 = 24.0;
const FRESH_SCORE: f64 = 1000.0;
const DAY_OLD_SCORE: f64 = 100.0;
const WEEK_OLD_SCORE: f64 = 10.0;
const DAYS_PER_WEEK: f64 = 7.0;
const UNKNOWN_AGE_SCORE: f64 = f64::NEG_INFINITY;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protocol {
    Torrent,
    Usenet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Standing {
    Alternative,
    Best,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pick {
    pub standing: Standing,
    pub score: i32,
    pub dual_audio: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Candidate<'a> {
    pub release: Release<'a>,
    pub availability_score: i32,
    pub protocol: Protocol,
    pub size: u64,
    pub seeders: Option<u32>,
    pub peers: Option<u32>,
    pub age_hours: Option<f64>,
    pub runtime_minutes: u32,
    pub special: bool,
    pub full_season: bool,
    pub anime: bool,
    pub episode_count: usize,
    pub first_episode: i32,
    pub pick: Option<Pick>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    QualityNotWanted,
    BelowMinimumFormatScore { score: i32, minimum: i32 },
    WantedLanguage,
    UnknownRuntime,
    BelowMinimumSize,
    AboveMaximumSize,
}

pub struct Decision<'a> {
    pub candidate: Candidate<'a>,
    pub rank: Option<usize>,
    pub score: i32,
    pub standing: Option<Standing>,
    pub formats: Vec<(&'static CustomFormat, i32)>,
    pub rejections: Vec<Rejection>,
}

impl Decision<'_> {
    pub fn accepted(&self) -> bool {
        self.rejections.is_empty()
    }
}

pub fn aggregate_languages(
    flavor: Flavor,
    parsed: &[Language],
    original: Language,
) -> Vec<Language> {
    let original = known_language(flavor, original);
    let mut languages = parsed.to_vec();
    if languages.is_empty() || languages == [Language::Unknown] {
        languages = vec![original];
    }
    if let Some(position) = languages
        .iter()
        .position(|language| *language == Language::Original)
    {
        languages.remove(position);
        if languages.contains(&original) {
            languages.push(Language::Unknown);
        } else {
            languages.push(original);
        }
    }
    languages
}

fn megabytes(value: f64) -> i64 {
    (value * BYTES_PER_MEGABYTE).round_ties_even() as i64
}

fn round_size(size: i64) -> i64 {
    size / SIZE_STEP * SIZE_STEP
}

fn size(size: u64) -> i64 {
    i64::try_from(size).unwrap_or(i64::MAX)
}

fn runtime(profile: &Profile, candidate: &Candidate) -> u32 {
    match (profile.flavor(), candidate.runtime_minutes) {
        (Flavor::Movie, 0) => DEFAULT_MOVIE_RUNTIME,
        (_, minutes) => minutes,
    }
}

fn wanted_language(profile: &Profile, candidate: &Candidate) -> bool {
    let languages = candidate.release.languages;
    match profile.language() {
        None | Some(ANY_LANGUAGE) => true,
        Some(ORIGINAL_LANGUAGE) => {
            let original = candidate
                .release
                .original_language
                .map_or(Language::Unknown, |original| {
                    known_language(profile.flavor(), original)
                });
            languages.contains(&original)
        }
        Some(name) => Language::from_name(name).is_some_and(|wanted| languages.contains(&wanted)),
    }
}

fn size_rejection(profile: &Profile, candidate: &Candidate) -> Option<Rejection> {
    if candidate.size == 0 || (profile.flavor() == Flavor::Series && candidate.special) {
        return None;
    }
    let minutes = runtime(profile, candidate);
    if minutes == 0 {
        return Some(Rejection::UnknownRuntime);
    }
    let limits = profile.size_limits(&candidate.release.quality.definition)?;
    let release_size = size(candidate.size);
    let factor = i64::from(minutes);
    if release_size < megabytes(limits.minimum).saturating_mul(factor) {
        return Some(Rejection::BelowMinimumSize);
    }
    match limits.maximum {
        Some(maximum)
            if maximum > 0.0 && release_size > megabytes(maximum).saturating_mul(factor) =>
        {
            Some(Rejection::AboveMaximumSize)
        }
        _ => None,
    }
}

pub fn evaluate<'a>(profile: &Profile, candidate: Candidate<'a>) -> Decision<'a> {
    let rank = profile.rank(&candidate.release.quality.definition);
    let formats = profile.matched(&candidate.release);
    let format_score: i32 = formats.iter().map(|(_, score)| score).sum();
    let pick = candidate
        .pick
        .filter(|pick| profile.fits_pick(&formats, pick.dual_audio));
    let score = format_score.saturating_add(pick.map_or(0, |pick| pick.score));
    let mut rejections = Vec::new();
    if rank.is_none() {
        rejections.push(Rejection::QualityNotWanted);
    }
    if score < profile.minimum_format_score() {
        rejections.push(Rejection::BelowMinimumFormatScore {
            score,
            minimum: profile.minimum_format_score(),
        });
    }
    if !wanted_language(profile, &candidate) {
        rejections.push(Rejection::WantedLanguage);
    }
    rejections.extend(size_rejection(profile, &candidate));
    Decision {
        candidate,
        rank,
        score,
        standing: pick.map(|pick| pick.standing),
        formats,
        rejections,
    }
}

fn logarithm(count: Option<u32>) -> f64 {
    match count {
        Some(count) if count > 0 => f64::from(count).log10().round_ties_even(),
        _ => 0.0,
    }
}

fn age_score(hours: f64) -> f64 {
    let days = (hours / HOURS_PER_DAY).floor();
    if hours < 1.0 {
        FRESH_SCORE
    } else if hours <= HOURS_PER_DAY {
        DAY_OLD_SCORE
    } else if days <= DAYS_PER_WEEK {
        WEEK_OLD_SCORE
    } else {
        -days.log10().round_ties_even()
    }
}

fn size_score(profile: &Profile, decision: &Decision) -> i64 {
    let candidate = &decision.candidate;
    let release_size = size(candidate.size);
    let preferred = profile
        .size_limits(&candidate.release.quality.definition)
        .and_then(|limits| limits.preferred);
    let minutes = runtime(profile, candidate);
    match preferred {
        Some(preferred) if minutes > 0 => {
            let target = i64::from(minutes).saturating_mul(megabytes(preferred));
            -round_size(release_size.saturating_sub(target)).abs()
        }
        _ => round_size(release_size),
    }
}

fn ranking_score(decision: &Decision) -> i32 {
    decision
        .score
        .saturating_add(decision.candidate.availability_score)
}

fn compare_revision(left: &Revision, right: &Revision) -> Ordering {
    left.real
        .cmp(&right.real)
        .then(left.version.cmp(&right.version))
}

pub fn compare(
    profile: &Profile,
    preferred: Protocol,
    left: &Decision,
    right: &Decision,
) -> Ordering {
    let (x, y) = (&left.candidate, &right.candidate);
    let both = |protocol| x.protocol == protocol && y.protocol == protocol;
    let series = profile.flavor() == Flavor::Series;
    left.standing
        .cmp(&right.standing)
        .then(left.rank.cmp(&right.rank))
        .then_with(|| compare_revision(&x.release.quality.revision, &y.release.quality.revision))
        .then(ranking_score(left).cmp(&ranking_score(right)))
        .then((x.protocol == preferred).cmp(&(y.protocol == preferred)))
        .then_with(|| {
            if !series {
                return Ordering::Equal;
            }
            x.full_season.cmp(&y.full_season).then_with(|| {
                if x.anime && y.anime {
                    x.episode_count.cmp(&y.episode_count)
                } else {
                    y.episode_count.cmp(&x.episode_count)
                }
            })
        })
        .then_with(|| {
            if series {
                y.first_episode.cmp(&x.first_episode)
            } else {
                Ordering::Equal
            }
        })
        .then_with(|| {
            if !both(Protocol::Torrent) {
                return Ordering::Equal;
            }
            logarithm(x.seeders)
                .total_cmp(&logarithm(y.seeders))
                .then(logarithm(x.peers).total_cmp(&logarithm(y.peers)))
        })
        .then_with(|| {
            if !both(Protocol::Usenet) {
                return Ordering::Equal;
            }
            let age =
                |candidate: &Candidate| candidate.age_hours.map_or(UNKNOWN_AGE_SCORE, age_score);
            age(x).total_cmp(&age(y))
        })
        .then_with(|| size_score(profile, left).cmp(&size_score(profile, right)))
}

pub fn ranked<'a>(
    profile: &Profile,
    preferred: Protocol,
    candidates: impl IntoIterator<Item = Candidate<'a>>,
) -> Vec<(usize, Decision<'a>)> {
    let mut decisions: Vec<(usize, Decision<'a>)> = candidates
        .into_iter()
        .map(|candidate| evaluate(profile, candidate))
        .enumerate()
        .filter(|(_, decision)| decision.accepted())
        .collect();
    decisions.sort_by(|(_, left), (_, right)| compare(profile, preferred, right, left));
    decisions
}

pub fn rank<'a>(
    profile: &Profile,
    preferred: Protocol,
    candidates: impl IntoIterator<Item = Candidate<'a>>,
) -> Vec<Decision<'a>> {
    ranked(profile, preferred, candidates)
        .into_iter()
        .map(|(_, decision)| decision)
        .collect()
}
