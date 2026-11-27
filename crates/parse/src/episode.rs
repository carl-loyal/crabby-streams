use crate::pattern::bounded;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use crabby_regex::{Capture, Match};

use crate::Flavor;
use crate::group::parse_release_group;
use crate::language::{Language, parse_languages};
use crate::movie::{reject_before_parsing, simplify, unreverse};
use crate::quality::{QualityModel, parse_quality};
use crate::sonarr;
use crate::text::{
    byte_offset, contains_ignore_case, is_blank, parse_int, remove_file_extension, utf16_len,
    utf16_offset,
};

const NUMBER_WORDS: [&str; 10] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
];

const SHORT_MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

const FUTURE_DAYS: i64 = 14;
const SECONDS_PER_DAY: u64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl fmt::Display for Date {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{:04}-{:02}-{:02}",
            self.year, self.month, self.day
        )
    }
}

impl Date {
    pub fn new(year: i32, month: u32, day: u32) -> Option<Self> {
        let valid = (1..=9999).contains(&year)
            && (1..=12).contains(&month)
            && day >= 1
            && day <= days_in_month(year, month);
        valid.then_some(Self { year, month, day })
    }

    pub fn today() -> Self {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        Self::from_days(i64::try_from(seconds / SECONDS_PER_DAY).unwrap_or(0))
    }

