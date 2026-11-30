use std::io::Read;

use flate2::read::DeflateDecoder;
use lzma_rust2::Lzma2Reader;

use crate::Error;

pub const LONGEST_TEXT_BYTES: usize = 16 * 1024 * 1024;
const LONGEST_DICTIONARY: u32 = 64 * 1024 * 1024;
const LONGEST_ZIP_ENTRIES: usize = 4096;
const UTF8_BOM: &[u8] = &[0xef, 0xbb, 0xbf];
const UTF16_LE_BOM: &[u8] = &[0xff, 0xfe];
const UTF16_BE_BOM: &[u8] = &[0xfe, 0xff];
const CP1252_FIRST_SPECIAL: u8 = 0x80;
const CP1252_SPECIALS: [u16; 32] = [
    0x20ac, 0x0081, 0x201a, 0x0192, 0x201e, 0x2026, 0x2020, 0x2021, 0x02c6, 0x2030, 0x0160, 0x2039,
    0x0152, 0x008d, 0x017d, 0x008f, 0x0090, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014,
    0x02dc, 0x2122, 0x0161, 0x203a, 0x0153, 0x009d, 0x017e, 0x0178,
];
const SNIFFED_CHARACTERS: usize = 64 * 1024;
const WEBVTT_MARK: &str = "WEBVTT";
const ASS_MARKS: [&str; 2] = ["[script info]", "[v4+ styles]"];
const SSA_STYLES_MARK: &str = "[v4 styles]";
const SRT_ARROW: &str = "-->";
const SUBTITLE_EXTENSIONS: [&str; 4] = ["srt", "ass", "ssa", "vtt"];

const ZIP_END_SIGNATURE: u32 = 0x0605_4b50;
const ZIP_CENTRAL_SIGNATURE: u32 = 0x0201_4b50;
const ZIP_LOCAL_SIGNATURE: u32 = 0x0403_4b50;
const ZIP_END_BYTES: usize = 22;
const ZIP_LONGEST_COMMENT: usize = 0xffff;
const ZIP_CENTRAL_BYTES: usize = 46;
const ZIP_LOCAL_BYTES: usize = 30;
const ZIP_ENCRYPTED_FLAG: u16 = 1;
const ZIP_STORED: u16 = 0;
const ZIP_DEFLATED: u16 = 8;
const ZIP64_MARK: u32 = u32::MAX;
const ZIP_END_COUNT: usize = 10;
const ZIP_END_DIRECTORY: usize = 16;
const ZIP_CENTRAL_FLAGS: usize = 8;
const ZIP_CENTRAL_METHOD: usize = 10;
const ZIP_CENTRAL_COMPRESSED: usize = 20;
const ZIP_CENTRAL_SIZE: usize = 24;
const ZIP_CENTRAL_NAME_LENGTH: usize = 28;
const ZIP_CENTRAL_EXTRA_LENGTH: usize = 30;
const ZIP_CENTRAL_COMMENT_LENGTH: usize = 32;
const ZIP_CENTRAL_LOCAL_OFFSET: usize = 42;
const ZIP_LOCAL_NAME_LENGTH: usize = 26;
const ZIP_LOCAL_EXTRA_LENGTH: usize = 28;
const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
const BROKEN_ZIP: Error = Error::Archive("the zip archive is broken");
const BROKEN_XZ: Error = Error::Archive("the xz stream is broken");

