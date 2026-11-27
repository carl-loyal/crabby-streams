#[path = "src/data.rs"]
mod data;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crabby_parse::{Language, Resolution, qualities};
use serde::Deserialize;
use serde_json::Value;

use data::{Condition, Data, Format, Group, GroupFormat, Guide, Item, Profile, Size, Sizes, Test};

const GUIDES_VARIABLE: &str = "CRABBY_TRASH_GUIDES";
const MOVIE_SOURCES: std::ops::RangeInclusive<i32> = 0..=9;
const SERIES_SOURCES: std::ops::RangeInclusive<i32> = 0..=7;
const MODIFIERS: std::ops::RangeInclusive<i32> = 0..=5;
const RELEASE_TYPES: std::ops::RangeInclusive<i32> = 0..=4;
const RESOLUTIONS: [Resolution; 8] = [
    Resolution::Unknown,
    Resolution::R360p,
    Resolution::R480p,
    Resolution::R540p,
    Resolution::R576p,
    Resolution::R720p,
    Resolution::R1080p,
    Resolution::R2160p,
];
const REVISION_VARIABLE: &str = "CRABBY_TRASH_REVISION";

#[derive(Clone, Copy, PartialEq)]
enum Flavor {
    Movie,
    Series,
}

impl Flavor {
    fn parse(self) -> crabby_parse::Flavor {
        match self {
            Self::Movie => crabby_parse::Flavor::Movie,
            Self::Series => crabby_parse::Flavor::Series,
        }
    }

    fn directory(self) -> &'static str {
        match self {
            Self::Movie => "radarr",
            Self::Series => "sonarr",
        }
    }
}

