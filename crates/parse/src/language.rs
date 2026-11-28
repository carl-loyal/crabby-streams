use crate::pattern::bounded;
use std::sync::LazyLock;

use crabby_regex::Regex;

use crate::Flavor;
use crate::pattern::compile;
use crate::{radarr, sonarr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    Unknown,
    English,
    French,
    Spanish,
    German,
    Italian,
    Danish,
    Dutch,
    Japanese,
    Icelandic,
    Chinese,
    Russian,
    Polish,
    Vietnamese,
    Swedish,
    Norwegian,
    Finnish,
    Turkish,
    Portuguese,
    Flemish,
    Greek,
    Korean,
    Hungarian,
    Hebrew,
    Lithuanian,
    Czech,
    Hindi,
    Romanian,
    Thai,
    Bulgarian,
    PortugueseBrazil,
    Arabic,
    Ukrainian,
    Persian,
    Bengali,
    Slovak,
    Latvian,
    SpanishLatino,
    Catalan,
    Croatian,
    Serbian,
    Bosnian,
    Estonian,
    Tamil,
    Indonesian,
    Telugu,
    Macedonian,
    Slovenian,
    Malayalam,
    Kannada,
    Albanian,
    Afrikaans,
    Marathi,
    Tagalog,
    Urdu,
    Romansh,
    Mongolian,
    Georgian,
    Irish,
    Azerbaijani,
    Uzbek,
    Malay,
    Original,
}

use Language as L;

struct Entry {
    language: Language,
    name: &'static str,
    movie: Option<i32>,
    series: Option<i32>,
}

const fn entry(
    language: Language,
    name: &'static str,
    movie: Option<i32>,
    series: Option<i32>,
) -> Entry {
    Entry {
        language,
        name,
        movie,
        series,
    }
}