const XZ_MAGIC: &[u8] = &[0xfd, b'7', b'z', b'X', b'Z', 0x00];
const XZ_HEADER_BYTES: usize = 12;
const XZ_CHECK_TYPE_MASK: u8 = 0x0f;
const XZ_CHECK_BYTES: [usize; 16] = [0, 4, 4, 4, 8, 8, 8, 16, 16, 16, 32, 32, 32, 64, 64, 64];
const XZ_INDEX_INDICATOR: u8 = 0;
const XZ_HEADER_UNIT: usize = 4;
const XZ_FILTER_COUNT_MASK: u8 = 0x03;
const XZ_COMPRESSED_SIZE_FLAG: u8 = 0x40;
const XZ_UNCOMPRESSED_SIZE_FLAG: u8 = 0x80;
const XZ_LZMA2_FILTER: u64 = 0x21;
const XZ_LZMA2_PROPERTY_BYTES: u64 = 1;
const XZ_LARGEST_DICTIONARY_CODE: u8 = 40;
const XZ_DICTIONARY_BASE_SHIFT: u32 = 11;
const XZ_LONGEST_BLOCKS: usize = 1024;
const VARINT_PAYLOAD: u8 = 0x7f;
const VARINT_MORE: u8 = 0x80;
const VARINT_SHIFT: u32 = 7;
const VARINT_LONGEST_BYTES: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Srt,
    Ass,
    Vtt,
}

impl Format {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Ass => "ass",
            Self::Vtt => "vtt",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subtitle {
    pub format: Format,
    pub text: String,
}

fn utf16(bytes: &[u8], from_pair: fn([u8; 2]) -> u16) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().map(|pair| from_pair(*pair)).collect();
    String::from_utf16_lossy(&units)
}

fn cp1252(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| {
            let special = byte
                .checked_sub(CP1252_FIRST_SPECIAL)
                .and_then(|index| CP1252_SPECIALS.get(usize::from(index)));
            special
                .and_then(|code| char::from_u32(u32::from(*code)))
                .unwrap_or_else(|| char::from(*byte))
        })
        .collect()
}

pub fn text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(UTF8_BOM) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(UTF16_LE_BOM) {
        return utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(UTF16_BE_BOM) {
        return utf16(rest, u16::from_be_bytes);
    }
    match std::str::from_utf8(bytes) {
        Ok(valid) => valid.to_owned(),
        Err(_) => cp1252(bytes),
    }
}

fn first_text_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

pub fn sniff(text: &str) -> Option<Format> {
    let first = first_text_line(text);
    if first.starts_with(WEBVTT_MARK) {
        return Some(Format::Vtt);
    }
    let head: String = text
        .chars()
        .take(SNIFFED_CHARACTERS)
        .collect::<String>()
        .to_lowercase();
    if ASS_MARKS
        .iter()
        .chain(std::iter::once(&SSA_STYLES_MARK))
        .any(|mark| head.contains(mark))
    {
        return Some(Format::Ass);
    }
    let numbered = !first.is_empty() && first.bytes().all(|byte| byte.is_ascii_digit());
    (numbered && text.contains(SRT_ARROW)).then_some(Format::Srt)
}

pub fn subtitle(bytes: &[u8]) -> Result<Subtitle, Error> {
    if bytes.len() > LONGEST_TEXT_BYTES {
        return Err(Error::Archive("the subtitle is too large"));
    }
    let text = text(bytes);
    let format = sniff(&text).ok_or(Error::NotText)?;
    Ok(Subtitle { format, text })
}

pub fn is_subtitle_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        SUBTITLE_EXTENSIONS
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

fn number16(bytes: &[u8], at: usize) -> Option<u16> {
    let pair = bytes.get(at..at + 2)?;
    Some(u16::from_le_bytes([pair[0], pair[1]]))
}

fn number32(bytes: &[u8], at: usize) -> Option<u32> {
    let quad = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([quad[0], quad[1], quad[2], quad[3]]))
}

fn index(value: impl Into<u64>) -> Option<usize> {
    usize::try_from(value.into()).ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    method: u16,
    local_offset: usize,
    compressed: usize,
    size: usize,
}

pub fn is_zip(bytes: &[u8]) -> bool {
    bytes.starts_with(ZIP_MAGIC)
}

fn zip_end(bytes: &[u8]) -> Option<usize> {
    let last = bytes.len().checked_sub(ZIP_END_BYTES)?;
    let first = last.saturating_sub(ZIP_LONGEST_COMMENT);
    (first..=last)
        .rev()
        .find(|at| number32(bytes, *at) == Some(ZIP_END_SIGNATURE))
}

