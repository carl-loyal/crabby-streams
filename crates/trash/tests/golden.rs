use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::thread;

use crabby_parse::{
    Definition, Flavor, Language, parse_episode_title, parse_movie_title, qualities,
};
use crabby_trash::{
    Profile, Release, ReleaseType, SizeLimits, aggregate_languages, catalog, profiles,
};
use serde::Deserialize;

const PARSER_STACK_BYTES: usize = 16 * 1024 * 1024;
const SHOWN_DIFFERENCES: usize = 25;
const SIZE_TOLERANCE: f64 = 1e-9;
const NO_LANGUAGE: &str = "Any";
const FORMATS_SONARR_NEVER_MATCHES: [&str; 1] = ["German DL (undefined)"];

const MOVIE_PROFILES: &str = include_str!("data/golden/movie-profiles.json");
const SERIES_PROFILES: &str = include_str!("data/golden/series-profiles.json");
const MOVIE_SIZES: &str = include_str!("data/golden/movie-sizes.json");
const MOVIE_RELEASES: &str = include_str!("data/golden/movie-releases.jsonl");
const SERIES_RELEASES: &str = include_str!("data/golden/series-releases.jsonl");
const MOVIE_FORMATS: &str = include_str!("data/golden/movie-formats.json");
const SERIES_FORMATS: &str = include_str!("data/golden/series-formats.json");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoldenProfile {
    name: String,
    min_format_score: i32,
    language: Option<String>,
    items: Vec<GoldenItem>,
    sizes: Vec<GoldenSize>,
    scores: BTreeMap<String, i32>,
}

#[derive(Deserialize)]
struct GoldenItem {
    allowed: bool,
    qualities: Vec<String>,
}

#[derive(Deserialize)]
struct GoldenSize {
    quality: String,
    min: f64,
    preferred: Option<f64>,
    max: Option<f64>,
}

#[derive(Deserialize)]
struct GoldenSizeTables {
    movie: Vec<GoldenSize>,
    anime: Vec<GoldenSize>,
}

#[derive(Deserialize)]
struct GoldenRelease {
    title: String,
    parsed: bool,
    #[serde(default)]
    season_title: bool,
    formats: Vec<String>,
    quality: Option<String>,
    version: Option<u32>,
    real: Option<u32>,
    languages: Vec<String>,
    original: Option<String>,
    release_type: Option<String>,
    group: Option<String>,
}

#[derive(Default)]
struct Differences {
    count: usize,
    report: String,
}

impl Differences {
    fn add(
        &mut self,
        area: &str,
        subject: &str,
        expected: impl std::fmt::Debug,
        found: impl std::fmt::Debug,
    ) {
        self.count += 1;
        if self.count <= SHOWN_DIFFERENCES {
            let _ = writeln!(
                self.report,
                "{area}: {subject}\n  expected {expected:?}\n  found    {found:?}"
            );
        }
    }

    fn check<T: PartialEq + std::fmt::Debug>(
        &mut self,
        area: &str,
        subject: &str,
        expected: T,
        found: T,
    ) {
        if expected != found {
            self.add(area, subject, expected, found);
        }
    }

    fn assert_none(self, checked: usize) {
        assert!(
            self.count == 0,
            "{} differences in {checked} checks\n{}",
            self.count,
            self.report
        );
    }
}

fn definition(flavor: Flavor, name: &str) -> &'static Definition {
    qualities(flavor)
        .iter()
        .find(|definition| definition.name == name)
        .unwrap_or_else(|| panic!("unknown quality {name}"))
}

fn dense_ranks(ordered: impl Iterator<Item = (String, usize)>) -> BTreeMap<String, usize> {
    let pairs: Vec<(String, usize)> = ordered.collect();
    let levels: BTreeSet<usize> = pairs.iter().map(|(_, level)| *level).collect();
    let dense: BTreeMap<usize, usize> = levels
        .into_iter()
        .enumerate()
        .map(|(index, level)| (level, index))
        .collect();
    pairs
        .into_iter()
        .map(|(quality, level)| (quality, dense[&level]))
        .collect()
}

fn same_size(expected: &GoldenSize, found: Option<SizeLimits>) -> bool {
    let close = |left: f64, right: f64| (left - right).abs() < SIZE_TOLERANCE;
    let close_option = |left: Option<f64>, right: Option<f64>| match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => close(left, right),
        _ => false,
    };
    found.is_some_and(|found| {
        close(expected.min, found.minimum)
            && close_option(expected.preferred, found.preferred)
            && close_option(expected.max, found.maximum)
    })
}

