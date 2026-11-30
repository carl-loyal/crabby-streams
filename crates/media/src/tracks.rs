use std::cmp::Reverse;

use crabby_config::{AnimeAudio, Language};

use crate::info::{Kind, MediaInfo, StreamInfo};

const JAPANESE: &str = "ja";
const ENGLISH: &str = "en";
const COMMENTARY: &str = "commentary";
const SIGNS: [&str; 2] = ["sign", "song"];
const FORCED: &str = "forced";
const FULL: &str = "full";

const LANGUAGES: [(&str, &[&str]); 40] = [
    ("ar", &["ara"]),
    ("bg", &["bul"]),
    ("ca", &["cat"]),
    ("cs", &["cze", "ces"]),
    ("da", &["dan"]),
    ("de", &["ger", "deu"]),
    ("el", &["gre", "ell"]),
    ("en", &["eng"]),
    ("es", &["spa"]),
    ("et", &["est"]),
    ("fa", &["per", "fas"]),
    ("fi", &["fin"]),
    ("fr", &["fre", "fra"]),
    ("he", &["heb"]),
    ("hi", &["hin"]),
    ("hr", &["hrv"]),
    ("hu", &["hun"]),
    ("id", &["ind"]),
    ("is", &["ice", "isl"]),
    ("it", &["ita"]),
    ("ja", &["jpn"]),
    ("ko", &["kor"]),
    ("lt", &["lit"]),
    ("lv", &["lav"]),
    ("ms", &["may", "msa"]),
    ("nl", &["dut", "nld"]),
    ("no", &["nor", "nob", "nno"]),
    ("pl", &["pol"]),
    ("pt", &["por"]),
    ("ro", &["rum", "ron"]),
    ("ru", &["rus"]),
    ("sk", &["slo", "slk"]),
    ("sl", &["slv"]),
    ("sr", &["srp"]),
    ("sv", &["swe"]),
    ("ta", &["tam"]),
    ("th", &["tha"]),
    ("tr", &["tur"]),
    ("uk", &["ukr"]),
    ("zh", &["chi", "zho"]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preference<'a> {
    pub language: Language,
    pub anime: bool,
    pub anime_audio: AnimeAudio,
    pub original_language: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tracks {
    pub audio: Option<usize>,
    pub subtitle: Option<usize>,
}

pub fn same_language(stream: Option<&str>, code: &str) -> bool {
    let Some(stream) = stream else {
        return false;
    };
    let stream = stream.split(['-', '_']).next().unwrap_or_default();
    let code = code.split(['-', '_']).next().unwrap_or_default();
    if stream.eq_ignore_ascii_case(code) {
        return true;
    }
    LANGUAGES
        .iter()
        .find(|(short, long)| {
            short.eq_ignore_ascii_case(code)
                || long.iter().any(|long| long.eq_ignore_ascii_case(code))
        })
        .is_some_and(|(short, long)| {
            short.eq_ignore_ascii_case(stream)
                || long.iter().any(|long| long.eq_ignore_ascii_case(stream))
        })
}

fn title_has(stream: &StreamInfo, words: &[&str]) -> bool {
    stream.title.as_deref().is_some_and(|title| {
        let title = title.to_ascii_lowercase();
        words.iter().any(|word| title.contains(word))
    })
}

pub fn is_forced(stream: &StreamInfo) -> bool {
    stream.forced || title_has(stream, &[FORCED])
}

pub fn signs_only(stream: &StreamInfo) -> bool {
    title_has(stream, &SIGNS) && !title_has(stream, &[FULL])
}

fn streams(info: &MediaInfo, audio: bool) -> impl Iterator<Item = &StreamInfo> {
    info.streams.iter().filter(move |stream| match stream.kind {
        Kind::Audio(_) => audio,
        Kind::Subtitle(_) => !audio,
        _ => false,
    })
}

fn channels(stream: &StreamInfo) -> u16 {
    match &stream.kind {
        Kind::Audio(audio) => audio.channels,
        _ => 0,
    }
}

fn best_audio<'a>(info: &'a MediaInfo, language: Option<&str>) -> Option<&'a StreamInfo> {
    streams(info, true)
        .filter(|stream| {
            language.is_none_or(|code| same_language(stream.language.as_deref(), code))
        })
        .min_by_key(|stream| {
            (
                title_has(stream, &[COMMENTARY]),
                !stream.default,
                Reverse(channels(stream)),
                stream.index,
            )
        })
}

fn text(stream: &StreamInfo) -> bool {
    matches!(stream.kind, Kind::Subtitle(subtitle) if subtitle.text)
}

fn full_subtitle<'a>(info: &'a MediaInfo, language: &str) -> Option<&'a StreamInfo> {
    streams(info, false)
        .filter(|stream| same_language(stream.language.as_deref(), language) && !is_forced(stream))
        .min_by_key(|stream| {
            (
                signs_only(stream),
                stream.hearing_impaired,
                title_has(stream, &[COMMENTARY]),
                !stream.default,
                !text(stream),
                stream.index,
            )
        })
}

fn forced_subtitle<'a>(info: &'a MediaInfo, language: &str) -> Option<&'a StreamInfo> {
    streams(info, false)
        .filter(|stream| same_language(stream.language.as_deref(), language) && is_forced(stream))
        .min_by_key(|stream| (!stream.default, !text(stream), stream.index))
}

pub fn default_tracks(info: &MediaInfo, preference: &Preference) -> Tracks {
    let user = preference.language.code();
    let subtitles_for = |audio: Option<&StreamInfo>| {
        let in_user_language =
            audio.is_some_and(|stream| same_language(stream.language.as_deref(), user));
        if in_user_language {
            forced_subtitle(info, user)
        } else {
            full_subtitle(info, user).or_else(|| {
                (user != ENGLISH)
                    .then(|| full_subtitle(info, ENGLISH))
                    .flatten()
            })
        }
    };
    let original = || {
        let wanted = if preference.anime {
            Some(JAPANESE)
        } else {
            preference.original_language
        };
        wanted
            .and_then(|code| best_audio(info, Some(code)))
            .or_else(|| {
                preference
                    .original_language
                    .and_then(|code| best_audio(info, Some(code)))
            })
            .or_else(|| best_audio(info, None))
    };
    let audio = if preference.anime && preference.anime_audio == AnimeAudio::Sub {
        original()
    } else {
        best_audio(info, Some(user)).or_else(original)
    };
    Tracks {
        audio: audio.map(|stream| stream.index),
        subtitle: subtitles_for(audio).map(|stream| stream.index),
    }
}