pub fn zip_entries(bytes: &[u8]) -> Result<Vec<ZipEntry>, Error> {
    let end = zip_end(bytes).ok_or(Error::Archive("the zip archive has no directory"))?;
    let count = index(number16(bytes, end + ZIP_END_COUNT).ok_or(BROKEN_ZIP)?).ok_or(BROKEN_ZIP)?;
    if count > LONGEST_ZIP_ENTRIES {
        return Err(Error::Archive("the zip archive has too many files"));
    }
    let mut at =
        index(number32(bytes, end + ZIP_END_DIRECTORY).ok_or(BROKEN_ZIP)?).ok_or(BROKEN_ZIP)?;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        if number32(bytes, at) != Some(ZIP_CENTRAL_SIGNATURE) {
            return Err(BROKEN_ZIP);
        }
        let field16 = |offset| number16(bytes, at + offset).ok_or(BROKEN_ZIP);
        let field32 = |offset| number32(bytes, at + offset).ok_or(BROKEN_ZIP);
        let flags = field16(ZIP_CENTRAL_FLAGS)?;
        let method = field16(ZIP_CENTRAL_METHOD)?;
        let compressed = field32(ZIP_CENTRAL_COMPRESSED)?;
        let size = field32(ZIP_CENTRAL_SIZE)?;
        let name_bytes = usize::from(field16(ZIP_CENTRAL_NAME_LENGTH)?);
        let extra_bytes = usize::from(field16(ZIP_CENTRAL_EXTRA_LENGTH)?);
        let comment_bytes = usize::from(field16(ZIP_CENTRAL_COMMENT_LENGTH)?);
        let local_offset = field32(ZIP_CENTRAL_LOCAL_OFFSET)?;
        let name_start = at + ZIP_CENTRAL_BYTES;
        let name = bytes
            .get(name_start..name_start + name_bytes)
            .ok_or(BROKEN_ZIP)?;
        at = name_start + name_bytes + extra_bytes + comment_bytes;
        let usable = flags & ZIP_ENCRYPTED_FLAG == 0
            && matches!(method, ZIP_STORED | ZIP_DEFLATED)
            && ![compressed, size, local_offset].contains(&ZIP64_MARK);
        if !usable {
            continue;
        }
        entries.push(ZipEntry {
            name: String::from_utf8_lossy(name).into_owned(),
            method,
            local_offset: index(local_offset).ok_or(BROKEN_ZIP)?,
            compressed: index(compressed).ok_or(BROKEN_ZIP)?,
            size: index(size).ok_or(BROKEN_ZIP)?,
        });
    }
    Ok(entries)
}

pub fn zip_extract(bytes: &[u8], entry: &ZipEntry) -> Result<Vec<u8>, Error> {
    if entry.size > LONGEST_TEXT_BYTES {
        return Err(Error::Archive("the subtitle is too large"));
    }
    let at = entry.local_offset;
    if number32(bytes, at) != Some(ZIP_LOCAL_SIGNATURE) {
        return Err(BROKEN_ZIP);
    }
    let name_bytes = usize::from(number16(bytes, at + ZIP_LOCAL_NAME_LENGTH).ok_or(BROKEN_ZIP)?);
    let extra_bytes = usize::from(number16(bytes, at + ZIP_LOCAL_EXTRA_LENGTH).ok_or(BROKEN_ZIP)?);
    let start = at + ZIP_LOCAL_BYTES + name_bytes + extra_bytes;
    let data = bytes
        .get(start..start + entry.compressed)
        .ok_or(BROKEN_ZIP)?;
    let content = if entry.method == ZIP_STORED {
        data.to_vec()
    } else {
        let mut content = Vec::with_capacity(entry.size);
        DeflateDecoder::new(data)
            .take(u64::try_from(entry.size).unwrap_or(u64::MAX) + 1)
            .read_to_end(&mut content)
            .map_err(|_| BROKEN_ZIP)?;
        content
    };
    if content.len() != entry.size {
        return Err(BROKEN_ZIP);
    }
    Ok(content)
}