    pub fn from_days(days: i64) -> Self {
        let shifted = days + 719_468;
        let era = shifted.div_euclid(146_097);
        let day_of_era = shifted.rem_euclid(146_097);
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_index = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_index + 2) / 5 + 1;
        let month = if month_index < 10 {
            month_index + 3
        } else {
            month_index - 9
        };
        let year = year_of_era + era * 400 + i64::from(month <= 2);
        Self {
            year: i32::try_from(year).unwrap_or(i32::MAX),
            month: u32::try_from(month).unwrap_or(1),
            day: u32::try_from(day).unwrap_or(1),
        }
    }

    pub fn days(self) -> i64 {
        let year = i64::from(self.year) - i64::from(self.month <= 2);
        let era = year.div_euclid(400);
        let year_of_era = year.rem_euclid(400);
        let month = i64::from(self.month);
        let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5
            + i64::from(self.day)
            - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        era * 146_097 + day_of_era - 719_468
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeriesTitleInfo {
    pub title: String,
    pub title_without_year: String,
    pub year: i32,
    pub all_titles: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedEpisode {
    pub series_title: String,
    pub title_info: SeriesTitleInfo,
    pub seasons: Vec<i32>,
    pub episodes: Vec<i32>,
    pub absolute_episodes: Vec<i32>,
    pub special_absolute_episodes: Vec<f64>,
    pub air_date: Option<Date>,
    pub daily_part: Option<i32>,
    pub full_season: bool,
    pub partial_season: bool,
    pub season_part: i32,
    pub season_extra: bool,
    pub split_episode: bool,
    pub mini_series: bool,
    pub special: bool,
    pub release_title: String,
    pub release_tokens: String,
    pub release_group: Option<String>,
    pub languages: Vec<Language>,
    pub quality: QualityModel,
}

impl ParsedEpisode {
    fn new(release_title: &str, quality: QualityModel) -> Self {
        Self {
            series_title: String::new(),
            title_info: SeriesTitleInfo::default(),
            seasons: vec![0],
            episodes: Vec::new(),
            absolute_episodes: Vec::new(),
            special_absolute_episodes: Vec::new(),
            air_date: None,
            daily_part: None,
            full_season: false,
            partial_season: false,
            season_part: 0,
            season_extra: false,
            split_episode: false,
            mini_series: false,
            special: false,
            release_title: release_title.to_owned(),
            release_tokens: String::new(),
            release_group: None,
            languages: Vec::new(),
            quality,
        }
    }

    pub fn multi_season(&self) -> bool {
        self.seasons.len() > 1
    }

    pub fn daily(&self) -> bool {
        self.air_date.is_some()
    }
}

enum Failure {
    NextPattern,
    Abort,
}

type Step<T> = Result<T, Failure>;

fn number(value: &str) -> Step<i32> {
    let normalized: String = value
        .chars()
        .map(|letter| {
            crabby_regex::decimal_value(letter)
                .and_then(|digit| char::from_digit(digit, 10))
                .unwrap_or(letter)
        })
        .collect();
    if let Some(parsed) = parse_int(&normalized) {
        return Ok(parsed);
    }
    let lower = value.to_lowercase();
    NUMBER_WORDS
        .iter()
        .position(|word| *word == lower)
        .and_then(|found| i32::try_from(found).ok())
        .ok_or(Failure::Abort)
}

fn decimal(value: &str) -> Step<f64> {
    let normalized: String = value
        .chars()
        .map(|letter| {
            crabby_regex::decimal_value(letter)
                .and_then(|digit| char::from_digit(digit, 10))
                .unwrap_or(letter)
        })
        .collect();
    let trimmed = normalized.trim();
    let valid = !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|letter| letter.is_ascii_digit() || matches!(letter, '.' | '+' | '-' | 'e' | 'E'));
    if !valid {
        return Err(Failure::Abort);
    }
    trimmed.parse().map_err(|_| Failure::Abort)
}

fn integer(value: &str) -> Step<i32> {
    parse_int(value).ok_or(Failure::Abort)
}

fn end(capture: Option<Capture<'_>>) -> usize {
    capture.map_or(0, |capture| capture.end())
}

pub fn parse_episode_title(title: &str) -> Option<ParsedEpisode> {
    bounded(|| episode_title(title)).flatten()
}

fn episode_title(title: &str) -> Option<ParsedEpisode> {
    if reject_before_parsing(Flavor::Series, title) {
        return None;
    }
    let title = unreverse(Flavor::Series, title);
    let mut release_title = remove_file_extension(Flavor::Series, &title)
        .replace('\u{3010}', "[")
        .replace('\u{3011}', "]");
    for replace in &sonarr::PRE_SUBSTITUTION {
        replace.try_replace(&mut release_title);
    }
    let mut simple_title = simplify(Flavor::Series, &release_title);
    let air_date = sonarr::SIX_DIGIT_AIR_DATE.find(&simple_title).map(|found| {
        (
            found.value("airyear").to_owned(),
            found.value("airmonth").to_owned(),
            found.value("airday").to_owned(),
            found.value("airdate").to_owned(),
        )
    });
    if let Some((year, month, day, whole)) = air_date
        && (month != "00" || day != "00")
        && !whole.is_empty()
    {
        simple_title = simple_title.replace(&whole, &format!("20{year}.{month}.{day}"));
    }
    for pattern in &sonarr::REPORT_TITLE {
        let matches = pattern.all(&simple_title);
        if matches.is_empty() {
            continue;
        }
        let mut result = match parse_matches(&matches, &simple_title, &release_title) {
            Ok(result) => result,
            Err(Failure::NextPattern) => continue,
            Err(Failure::Abort) => return None,
        };
        if result.full_season && contains_ignore_case(&result.release_tokens, "Special") {
            result.full_season = false;
            result.special = true;
        }
        result.languages = parse_languages(Flavor::Series, &result.release_tokens);
        result.quality = parse_quality(Flavor::Series, &title);
        result.release_group = parse_release_group(Flavor::Series, &release_title);
        let subgroup = matches[0].value("subgroup");
        if !is_blank(subgroup) {
            result.release_group = Some(subgroup.to_owned());
        }
        return Some(result);
    }
    None
}

fn parse_matches(
    matches: &[Match<'_, '_>],
    simple_title: &str,
    release_title: &str,
) -> Step<ParsedEpisode> {
    let first = &matches[0];
    let series_name = first.value("title").replace(['.', '_'], " ");
    let series_name = sonarr::REQUEST_INFO.replace(&series_name, "");
    let series_name = series_name.trim_matches(' ').to_owned();
    let air_year = parse_int(first.value("airyear")).unwrap_or(0);
    let mut last_index = end(first.group("title"));
    let placeholder = parse_quality(Flavor::Series, "");
    let mut result = if air_year < 1900 {
        let mut result = ParsedEpisode::new(release_title, placeholder);
        episode_numbers(matches, &mut result, &mut last_index)?;
        result
    } else {
        daily(first, air_year, release_title, placeholder, &mut last_index)?
    };
    let start = utf16_offset(simple_title, last_index);
    result.release_tokens = if start < utf16_len(release_title) {
        byte_offset(release_title, start).map_or_else(
            || release_title.to_owned(),
            |from| release_title[from..].to_owned(),
        )
    } else {
        release_title.to_owned()
    };
    result.title_info = title_info(&series_name, first)?;
    result.series_title = series_name;
    Ok(result)
}

fn episode_numbers(
    matches: &[Match<'_, '_>],
    result: &mut ParsedEpisode,
    last_index: &mut usize,
) -> Step<()> {
    let first_match = &matches[0];
    for found in matches {
        let episodes: Vec<Capture<'_>> = found.captures("episode").collect();
        let absolutes: Vec<Capture<'_>> = found.captures("absoluteepisode").collect();
        if let (Some(low), Some(high)) = (episodes.first(), episodes.last()) {
            let first = number(low.as_str())?;
            let last = number(high.as_str())?;
            if first > last {
                return Err(Failure::NextPattern);
            }
            result.episodes = (first..=last).collect();
            *last_index = (*last_index).max(high.end());
            if found.success("special") {
                result.special = true;
            }
            if found.success("splitepisode") {
                result.split_episode = true;
            }
        }
        if let (Some(low), Some(high)) = (absolutes.first(), absolutes.last()) {
            let first = decimal(low.as_str())?;
            let last = decimal(high.as_str())?;
            if first > last {
                return Err(Failure::NextPattern);
            }
            if first.fract() != 0.0 || last.fract() != 0.0 {
                if absolutes.len() != 1 {
                    return Err(Failure::NextPattern);
                }
                result.special_absolute_episodes = vec![first];
                result.special = true;
                *last_index = (*last_index).max(low.end());
            } else {
                result.absolute_episodes = (absolute(first)?..=absolute(last)?).collect();
                if found.success("special") {
                    result.special = true;
                }
                *last_index = (*last_index).max(high.end());
            }
        }
        if episodes.is_empty() && absolutes.is_empty() {
            if !is_blank(first_match.value("extras")) {
                result.season_extra = true;
            }
            let season_part = first_match.value("seasonpart");
            if !is_blank(season_part) {
                result.season_part = integer(season_part)?;
                result.partial_season = true;
            } else if first_match.success("special") {
                result.special = true;
            } else {
                result.full_season = true;
            }
        }
        if episodes.len() == 2
            && first_match.success("episodecount")
            && episodes[1].as_str() == first_match.value("episodecount")
        {
            result.episodes.clear();
            result.full_season = true;
        }
    }
    let mut seasons = Vec::new();
    for season in first_match.captures("season") {
        if let Some(parsed) = parse_int(season.as_str()) {
            seasons.push(parsed);
            *last_index = (*last_index).max(season.end());
        }
    }
    seasons.sort_unstable();
    seasons.dedup();
    match seasons.as_slice() {
        [] if result.absolute_episodes.is_empty() && !result.episodes.is_empty() => {
            result.seasons = vec![1];
            result.mini_series = true;
        }
        [] => {}
        [low, high] => result.seasons = (*low..=*high).collect(),
        _ => result.seasons = seasons,
    }
    Ok(())
}

fn absolute(value: f64) -> Step<i32> {
    if value.is_finite() && value.abs() <= f64::from(i32::MAX) {
        Ok(value as i32)
    } else {
        Err(Failure::Abort)
    }
}

fn daily(
    first: &Match<'_, '_>,
    air_year: i32,
    release_title: &str,
    placeholder: QualityModel,
    last_index: &mut usize,
) -> Step<ParsedEpisode> {
    let (mut month, mut day);
    if first.success("ambiguousairmonth") && first.success("ambiguousairday") {
        month = integer(first.value("ambiguousairmonth"))?;
        day = integer(first.value("ambiguousairday"))?;
        if day <= 12 && month <= 12 {
            return Err(Failure::Abort);
        }
    } else if first.success("shortairmonth") {
        let short = first.value("shortairmonth").to_lowercase();
        let index = SHORT_MONTHS
            .iter()
            .position(|known| *known == short)
            .ok_or(Failure::Abort)?;
        month = i32::try_from(index + 1).map_err(|_| Failure::Abort)?;
        day = integer(first.value("airday"))?;
    } else {
        month = integer(first.value("airmonth"))?;
        day = integer(first.value("airday"))?;
    }
    if month > 12 {
        std::mem::swap(&mut month, &mut day);
    }
    let date = Date::new(
        air_year,
        u32::try_from(month).map_err(|_| Failure::Abort)?,
        u32::try_from(day).map_err(|_| Failure::Abort)?,
    )
    .ok_or(Failure::Abort)?;
    if date.days() > Date::today().days() + FUTURE_DAYS {
        return Err(Failure::Abort);
    }
    let epoch = Date {
        year: 1970,
        month: 1,
        day: 1,
    };
    if date < epoch && is_blank(first.value("titleyear")) {
        return Err(Failure::Abort);
    }
    for group in ["airyear", "airmonth", "airday"] {
        *last_index = (*last_index).max(end(first.group(group)));
    }
    let mut result = ParsedEpisode::new(release_title, placeholder);
    result.air_date = Some(date);
    if let Some(part) = first.group("part") {
        result.daily_part = Some(integer(part.as_str())?);
    }
    Ok(result)
}

fn title_info(title: &str, first: &Match<'_, '_>) -> Step<SeriesTitleInfo> {
    let mut info = SeriesTitleInfo {
        title: title.to_owned(),
        title_without_year: title.to_owned(),
        ..SeriesTitleInfo::default()
    };
    if let Some(found) = sonarr::YEAR_IN_TITLE.find(title) {
        info.title_without_year = found.value("title").to_owned();
        info.year = integer(found.value("year"))?;
    }
    if let Some(components) = sonarr::TITLE_COMPONENTS.find(&info.title_without_year) {
        info.all_titles = components
            .captures("title")
            .map(|capture| capture.as_str().to_owned())
            .collect();
    } else if first.captures("title").count() > 1 {
        info.all_titles = first
            .captures("title")
            .map(|capture| capture.as_str().replace(['.', '_'], " "))
            .collect();
    }
    Ok(info)
}
