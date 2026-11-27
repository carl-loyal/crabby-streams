use std::collections::BTreeSet;
use std::fmt;

use crabby_config::oidc::{claims, precedence};
use crabby_config::{AnimeAudio, Language, Quality};
use serde_json::{Map, Value, json};

const SHOWN_VALUE_LETTERS: usize = 64;
const LANGUAGE_FIELD: &str = "language";
const QUALITY_FIELD: &str = "quality";
const CATEGORIES_FIELD: &str = "categories";
const ANIME_AUDIO_FIELD: &str = "anime_audio";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    Anime,
}

impl Category {
    pub const ALL: &'static [Self] = &[Self::Anime];

    pub const fn code(self) -> &'static str {
        match self {
            Self::Anime => "anime",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|category| category.code() == code)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub language: Language,
    pub quality: Quality,
    pub categories: BTreeSet<Category>,
    pub anime_audio: AnimeAudio,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            language: Language::En,
            quality: Quality::P1080,
            categories: BTreeSet::new(),
            anime_audio: AnimeAudio::Sub,
        }
    }
}

fn field<T>(map: &Map<String, Value>, name: &str, from_code: fn(&str) -> Option<T>) -> Option<T> {
    map.get(name).and_then(Value::as_str).and_then(from_code)
}

impl Preferences {
    pub fn anime(&self) -> bool {
        self.categories.contains(&Category::Anime)
    }

    pub fn to_json(&self) -> String {
        let categories: Vec<&str> = self
            .categories
            .iter()
            .map(|category| category.code())
            .collect();
        json!({
            LANGUAGE_FIELD: self.language.code(),
            QUALITY_FIELD: self.quality.code(),
            CATEGORIES_FIELD: categories,
            ANIME_AUDIO_FIELD: self.anime_audio.code(),
        })
        .to_string()
    }

    pub fn from_json(text: &str) -> Self {
        let defaults = Self::default();
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) else {
            return defaults;
        };
        Self {
            language: field(&map, LANGUAGE_FIELD, Language::from_code).unwrap_or(defaults.language),
            quality: field(&map, QUALITY_FIELD, Quality::from_code).unwrap_or(defaults.quality),
            categories: map
                .get(CATEGORIES_FIELD)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(Category::from_code)
                .collect(),
            anime_audio: field(&map, ANIME_AUDIO_FIELD, AnimeAudio::from_code)
                .unwrap_or(defaults.anime_audio),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Warning {
    Malformed {
        claim: &'static str,
    },
    Unknown {
        claim: &'static str,
        value: String,
    },
    Conflict {
        claim: &'static str,
        chosen: &'static str,
    },
}

impl fmt::Display for Warning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { claim } => {
                write!(
                    formatter,
                    "the claim {claim} is not a string or a list of strings"
                )
            }
            Self::Unknown { claim, value } => {
                write!(
                    formatter,
                    "the claim {claim} has the unknown value {value:?}"
                )
            }
            Self::Conflict { claim, chosen } => write!(
                formatter,
                "the claim {claim} has conflicting values, the server uses {chosen}"
            ),
        }
    }
}

fn split(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|letter: char| letter == ',' || letter.is_whitespace())
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
}

fn values(
    claim: &'static str,
    claims: &Map<String, Value>,
    warnings: &mut Vec<Warning>,
) -> Vec<String> {
    match claims.get(claim) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(text)) => split(text).collect(),
        Some(Value::Array(items)) => {
            let mut found = Vec::new();
            for item in items {
                match item.as_str() {
                    Some(text) => found.extend(split(text)),
                    None => warnings.push(Warning::Malformed { claim }),
                }
            }
            found
        }
        Some(_) => {
            warnings.push(Warning::Malformed { claim });
            Vec::new()
        }
    }
}

fn unknown(claim: &'static str, value: &str) -> Warning {
    Warning::Unknown {
        claim,
        value: value.chars().take(SHOWN_VALUE_LETTERS).collect(),
    }
}

struct Choice<T: 'static> {
    claim: &'static str,
    from_code: fn(&str) -> Option<T>,
    code: fn(T) -> &'static str,
    precedence: &'static [T],
    default: T,
}

impl<T: Copy + PartialEq> Choice<T> {
    fn choose(&self, claims: &Map<String, Value>, warnings: &mut Vec<Warning>) -> T {
        let mut known: Vec<T> = Vec::new();
        for value in values(self.claim, claims, warnings) {
            match (self.from_code)(&value) {
                Some(found) if !known.contains(&found) => known.push(found),
                Some(_) => {}
                None => warnings.push(unknown(self.claim, &value)),
            }
        }
        match known.as_slice() {
            [] => self.default,
            [only] => *only,
            _ => {
                let chosen = self
                    .precedence
                    .iter()
                    .copied()
                    .find(|candidate| known.contains(candidate))
                    .unwrap_or(known[0]);
                warnings.push(Warning::Conflict {
                    claim: self.claim,
                    chosen: (self.code)(chosen),
                });
                chosen
            }
        }
    }
}

pub fn preferences(claims: &Map<String, Value>) -> (Preferences, Vec<Warning>) {
    let defaults = Preferences::default();
    let mut warnings = Vec::new();
    let language = Choice {
        claim: claims::LANGUAGE,
        from_code: Language::from_code,
        code: Language::code,
        precedence: precedence::LANGUAGE,
        default: defaults.language,
    }
    .choose(claims, &mut warnings);
    let quality = Choice {
        claim: claims::QUALITY,
        from_code: Quality::from_code,
        code: Quality::code,
        precedence: precedence::QUALITY,
        default: defaults.quality,
    }
    .choose(claims, &mut warnings);
    let anime_audio = Choice {
        claim: claims::ANIME_AUDIO,
        from_code: AnimeAudio::from_code,
        code: AnimeAudio::code,
        precedence: precedence::ANIME_AUDIO,
        default: defaults.anime_audio,
    }
    .choose(claims, &mut warnings);
    let mut categories = BTreeSet::new();
    for value in values(claims::CATEGORIES, claims, &mut warnings) {
        match Category::from_code(&value) {
            Some(category) => {
                categories.insert(category);
            }
            None => warnings.push(unknown(claims::CATEGORIES, &value)),
        }
    }
    (
        Preferences {
            language,
            quality,
            categories,
            anime_audio,
        },
        warnings,
    )
}