pub fn is_xz(bytes: &[u8]) -> bool {
    bytes.starts_with(XZ_MAGIC)
}

fn varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0_u64;
    for position in 0..VARINT_LONGEST_BYTES {
        let byte = *bytes.get(*at)?;
        *at += 1;
        let shift = u32::try_from(position).ok()? * VARINT_SHIFT;
        value |= u64::from(byte & VARINT_PAYLOAD) << shift;
        if byte & VARINT_MORE == 0 {
            return Some(value);
        }
    }
    None
}

fn dictionary_size(code: u8) -> Option<u32> {
    match code {
        XZ_LARGEST_DICTIONARY_CODE => Some(u32::MAX),
        code if code < XZ_LARGEST_DICTIONARY_CODE => {
            Some((2 | u32::from(code & 1)) << (u32::from(code / 2) + XZ_DICTIONARY_BASE_SHIFT))
        }
        _ => None,
    }
}

fn padded(length: usize) -> usize {
    length.div_ceil(XZ_HEADER_UNIT) * XZ_HEADER_UNIT
}

pub fn xz(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    if !is_xz(bytes) || bytes.len() < XZ_HEADER_BYTES {
        return Err(BROKEN_XZ);
    }
    let check_type = bytes[XZ_MAGIC.len() + 1] & XZ_CHECK_TYPE_MASK;
    let check_bytes = XZ_CHECK_BYTES[usize::from(check_type)];
    let mut output = Vec::new();
    let mut at = XZ_HEADER_BYTES;
    for _ in 0..XZ_LONGEST_BLOCKS {
        let size_code = *bytes.get(at).ok_or(BROKEN_XZ)?;
        if size_code == XZ_INDEX_INDICATOR {
            return Ok(output);
        }
        let header_bytes = (usize::from(size_code) + 1) * XZ_HEADER_UNIT;
        let flags = *bytes.get(at + 1).ok_or(BROKEN_XZ)?;
        if flags & XZ_FILTER_COUNT_MASK != 0 {
            return Err(Error::Archive("the xz stream uses more than one filter"));
        }
        let mut field = at + 2;
        if flags & XZ_COMPRESSED_SIZE_FLAG != 0 {
            varint(bytes, &mut field).ok_or(BROKEN_XZ)?;
        }
        if flags & XZ_UNCOMPRESSED_SIZE_FLAG != 0 {
            varint(bytes, &mut field).ok_or(BROKEN_XZ)?;
        }
        let filter = varint(bytes, &mut field).ok_or(BROKEN_XZ)?;
        let property_bytes = varint(bytes, &mut field).ok_or(BROKEN_XZ)?;
        if filter != XZ_LZMA2_FILTER || property_bytes != XZ_LZMA2_PROPERTY_BYTES {
            return Err(Error::Archive("the xz stream does not use LZMA2 alone"));
        }
        let dictionary = bytes
            .get(field)
            .and_then(|code| dictionary_size(*code))
            .ok_or(BROKEN_XZ)?;
        if dictionary > LONGEST_DICTIONARY {
            return Err(Error::Archive("the xz dictionary is too large"));
        }
        let data_start = at + header_bytes;
        let data = bytes.get(data_start..).ok_or(BROKEN_XZ)?;
        let room = LONGEST_TEXT_BYTES.saturating_sub(output.len()) + 1;
        let mut reader = Lzma2Reader::new(data, dictionary, None);
        (&mut reader)
            .take(u64::try_from(room).unwrap_or(u64::MAX))
            .read_to_end(&mut output)
            .map_err(|_| BROKEN_XZ)?;
        if output.len() > LONGEST_TEXT_BYTES {
            return Err(Error::Archive("the subtitle is too large"));
        }
        let consumed = data.len() - reader.into_inner().len();
        at = data_start + padded(consumed) + check_bytes;
    }
    Err(Error::Archive("the xz stream has too many blocks"))
}