const LANGUAGES: [Entry; 63] = [
    entry(L::Unknown, "Unknown", Some(0), Some(0)),
    entry(L::English, "English", Some(1), Some(1)),
    entry(L::French, "French", Some(2), Some(2)),
    entry(L::Spanish, "Spanish", Some(3), Some(3)),
    entry(L::German, "German", Some(4), Some(4)),
    entry(L::Italian, "Italian", Some(5), Some(5)),
    entry(L::Danish, "Danish", Some(6), Some(6)),
    entry(L::Dutch, "Dutch", Some(7), Some(7)),
    entry(L::Japanese, "Japanese", Some(8), Some(8)),
    entry(L::Icelandic, "Icelandic", Some(9), Some(9)),
    entry(L::Chinese, "Chinese", Some(10), Some(10)),
    entry(L::Russian, "Russian", Some(11), Some(11)),
    entry(L::Polish, "Polish", Some(12), Some(12)),
    entry(L::Vietnamese, "Vietnamese", Some(13), Some(13)),
    entry(L::Swedish, "Swedish", Some(14), Some(14)),
    entry(L::Norwegian, "Norwegian", Some(15), Some(15)),
    entry(L::Finnish, "Finnish", Some(16), Some(16)),
    entry(L::Turkish, "Turkish", Some(17), Some(17)),
    entry(L::Portuguese, "Portuguese", Some(18), Some(18)),
    entry(L::Flemish, "Flemish", Some(19), Some(19)),
    entry(L::Greek, "Greek", Some(20), Some(20)),
    entry(L::Korean, "Korean", Some(21), Some(21)),
    entry(L::Hungarian, "Hungarian", Some(22), Some(22)),
    entry(L::Hebrew, "Hebrew", Some(23), Some(23)),
    entry(L::Lithuanian, "Lithuanian", Some(24), Some(24)),
    entry(L::Czech, "Czech", Some(25), Some(25)),
    entry(L::Hindi, "Hindi", Some(26), Some(27)),
    entry(L::Romanian, "Romanian", Some(27), Some(35)),
    entry(L::Thai, "Thai", Some(28), Some(32)),
    entry(L::Bulgarian, "Bulgarian", Some(29), Some(28)),
    entry(
        L::PortugueseBrazil,
        "Portuguese (Brazil)",
        Some(30),
        Some(33),
    ),
    entry(L::Arabic, "Arabic", Some(31), Some(26)),
    entry(L::Ukrainian, "Ukrainian", Some(32), Some(30)),
    entry(L::Persian, "Persian", Some(33), Some(37)),
    entry(L::Bengali, "Bengali", Some(34), None),
    entry(L::Slovak, "Slovak", Some(35), Some(31)),
    entry(L::Latvian, "Latvian", Some(36), Some(36)),
    entry(L::SpanishLatino, "Spanish (Latino)", Some(37), Some(34)),
    entry(L::Catalan, "Catalan", Some(38), Some(38)),
    entry(L::Croatian, "Croatian", Some(39), Some(39)),
    entry(L::Serbian, "Serbian", Some(40), Some(40)),
    entry(L::Bosnian, "Bosnian", Some(41), Some(41)),
    entry(L::Estonian, "Estonian", Some(42), Some(42)),
    entry(L::Tamil, "Tamil", Some(43), Some(43)),
    entry(L::Indonesian, "Indonesian", Some(44), Some(44)),
    entry(L::Telugu, "Telugu", Some(45), None),
    entry(L::Macedonian, "Macedonian", Some(46), Some(45)),
    entry(L::Slovenian, "Slovenian", Some(47), Some(46)),
    entry(L::Malayalam, "Malayalam", Some(48), Some(29)),
    entry(L::Kannada, "Kannada", Some(49), None),
    entry(L::Albanian, "Albanian", Some(50), None),
    entry(L::Afrikaans, "Afrikaans", Some(51), None),
    entry(L::Marathi, "Marathi", Some(52), None),
    entry(L::Tagalog, "Tagalog", Some(53), None),
    entry(L::Urdu, "Urdu", Some(54), Some(50)),
    entry(L::Romansh, "Romansh", Some(55), Some(51)),
    entry(L::Mongolian, "Mongolian", Some(56), None),
    entry(L::Georgian, "Georgian", Some(57), Some(52)),
    entry(L::Irish, "Irish", Some(58), Some(53)),
    entry(L::Azerbaijani, "Azerbaijani", None, Some(47)),
    entry(L::Uzbek, "Uzbek", None, Some(48)),
    entry(L::Malay, "Malay", None, Some(49)),
    entry(L::Original, "Original", Some(-2), Some(-2)),
];

const ISO_CODES: [(&str, Language); 61] = [
    ("en", L::English),
    ("fr", L::French),
    ("es", L::Spanish),
    ("de", L::German),
    ("it", L::Italian),
    ("da", L::Danish),
    ("nl", L::Dutch),
    ("ja", L::Japanese),
    ("is", L::Icelandic),
    ("zh", L::Chinese),
    ("cn", L::Chinese),
    ("ru", L::Russian),
    ("pl", L::Polish),
    ("vi", L::Vietnamese),
    ("sv", L::Swedish),
    ("no", L::Norwegian),
    ("nb", L::Norwegian),
    ("nn", L::Norwegian),
    ("fi", L::Finnish),
    ("tr", L::Turkish),
    ("pt", L::Portuguese),
    ("el", L::Greek),
    ("ko", L::Korean),
    ("hu", L::Hungarian),
    ("he", L::Hebrew),
    ("lt", L::Lithuanian),
    ("cs", L::Czech),
    ("hi", L::Hindi),
    ("ro", L::Romanian),
    ("th", L::Thai),
    ("bg", L::Bulgarian),
    ("ar", L::Arabic),
    ("uk", L::Ukrainian),
    ("fa", L::Persian),
    ("bn", L::Bengali),
    ("sk", L::Slovak),
    ("lv", L::Latvian),
    ("ca", L::Catalan),
    ("hr", L::Croatian),
    ("sr", L::Serbian),
    ("bs", L::Bosnian),
    ("et", L::Estonian),
    ("ta", L::Tamil),
    ("id", L::Indonesian),
    ("te", L::Telugu),
    ("mk", L::Macedonian),
    ("sl", L::Slovenian),
    ("ml", L::Malayalam),
    ("kn", L::Kannada),
    ("sq", L::Albanian),
    ("af", L::Afrikaans),
    ("mr", L::Marathi),
    ("tl", L::Tagalog),
    ("ur", L::Urdu),
    ("rm", L::Romansh),
    ("mn", L::Mongolian),
    ("ka", L::Georgian),
    ("ga", L::Irish),
    ("az", L::Azerbaijani),
    ("uz", L::Uzbek),
    ("ms", L::Malay),
];

