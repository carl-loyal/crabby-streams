use crate::pattern::bounded;
use crabby_regex::Match;

use crate::Flavor;
use crate::group::{common, parse_release_group};
use crate::language::{Language, parse_languages};
use crate::quality::{Quality, QualityModel, parse_quality, parse_quality_name};
use crate::radarr;
use crate::text::{
    byte_offset, has_letter_or_digit, is_blank, parse_int, remove_file_extension, utf16_len,
    utf16_offset,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedMovie {
    pub titles: Vec<String>,
    pub year: u32,
    pub release_group: Option<String>,
    pub languages: Vec<Language>,
    pub quality: QualityModel,
    pub release_title: String,
    pub simple_release_title: String,
}

impl ParsedMovie {
    pub fn primary_title(&self) -> &str {
        self.titles.first().map_or("", String::as_str)
    }
}

pub(crate) fn reject_before_parsing(flavor: Flavor, title: &str) -> bool {
    let lower = title.to_lowercase();
    if lower.contains("password") && lower.contains("yenc") {
        return true;
    }
    if !has_letter_or_digit(title) {
        return true;
    }
    let without_extension = remove_file_extension(flavor, title);
    match flavor {
        Flavor::Movie => radarr::REJECT_HASHED_RELEASES
            .iter()
            .any(|pattern| pattern.is_match(&without_extension)),
        Flavor::Series => crate::sonarr::REJECT_HASHED_RELEASES
            .iter()
            .chain(&crate::sonarr::SEASON_FOLDER)
            .any(|pattern| pattern.is_match(&without_extension)),
    }
}

pub(crate) fn unreverse(flavor: Flavor, title: &str) -> String {
    let reversed = match flavor {
        Flavor::Movie => &radarr::REVERSED_TITLE,
        Flavor::Series => &crate::sonarr::REVERSED_TITLE,
    };
    if !reversed.is_match(title) {
        return title.to_owned();
    }
    let without_extension = remove_file_extension(flavor, title);
    let mut unreversed: String = without_extension.chars().rev().collect();
    unreversed.push_str(&title[without_extension.len()..]);
    unreversed
}

pub(crate) fn simplify(flavor: Flavor, release_title: &str) -> String {
    let common = common(flavor);
    let (simple_title, clean_quality_brackets) = match flavor {
        Flavor::Movie => (&radarr::SIMPLE_TITLE, &radarr::CLEAN_QUALITY_BRACKETS),
        Flavor::Series => (
            &crate::sonarr::SIMPLE_TITLE,
            &crate::sonarr::CLEAN_QUALITY_BRACKETS,
        ),
    };
    let simple = simple_title.replace(release_title);
    let simple = common.website_prefix.replace(&simple);
    let simple = common.website_postfix.replace(&simple);
    let simple = common.clean_torrent_suffix.replace(&simple);
    clean_quality_brackets.replace_with(&simple, |found| {
        if parse_quality_name(flavor, found.as_str()).quality() == Quality::Unknown {
            found.as_str().to_owned()
        } else {
            String::new()
        }
    })
}

pub fn parse_movie_title(title: &str, is_directory: bool) -> Option<ParsedMovie> {
    bounded(|| movie_title(title, is_directory)).flatten()
}

fn movie_title(title: &str, is_directory: bool) -> Option<ParsedMovie> {
    if reject_before_parsing(Flavor::Movie, title) {
        return None;
    }
    let title = unreverse(Flavor::Movie, title);
    let release_title = remove_file_extension(Flavor::Movie, &title);
    let release_title = release_title
        .trim_matches(['-', '_'])
        .replace('\u{3010}', "[")
        .replace('\u{3011}', "]");
    let simple_title = simplify(Flavor::Movie, &release_title);
    let folder: &[_] = if is_directory {
        &radarr::REPORT_MOVIE_TITLE_FOLDER
    } else {
        &[]
    };
    for pattern in radarr::REPORT_MOVIE_TITLE.iter().chain(folder) {
        let Some(found) = pattern.find(&simple_title) else {
            continue;
        };
        let Some((titles, year)) = movie_titles(&found) else {
            continue;
        };
        let simple_release_title = mask_title(&simple_title, &found, &release_title)?;
        let mut release_group = parse_release_group(Flavor::Movie, &simple_release_title);
        let subgroup = found.value("subgroup");
        if !is_blank(subgroup) {
            release_group = Some(subgroup.to_owned());
        }
        let language_title = match release_group.as_deref() {
            Some(group) if !is_blank(group) => simple_release_title.replace(group, "RlsGrp"),
            _ => simple_release_title.clone(),
        };
        return Some(ParsedMovie {
            titles,
            year,
            release_group,
            languages: parse_languages(Flavor::Movie, &language_title),
            quality: parse_quality(Flavor::Movie, &title),
            release_title,
            simple_release_title,
        });
    }
    None
}

fn mask_title(simple_title: &str, found: &Match<'_, '_>, release_title: &str) -> Option<String> {
    let simple_release_title = radarr::SIMPLE_RELEASE_TITLE.replace(release_title, "");
    let Some(movie) = found.group("title") else {
        return Some(simple_release_title);
    };
    if is_blank(movie.as_str()) {
        return Some(simple_release_title);
    }
    let start = utf16_offset(simple_title, movie.start());
    let length = utf16_len(movie.as_str());
    if start + length > utf16_len(&simple_release_title) {
        return None;
    }
    let from = byte_offset(&simple_release_title, start)?;
    let to = byte_offset(&simple_release_title, start + length)?;
    let replacement = if movie.as_str().contains('.') {
        "A.Movie"
    } else {
        "A Movie"
    };
    Some(format!(
        "{}{replacement}{}",
        &simple_release_title[..from],
        &simple_release_title[to..]
    ))
}

fn is_single_digit(part: &str) -> bool {
    part.chars().count() == 1 && parse_int(part).is_some()
}

fn movie_titles(found: &Match<'_, '_>) -> Option<(Vec<String>, u32)> {
    let title = found.group("title")?;
    if title.as_str() == "(" {
        return None;
    }
    let name = title.as_str().replace('_', " ");
    let name = radarr::NORMALIZE_ALTERNATIVE_TITLE.replace(&name, " AKA ");
    let name = radarr::REQUEST_INFO.replace(&name, "");
    let parts: Vec<&str> = name.trim_matches(' ').split('.').collect();
    let mut movie_name = String::new();
    let mut previous_acronym = false;
    for (index, part) in parts.iter().enumerate() {
        let next = parts.get(index + 1).copied().unwrap_or("");
        let lower = part.to_lowercase();
        let single = part.chars().count() == 1;
        let letter = single
            && lower != "a"
            && parse_int(part).is_none()
            && (previous_acronym || index < parts.len() - 1)
            && (previous_acronym || !is_single_digit(next));
        let article = lower == "a" && (previous_acronym || next.chars().count() == 1);
        if letter || article || lower == "dr" {
            movie_name.push_str(part);
            movie_name.push('.');
            previous_acronym = true;
        } else {
            if previous_acronym {
                movie_name.push(' ');
                previous_acronym = false;
            }
            movie_name.push_str(part);
            movie_name.push(' ');
        }
    }
    let movie_name = movie_name.trim_matches(' ').to_owned();
    let year = parse_int(found.value("year"))
        .and_then(|year| u32::try_from(year).ok())
        .unwrap_or(0);
    let unbracketed = radarr::BRACKETED_ALTERNATIVE_TITLE.replace(&movie_name, "$1 AKA $2");
    let mut titles = vec![movie_name.clone()];
    let mut start = 0;
    let mut pieces = Vec::new();
    for separator in radarr::ALTERNATIVE_TITLE.all(&unbracketed) {
        pieces.push(&unbracketed[start..separator.start()]);
        start = separator.end();
    }
    pieces.push(&unbracketed[start..]);
    titles.extend(
        pieces
            .into_iter()
            .filter(|piece| !is_blank(piece) && *piece != movie_name)
            .map(str::to_owned),
    );
    Some((titles, year))
}
