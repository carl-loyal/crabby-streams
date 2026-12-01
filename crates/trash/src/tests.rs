use crabby_parse::{Flavor, Language, parse_episode_title, parse_movie_title, qualities};

use crate::data::{Condition, Format, Test};
use crate::format::source_id;
use crate::{
    Candidate, CustomFormat, Pick, Protocol, Rejection, Release, ReleaseType, Standing,
    aggregate_languages, catalog, evaluate, profile, profiles, rank,
};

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

fn definition(flavor: Flavor, name: &str) -> &'static crabby_parse::Definition {
    qualities(flavor)
        .iter()
        .find(|definition| definition.name == name)
        .unwrap_or_else(|| panic!("a quality {name}"))
}

#[test]
fn each_profile_names_known_qualities_and_a_size_table() {
    for flavor in [Flavor::Movie, Flavor::Series] {
        for profile in profiles(flavor) {
            for quality in profile.qualities() {
                definition(flavor, quality);
            }
            let limits = profile.size_limits(definition(flavor, "Bluray-720p"));
            assert!(limits.is_some(), "{}", profile.slug());
        }
    }
}

#[test]
fn profiles_take_format_items_and_default_groups() {
    let movie = profile(Flavor::Movie, "hd-bluray-web").expect("a movie profile");
    assert_eq!(movie.formats().len(), 41);
    let sum: i32 = movie.formats().iter().map(|(_, score)| score).sum();
    assert_eq!(sum, -119_707);
    let anime = profile(Flavor::Series, "anime-remux-1080p").expect("an anime profile");
    assert_eq!(anime.formats().len(), 57);
    let sum: i32 = anime.formats().iter().map(|(_, score)| score).sum();
    assert_eq!(sum, -36_391);
    let score = |name: &str| {
        anime
            .formats()
            .iter()
            .find(|(format, _)| format.name() == name)
            .map(|(_, score)| *score)
    };
    assert_eq!(score("v0"), Some(-51));
    assert_eq!(score("Dubs Only"), Some(-10_000));
    assert_eq!(score("Anime Dual Audio"), Some(0));
}

#[test]
fn ranks_follow_the_profile_order_and_groups() {
    let movie = profile(Flavor::Movie, "hd-bluray-web").expect("a movie profile");
    let rank = |name| movie.rank(definition(Flavor::Movie, name));
    assert!(rank("Bluray-1080p") > rank("WEBDL-1080p"));
    assert_eq!(rank("WEBDL-1080p"), rank("WEBRip-1080p"));
    assert!(rank("WEBRip-1080p") > rank("Bluray-720p"));
    assert_eq!(rank("Remux-1080p"), None);
    assert_eq!(rank("Unknown"), None);
}

#[test]
fn size_limits_treat_the_service_maximum_as_unlimited() {
    let movie = profile(Flavor::Movie, "hd-bluray-web").expect("a movie profile");
    let limits = movie
        .size_limits(definition(Flavor::Movie, "Bluray-720p"))
        .expect("limits");
    assert_eq!(limits.minimum, 25.7);
    assert_eq!(limits.preferred, None);
    assert_eq!(limits.maximum, None);
}

#[test]
fn a_release_scores_the_sum_of_its_profile_formats() {
    let movie = profile(Flavor::Movie, "hd-bluray-web").expect("a movie profile");
    let parsed =
        parse_movie_title("Movie.2019.REPACK.1080p.BluRay.x265-GRP", false).expect("a title");
    let release = Release::movie(&parsed, &parsed.languages, Some(Language::English));
    let matched = movie.matched(&release);
    let names: Vec<&str> = matched.iter().map(|(format, _)| format.name()).collect();
    assert!(names.contains(&"Repack/Proper"), "{names:?}");
    assert!(names.contains(&"x265 (HD)"), "{names:?}");
    let sum: i32 = matched.iter().map(|(_, score)| score).sum();
    assert_eq!(movie.score(&release), sum);
}

const GIGABYTE: u64 = 1024 * 1024 * 1024;

