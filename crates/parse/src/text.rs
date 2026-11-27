use crate::Flavor;
use crate::quality::extension_quality;
use crate::{radarr, sonarr};

const USENET_EXTENSIONS: [&str; 2] = [".par2", ".nzb"];

pub(crate) fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

pub(crate) fn parse_int(text: &str) -> Option<i32> {
    let trimmed = text.trim_matches(|letter: char| matches!(letter, '\t'..='\r' | ' '));
    let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    trimmed.parse().ok()
}

pub(crate) fn contains_ignore_case(text: &str, needle: &str) -> bool {
    text.to_lowercase().contains(&needle.to_lowercase())
}

pub(crate) fn path_extension(name: &str) -> &str {
    let file = name.rsplit('/').next().unwrap_or(name);
    match file.rfind('.') {
        Some(dot) if dot + 1 < file.len() => &file[dot..],
        _ => "",
    }
}

pub(crate) fn last_extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(dot) if dot + 1 < name.len() => &name[dot..],
        _ => "",
    }
}

pub(crate) fn remove_file_extension(flavor: Flavor, title: &str) -> String {
    let pattern = match flavor {
        Flavor::Movie => &radarr::FILE_EXTENSION,
        Flavor::Series => &sonarr::FILE_EXTENSION,
    };
    pattern.replace_with(title, |found| {
        let extension = found.as_str().to_lowercase();
        if extension_quality(flavor, &extension).is_some()
            || USENET_EXTENSIONS.contains(&extension.as_str())
        {
            String::new()
        } else {
            found.as_str().to_owned()
        }
    })
}

pub(crate) fn utf16_offset(text: &str, byte: usize) -> usize {
    text[..byte].encode_utf16().count()
}

pub(crate) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

pub(crate) fn byte_offset(text: &str, unit: usize) -> Option<usize> {
    let mut counted = 0;
    for (byte, letter) in text.char_indices() {
        if counted >= unit {
            return Some(byte);
        }
        counted += letter.len_utf16();
    }
    (counted >= unit).then_some(text.len())
}

pub(crate) fn has_letter_or_digit(text: &str) -> bool {
    text.chars().any(crabby_regex::is_letter_or_digit)
}
