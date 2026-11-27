use crabby_parse::{
    Date, Detection, Flavor, Language, Modifier, ParsedEpisode, QualityModel, Source,
    parse_episode_title, parse_languages, parse_movie_title, parse_quality, parse_release_group,
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    api: String,
    method: String,
    title: String,
    source: Option<String>,
    resolution: Option<u32>,
    modifier: Option<String>,
    quality: Option<String>,
    version: Option<u32>,
    repack: Option<bool>,
    real: Option<u32>,
    source_from: Option<String>,
    resolution_from: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    release_group: Option<Option<String>>,
    languages_contain: Option<Vec<String>>,
    languages_exactly: Option<Vec<String>>,
    languages_first: Option<String>,
    language_count: Option<usize>,
    none: Option<bool>,
    series_title: Option<String>,
    seasons: Option<Vec<i32>>,
    episodes: Option<Vec<i32>>,
    single_or_default_episode: Option<i32>,
    absolute: Option<Vec<i32>>,
    special_absolute: Option<Vec<f64>>,
    air_date: Option<String>,
    relative_days: Option<i64>,
    relative_air_date: Option<bool>,
    daily_part: Option<i32>,
    full_season: Option<bool>,
    partial_season: Option<bool>,
    season_part: Option<i32>,
    season_extra: Option<bool>,
    multi_season: Option<bool>,
    split_episode: Option<bool>,
    special: Option<bool>,
    directory: Option<bool>,
    primary_title: Option<String>,
    titles: Option<Vec<String>>,
    loose_title: Option<String>,
    year: Option<u32>,
    title_without_year: Option<String>,
    title_year: Option<i32>,
    any: Option<bool>,
    quality_known: Option<bool>,
    release_title: Option<String>,
    all_titles: Option<Vec<String>>,
    loose_series_title: Option<String>,
}