impl Language {
    fn entry(self) -> &'static Entry {
        let index = LANGUAGES
            .iter()
            .position(|entry| entry.language == self)
            .unwrap_or(0);
        &LANGUAGES[index]
    }

    pub fn name(self) -> &'static str {
        self.entry().name
    }

    pub fn id(self, flavor: Flavor) -> Option<i32> {
        let entry = self.entry();
        match flavor {
            Flavor::Movie => entry.movie,
            Flavor::Series => entry.series,
        }
    }

    pub fn from_id(flavor: Flavor, id: i32) -> Option<Self> {
        LANGUAGES
            .iter()
            .find(|entry| entry.language.id(flavor) == Some(id))
            .map(|entry| entry.language)
    }

    pub fn from_iso(code: &str) -> Option<Self> {
        ISO_CODES
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(code))
            .map(|(_, language)| *language)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        LANGUAGES
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.language)
    }
}

const MOVIE_WORDS: &[(&[&str], Language)] = &[
    (&["english"], L::English),
    (&["spanish"], L::Spanish),
    (&["danish"], L::Danish),
    (&["dutch"], L::Dutch),
    (&["japanese"], L::Japanese),
    (&["icelandic"], L::Icelandic),
    (&["mandarin", "cantonese", "chinese"], L::Chinese),
    (&["korean"], L::Korean),
    (&["russian"], L::Russian),
    (&["romanian"], L::Romanian),
    (&["hindi"], L::Hindi),
    (&["arabic"], L::Arabic),
    (&["thai"], L::Thai),
    (&["bulgarian"], L::Bulgarian),
    (&["polish"], L::Polish),
    (&["vietnamese"], L::Vietnamese),
    (&["swedish"], L::Swedish),
    (&["norwegian"], L::Norwegian),
    (&["finnish"], L::Finnish),
    (&["turkish"], L::Turkish),
    (&["portuguese"], L::Portuguese),
    (&["brazilian"], L::PortugueseBrazil),
    (&["hungarian"], L::Hungarian),
    (&["hebrew"], L::Hebrew),
    (&["ukrainian"], L::Ukrainian),
    (&["persian"], L::Persian),
    (&["bengali"], L::Bengali),
    (&["slovak"], L::Slovak),
    (&["latvian"], L::Latvian),
    (&["latino"], L::SpanishLatino),
    (&["tamil"], L::Tamil),
    (&["telugu"], L::Telugu),
    (&["malayalam"], L::Malayalam),
    (&["kannada"], L::Kannada),
    (&["albanian"], L::Albanian),
    (&["afrikaans"], L::Afrikaans),
    (&["marathi"], L::Marathi),
    (&["tagalog"], L::Tagalog),
];

const MOVIE_CASE_SENSITIVE_GROUPS: &[(&str, Language)] = &[
    ("english", L::English),
    ("lithuanian", L::Lithuanian),
    ("czech", L::Czech),
    ("polish", L::Polish),
    ("bulgarian", L::Bulgarian),
    ("slovak", L::Slovak),
    ("spanish", L::Spanish),
    ("german", L::German),
];

