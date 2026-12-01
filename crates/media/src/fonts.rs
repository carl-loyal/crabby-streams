use std::collections::{HashMap, HashSet};

use bytes::Bytes;

use crate::info::{Kind, MediaInfo};
use crate::subtitle::{Script, font_extension};

const COLLECTION_TAG: &[u8] = b"ttcf";
const NAME_TAG: &[u8] = b"name";
const NAME_IDS: [u16; 3] = [1, 4, 16];
const UNICODE_PLATFORM: u16 = 0;
const MAC_PLATFORM: u16 = 1;
const WINDOWS_PLATFORM: u16 = 3;
const OFFSET_TABLE_BYTES: usize = 12;
const TABLE_RECORD_BYTES: usize = 16;
const NAME_HEADER_BYTES: usize = 6;
const NAME_RECORD_BYTES: usize = 12;
const COLLECTION_HEADER_BYTES: usize = 12;
const COLLECTION_OFFSET_BYTES: usize = 4;
const MAX_FACES: usize = 64;
const STYLES_SECTION: &str = "styles]";
const FORMAT_PREFIX: &str = "Format:";
const STYLE_PREFIX: &str = "Style:";
const FONT_FIELD: &str = "fontname";
const FONT_OVERRIDE: &str = "\\fn";
const OVERRIDE_ENDS: [char; 2] = ['\\', '}'];
const VERTICAL_PREFIX: char = '@';

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        data.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_at(data: &[u8], at: usize) -> Option<usize> {
    let value = u32::from_be_bytes(data.get(at..at.checked_add(4)?)?.try_into().ok()?);
    usize::try_from(value).ok()
}

fn normalized(name: &str) -> String {
    name.trim()
        .trim_start_matches(VERTICAL_PREFIX)
        .to_lowercase()
}

fn decoded(platform: u16, raw: &[u8]) -> Option<String> {
    match platform {
        UNICODE_PLATFORM | WINDOWS_PLATFORM => {
            let units: Vec<u16> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_be_bytes)
                .collect();
            Some(String::from_utf16_lossy(&units))
        }
        MAC_PLATFORM => Some(raw.iter().copied().map(char::from).collect()),
        _ => None,
    }
}

fn face_names(data: &[u8], face: usize, names: &mut HashSet<String>) -> Option<()> {
    let tables = usize::from(u16_at(data, face.checked_add(4)?)?);
    let table = (0..tables)
        .map(|table| face + OFFSET_TABLE_BYTES + table * TABLE_RECORD_BYTES)
        .find(|record| data.get(*record..record + NAME_TAG.len()) == Some(NAME_TAG))?;
    let start = u32_at(data, table + 8)?;
    let count = usize::from(u16_at(data, start.checked_add(2)?)?);
    let strings = start.checked_add(usize::from(u16_at(data, start + 4)?))?;
    for index in 0..count {
        let record = start + NAME_HEADER_BYTES + index * NAME_RECORD_BYTES;
        let platform = u16_at(data, record)?;
        if !NAME_IDS.contains(&u16_at(data, record + 6)?) {
            continue;
        }
        let length = usize::from(u16_at(data, record + 8)?);
        let offset = strings.checked_add(usize::from(u16_at(data, record + 10)?))?;
        if let Some(name) = data
            .get(offset..offset.checked_add(length)?)
            .and_then(|raw| decoded(platform, raw))
        {
            names.insert(normalized(&name));
        }
    }
    Some(())
}

pub fn font_names(data: &[u8]) -> HashSet<String> {
    let faces: Vec<usize> = if data.get(..COLLECTION_TAG.len()) == Some(COLLECTION_TAG) {
        let count = u32_at(data, 8).unwrap_or(0).min(MAX_FACES);
        (0..count)
            .filter_map(|face| {
                u32_at(
                    data,
                    COLLECTION_HEADER_BYTES + face * COLLECTION_OFFSET_BYTES,
                )
            })
            .collect()
    } else {
        vec![0]
    };
    let mut names = HashSet::new();
    for face in faces {
        let _ = face_names(data, face, &mut names);
    }
    names
}

pub fn script_fonts(script: &Script) -> HashSet<String> {
    let mut fonts = HashSet::new();
    let mut styles = false;
    let mut column = None;
    for line in script.header.lines().map(str::trim) {
        if line.starts_with('[') {
            styles = line.to_ascii_lowercase().ends_with(STYLES_SECTION);
            column = None;
            continue;
        }
        if !styles {
            continue;
        }
        if let Some(format) = line.strip_prefix(FORMAT_PREFIX) {
            column = format
                .split(',')
                .position(|field| field.trim().eq_ignore_ascii_case(FONT_FIELD));
        } else if let (Some(style), Some(column)) = (line.strip_prefix(STYLE_PREFIX), column)
            && let Some(font) = style.split(',').nth(column)
        {
            fonts.insert(normalized(font));
        }
    }
    for cue in &script.cues {
        for (at, _) in cue.event.match_indices(FONT_OVERRIDE) {
            let rest = &cue.event[at + FONT_OVERRIDE.len()..];
            let font = rest.split(OVERRIDE_ENDS).next().unwrap_or_default();
            fonts.insert(normalized(font));
        }
    }
    fonts.remove("");
    fonts
}

pub fn used_fonts(
    script: &Script,
    info: &MediaInfo,
    attachments: &HashMap<usize, Bytes>,
) -> Option<HashSet<usize>> {
    let wanted = script_fonts(script);
    if wanted.is_empty() {
        return None;
    }
    let used: HashSet<usize> = info
        .streams
        .iter()
        .filter(|stream| {
            matches!(&stream.kind, Kind::Attachment(attachment) if font_extension(attachment).is_some())
        })
        .filter(|stream| {
            attachments.get(&stream.index).is_some_and(|data| {
                font_names(data)
                    .iter()
                    .any(|name| wanted.contains(name))
            })
        })
        .map(|stream| stream.index)
        .collect();
    (!used.is_empty()).then_some(used)
}
