use crabby_parse::{Flavor, Language, parse_episode_title, parse_movie_title, qualities};

use crate::data::{Condition, Format, Test};
use crate::format::source_id;
use crate::{CustomFormat, Release, ReleaseType, catalog};

const MOVIE_X265_HD: &str = "dc98083864ea246d05a42df0d05f81cc";
const MOVIE_REPACK_PROPER: &str = "e7718d7a3ce595f289bfee26adc178f5";
const MOVIE_REMUX_TIER_01: &str = "3a3ff47579026e76d6504ebea39390de";
const SERIES_SEASON_PACK: &str = "3bc5f395426614e155e585a2f056cdf1";
const SERIES_REMUX_TIER_01: &str = "9965a052eb87b0d10313b1cea89eb451";

fn movie_matches(id: &str, title: &str) -> bool {
    let parsed = parse_movie_title(title, false).expect("a movie title");
    let release = Release::movie(&parsed, &parsed.languages, Some(Language::English));
    catalog(Flavor::Movie)
        .get(id)
        .expect("a known format")
        .matches(&release)
}

fn episode_matches(id: &str, title: &str) -> bool {
    let parsed = parse_episode_title(title).expect("an episode title");
    let release = Release::episode(&parsed, &parsed.languages, Some(Language::English));
    catalog(Flavor::Series)
        .get(id)
        .expect("a known format")
        .matches(&release)
}

fn condition(test: Test, negate: bool, required: bool) -> Condition {
    Condition {
        name: String::new(),
        test,
        negate,
        required,
    }
}

fn synthetic(conditions: Vec<Condition>, scores: Vec<(&str, i32)>) -> CustomFormat {
    let format = Box::leak(Box::new(Format {
        id: String::new(),
        name: String::new(),
        scores: scores
            .into_iter()
            .map(|(set, score)| (set.to_owned(), score))
            .collect(),
        conditions,
    }));
    CustomFormat::new(format)
}

fn release<'a>(title: &'a str, languages: &'a [Language], flags: i32) -> Release<'a> {
    let parsed = Box::leak(Box::new(parse_movie_title(title, false).expect("a title")));
    Release {
        title: Some(title),
        languages,
        indexer_flags: flags,
        ..Release::movie(parsed, languages, Some(Language::Japanese))
    }
}

#[test]
fn each_guide_loads_and_compiles() {
    assert!(catalog(Flavor::Movie).formats().len() > 200);
    assert!(catalog(Flavor::Series).formats().len() > 200);
    assert_eq!(crate::revision().len(), 40);
}

#[test]
fn a_kind_needs_one_match_and_no_failed_requirement() {
    let title = |pattern: &str, required| {
        condition(Test::ReleaseTitle(pattern.to_owned()), false, required)
    };
    let english = [Language::English];
    let sample = release("Movie.2019.1080p.BluRay.x264-GRP", &english, 0);
    assert!(synthetic(vec![title("x264", false), title("x265", false)], vec![]).matches(&sample));
    assert!(!synthetic(vec![title("x265", false), title("hevc", false)], vec![]).matches(&sample));
    assert!(!synthetic(vec![title("x264", false), title("x265", true)], vec![]).matches(&sample));
    let both_kinds = vec![
        title("x264", false),
        condition(Test::Resolution(2160), false, false),
    ];
    assert!(!synthetic(both_kinds, vec![]).matches(&sample));
    let negated = vec![condition(Test::Resolution(2160), true, true)];
    assert!(synthetic(negated, vec![]).matches(&sample));
    assert!(synthetic(vec![title("BLURAY", true)], vec![]).matches(&sample));
}

#[test]
fn languages_follow_the_original_and_except_rules() {
    let japanese = [Language::Japanese];
    let japanese_english = [Language::Japanese, Language::English];
    let title = "Movie.2019.1080p.BluRay.x264-GRP";
    let language = |id, except, negate| {
        synthetic(
            vec![condition(Test::Language { id, except }, negate, false)],
            vec![],
        )
    };
    let original = -2;
    let english = 1;
    assert!(language(original, false, false).matches(&release(title, &japanese, 0)));
    assert!(!language(original, true, false).matches(&release(title, &japanese, 0)));
    assert!(language(original, true, false).matches(&release(title, &japanese_english, 0)));
    assert!(language(english, false, true).matches(&release(title, &japanese, 0)));
    assert!(!language(english, false, true).matches(&release(title, &japanese_english, 0)));
}