fn compare_profile(differences: &mut Differences, golden: &GoldenProfile, profile: &Profile) {
    let name = golden.name.as_str();
    differences.check(
        "minimum score",
        name,
        golden.min_format_score,
        profile.minimum_format_score(),
    );
    if profile.flavor() == Flavor::Movie {
        differences.check(
            "language",
            name,
            golden.language.as_deref().unwrap_or(NO_LANGUAGE),
            profile.language().unwrap_or(NO_LANGUAGE),
        );
    }
    let scores: BTreeMap<String, i32> = profile
        .formats()
        .iter()
        .filter(|(_, score)| *score != 0)
        .map(|(format, score)| (format.name().to_owned(), *score))
        .collect();
    differences.check("scores", name, &golden.scores, &scores);

    let expected = dense_ranks(
        golden
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.allowed)
            .flat_map(|(position, item)| {
                item.qualities
                    .iter()
                    .map(move |quality| (quality.clone(), position))
            }),
    );
    let found = dense_ranks(profile.qualities().filter_map(|quality| {
        profile
            .rank(definition(profile.flavor(), quality))
            .map(|rank| (quality.to_owned(), rank))
    }));
    differences.check("ranks", name, expected, found);
}

fn compare_profiles(flavor: Flavor, text: &str, differences: &mut Differences) -> usize {
    let golden: Vec<GoldenProfile> = serde_json::from_str(text).expect("valid golden profiles");
    let mine: Vec<&Profile> = profiles(flavor).iter().collect();
    differences.check(
        "profile count",
        &format!("{flavor:?}"),
        golden.len(),
        mine.len(),
    );
    for expected in &golden {
        match mine.iter().find(|profile| profile.name() == expected.name) {
            Some(profile) => compare_profile(differences, expected, profile),
            None => differences.add("profile", &expected.name, "present", "missing"),
        }
    }
    golden.len()
}

#[test]
fn profiles_match_recyclarr() {
    let mut differences = Differences::default();
    let checked = compare_profiles(Flavor::Movie, MOVIE_PROFILES, &mut differences)
        + compare_profiles(Flavor::Series, SERIES_PROFILES, &mut differences);
    differences.assert_none(checked);
}

#[test]
fn series_sizes_match_recyclarr() {
    let golden: Vec<GoldenProfile> =
        serde_json::from_str(SERIES_PROFILES).expect("valid golden profiles");
    let mut differences = Differences::default();
    let mut checked = 0;
    for expected in &golden {
        let profile = profiles(Flavor::Series)
            .iter()
            .find(|profile| profile.name() == expected.name)
            .expect("a known profile");
        for size in &expected.sizes {
            checked += 1;
            let found = profile.size_limits(definition(Flavor::Series, &size.quality));
            if !same_size(size, found) {
                let subject = format!("{} {}", expected.name, size.quality);
                differences.add(
                    "size",
                    &subject,
                    (size.min, size.preferred, size.max),
                    found,
                );
            }
        }
    }
    assert!(checked > 0);
    differences.assert_none(checked);
}

#[test]
fn movie_sizes_match_recyclarr() {
    let tables: GoldenSizeTables = serde_json::from_str(MOVIE_SIZES).expect("valid golden sizes");
    let mut differences = Differences::default();
    let mut checked = 0;
    for profile in profiles(Flavor::Movie) {
        let table = if profile.anime() {
            &tables.anime
        } else {
            &tables.movie
        };
        for size in table {
            let found = profile.size_limits(definition(Flavor::Movie, &size.quality));
            checked += 1;
            if !same_size(size, found) {
                let subject = format!("{} {}", profile.name(), size.quality);
                differences.add(
                    "size",
                    &subject,
                    (size.min, size.preferred, size.max),
                    found,
                );
            }
        }
    }
    assert!(checked > 0);
    differences.assert_none(checked);
}

fn language_names(languages: &[Language]) -> Vec<String> {
    languages
        .iter()
        .map(|language| language.name().to_owned())
        .collect()
}

fn synced_formats(flavor: Flavor) -> BTreeSet<String> {
    let text = match flavor {
        Flavor::Movie => MOVIE_FORMATS,
        Flavor::Series => SERIES_FORMATS,
    };
    serde_json::from_str(text).expect("valid golden format names")
}

#[test]
fn synced_formats_are_in_the_catalog() {
    for flavor in [Flavor::Movie, Flavor::Series] {
        let names: BTreeSet<&str> = catalog(flavor)
            .formats()
            .iter()
            .map(|format| format.name())
            .collect();
        let synced = synced_formats(flavor);
        let missing: Vec<&String> = synced
            .iter()
            .filter(|name| !names.contains(name.as_str()))
            .collect();
        assert!(missing.is_empty(), "{flavor:?}: {missing:?}");
    }
}

fn format_names(release: &Release, flavor: Flavor, synced: &BTreeSet<String>) -> Vec<String> {
    let mut names: Vec<String> = catalog(flavor)
        .matching(release)
        .iter()
        .map(|format| format.name().to_owned())
        .filter(|name| synced.contains(name))
        .collect();
    names.sort();
    names
}