const MOVIE_GROUPS: &[(&str, Language)] = &[
    ("english", L::English),
    ("italian", L::Italian),
    ("german", L::German),
    ("flemish", L::Flemish),
    ("greek", L::Greek),
    ("french", L::French),
    ("russian", L::Russian),
    ("bulgarian", L::Bulgarian),
    ("brazilian", L::PortugueseBrazil),
    ("dutch", L::Dutch),
    ("hungarian", L::Hungarian),
    ("hebrew", L::Hebrew),
    ("polish", L::Polish),
    ("chinese", L::Chinese),
    ("spanish", L::Spanish),
    ("catalan", L::Catalan),
    ("ukrainian", L::Ukrainian),
    ("latvian", L::Latvian),
    ("romanian", L::Romanian),
    ("telugu", L::Telugu),
    ("vietnamese", L::Vietnamese),
    ("japanese", L::Japanese),
    ("korean", L::Korean),
    ("urdu", L::Urdu),
    ("romansh", L::Romansh),
    ("mongolian", L::Mongolian),
    ("georgian", L::Georgian),
    ("irish", L::Irish),
    ("original", L::Original),
];

const SERIES_WORDS: &[(&[&str], Language)] = &[
    (&["spanish"], L::Spanish),
    (&["danish"], L::Danish),
    (&["dutch"], L::Dutch),
    (&["japanese"], L::Japanese),
    (&["icelandic"], L::Icelandic),
    (&["mandarin", "cantonese", "chinese"], L::Chinese),
    (&["korean"], L::Korean),
    (&["russian"], L::Russian),
    (&["polish"], L::Polish),
    (&["vietnamese"], L::Vietnamese),
    (&["swedish"], L::Swedish),
    (&["norwegian"], L::Norwegian),
    (&["finnish"], L::Finnish),
    (&["turkish"], L::Turkish),
    (&["portuguese"], L::Portuguese),
    (&["hungarian"], L::Hungarian),
    (&["hebrew"], L::Hebrew),
    (&["arabic"], L::Arabic),
    (&["hindi"], L::Hindi),
    (&["malayalam"], L::Malayalam),
    (&["ukrainian"], L::Ukrainian),
    (&["bulgarian"], L::Bulgarian),
    (&["slovak"], L::Slovak),
    (&["brazilian", "dublado"], L::PortugueseBrazil),
    (&["latino"], L::SpanishLatino),
    (&["latvian"], L::Latvian),
    (&["azerbaijani", "azerbaijan"], L::Azerbaijani),
    (&["uzbek", "uzbekistan"], L::Uzbek),
];

const SERIES_CASE_SENSITIVE_GROUPS: &[(&str, Language)] = &[
    ("lithuanian", L::Lithuanian),
    ("czech", L::Czech),
    ("polish", L::Polish),
    ("bulgarian", L::Bulgarian),
    ("slovak", L::Slovak),
    ("german", L::German),
];

const SERIES_GROUPS: &[(&str, Language)] = &[
    ("english", L::English),
    ("italian", L::Italian),
    ("german", L::German),
    ("flemish", L::Flemish),
    ("greek", L::Greek),
    ("french", L::French),
    ("russian", L::Russian),
    ("dutch", L::Dutch),
    ("hungarian", L::Hungarian),
    ("hebrew", L::Hebrew),
    ("polish", L::Polish),
    ("chinese", L::Chinese),
    ("bulgarian", L::Bulgarian),
    ("ukrainian", L::Ukrainian),
    ("spanish", L::Spanish),
    ("thai", L::Thai),
    ("romanian", L::Romanian),
    ("catalan", L::Catalan),
    ("latvian", L::Latvian),
    ("turkish", L::Turkish),
    ("urdu", L::Urdu),
    ("romansh", L::Romansh),
    ("georgian", L::Georgian),
    ("irish", L::Irish),
    ("japanese", L::Japanese),
    ("portuguese", L::Portuguese),
    ("original", L::Original),
];

