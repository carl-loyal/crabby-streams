use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::synthetic::{ScriptTrack, Spec, build};
use crate::*;

const SFNT_VERSION: u32 = 0x0001_0000;
const TABLE_COUNT: u16 = 1;
const SEARCH_FIELDS: [u8; 6] = [0; 6];
const NAME_TABLE: &[u8; 4] = b"name";
const NO_CHECKSUM: u32 = 0;
const NAME_TABLE_START: usize = 28;
const NAME_FORMAT: u16 = 0;
const NAME_RECORDS: u16 = 1;
const NAME_STRINGS_START: u16 = 18;
const WINDOWS_PLATFORM: u16 = 3;
const UNICODE_BMP: u16 = 1;
const SHIFT_JIS: u16 = 2;
const MAC_PLATFORM: u16 = 1;
const NAME_HEADER_BYTES: usize = 6;
const RECORD_ENCODING_AT: usize = 2;
const ENGLISH: u16 = 0x409;
const FAMILY_NAME: u16 = 1;
const FIRST_STRING: u16 = 0;
const COLLECTION_TAG: &[u8; 4] = b"ttcf";
const COLLECTION_VERSION: u32 = 0x0001_0000;
const COLLECTION_HEADER_BYTES: usize = 12;
const COLLECTION_OFFSET_BYTES: usize = 4;
const HEADER: &str = "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\n\
     Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
     BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
     BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
     Style: Default,DejaVu Sans,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,\
     100,100,0,0,1,1,0,2,10,10,10,1\n\n[Events]\n\
     Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

fn number<T: TryFrom<usize>>(value: usize) -> T {
    T::try_from(value).ok().expect("a small number")
}

fn sfnt(name: &str, base: usize) -> Vec<u8> {
    let encoded: Vec<u8> = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut font = Vec::new();
    font.extend(SFNT_VERSION.to_be_bytes());
    font.extend(TABLE_COUNT.to_be_bytes());
    font.extend(SEARCH_FIELDS);
    font.extend(NAME_TABLE);
    font.extend(NO_CHECKSUM.to_be_bytes());
    font.extend(number::<u32>(base + NAME_TABLE_START).to_be_bytes());
    font.extend(number::<u32>(usize::from(NAME_STRINGS_START) + encoded.len()).to_be_bytes());
    for field in [
        NAME_FORMAT,
        NAME_RECORDS,
        NAME_STRINGS_START,
        WINDOWS_PLATFORM,
        UNICODE_BMP,
        ENGLISH,
        FAMILY_NAME,
        number(encoded.len()),
        FIRST_STRING,
    ] {
        font.extend(field.to_be_bytes());
    }
    font.extend(encoded);
    font
}

fn collection(names: &[&str]) -> Vec<u8> {
    let mut start = COLLECTION_HEADER_BYTES + names.len() * COLLECTION_OFFSET_BYTES;
    let mut offsets = Vec::new();
    let mut faces = Vec::new();
    for name in names {
        let face = sfnt(name, start);
        offsets.push(number::<u32>(start));
        start += face.len();
        faces.extend(face);
    }
    let mut data = COLLECTION_TAG.to_vec();
    data.extend(COLLECTION_VERSION.to_be_bytes());
    data.extend(number::<u32>(names.len()).to_be_bytes());
    for offset in offsets {
        data.extend(offset.to_be_bytes());
    }
    data.extend(faces);
    data
}

fn names(list: &[&str]) -> HashSet<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

fn readable(list: &[&str]) -> FontNames {
    FontNames {
        names: names(list),
        readable: true,
    }
}