fn candidate(
    title: &str,
    languages: &[Language],
    size: u64,
    protocol: Protocol,
) -> Candidate<'static> {
    let parsed = Box::leak(Box::new(
        parse_movie_title(title, false).expect("a movie title"),
    ));
    let languages = Box::leak(languages.to_vec().into_boxed_slice());
    Candidate {
        release: Release::movie(parsed, languages, Some(Language::English)),
        availability_score: 0,
        protocol,
        size,
        seeders: None,
        peers: None,
        age_hours: None,
        runtime_minutes: 120,
        special: false,
        full_season: false,
        anime: false,
        episode_count: 0,
        first_episode: 0,
        pick: None,
    }
}

fn english(title: &str) -> Candidate<'static> {
    candidate(title, &[Language::English], 8 * GIGABYTE, Protocol::Torrent)
}

fn title(candidate: &Candidate<'static>) -> &'static str {
    candidate.release.title.expect("a title")
}

#[test]
fn an_original_language_without_an_id_counts_as_unknown() {
    const NOT_ORIGINAL: &str = "Language: Not Original";
    let names = |flavor, title: &str, original| {
        let parsed;
        let episode;
        let release = match flavor {
            Flavor::Movie => {
                parsed = parse_movie_title(title, false).expect("a title");
                Release::movie(&parsed, &parsed.languages, Some(original))
            }
            Flavor::Series => {
                episode = parse_episode_title(title).expect("a title");
                Release::episode(&episode, &episode.languages, Some(original))
            }
        };
        catalog(flavor)
            .matching(&release)
            .iter()
            .any(|format| format.name() == NOT_ORIGINAL)
    };
    let episode = "Show.Title.S01E01.1080p.WEB-DL.DDP5.1.H.264-GRP";
    let movie = "Movie.Title.2019.1080p.WEB-DL.DDP5.1.H.264-GRP";
    assert_eq!(Language::Bengali.id(Flavor::Series), None);
    assert_eq!(Language::Malay.id(Flavor::Movie), None);
    assert_eq!(
        names(Flavor::Series, episode, Language::Bengali),
        names(Flavor::Series, episode, Language::Unknown)
    );
    assert_eq!(
        names(Flavor::Movie, movie, Language::Malay),
        names(Flavor::Movie, movie, Language::Unknown)
    );
    assert!(names(Flavor::Movie, movie, Language::Malay));
    assert_eq!(
        aggregate_languages(Flavor::Movie, &[Language::Original], Language::Malay),
        [Language::Unknown]
    );
}

#[test]
fn languages_aggregate_like_radarr_and_sonarr() {
    let original = Language::English;
    assert_eq!(
        aggregate_languages(Flavor::Movie, &[], original),
        [Language::English]
    );
    assert_eq!(
        aggregate_languages(Flavor::Movie, &[Language::Unknown], original),
        [Language::English]
    );
    assert_eq!(
        aggregate_languages(
            Flavor::Movie,
            &[Language::German, Language::Original],
            original
        ),
        [Language::German, Language::English]
    );
    assert_eq!(
        aggregate_languages(
            Flavor::Movie,
            &[Language::English, Language::Original],
            original
        ),
        [Language::English, Language::Unknown]
    );
}

#[test]
fn decisions_reject_unwanted_releases() {
    let movie = profile(Flavor::Movie, "hd-bluray-web").expect("a movie profile");
    let rejections = |candidate| evaluate(movie, candidate).rejections;
    assert!(rejections(english("Movie.2019.1080p.BluRay.x264-GRP")).is_empty());
    assert!(
        rejections(english("Movie.2019.1080p.BluRay.REMUX.AVC-GRP"))
            .contains(&Rejection::QualityNotWanted)
    );
    let german = candidate(
        "Movie.2019.1080p.BluRay.x264-GRP",
        &[Language::German],
        8 * GIGABYTE,
        Protocol::Torrent,
    );
    assert_eq!(rejections(german), [Rejection::WantedLanguage]);
    let small = candidate(
        "Movie.2019.720p.BluRay.x264-GRP",
        &[Language::English],
        GIGABYTE,
        Protocol::Torrent,
    );
    assert_eq!(rejections(small), [Rejection::BelowMinimumSize]);
    let anime = profile(Flavor::Movie, "anime-remux-1080p").expect("an anime profile");
    let plain = evaluate(anime, english("Movie.2019.1080p.BluRay.x264-GRP"));
    assert!(
        plain
            .rejections
            .iter()
            .any(|rejection| matches!(rejection, Rejection::BelowMinimumFormatScore { .. })),
        "{:?}",
        plain.rejections
    );
}

#[test]
fn ranking_follows_the_decision_comparer() {
    let movie = profile(Flavor::Movie, "hd-bluray-web").expect("a movie profile");
    let order = |candidates: Vec<Candidate<'static>>| -> Vec<&'static str> {
        rank(movie, Protocol::Torrent, candidates)
            .iter()
            .map(|decision| title(&decision.candidate))
            .collect()
    };
    let web = english("Movie.2019.1080p.WEB-DL.DDP5.1.H.264-GRP");
    let bluray = english("Movie.2019.1080p.BluRay.x264-GRP");
    let small = english("Movie.2019.720p.BluRay.x264-GRP");
    assert_eq!(
        order(vec![small, web, bluray]),
        [title(&bluray), title(&web), title(&small)]
    );
    let available = Candidate {
        availability_score: i32::MAX,
        ..small
    };
    assert_eq!(order(vec![available, bluray])[0], title(&bluray));
    let repack = english("Movie.2019.REPACK.1080p.BluRay.x264-GRP");
    assert_eq!(order(vec![bluray, repack])[0], title(&repack));
    let tier = english("Movie.2019.1080p.BluRay.x264-DON");
    assert!(evaluate(movie, tier).score > evaluate(movie, bluray).score);
    assert_eq!(order(vec![bluray, tier])[0], title(&tier));
    let difference = evaluate(movie, tier).score - evaluate(movie, bluray).score;
    let slightly = Candidate {
        availability_score: difference - 1,
        ..bluray
    };
    assert_eq!(order(vec![slightly, tier])[0], title(&tier));
    let enough = Candidate {
        availability_score: difference + 1,
        ..bluray
    };
    assert_eq!(order(vec![tier, enough])[0], title(&bluray));
    let unwanted = Candidate {
        availability_score: i32::MAX,
        ..english("Movie.2019.1080p.BluRay.x265-GRP")
    };
    assert!(!evaluate(movie, unwanted).accepted());
    assert!(rank(movie, Protocol::Torrent, vec![unwanted]).is_empty());
    let usenet = Candidate {
        protocol: Protocol::Usenet,
        ..bluray
    };
    let seeded = Candidate {
        seeders: Some(1000),
        ..bluray
    };
    let ranked = rank(movie, Protocol::Torrent, vec![usenet, bluray, seeded]);
    let protocols: Vec<_> = ranked
        .iter()
        .map(|decision| (decision.candidate.protocol, decision.candidate.seeders))
        .collect();
    assert_eq!(
        protocols,
        [
            (Protocol::Torrent, Some(1000)),
            (Protocol::Torrent, None),
            (Protocol::Usenet, None)
        ]
    );
    let large = Candidate {
        size: 20 * GIGABYTE,
        ..bluray
    };
    let ranked = rank(movie, Protocol::Torrent, vec![bluray, large]);
    assert_eq!(ranked[0].candidate.size, 20 * GIGABYTE);
    let old = Candidate {
        age_hours: Some(24.0 * 400.0),
        ..usenet
    };
    let fresh = Candidate {
        age_hours: Some(0.5),
        ..usenet
    };
    let ranked = rank(movie, Protocol::Usenet, vec![usenet, old, fresh]);
    let ages: Vec<_> = ranked
        .iter()
        .map(|decision| decision.candidate.age_hours)
        .collect();
    assert_eq!(ages, [Some(0.5), Some(24.0 * 400.0), None]);
}

fn episode(title: &str, episode_count: usize, anime: bool) -> Candidate<'static> {
    let parsed = Box::leak(Box::new(
        parse_episode_title(title).expect("an episode title"),
    ));
    let languages = Box::leak(vec![Language::English].into_boxed_slice());
    Candidate {
        release: Release::episode(parsed, languages, Some(Language::English)),
        availability_score: 0,
        protocol: Protocol::Torrent,
        size: 0,
        seeders: None,
        peers: None,
        age_hours: None,
        runtime_minutes: 45,
        special: false,
        full_season: parsed.full_season,
        anime,
        episode_count,
        first_episode: parsed.episodes.first().copied().unwrap_or(0),
        pick: None,
    }
}