#[test]
fn indexer_flags_need_each_bit() {
    let english = [Language::English];
    let title = "Movie.2019.1080p.BluRay.x264-GRP";
    let flag = synthetic(
        vec![condition(Test::IndexerFlag(0b110), false, false)],
        vec![],
    );
    assert!(flag.matches(&release(title, &english, 0b111)));
    assert!(!flag.matches(&release(title, &english, 0b010)));
}

#[test]
fn scores_use_the_set_then_the_default_then_zero() {
    let format = synthetic(vec![], vec![("default", 5), ("anime", 9)]);
    assert_eq!(format.score(Some("anime")), 9);
    assert_eq!(format.score(Some("german")), 5);
    assert_eq!(format.score(None), 5);
    assert_eq!(synthetic(vec![], vec![]).score(Some("anime")), 0);
}

#[test]
fn guide_formats_match_known_titles() {
    assert!(movie_matches(
        MOVIE_X265_HD,
        "Movie.2019.1080p.BluRay.x265-GRP"
    ));
    assert!(!movie_matches(
        MOVIE_X265_HD,
        "Movie.2019.2160p.BluRay.x265-GRP"
    ));
    assert!(movie_matches(
        MOVIE_REPACK_PROPER,
        "Movie.2019.REPACK.1080p.BluRay.x264-GRP"
    ));
    assert!(!movie_matches(
        MOVIE_REPACK_PROPER,
        "Movie.2019.REPACK2.1080p.BluRay.x264-GRP"
    ));
    let remux = "Movie.2019.1080p.BluRay.REMUX.AVC.DTS-HD.MA.5.1-BLURANiUM";
    assert!(movie_matches(MOVIE_REMUX_TIER_01, remux));
    assert!(!movie_matches(
        MOVIE_REMUX_TIER_01,
        "Movie.2019.1080p.BluRay.x264-BLURANiUM"
    ));
    assert!(episode_matches(
        SERIES_SEASON_PACK,
        "Show.S01.1080p.WEB-DL.DDP5.1.H.264-GRP"
    ));
    assert!(!episode_matches(
        SERIES_SEASON_PACK,
        "Show.S01E01.1080p.WEB-DL.DDP5.1.H.264-GRP"
    ));
    assert!(episode_matches(
        SERIES_REMUX_TIER_01,
        "Show.S01E01.1080p.BluRay.REMUX.AVC-BMF"
    ));
    assert!(!episode_matches(
        SERIES_REMUX_TIER_01,
        "Show.S01E01.1080p.BluRay.x264-BMF"
    ));
}

#[test]
fn release_types_follow_sonarr() {
    let kind = |title| ReleaseType::of(&parse_episode_title(title).expect("an episode title"));
    assert_eq!(
        kind("Show.S01E01.720p.HDTV.x264-GRP"),
        ReleaseType::SingleEpisode
    );
    assert_eq!(
        kind("Show.S01E01E02.720p.HDTV.x264-GRP"),
        ReleaseType::MultiEpisode
    );
    assert_eq!(kind("Show.S01.720p.HDTV.x264-GRP"), ReleaseType::SeasonPack);
    assert_eq!(
        kind("Show.S01-S03.720p.HDTV.x264-GRP"),
        ReleaseType::MultiSeasonPack
    );
}

#[test]
fn series_sources_use_the_sonarr_numbers() {
    let expected = [
        ("Unknown", 0),
        ("SDTV", 1),
        ("HDTV-720p", 1),
        ("Raw-HD", 2),
        ("WEBDL-1080p", 3),
        ("WEBRip-720p", 4),
        ("DVD", 5),
        ("Bluray-720p", 6),
        ("Bluray-1080p Remux", 7),
        ("Bluray-2160p Remux", 7),
    ];
    for (name, id) in expected {
        let definition = qualities(Flavor::Series)
            .iter()
            .find(|definition| definition.name == name)
            .unwrap_or_else(|| panic!("a series quality {name}"));
        assert_eq!(source_id(Flavor::Series, definition), id, "{name}");
    }
}