#[test]
fn font_files_and_collections_give_their_family_names() {
    assert_eq!(
        font_names(&sfnt("DejaVu Sans", 0)),
        readable(&["dejavu sans"])
    );
    assert_eq!(
        font_names(&collection(&["Alpha", "Beta Bold"])),
        readable(&["alpha", "beta bold"])
    );
    let font = sfnt("DejaVu Sans", 0);
    for length in 0..font.len() {
        let _ = font_names(&font[..length]);
    }
    assert_eq!(font_names(b"not a font"), FontNames::default());
    let mut legacy = sfnt("Alpha", 0);
    let encoding = NAME_TABLE_START + NAME_HEADER_BYTES + RECORD_ENCODING_AT;
    legacy[encoding..encoding + 2].copy_from_slice(&SHIFT_JIS.to_be_bytes());
    assert_eq!(
        font_names(&legacy),
        FontNames {
            names: names(&["alpha"]),
            readable: false,
        }
    );
    assert_eq!(font_names(&sfnt("Alpha\0\0", 0)), readable(&["alpha"]));
    let mut mac = sfnt("\u{c3a9}", 0);
    let platform = NAME_TABLE_START + NAME_HEADER_BYTES;
    mac[platform..platform + 2].copy_from_slice(&MAC_PLATFORM.to_be_bytes());
    assert_eq!(
        font_names(&mac),
        FontNames {
            names: names(&["\u{e3}\u{a9}"]),
            readable: false,
        }
    );
    assert_eq!(font_names(&sfnt("\0Alpha", 0)), FontNames::default());
    let mut wide = sfnt("Foo", 0);
    wide[platform..platform + 2].copy_from_slice(&MAC_PLATFORM.to_be_bytes());
    assert_eq!(font_names(&wide), FontNames::default());
}

#[test]
fn a_script_names_the_fonts_of_its_styles_and_overrides() {
    let cue = |event: &str| Cue {
        start: Duration::ZERO,
        end: Duration::from_secs(1),
        event: event.to_owned(),
    };
    let script = Script {
        header: HEADER.to_owned(),
        cues: vec![
            cue("0,Default,,0,0,0,,{\\fnOpen Sans\\b1}Hi"),
            cue("0,Default,,0,0,0,,{\\fn@Vertical}x{\\fn}y"),
        ],
    };
    assert_eq!(
        script_fonts(&script),
        names(&["dejavu sans", "open sans", "vertical"])
    );
}

#[test]
fn only_the_attached_fonts_a_script_names_are_used() {
    let pick = |font: &str| {
        let spec = Spec {
            scripts: vec![ScriptTrack {
                header: HEADER,
                events: vec![(0, 2000, "0,Default,,0,0,0,,Hello")],
            }],
            attachment: Some(("font.ttf", "font/ttf", sfnt(font, 0))),
            ..Spec::h264()
        };
        let mut source =
            open(Cursor::new(build(&spec)), Arc::new(AtomicBool::new(false))).expect("a demuxer");
        let info = source.info();
        let script_index = info
            .streams
            .iter()
            .find(|stream| matches!(stream.kind, Kind::Subtitle(_)))
            .expect("a script")
            .index;
        let attachment_index = info
            .streams
            .iter()
            .find(|stream| matches!(stream.kind, Kind::Attachment(_)))
            .expect("a font")
            .index;
        let script =
            read_text(&mut source, script_index, &AtomicBool::new(false)).expect("a script");
        let fonts = attached_fonts(&info, &source.attachments());
        (used_fonts([&script], &fonts), attachment_index)
    };
    let (used, index) = pick("DejaVu Sans");
    assert_eq!(used, Some(HashSet::from([index])));
    let (unused, _) = pick("Other Font");
    assert_eq!(unused, None);
}

#[test]
fn the_fonts_of_every_script_and_each_unreadable_font_are_kept() {
    let script = |font: &str| Script {
        header: format!("[V4+ Styles]\nStyle: Default,{font},20\n"),
        cues: Vec::new(),
    };
    let legacy = FontNames {
        names: names(&["epsilon"]),
        readable: false,
    };
    let fonts = HashMap::from([
        (1, readable(&["alpha"])),
        (2, readable(&["dfpbeta-w4", "beta"])),
        (3, FontNames::default()),
        (4, readable(&["gamma"])),
        (5, legacy),
    ]);
    assert_eq!(
        used_fonts([&script("Alpha"), &script("Beta")], &fonts),
        Some(HashSet::from([1, 2, 3, 5]))
    );
    assert_eq!(
        used_fonts([&script("Epsilon")], &fonts),
        Some(HashSet::from([3, 5]))
    );
    assert_eq!(used_fonts([&script("Delta")], &fonts), None);
}