#[derive(Deserialize)]
struct RawFormat {
    trash_id: String,
    name: String,
    #[serde(default)]
    trash_scores: BTreeMap<String, i32>,
    specifications: Vec<RawSpecification>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSpecification {
    name: String,
    implementation: String,
    negate: bool,
    required: bool,
    fields: RawFields,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFields {
    value: Value,
    #[serde(rename = "exceptLanguage")]
    except_language: Option<bool>,
}

#[derive(Deserialize)]
struct RawGroup {
    trash_id: String,
    name: String,
    #[serde(default)]
    default: Option<String>,
    custom_formats: Vec<RawGroupFormat>,
    quality_profiles: RawGroupProfiles,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGroupFormat {
    #[serde(rename = "name")]
    _name: String,
    trash_id: String,
    required: bool,
    #[serde(default)]
    default: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGroupProfiles {
    include: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawProfile {
    trash_id: String,
    name: String,
    trash_score_set: Option<String>,
    trash_quality_definition: Option<BTreeMap<String, String>>,
    #[serde(rename = "minFormatScore")]
    min_format_score: i32,
    language: Option<String>,
    items: Vec<RawItem>,
    #[serde(rename = "formatItems")]
    format_items: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawItem {
    name: String,
    allowed: bool,
    #[serde(default)]
    items: Vec<String>,
}

#[derive(Deserialize)]
struct RawSizes {
    trash_id: String,
    #[serde(rename = "type")]
    kind: String,
    qualities: Vec<RawSize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSize {
    quality: String,
    min: f64,
    preferred: f64,
    max: f64,
}

fn files(directory: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", directory.display()))
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    paths.sort();
    paths
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> T {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("cannot parse {}: {error}", path.display()))
}

fn number(value: &Value, context: &str) -> i32 {
    value
        .as_i64()
        .and_then(|number| i32::try_from(number).ok())
        .unwrap_or_else(|| panic!("{context}: the value is not a number"))
}

fn pattern(value: &Value, context: &str) -> String {
    let source = value
        .as_str()
        .unwrap_or_else(|| panic!("{context}: the value is not a string"));
    if source.is_empty() {
        panic!("{context}: the regular expression is empty");
    }
    for candidate in [source.to_owned(), format!("(?i:{source})")] {
        if let Err(error) = crabby_regex::Regex::new(&candidate) {
            panic!("{context}: the regular expression does not compile: {error}");
        }
    }
    source.to_owned()
}

fn checked(value: i32, valid: bool, context: &str) -> i32 {
    assert!(valid, "{context}: the value {value} is not valid");
    value
}

fn test(flavor: Flavor, specification: &RawSpecification, context: &str) -> Test {
    let value = &specification.fields.value;
    let except = specification.fields.except_language;
    if except.is_some() && specification.implementation != "LanguageSpecification" {
        panic!("{context}: exceptLanguage is only for a language condition");
    }
    match (specification.implementation.as_str(), flavor) {
        ("ReleaseTitleSpecification", _) => Test::ReleaseTitle(pattern(value, context)),
        ("ReleaseGroupSpecification", _) => Test::ReleaseGroup(pattern(value, context)),
        ("SourceSpecification", _) => {
            let id = number(value, context);
            let sources = match flavor {
                Flavor::Movie => MOVIE_SOURCES,
                Flavor::Series => SERIES_SOURCES,
            };
            Test::Source(checked(id, sources.contains(&id), context))
        }
        ("ResolutionSpecification", _) => {
            let id = number(value, context);
            let known = RESOLUTIONS
                .iter()
                .any(|resolution| *resolution as i32 == id);
            Test::Resolution(checked(id, known, context))
        }
        ("QualityModifierSpecification", Flavor::Movie) => {
            let id = number(value, context);
            Test::QualityModifier(checked(id, MODIFIERS.contains(&id), context))
        }
        ("LanguageSpecification", _) => {
            let id = number(value, context);
            let known = Language::from_id(flavor.parse(), id).is_some();
            Test::Language {
                id: checked(id, known, context),
                except: except.unwrap_or(false),
            }
        }
        ("ReleaseTypeSpecification", Flavor::Series) => {
            let id = number(value, context);
            Test::ReleaseType(checked(id, RELEASE_TYPES.contains(&id), context))
        }
        ("IndexerFlagSpecification", _) => Test::IndexerFlag(number(value, context)),
        (implementation, _) => panic!("{context}: unknown condition type {implementation}"),
    }
}

fn format(flavor: Flavor, path: &Path) -> Format {
    let raw: RawFormat = read(path);
    let conditions = raw
        .specifications
        .iter()
        .map(|specification| {
            let context = format!("{} ({})", path.display(), specification.name);
            Condition {
                name: specification.name.clone(),
                test: test(flavor, specification, &context),
                negate: specification.negate,
                required: specification.required,
            }
        })
        .collect();
    Format {
        id: raw.trash_id,
        name: raw.name,
        scores: raw.trash_scores.into_iter().collect(),
        conditions,
    }
}

fn group(path: &Path) -> Group {
    let raw: RawGroup = read(path);
    Group {
        id: raw.trash_id,
        name: raw.name,
        default: raw
            .default
            .is_some_and(|value| value.eq_ignore_ascii_case("true")),
        formats: raw
            .custom_formats
            .into_iter()
            .map(|format| GroupFormat {
                id: format.trash_id,
                required: format.required,
                default: format.default,
            })
            .collect(),
        profiles: raw.quality_profiles.include.into_values().collect(),
    }
}

fn profile(path: &Path) -> Profile {
    let raw: RawProfile = read(path);
    let slug = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("a file name")
        .to_owned();
    Profile {
        id: raw.trash_id,
        slug,
        name: raw.name,
        score_set: raw.trash_score_set,
        min_format_score: raw.min_format_score,
        language: raw.language,
        size_table: raw.trash_quality_definition.map(|tables| {
            let mut ids = tables.into_values();
            let id = ids.next().expect("a size table");
            assert!(
                ids.next().is_none(),
                "{} names more than one size table",
                path.display()
            );
            id
        }),
        items: raw
            .items
            .into_iter()
            .map(|item| Item {
                name: item.name,
                allowed: item.allowed,
                qualities: item.items,
            })
            .collect(),
        formats: raw.format_items.into_values().collect(),
    }
}

fn sizes(path: &Path) -> Sizes {
    let raw: RawSizes = read(path);
    Sizes {
        id: raw.trash_id,
        kind: raw.kind,
        qualities: raw
            .qualities
            .into_iter()
            .map(|size| Size {
                quality: size.quality,
                min: size.min,
                preferred: size.preferred,
                max: size.max,
            })
            .collect(),
    }
}

fn check_unique<'a>(flavor: Flavor, kind: &str, ids: impl Iterator<Item = &'a str>) {
    let mut seen = HashSet::new();
    for id in ids {
        assert!(
            seen.insert(id),
            "{} has more than one {kind} with the id {id}",
            flavor.directory()
        );
    }
}

fn check_qualities(flavor: Flavor, profile: &Profile) {
    let known: HashSet<&str> = qualities(flavor.parse())
        .iter()
        .map(|definition| definition.name)
        .collect();
    for item in &profile.items {
        let names: Vec<&str> = if item.qualities.is_empty() {
            vec![item.name.as_str()]
        } else {
            item.qualities.iter().map(String::as_str).collect()
        };
        for name in names {
            assert!(
                known.contains(name),
                "{} profile {} names unknown quality {name}",
                flavor.directory(),
                profile.slug
            );
        }
    }
}

fn check_references(flavor: Flavor, guide: &Guide) {
    check_unique(
        flavor,
        "format",
        guide.formats.iter().map(|format| format.id.as_str()),
    );
    check_unique(
        flavor,
        "group",
        guide.groups.iter().map(|group| group.id.as_str()),
    );
    check_unique(
        flavor,
        "profile",
        guide.profiles.iter().map(|profile| profile.id.as_str()),
    );
    check_unique(
        flavor,
        "size table",
        guide.sizes.iter().map(|sizes| sizes.id.as_str()),
    );
    let formats: HashSet<&str> = guide
        .formats
        .iter()
        .map(|format| format.id.as_str())
        .collect();
    let profiles: HashSet<&str> = guide
        .profiles
        .iter()
        .map(|profile| profile.id.as_str())
        .collect();
    let tables: HashSet<&str> = guide.sizes.iter().map(|sizes| sizes.id.as_str()).collect();
    let name = flavor.directory();
    for profile in &guide.profiles {
        check_qualities(flavor, profile);
        for id in &profile.formats {
            assert!(
                formats.contains(id.as_str()),
                "{name} profile {} names unknown format {id}",
                profile.slug
            );
        }
        if let Some(table) = &profile.size_table {
            assert!(
                tables.contains(table.as_str()),
                "{name} profile {} names unknown size table {table}",
                profile.slug
            );
        }
    }
    for group in &guide.groups {
        for format in &group.formats {
            assert!(
                formats.contains(format.id.as_str()),
                "{name} group {} names unknown format {}",
                group.name,
                format.id
            );
        }
        for id in &group.profiles {
            assert!(
                profiles.contains(id.as_str()),
                "{name} group {} names unknown profile {id}",
                group.name
            );
        }
    }
}

fn guide(root: &Path, flavor: Flavor) -> Guide {
    let base = root.join(flavor.directory());
    let guide = Guide {
        formats: files(&base.join("cf"))
            .iter()
            .map(|path| format(flavor, path))
            .collect(),
        groups: files(&base.join("cf-groups"))
            .iter()
            .map(|path| group(path))
            .collect(),
        profiles: files(&base.join("quality-profiles"))
            .iter()
            .map(|path| profile(path))
            .collect(),
        sizes: files(&base.join("quality-size"))
            .iter()
            .map(|path| sizes(path))
            .collect(),
    };
    check_references(flavor, &guide);
    guide
}

fn main() {
    println!("cargo::rerun-if-env-changed={GUIDES_VARIABLE}");
    println!("cargo::rerun-if-env-changed={REVISION_VARIABLE}");
    let root = std::env::var_os(GUIDES_VARIABLE)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            panic!("{GUIDES_VARIABLE} must give the docs/json directory of the TRaSH Guides")
        });
    println!("cargo::rerun-if-changed={}", root.display());
    let data = Data {
        revision: std::env::var(REVISION_VARIABLE).unwrap_or_else(|_| "unknown".to_owned()),
        movie: guide(&root, Flavor::Movie),
        series: guide(&root, Flavor::Series),
    };
    let output = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("trash.json");
    std::fs::write(
        &output,
        serde_json::to_string(&data).expect("serializable data"),
    )
    .unwrap_or_else(|error| panic!("cannot write {}: {error}", output.display()));
}
