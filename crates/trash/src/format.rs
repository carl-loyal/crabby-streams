use std::mem::Discriminant;

use crabby_parse::{
    Definition, Flavor, Language, Modifier, ParsedEpisode, ParsedMovie, QualityModel, Source,
};
use crabby_regex::Regex;

use crate::data::{Condition, Format, Test};

const ORIGINAL_LANGUAGE: i32 = -2;
const DEFAULT_SCORE_SET: &str = "default";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReleaseType {
    Unknown = 0,
    SingleEpisode = 1,
    MultiEpisode = 2,
    SeasonPack = 3,
    MultiSeasonPack = 4,
}

impl ReleaseType {
    pub fn of(episode: &ParsedEpisode) -> Self {
        if episode.episodes.len() > 1 || episode.absolute_episodes.len() > 1 {
            Self::MultiEpisode
        } else if episode.episodes.len() == 1 || episode.absolute_episodes.len() == 1 {
            Self::SingleEpisode
        } else if episode.full_season && episode.multi_season() {
            Self::MultiSeasonPack
        } else if episode.full_season {
            Self::SeasonPack
        } else {
            Self::Unknown
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Release<'a> {
    pub flavor: Flavor,
    pub title: Option<&'a str>,
    pub filename: Option<&'a str>,
    pub group: Option<&'a str>,
    pub quality: QualityModel,
    pub languages: &'a [Language],
    pub original_language: Option<Language>,
    pub release_type: ReleaseType,
    pub indexer_flags: i32,
}

impl<'a> Release<'a> {
    pub fn movie(
        parsed: &'a ParsedMovie,
        languages: &'a [Language],
        original_language: Option<Language>,
    ) -> Self {
        Self {
            flavor: Flavor::Movie,
            title: Some(&parsed.simple_release_title),
            filename: None,
            group: parsed.release_group.as_deref(),
            quality: parsed.quality,
            languages,
            original_language,
            release_type: ReleaseType::Unknown,
            indexer_flags: 0,
        }
    }

    pub fn episode(
        parsed: &'a ParsedEpisode,
        languages: &'a [Language],
        original_language: Option<Language>,
    ) -> Self {
        Self {
            flavor: Flavor::Series,
            title: Some(&parsed.release_title),
            filename: None,
            group: parsed.release_group.as_deref(),
            quality: parsed.quality,
            languages,
            original_language,
            release_type: ReleaseType::of(parsed),
            indexer_flags: 0,
        }
    }
}

pub(crate) fn source_id(flavor: Flavor, definition: &Definition) -> i32 {
    match flavor {
        Flavor::Movie => match definition.source {
            Source::Unknown => 0,
            Source::Cam => 1,
            Source::Telesync => 2,
            Source::Telecine => 3,
            Source::Workprint => 4,
            Source::Dvd => 5,
            Source::Television => 6,
            Source::WebDl => 7,
            Source::WebRip => 8,
            Source::Bluray => 9,
        },
        Flavor::Series => match (definition.source, definition.modifier) {
            (Source::Television, Modifier::RawHd) => 2,
            (Source::Bluray, Modifier::Remux) => 7,
            (Source::Television, _) => 1,
            (Source::WebDl, _) => 3,
            (Source::WebRip, _) => 4,
            (Source::Dvd, _) => 5,
            (Source::Bluray, _) => 6,
            (
                Source::Unknown
                | Source::Cam
                | Source::Telesync
                | Source::Telecine
                | Source::Workprint,
                _,
            ) => 0,
        },
    }
}

fn modifier_id(modifier: Modifier) -> i32 {
    match modifier {
        Modifier::None => 0,
        Modifier::Regional => 1,
        Modifier::Screener => 2,
        Modifier::RawHd => 3,
        Modifier::BrDisk => 4,
        Modifier::Remux => 5,
    }
}

pub(crate) fn known_language(flavor: Flavor, language: Language) -> Language {
    if language.id(flavor).is_some() {
        language
    } else {
        Language::Unknown
    }
}

fn found(regex: &Regex, text: Option<&str>) -> bool {
    text.is_some_and(|text| regex.is_match(text).unwrap_or(false))
}

struct Compiled {
    condition: &'static Condition,
    regex: Option<Regex>,
}

impl Compiled {
    fn new(condition: &'static Condition) -> Self {
        let regex = match &condition.test {
            Test::ReleaseTitle(source) | Test::ReleaseGroup(source) => Some(
                Regex::new(&format!("(?i:{source})"))
                    .expect("the build script compiles each regular expression"),
            ),
            _ => None,
        };
        Self { condition, regex }
    }

    fn language(release: &Release, id: i32, except: bool) -> bool {
        let original = release
            .original_language
            .map(|original| known_language(release.flavor, original));
        let wanted = match original {
            Some(original) if id == ORIGINAL_LANGUAGE && original != Language::Unknown => {
                original.id(release.flavor)
            }
            _ => Some(id),
        };
        let mut languages = release
            .languages
            .iter()
            .map(|language| language.id(release.flavor));
        if except {
            languages.any(|language| language != wanted)
        } else {
            languages.any(|language| language == wanted)
        }
    }

    fn satisfied(&self, release: &Release) -> bool {
        let definition = &release.quality.definition;
        let hit = match (&self.condition.test, &self.regex) {
            (Test::ReleaseTitle(_), Some(regex)) => {
                found(regex, release.title) || found(regex, release.filename)
            }
            (Test::ReleaseGroup(_), Some(regex)) => found(regex, release.group),
            (Test::Source(id), _) => source_id(release.flavor, definition) == *id,
            (Test::Resolution(id), _) => i64::from(definition.resolution) == i64::from(*id),
            (Test::QualityModifier(id), _) => modifier_id(definition.modifier) == *id,
            (Test::Language { id, except }, _) => Self::language(release, *id, *except),
            (Test::ReleaseType(id), _) => release.release_type as i32 == *id,
            (Test::IndexerFlag(flag), _) => release.indexer_flags & flag == *flag,
            (Test::ReleaseTitle(_) | Test::ReleaseGroup(_), None) => false,
        };
        hit != self.condition.negate
    }
}

pub struct CustomFormat {
    format: &'static Format,
    kinds: Vec<Vec<Compiled>>,
}

impl CustomFormat {
    pub(crate) fn new(format: &'static Format) -> Self {
        let mut kinds: Vec<(Discriminant<Test>, Vec<Compiled>)> = Vec::new();
        for condition in &format.conditions {
            let kind = std::mem::discriminant(&condition.test);
            let compiled = Compiled::new(condition);
            match kinds.iter_mut().find(|(existing, _)| *existing == kind) {
                Some((_, conditions)) => conditions.push(compiled),
                None => kinds.push((kind, vec![compiled])),
            }
        }
        Self {
            format,
            kinds: kinds
                .into_iter()
                .map(|(_, conditions)| conditions)
                .collect(),
        }
    }

    pub fn id(&self) -> &'static str {
        &self.format.id
    }

    pub fn name(&self) -> &'static str {
        &self.format.name
    }

    pub fn score(&self, score_set: Option<&str>) -> i32 {
        let lookup = |set: &str| {
            self.format
                .scores
                .iter()
                .find(|(name, _)| name == set)
                .map(|(_, score)| *score)
        };
        score_set
            .and_then(lookup)
            .or_else(|| lookup(DEFAULT_SCORE_SET))
            .unwrap_or(0)
    }

    pub fn matches(&self, release: &Release) -> bool {
        self.kinds.iter().all(|conditions| {
            let mut any = false;
            for compiled in conditions {
                let satisfied = compiled.satisfied(release);
                if compiled.condition.required && !satisfied {
                    return false;
                }
                any |= satisfied;
            }
            any
        })
    }
}