#[test]
fn series_ranking_prefers_packs_then_episode_counts() {
    let series = profile(Flavor::Series, "web-1080p-alternative").expect("a series profile");
    let first = |candidates: Vec<Candidate<'static>>| {
        title(&rank(series, Protocol::Torrent, candidates)[0].candidate)
    };
    let single = episode("Show.S01E01.1080p.WEB-DL.DDP5.1.H.264-GRP", 1, false);
    let double = episode("Show.S01E01E02.1080p.WEB-DL.DDP5.1.H.264-GRP", 2, false);
    let pack = episode("Show.S01.1080p.WEB-DL.DDP5.1.H.264-GRP", 10, false);
    assert_eq!(first(vec![single, pack]), title(&pack));
    assert_eq!(first(vec![double, single]), title(&single));
    let anime_single = Candidate {
        anime: true,
        ..single
    };
    let anime_double = Candidate {
        anime: true,
        ..double
    };
    assert_eq!(first(vec![anime_single, anime_double]), title(&double));
    let later = episode("Show.S01E05.1080p.WEB-DL.DDP5.1.H.264-GRP", 1, false);
    assert_eq!(first(vec![later, single]), title(&single));
}

fn audio_score(flavor: Flavor, slug: &str, audio: crate::AnimeAudio, name: &str) -> Option<i32> {
    profile(flavor, slug)
        .expect("a profile")
        .for_anime_audio(audio)
        .formats()
        .iter()
        .find(|(format, _)| format.name() == name)
        .map(|(_, score)| *score)
}