fn loose(title: &str) -> String {
    title
        .chars()
        .filter(|letter| letter.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn check_movie(report: &mut Report, check: &Check) {
    let parsed = parse_movie_title(&check.title, check.directory.unwrap_or(false));
    if check.none == Some(true) {
        if let Some(parsed) = parsed {
            report.fail(&format!("want no result, got {parsed:?}"));
        }
        return;
    }
    let Some(parsed) = parsed else {
        report.fail("want a movie, got none");
        return;
    };
    if check.languages_contain.is_some()
        || check.languages_exactly.is_some()
        || check.language_count.is_some()
        || check.languages_first.is_some()
    {
        check_languages(report, check, &parsed.languages);
    }
    let primary = parsed.titles.first().cloned().unwrap_or_default();
    report.expect(
        "primary title",
        check.primary_title.clone(),
        primary.clone(),
    );
    report.expect("titles", check.titles.clone(), parsed.titles.clone());
    report.expect(
        "loose title",
        check.loose_title.as_deref().map(loose),
        loose(&primary),
    );
    report.expect("year", check.year, parsed.year);
    report.expect(
        "release group",
        check.release_group.clone(),
        parsed.release_group.clone(),
    );
}

fn nullable<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

struct Report {
    failures: Vec<String>,
    check: String,
}

impl Report {
    fn expect<T: PartialEq + std::fmt::Debug>(&mut self, field: &str, want: Option<T>, got: T) {
        if let Some(want) = want
            && want != got
        {
            self.failures.push(format!(
                "{}: {field}: want {want:?}, got {got:?}",
                self.check
            ));
        }
    }

    fn fail(&mut self, message: &str) {
        self.failures.push(format!("{}: {message}", self.check));
    }
}

fn source_name(source: Source) -> String {
    format!("{source:?}")
}

fn modifier_name(modifier: Modifier) -> String {
    format!("{modifier:?}")
}

fn detection_name(detection: Detection) -> String {
    format!("{detection:?}")
}

fn names(languages: &[Language]) -> Vec<String> {
    languages
        .iter()
        .map(|language| language.name().to_owned())
        .collect()
}

fn sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values
}

fn check_quality(report: &mut Report, check: &Check, model: &QualityModel) {
    report.expect(
        "source",
        check.source.clone(),
        source_name(model.definition.source),
    );
    report.expect("resolution", check.resolution, model.definition.resolution);
    report.expect(
        "modifier",
        check.modifier.clone(),
        modifier_name(model.definition.modifier),
    );
    report.expect(
        "quality",
        check.quality.clone(),
        model.definition.name.to_owned(),
    );
    report.expect("version", check.version, model.revision.version);
    report.expect("repack", check.repack, model.revision.repack);
    report.expect("real", check.real, model.revision.real);
    report.expect(
        "source_from",
        check.source_from.clone(),
        detection_name(model.source_from),
    );
    report.expect(
        "resolution_from",
        check.resolution_from.clone(),
        detection_name(model.resolution_from),
    );
}

fn check_languages(report: &mut Report, check: &Check, languages: &[Language]) {
    let found = names(languages);
    if let Some(wanted) = &check.languages_contain {
        for language in wanted {
            if !found.contains(language) {
                report.fail(&format!("languages: {language} missing from {found:?}"));
            }
        }
    }
    report.expect(
        "languages",
        check.languages_exactly.clone().map(sorted),
        sorted(found.clone()),
    );
    report.expect(
        "first language",
        check.languages_first.clone(),
        found.first().cloned().unwrap_or_default(),
    );
    report.expect("language count", check.language_count, found.len());
}

fn relative_title(check: &Check) -> (String, Option<String>) {
    let Some(days) = check.relative_days else {
        return (check.title.clone(), None);
    };
    let date = Date::from_days(Date::today().days() + days);
    let title = check
        .title
        .replace("{year}", &format!("{:04}", date.year))
        .replace("{month}", &format!("{:02}", date.month))
        .replace("{day}", &format!("{:02}", date.day));
    (title, Some(date.to_string()))
}

fn check_episode(report: &mut Report, check: &Check) {
    let (title, relative_date) = relative_title(check);
    let parsed = parse_episode_title(&title);
    if check.none == Some(true) {
        if let Some(parsed) = parsed {
            report.fail(&format!("want no result, got {parsed:?}"));
        }
        return;
    }
    if check.any == Some(true) {
        return;
    }
    let Some(parsed) = parsed else {
        report.fail("want a result, got none");
        return;
    };
    if check.source_from.is_some() || check.resolution_from.is_some() {
        check_quality(report, check, &parsed.quality);
    }
    report.expect(
        "known quality",
        check.quality_known,
        parsed.quality.definition.name != "Unknown",
    );
    report.expect(
        "title without year",
        check.title_without_year.clone(),
        parsed.title_info.title_without_year.clone(),
    );
    report.expect("title year", check.title_year, parsed.title_info.year);
    report.expect(
        "release title",
        check.release_title.clone(),
        parsed.release_title.clone(),
    );
    report.expect(
        "all titles",
        check.all_titles.clone(),
        sorted(parsed.title_info.all_titles.clone()),
    );
    report.expect(
        "loose series title",
        check.loose_series_title.as_deref().map(loose),
        loose(&parsed.series_title),
    );
    if check.api == "episode" && check.languages_contain.is_some()
        || check.languages_exactly.is_some()
        || check.language_count.is_some()
    {
        check_languages(report, check, &parsed.languages);
    }
    check_episode_fields(report, check, &parsed, relative_date);
}

fn check_episode_fields(
    report: &mut Report,
    check: &Check,
    parsed: &ParsedEpisode,
    relative_date: Option<String>,
) {
    report.expect(
        "series title",
        check.series_title.clone(),
        parsed.series_title.clone(),
    );
    report.expect("seasons", check.seasons.clone(), parsed.seasons.clone());
    let mut episodes = parsed.episodes.clone();
    episodes.sort_unstable();
    report.expect("episodes", check.episodes.clone(), episodes);
    if let Some(want) = check.single_or_default_episode {
        match parsed.episodes.as_slice() {
            [] if want == 0 => {}
            [only] if *only == want => {}
            other => report.fail(&format!("single episode: want {want}, got {other:?}")),
        }
    }
    let mut absolute = parsed.absolute_episodes.clone();
    absolute.sort_unstable();
    report.expect("absolute", check.absolute.clone(), absolute);
    report.expect(
        "special absolute",
        check.special_absolute.clone(),
        parsed.special_absolute_episodes.clone(),
    );
    let air_date = parsed.air_date.map(|date| date.to_string());
    report.expect(
        "air date",
        check.air_date.clone().map(Some),
        air_date.clone(),
    );
    if check.relative_air_date == Some(true) {
        report.expect("air date", Some(relative_date), air_date);
    }
    report.expect("daily part", check.daily_part.map(Some), parsed.daily_part);
    report.expect("full season", check.full_season, parsed.full_season);
    report.expect(
        "partial season",
        check.partial_season,
        parsed.partial_season,
    );
    report.expect("season part", check.season_part, parsed.season_part);
    report.expect("season extra", check.season_extra, parsed.season_extra);
    report.expect("multi season", check.multi_season, parsed.multi_season());
    report.expect("split episode", check.split_episode, parsed.split_episode);
    report.expect("special", check.special, parsed.special);
    report.expect(
        "release group",
        check.release_group.clone(),
        parsed.release_group.clone(),
    );
}

fn run(flavor: Flavor, data: &str) -> (usize, Vec<String>) {
    let mut report = Report {
        failures: Vec::new(),
        check: String::new(),
    };
    let mut count = 0;
    for line in data.lines() {
        let check: Check = match serde_json::from_str(line) {
            Ok(check) => check,
            Err(error) => panic!("bad test data line {line}: {error}"),
        };
        count += 1;
        report.check = format!("{} {:?}", check.method, check.title);
        match check.api.as_str() {
            "quality" => check_quality(&mut report, &check, &parse_quality(flavor, &check.title)),
            "group" => report.expect(
                "release group",
                check.release_group.clone(),
                parse_release_group(flavor, &check.title),
            ),
            "languages" => {
                check_languages(&mut report, &check, &parse_languages(flavor, &check.title));
            }
            "movie" => check_movie(&mut report, &check),
            "episode" => check_episode(&mut report, &check),
            other => panic!("unknown api {other}"),
        }
    }
    (count, report.failures)
}

fn verify(flavor: Flavor, data: &str) {
    let (count, failures) = run(flavor, data);
    assert!(count > 0);
    assert!(
        failures.is_empty(),
        "{} of {count} upstream checks fail:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn radarr_test_cases_pass() {
    verify(Flavor::Movie, include_str!("data/movie.jsonl"));
}

#[test]
fn sonarr_test_cases_pass() {
    verify(Flavor::Series, include_str!("data/series.jsonl"));
}
