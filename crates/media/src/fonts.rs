use std::collections::{HashMap, HashSet};

use bytes::Bytes;

use crate::info::{Kind, MediaInfo};
use crate::subtitle::{Script, font_extension};

const COLLECTION_TAG: &[u8] = b"ttcf";
const NAME_TAG: &[u8] = b"name";
const NAME_IDS: [u16; 4] = [1, 4, 6, 16];
const UNICODE_PLATFORM: u16 = 0;
const MAC_PLATFORM: u16 = 1;
const WINDOWS_PLATFORM: u16 = 3;
const WINDOWS_UTF16_ENCODINGS: [u16; 3] = [0, 1, 10];
const RECORD_ENCODING_AT: usize = 2;
const OFFSET_TABLE_BYTES: usize = 12;
const TABLE_RECORD_BYTES: usize = 16;
const NAME_HEADER_BYTES: usize = 6;
const NAME_RECORD_BYTES: usize = 12;
const COLLECTION_HEADER_BYTES: usize = 12;
const COLLECTION_OFFSET_BYTES: usize = 4;
const MAX_FACES: usize = 64;
const TABLE_COUNT_AT: usize = 4;
const TABLE_OFFSET_AT: usize = 8;
const NAME_COUNT_AT: usize = 2;
const NAME_STRINGS_AT: usize = 4;
const RECORD_NAME_ID_AT: usize = 6;
const RECORD_LENGTH_AT: usize = 8;
const RECORD_OFFSET_AT: usize = 10;
const COLLECTION_COUNT_AT: usize = 8;
const DEFAULT_FONT_COLUMN: usize = 1;
const STYLES_SECTION: &str = "styles]";
const FORMAT_PREFIX: &str = "Format:";
const STYLE_PREFIX: &str = "Style:";
const FONT_FIELD: &str = "fontname";
const FONT_OVERRIDE: &str = "\\fn";
const OVERRIDE_ENDS: [char; 2] = ['\\', '}'];
const VERTICAL_PREFIX: char = '@';
const NUL: char = '\0';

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
    name.split(NUL)
        .next()
        .unwrap_or_default()
        .trim()
        .trim_start_matches(VERTICAL_PREFIX)
        .to_lowercase()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontNames {
    pub names: HashSet<String>,
    pub readable: bool,
}

fn decoded(platform: u16, encoding: u16, raw: &[u8]) -> Option<(String, bool)> {
    match platform {
        UNICODE_PLATFORM | WINDOWS_PLATFORM => {
            let units: Vec<u16> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_be_bytes)
                .collect();
            let reliable =
                platform == UNICODE_PLATFORM || WINDOWS_UTF16_ENCODINGS.contains(&encoding);
            Some((String::from_utf16_lossy(&units), reliable))
        }
        MAC_PLATFORM => Some((
            raw.iter().copied().map(char::from).collect(),
            raw.is_ascii(),
        )),
        _ => None,
    }
}

fn face_names(data: &[u8], face: usize, names: &mut FontNames) -> Option<()> {
    let tables = usize::from(u16_at(data, face.checked_add(TABLE_COUNT_AT)?)?);
    let table = (0..tables)
        .map(|table| face + OFFSET_TABLE_BYTES + table * TABLE_RECORD_BYTES)
        .find(|record| data.get(*record..record + NAME_TAG.len()) == Some(NAME_TAG))?;
    let start = u32_at(data, table + TABLE_OFFSET_AT)?;
    let count = usize::from(u16_at(data, start.checked_add(NAME_COUNT_AT)?)?);
    let strings = start.checked_add(usize::from(u16_at(data, start + NAME_STRINGS_AT)?))?;
    for index in 0..count {
        let record = start + NAME_HEADER_BYTES + index * NAME_RECORD_BYTES;
        let platform = u16_at(data, record)?;
        let encoding = u16_at(data, record + RECORD_ENCODING_AT)?;
        if !NAME_IDS.contains(&u16_at(data, record + RECORD_NAME_ID_AT)?) {
            continue;
        }
        let length = usize::from(u16_at(data, record + RECORD_LENGTH_AT)?);
        let offset = strings.checked_add(usize::from(u16_at(data, record + RECORD_OFFSET_AT)?))?;
        if let Some((name, reliable)) = data
            .get(offset..offset.checked_add(length)?)
            .and_then(|raw| decoded(platform, encoding, raw))
        {
            let name = normalized(&name);
            if !name.is_empty() {
                names.names.insert(name);
                names.readable |= reliable;
            }
        }
    }
    Some(())
}

pub fn font_names(data: &[u8]) -> FontNames {
    let faces: Vec<usize> = if data.get(..COLLECTION_TAG.len()) == Some(COLLECTION_TAG) {
        let count = u32_at(data, COLLECTION_COUNT_AT)
            .unwrap_or(0)
            .min(MAX_FACES);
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
    let mut names = FontNames::default();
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
        } else if let Some(style) = line.strip_prefix(STYLE_PREFIX)
            && let Some(font) = style.split(',').nth(column.unwrap_or(DEFAULT_FONT_COLUMN))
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

pub fn attached_fonts(
    info: &MediaInfo,
    attachments: &HashMap<usize, Bytes>,
) -> HashMap<usize, FontNames> {
    info.streams
        .iter()
        .filter(|stream| {
            matches!(&stream.kind, Kind::Attachment(attachment) if font_extension(attachment).is_some())
        })
        .map(|stream| {
            let names = attachments
                .get(&stream.index)
                .map(|data| font_names(data))
                .unwrap_or_default();
            (stream.index, names)
        })
        .collect()
}

pub fn used_fonts<'a>(
    scripts: impl IntoIterator<Item = &'a Script>,
    fonts: &HashMap<usize, FontNames>,
) -> Option<HashSet<usize>> {
    let wanted: HashSet<String> = scripts.into_iter().flat_map(script_fonts).collect();
    let named = |font: &FontNames| font.names.iter().any(|name| wanted.contains(name));
    if !fonts.values().any(named) {
        return None;
    }
    Some(
        fonts
            .iter()
            .filter(|(_, font)| !font.readable || named(font))
            .map(|(&index, _)| index)
            .collect(),
    )
}