#[test]
fn anime_audio_changes_only_the_listed_scores() {
    use crate::AnimeAudio::{Dub, Sub};
    for flavor in [Flavor::Movie, Flavor::Series] {
        let english = "anime-remux-1080p";
        let german = "german-anime-hd-bluray-web";
        assert_eq!(
            audio_score(flavor, english, Sub, "Dubs Only"),
            Some(-10_000)
        );
        assert_eq!(
            audio_score(flavor, english, Sub, "Anime Dual Audio"),
            Some(0)
        );
        assert_eq!(audio_score(flavor, english, Dub, "Dubs Only"), Some(0));
        assert_eq!(
            audio_score(flavor, english, Dub, "Anime Dual Audio"),
            Some(101)
        );
        assert_eq!(
            audio_score(flavor, german, Dub, "German Subbed"),
            Some(9_000)
        );
        assert_eq!(audio_score(flavor, german, Dub, "German"), Some(10_000));
        assert_eq!(audio_score(flavor, german, Dub, "German DL"), Some(11_000));
        assert_eq!(
            audio_score(flavor, german, Sub, "German Subbed"),
            Some(12_000)
        );
        assert_eq!(audio_score(flavor, german, Sub, "German"), Some(-10_000));
        assert_eq!(audio_score(flavor, german, Sub, "German DL"), Some(11_000));
        let regular = profile(flavor, "german-hd-bluray-web").expect("a profile");
        assert!(!regular.anime());
        let changed = regular.for_anime_audio(Sub);
        assert!(
            regular
                .formats()
                .iter()
                .zip(changed.formats())
                .all(|(left, right)| left.1 == right.1)
        );
        let base = profile(flavor, english).expect("a profile");
        let dub = base.for_anime_audio(Dub);
        let differences = base
            .formats()
            .iter()
            .zip(dub.formats())
            .filter(|(left, right)| left.1 != right.1)
            .count();
        assert_eq!(differences, 2);
    }
}

const PICK_SCORE: i32 = 50_000;
const REMUX: &str = "Show.S01E01.1080p.BluRay.REMUX.AVC.FLAC-BMF";
const ENCODE: &str = "[Encoder] Show - 01 (BD 1080p HEVC FLAC)";

fn picked(title: &str, standing: Standing, dual_audio: bool) -> Candidate<'static> {
    Candidate {
        pick: Some(Pick {
            standing,
            score: PICK_SCORE,
            dual_audio,
        }),
        ..episode(title, 1, true)
    }
}