fn release_type_name(release_type: ReleaseType) -> &'static str {
    match release_type {
        ReleaseType::Unknown => "unknown",
        ReleaseType::SingleEpisode => "singleEpisode",
        ReleaseType::MultiEpisode => "multiEpisode",
        ReleaseType::SeasonPack => "seasonPack",
        ReleaseType::MultiSeasonPack => "multiSeasonPack",
    }
}

fn languages_with(
    flavor: Flavor,
    parsed: &[Language],
    original: Option<Language>,
) -> Vec<Language> {
    match original {
        Some(original) => aggregate_languages(flavor, parsed, original),
        None => parsed.to_vec(),
    }
}

fn compare_release(
    differences: &mut Differences,
    flavor: Flavor,
    synced: &BTreeSet<String>,
    golden: &GoldenRelease,
) {
    let title = golden.title.as_str();
    let original = golden
        .original
        .as_deref()
        .map(|name| Language::from_name(name).unwrap_or_else(|| panic!("unknown language {name}")));
    let found = match flavor {
        Flavor::Movie => parse_movie_title(title, false).map(|parsed| {
            let languages = languages_with(flavor, &parsed.languages, original);
            let release = Release::movie(&parsed, &languages, original);
            (
                parsed.quality,
                parsed.release_group.clone(),
                language_names(&languages),
                format_names(&release, flavor, synced),
                None,
            )
        }),
        Flavor::Series => parse_episode_title(title).map(|parsed| {
            let languages = languages_with(flavor, &parsed.languages, original);
            let release = Release::episode(&parsed, &languages, original);
            (
                parsed.quality,
                parsed.release_group.clone(),
                language_names(&languages),
                format_names(&release, flavor, synced),
                Some(release_type_name(release.release_type)),
            )
        }),
    };
    let Some((quality, group, languages, formats, release_type)) = found else {
        differences.check("parsed", title, golden.parsed, false);
        return;
    };
    if !golden.parsed {
        differences.add("parsed", title, false, true);
        return;
    }
    differences.check(
        "quality",
        title,
        golden.quality.as_deref(),
        Some(quality.definition.name),
    );
    differences.check(
        "revision",
        title,
        (golden.version, golden.real),
        (Some(quality.revision.version), Some(quality.revision.real)),
    );
    differences.check(
        "group",
        title,
        golden.group.as_deref().filter(|group| !group.is_empty()),
        group.as_deref(),
    );
    differences.check("languages", title, &golden.languages, &languages);
    differences.check("formats", title, &golden.formats, &formats);
    differences.check(
        "release type",
        title,
        golden.release_type.as_deref(),
        release_type,
    );
}

fn compare_releases(flavor: Flavor, text: &'static str) {
    thread::Builder::new()
        .stack_size(PARSER_STACK_BYTES)
        .spawn(move || {
            let synced = synced_formats(flavor);
            let mut differences = Differences::default();
            let mut checked = 0;
            for line in text.lines() {
                let golden: GoldenRelease =
                    serde_json::from_str(line).expect("a valid golden release");
                if golden.season_title {
                    continue;
                }
                checked += 1;
                compare_release(&mut differences, flavor, &synced, &golden);
            }
            assert!(checked > 0);
            differences.assert_none(checked);
        })
        .expect("a test thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

#[test]
fn movie_releases_match_radarr() {
    compare_releases(Flavor::Movie, MOVIE_RELEASES);
}

#[test]
fn series_releases_match_sonarr() {
    compare_releases(Flavor::Series, SERIES_RELEASES);
}

#[test]
fn each_synced_format_matches_a_golden_release() {
    for (flavor, text, never) in [
        (Flavor::Movie, MOVIE_RELEASES, &[][..]),
        (
            Flavor::Series,
            SERIES_RELEASES,
            &FORMATS_SONARR_NEVER_MATCHES[..],
        ),
    ] {
        let mut matched = BTreeSet::new();
        let mut originals = BTreeSet::new();
        for line in text.lines() {
            let golden: GoldenRelease = serde_json::from_str(line).expect("a valid golden release");
            matched.extend(golden.formats);
            originals.extend(golden.original);
        }
        let unmatched: Vec<String> = synced_formats(flavor)
            .into_iter()
            .filter(|name| !matched.contains(name) && !never.contains(&name.as_str()))
            .collect();
        assert!(unmatched.is_empty(), "{flavor:?}: {unmatched:?}");
        assert!(
            never.iter().all(|name| !matched.contains(*name)),
            "{flavor:?}"
        );
        assert!(originals.len() >= 3, "{flavor:?}: {originals:?}");
    }
}