static SERIES_LANGUAGE: LazyLock<Regex> = LazyLock::new(|| {
    let only = sonarr::LANGUAGES_ONLY.source();
    let only = only.strip_prefix("(?i)").unwrap_or(only);
    compile(&format!(
        "(?i)(?:{only})(?!(?:[-_. ](?:{only}))*[-_. ]subs?)"
    ))
});

fn add_words(languages: &mut Vec<Language>, lower: &str, words: &[(&[&str], Language)]) {
    for (needles, language) in words {
        if needles.iter().any(|needle| lower.contains(needle)) {
            languages.push(*language);
        }
    }
}

fn add_groups(
    languages: &mut Vec<Language>,
    found: &crabby_regex::Match<'_, '_>,
    groups: &[(&str, Language)],
) {
    for (group, language) in groups {
        if found.success(group) {
            languages.push(*language);
        }
    }
}

pub fn parse_languages(flavor: Flavor, title: &str) -> Vec<Language> {
    bounded(|| languages(flavor, title)).unwrap_or_else(|| vec![Language::Unknown])
}

fn languages(flavor: Flavor, title: &str) -> Vec<Language> {
    let mut languages = match flavor {
        Flavor::Movie => movie_languages(title),
        Flavor::Series => series_languages(title),
    };
    let title = match flavor {
        Flavor::Movie => title.to_owned(),
        Flavor::Series => clean_series_title(title),
    };
    let (dual, multi) = match flavor {
        Flavor::Movie => (
            &radarr::GERMAN_DUAL_LANGUAGE,
            &radarr::GERMAN_MULTI_LANGUAGE,
        ),
        Flavor::Series => (
            &sonarr::GERMAN_DUAL_LANGUAGE,
            &sonarr::GERMAN_MULTI_LANGUAGE,
        ),
    };
    if languages.is_empty() {
        languages.push(L::Unknown);
    }
    if languages == [L::German] {
        if dual.is_match(&title) {
            languages.push(L::Original);
        } else if multi.is_match(&title) {
            languages.push(L::Original);
            languages.push(L::English);
        }
    }
    let mut distinct = Vec::with_capacity(languages.len());
    for language in languages {
        if !distinct.contains(&language) {
            distinct.push(language);
        }
    }
    distinct
}

fn movie_languages(title: &str) -> Vec<Language> {
    let mut languages = Vec::new();
    add_words(&mut languages, &title.to_lowercase(), MOVIE_WORDS);
    for found in radarr::CASE_SENSITIVE_LANGUAGE.all(title) {
        add_groups(&mut languages, &found, MOVIE_CASE_SENSITIVE_GROUPS);
    }
    for found in radarr::LANGUAGE.all(title) {
        add_groups(&mut languages, &found, MOVIE_GROUPS);
    }
    languages
}

fn clean_series_title(title: &str) -> String {
    let mut title = title.to_owned();
    for replace in &sonarr::CLEAN_SERIES_TITLE {
        if replace.try_replace(&mut title) {
            break;
        }
    }
    title
}

fn series_languages(title: &str) -> Vec<Language> {
    let title = clean_series_title(title);
    let lower = title.to_lowercase();
    let mut languages = Vec::new();
    add_words(&mut languages, &lower, SERIES_WORDS);
    if let Some(found) = sonarr::CASE_SENSITIVE_LANGUAGE.find(&title) {
        add_groups(&mut languages, &found, SERIES_CASE_SENSITIVE_GROUPS);
    }
    for found in crate::pattern::all(&SERIES_LANGUAGE, &title) {
        add_groups(&mut languages, &found, SERIES_GROUPS);
    }
    if lower.contains("english") {
        languages.push(L::English);
    }
    languages
}