const GERMAN_DUAL_LANGUAGE: &str = "Show.S01E01.German.DL.1080p.BluRay.x264-GRP";

fn german_dual_language(standing: Standing) -> Candidate<'static> {
    let parsed = Box::leak(Box::new(
        parse_episode_title(GERMAN_DUAL_LANGUAGE).expect("an episode title"),
    ));
    let languages = Box::leak(
        crate::aggregate_languages(Flavor::Series, &parsed.languages, Language::Japanese)
            .into_boxed_slice(),
    );
    Candidate {
        release: Release::episode(parsed, languages, Some(Language::Japanese)),
        ..picked(GERMAN_DUAL_LANGUAGE, standing, false)
    }
}

fn anime_profile(slug: &str, audio: crate::AnimeAudio) -> crate::Profile {
    profile(Flavor::Series, slug)
        .expect("an anime profile")
        .for_anime_audio(audio)
}

fn first_title(profile: &crate::Profile, candidates: Vec<Candidate<'static>>) -> Option<String> {
    rank(profile, Protocol::Torrent, candidates)
        .first()
        .map(|decision| {
            decision
                .candidate
                .release
                .title
                .unwrap_or_default()
                .to_owned()
        })
}

#[test]
fn a_fitting_pick_beats_a_remux_and_the_minimum_score() {
    use crate::AnimeAudio::{Dub, Sub};
    let sub = anime_profile("anime-remux-1080p", Sub);
    let remux = episode(REMUX, 1, true);
    let encode = episode(ENCODE, 1, true);
    let plain = evaluate(&sub, encode);
    assert!(plain.standing.is_none());
    assert!(evaluate(&sub, remux).accepted());
    assert_eq!(
        first_title(&sub, vec![remux, encode]).as_deref(),
        Some(REMUX)
    );
    let best = picked(ENCODE, Standing::Best, false);
    let decision = evaluate(&sub, best);
    assert_eq!(decision.standing, Some(Standing::Best));
    assert!(decision.accepted(), "{:?}", decision.rejections);
    assert_eq!(decision.score, plain.score + PICK_SCORE);
    assert_eq!(
        first_title(&sub, vec![remux, best]).as_deref(),
        Some(ENCODE)
    );
    let alternative = picked(REMUX, Standing::Alternative, false);
    assert_eq!(
        first_title(&sub, vec![alternative, best]).as_deref(),
        Some(ENCODE)
    );

    let dub = anime_profile("anime-remux-1080p", Dub);
    assert_eq!(evaluate(&dub, best).standing, None);
    let dual = picked(ENCODE, Standing::Best, true);
    assert_eq!(evaluate(&dub, dual).standing, Some(Standing::Best));
    assert_eq!(
        first_title(&dub, vec![remux, dual]).as_deref(),
        Some(ENCODE)
    );
}

#[test]
fn a_pick_without_the_wanted_language_has_no_effect() {
    use crate::AnimeAudio::{Dub, Sub};
    let sub = anime_profile("anime-remux-1080p", Sub);
    let dubbed = picked("[Golumpa] Show - 01 (BD 1080p)", Standing::Best, true);
    assert_eq!(evaluate(&sub, dubbed).standing, None);

    let german_sub = anime_profile("german-anime-hd-bluray-web", Sub);
    let german_dub = anime_profile("german-anime-hd-bluray-web", Dub);
    for profile in [&german_sub, &german_dub] {
        assert_eq!(
            evaluate(profile, picked(ENCODE, Standing::Best, true)).standing,
            None
        );
    }
    let subbed = picked(
        "[Encoder] Show - 01 [GerSub] (BD 1080p)",
        Standing::Best,
        false,
    );
    assert_eq!(evaluate(&german_sub, subbed).standing, Some(Standing::Best));
    assert_eq!(evaluate(&german_dub, subbed).standing, None);
    let dual = german_dual_language(Standing::Alternative);
    assert_eq!(
        evaluate(&german_dub, dual).standing,
        Some(Standing::Alternative)
    );

    let regular = profile(Flavor::Series, "web-1080p-alternative").expect("a profile");
    assert_eq!(
        evaluate(regular, picked(ENCODE, Standing::Best, false)).standing,
        None
    );
}