pub fn unpack(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    if is_xz(bytes) {
        xz(bytes)
    } else {
        Ok(bytes.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUES: &str = "1\r\n00:00:01,000 --> 00:00:02,000\r\nHello\r\n";
    const BLOCKS_XZ: &[u8] = include_bytes!("../tests/data/blocks.srt.xz");
    const BLOCKS_TEXT: &[u8] = include_bytes!("../tests/data/blocks.srt");
    const ARCHIVE: &[u8] = include_bytes!("../tests/data/subtitles.zip");

    #[test]
    fn text_follows_the_byte_order_mark() {
        assert_eq!(text(b"\xef\xbb\xbfplain"), "plain");
        assert_eq!(text(b"\xff\xfeh\x00i\x00"), "hi");
        assert_eq!(text(b"\xfe\xff\x00h\x00i"), "hi");
    }

    #[test]
    fn text_falls_back_to_windows_1252() {
        assert_eq!(
            text(b"Gr\xfc\xdfe \x80 \x93x\x94"),
            "Gr\u{fc}\u{df}e \u{20ac} \u{201c}x\u{201d}"
        );
        assert_eq!(text("Gr\u{fc}\u{df}e".as_bytes()), "Gr\u{fc}\u{df}e");
    }

    #[test]
    fn sniff_finds_each_text_format() {
        assert_eq!(sniff(CUES), Some(Format::Srt));
        assert_eq!(
            sniff("WEBVTT\n\n00:01.000 --> 00:02.000\nHi\n"),
            Some(Format::Vtt)
        );
        assert_eq!(
            sniff("[Script Info]\nScriptType: v4.00+\n"),
            Some(Format::Ass)
        );
        assert_eq!(sniff("{1}{25}MicroDVD line\n"), None);
        assert_eq!(sniff("<html>blocked</html>"), None);
    }

    #[test]
    fn a_page_is_not_a_subtitle() {
        assert!(matches!(subtitle(b"<html></html>"), Err(Error::NotText)));
        let found = subtitle(CUES.as_bytes()).expect("a subtitle");
        assert_eq!(found.format, Format::Srt);
    }

    #[test]
    fn xz_reads_each_block() {
        assert_eq!(xz(BLOCKS_XZ).expect("unpack"), BLOCKS_TEXT);
        assert_eq!(unpack(BLOCKS_XZ).expect("unpack"), BLOCKS_TEXT);
        assert_eq!(unpack(BLOCKS_TEXT).expect("plain"), BLOCKS_TEXT);
    }

    #[test]
    fn a_cut_xz_stream_is_an_error() {
        let cut = &BLOCKS_XZ[..BLOCKS_XZ.len() / 2];
        assert!(xz(cut).is_err());
        assert!(xz(&BLOCKS_XZ[..XZ_HEADER_BYTES]).is_err());
    }

    #[test]
    fn zip_entries_give_stored_and_deflated_files() {
        assert!(is_zip(ARCHIVE));
        let entries = zip_entries(ARCHIVE).expect("read the directory");
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["Show.S01E01.srt", "Show.S01E02.srt", "readme.txt"]);
        for entry in &entries[..2] {
            let content = zip_extract(ARCHIVE, entry).expect("extract");
            assert!(
                sniff(&text(&content)) == Some(Format::Srt),
                "{}",
                entry.name
            );
        }
        assert!(is_subtitle_name("Show.S01E01.SRT"));
        assert!(!is_subtitle_name("readme.txt"));
    }

    #[test]
    fn a_broken_zip_is_an_error() {
        assert!(zip_entries(b"PK\x03\x04 not a zip").is_err());
        let mut bent = ARCHIVE.to_vec();
        let entries = zip_entries(ARCHIVE).expect("read the directory");
        let start = entries[1].local_offset;
        bent[start] = 0;
        assert!(zip_extract(&bent, &entries[1]).is_err());
    }
}
