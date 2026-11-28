use std::io::Read;

use lzma_rust2::{Lzma2Reader, LzmaReader};

use crate::Error;
use crate::crc::Crc32;
use crate::rar::Member;
use crate::window::{Stop, Window, joined, split};

pub const SIGNATURE: &[u8] = b"7z\xBC\xAF\x27\x1C";
const START_HEADER: usize = 32;
const START_HEADER_CRC: usize = 8;
const START_HEADER_CHECKED: usize = 12;
const NEXT_OFFSET: usize = 12;
const NEXT_SIZE: usize = 20;
const NEXT_CRC: usize = 28;
const MAX_NEXT_HEADER: u64 = 64 * 1024 * 1024;
const MAX_DEPTH: usize = 4;
const MAX_COUNT: u64 = 1_000_000;
const BITS_PER_BYTE: usize = 8;
const HIGH_BIT: u8 = 0x80;
const COPY: &[u8] = &[0x00];
const AES: &[u8] = &[0x06, 0xF1, 0x07, 0x01];
const LZMA: &[u8] = &[0x03, 0x01, 0x01];
const LZMA2: &[u8] = &[0x21];
const LZMA_PROPERTIES: usize = 5;
const LZMA_DICTIONARY: std::ops::Range<usize> = 1..5;
const LZMA2_LARGEST_DICTIONARY: u8 = 40;
const LZMA2_DICTIONARY_BASE: u32 = 2;
const LZMA2_DICTIONARY_SHIFT: u32 = 11;
const SMALLEST_DICTIONARY: u32 = 4096;
const CRC_BYTES: u64 = 4;
const CODER_ID_SIZE: u8 = 0x0F;
const CODER_COMPLEX: u8 = 0x10;
const CODER_ATTRIBUTES: u8 = 0x20;
const UTF16_UNIT: usize = 2;

const END: u64 = 0x00;
const HEADER: u64 = 0x01;
const ARCHIVE_PROPERTIES: u64 = 0x02;
const ADDITIONAL_STREAMS: u64 = 0x03;
const MAIN_STREAMS: u64 = 0x04;
const FILES: u64 = 0x05;
const PACK_INFO: u64 = 0x06;
const UNPACK_INFO: u64 = 0x07;
const SUBSTREAMS: u64 = 0x08;
const SIZE: u64 = 0x09;
const CRC: u64 = 0x0A;
const FOLDER: u64 = 0x0B;
const UNPACK_SIZE: u64 = 0x0C;
const STREAM_COUNT: u64 = 0x0D;
const EMPTY_STREAM: u64 = 0x0E;
const NAME: u64 = 0x11;
const ENCODED_HEADER: u64 = 0x17;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Coding {
    Copy,
    Compressed,
    Encrypted,
}

struct Coder {
    id: Vec<u8>,
    properties: Vec<u8>,
}

struct Folder {
    coding: Coding,
    unpack_size: u64,
    has_crc: bool,
    streams: u64,
    packed: u64,
    coder: Option<Coder>,
}

#[derive(Default)]
struct Streams {
    pack_position: u64,
    pack_sizes: Vec<u64>,
    folders: Vec<Folder>,
    sizes: Vec<Vec<u64>>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

fn broken() -> Error {
    Error::Archive("the 7z header is not valid")
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8, Error> {
        let byte = *self.bytes.get(self.at).ok_or_else(broken)?;
        self.at += 1;
        Ok(byte)
    }

    fn take(&mut self, count: u64) -> Result<&[u8], Error> {
        let count = usize::try_from(count).map_err(|_| broken())?;
        let end = self
            .at
            .checked_add(count)
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(broken)?;
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }

    fn number(&mut self) -> Result<u64, Error> {
        let first = self.byte()?;
        let mut mask = HIGH_BIT;
        let mut value = 0u64;
        for index in 0..BITS_PER_BYTE {
            if first & mask == 0 {
                let high = u64::from(first & mask.wrapping_sub(1));
                return Ok(value
                    | high
                        .checked_shl((BITS_PER_BYTE * index) as u32)
                        .unwrap_or(0));
            }
            value |= u64::from(self.byte()?) << (BITS_PER_BYTE * index);
            mask >>= 1;
        }
        Ok(value)
    }

    fn count(&mut self) -> Result<u64, Error> {
        let count = self.number()?;
        if count > MAX_COUNT {
            return Err(broken());
        }
        Ok(count)
    }

    fn bits(&mut self, count: u64) -> Result<Vec<bool>, Error> {
        let mut bits = Vec::new();
        let mut current = 0;
        for index in 0..count {
            if index % BITS_PER_BYTE as u64 == 0 {
                current = self.byte()?;
            }
            bits.push(current & (HIGH_BIT >> (index % BITS_PER_BYTE as u64)) != 0);
        }
        Ok(bits)
    }

    fn defined(&mut self, count: u64) -> Result<Vec<bool>, Error> {
        if self.byte()? != 0 {
            return Ok(vec![true; usize::try_from(count).map_err(|_| broken())?]);
        }
        self.bits(count)
    }

    fn digests(&mut self, count: u64) -> Result<Vec<bool>, Error> {
        let defined = self.defined(count)?;
        let present = defined.iter().filter(|&&defined| defined).count();
        self.take(present as u64 * CRC_BYTES)?;
        Ok(defined)
    }

    fn skip_properties(&mut self) -> Result<(), Error> {
        loop {
            if self.number()? == END {
                return Ok(());
            }
            let size = self.number()?;
            self.take(size)?;
        }
    }
}

fn folder(reader: &mut Reader<'_>) -> Result<(Folder, u64), Error> {
    let coders = reader.count()?;
    let mut coding = Coding::Copy;
    let mut outputs = 0u64;
    let mut inputs = 0u64;
    let mut single = None;
    for _ in 0..coders {
        let flags = reader.byte()?;
        let id = reader.take(u64::from(flags & CODER_ID_SIZE))?.to_vec();
        if id == AES {
            coding = Coding::Encrypted;
        } else if id != COPY && coding == Coding::Copy {
            coding = Coding::Compressed;
        }
        let (coder_inputs, coder_outputs) = if flags & CODER_COMPLEX != 0 {
            (reader.count()?, reader.count()?)
        } else {
            (1, 1)
        };
        inputs = inputs.checked_add(coder_inputs).ok_or_else(broken)?;
        outputs = outputs.checked_add(coder_outputs).ok_or_else(broken)?;
        let properties = if flags & CODER_ATTRIBUTES != 0 {
            let size = reader.number()?;
            reader.take(size)?.to_vec()
        } else {
            Vec::new()
        };
        if coders == 1 {
            single = Some(Coder { id, properties });
        }
    }
    if coders != 1 && coding == Coding::Copy {
        coding = Coding::Compressed;
    }
    let pairs = outputs.checked_sub(1).ok_or_else(broken)?;
    for _ in 0..pairs {
        reader.number()?;
        reader.number()?;
    }
    let packed = inputs.checked_sub(pairs).ok_or_else(broken)?;
    if packed > 1 {
        for _ in 0..packed {
            reader.number()?;
        }
    }
    Ok((
        Folder {
            coding,
            unpack_size: 0,
            has_crc: false,
            streams: 1,
            packed,
            coder: single,
        },
        outputs,
    ))
}

fn streams(reader: &mut Reader<'_>) -> Result<Streams, Error> {
    let mut streams = Streams::default();
    let mut outputs = Vec::new();
    let mut substreams = false;
    loop {
        match reader.number()? {
            END => break,
            PACK_INFO => {
                streams.pack_position = reader.number()?;
                let count = reader.count()?;
                loop {
                    match reader.number()? {
                        END => break,
                        SIZE => {
                            for _ in 0..count {
                                streams.pack_sizes.push(reader.number()?);
                            }
                        }
                        CRC => {
                            reader.digests(count)?;
                        }
                        _ => return Err(broken()),
                    }
                }
            }
            UNPACK_INFO => {
                if substreams || !streams.folders.is_empty() || reader.number()? != FOLDER {
                    return Err(broken());
                }
                let count = reader.count()?;
                if reader.byte()? != 0 {
                    return Err(broken());
                }
                for _ in 0..count {
                    let (folder, folder_outputs) = folder(reader)?;
                    streams.folders.push(folder);
                    outputs.push(folder_outputs);
                }
                if reader.number()? != UNPACK_SIZE {
                    return Err(broken());
                }
                for (folder, &count) in streams.folders.iter_mut().zip(&outputs) {
                    for output in 0..count {
                        let size = reader.number()?;
                        if output == count - 1 {
                            folder.unpack_size = size;
                        }
                    }
                }
                loop {
                    match reader.number()? {
                        END => break,
                        CRC => {
                            let defined = reader.digests(streams.folders.len() as u64)?;
                            for (folder, defined) in streams.folders.iter_mut().zip(defined) {
                                folder.has_crc = defined;
                            }
                        }
                        _ => return Err(broken()),
                    }
                }
            }
            SUBSTREAMS => {
                if substreams {
                    return Err(broken());
                }
                substreams = true;
                let mut kind = reader.number()?;
                if kind == STREAM_COUNT {
                    for folder in &mut streams.folders {
                        folder.streams = reader.count()?;
                    }
                    kind = reader.number()?;
                }
                for folder in &streams.folders {
                    let mut sizes = Vec::new();
                    if folder.streams > 0 {
                        let mut used = 0u64;
                        if kind == SIZE {
                            for _ in 1..folder.streams {
                                let size = reader.number()?;
                                used = used.checked_add(size).ok_or_else(broken)?;
                                sizes.push(size);
                            }
                        }
                        sizes.push(folder.unpack_size.checked_sub(used).ok_or_else(broken)?);
                    }
                    streams.sizes.push(sizes);
                }
                if kind == SIZE {
                    kind = reader.number()?;
                }
                loop {
                    match kind {
                        END => break,
                        CRC => {
                            let unknown: u64 = streams
                                .folders
                                .iter()
                                .map(|folder| {
                                    if folder.streams == 1 && folder.has_crc {
                                        0
                                    } else {
                                        folder.streams
                                    }
                                })
                                .sum();
                            reader.digests(unknown)?;
                        }
                        _ => return Err(broken()),
                    }
                    kind = reader.number()?;
                }
            }
            _ => return Err(broken()),
        }
    }
    if streams.sizes.is_empty() {
        streams.sizes = streams
            .folders
            .iter()
            .map(|folder| vec![folder.unpack_size])
            .collect();
    }
    let packed = streams
        .folders
        .iter()
        .try_fold(0u64, |total, folder| total.checked_add(folder.packed))
        .ok_or_else(broken)?;
    if streams.sizes.len() != streams.folders.len() || (streams.pack_sizes.len() as u64) < packed {
        return Err(broken());
    }
    Ok(streams)
}

fn names(reader: &mut Reader<'_>, size: u64, count: u64) -> Result<Vec<String>, Error> {
    let data = reader.take(size)?;
    let (&external, data) = data.split_first().ok_or_else(broken)?;
    if external != 0 {
        return Err(broken());
    }
    let units: Vec<u16> = data
        .as_chunks::<UTF16_UNIT>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    let names: Vec<String> = units
        .split(|&unit| unit == 0)
        .take(usize::try_from(count).map_err(|_| broken())?)
        .map(String::from_utf16_lossy)
        .collect();
    if names.len() as u64 != count {
        return Err(broken());
    }
    Ok(names)
}

fn files(reader: &mut Reader<'_>) -> Result<Vec<(String, bool)>, Error> {
    let count = reader.count()?;
    let mut empty = vec![false; usize::try_from(count).map_err(|_| broken())?];
    let mut names_found = Vec::new();
    loop {
        let kind = reader.number()?;
        if kind == END {
            break;
        }
        let size = reader.number()?;
        match kind {
            EMPTY_STREAM => {
                let start = reader.at;
                empty = reader.bits(count)?;
                reader.at = start;
                reader.take(size)?;
            }
            NAME => names_found = names(reader, size, count)?,
            _ => {
                reader.take(size)?;
            }
        }
    }
    if names_found.is_empty() {
        names_found = (0..count).map(|index| index.to_string()).collect();
    }
    Ok(names_found.into_iter().zip(empty).collect())
}

fn members_of(
    streams: &Streams,
    files: Vec<(String, bool)>,
    sizes: &[u64],
) -> Result<Vec<Member>, Error> {
    let mut members = Vec::new();
    let mut files = files.into_iter().filter(|(_, empty)| !empty);
    let mut pack_offset = (START_HEADER as u64)
        .checked_add(streams.pack_position)
        .ok_or_else(broken)?;
    let mut pack_sizes = streams.pack_sizes.iter();
    for (index, folder) in streams.folders.iter().enumerate() {
        let mut offset = pack_offset;
        for &size in streams.sizes.get(index).ok_or_else(broken)? {
            let (name, _) = files.next().ok_or_else(broken)?;
            members.push(Member {
                name,
                size,
                pieces: split(sizes, offset, size)?,
                stored: folder.coding == Coding::Copy,
                encrypted: folder.coding == Coding::Encrypted,
            });
            offset = offset.checked_add(size).ok_or_else(broken)?;
        }
        for _ in 0..folder.packed {
            let size = pack_sizes.next().ok_or_else(broken)?;
            pack_offset = pack_offset.checked_add(*size).ok_or_else(broken)?;
        }
    }
    Ok(members)
}

pub fn members<W: Window>(window: &W) -> Result<Vec<Member>, Stop> {
    let sizes: Vec<u64> = (0..window.count())
        .map(|volume| window.size(volume))
        .collect();
    let start = joined(window, 0, START_HEADER)?;
    if !start.starts_with(SIGNATURE) {
        return Err(Stop::Fail(Error::Archive("the 7z signature is missing")));
    }
    let u32_at =
        |at: usize| u32::from_le_bytes([start[at], start[at + 1], start[at + 2], start[at + 3]]);
    let u64_at = |at: usize| u64::from_le_bytes(start[at..at + 8].try_into().unwrap_or_default());
    if Crc32::of(&start[START_HEADER_CHECKED..START_HEADER]) != u32_at(START_HEADER_CRC) {
        return Err(Stop::Fail(Error::Archive(
            "the 7z start header checksum is not correct",
        )));
    }
    let size = u64_at(NEXT_SIZE);
    if size > MAX_NEXT_HEADER {
        return Err(Stop::Fail(broken()));
    }
    let offset = (START_HEADER as u64)
        .checked_add(u64_at(NEXT_OFFSET))
        .ok_or_else(broken)?;
    let length = usize::try_from(size).map_err(|_| broken())?;
    let mut header = joined(window, offset, length)?;
    if Crc32::of(&header) != u32_at(NEXT_CRC) {
        return Err(Stop::Fail(Error::Archive(
            "the 7z header checksum is not correct",
        )));
    }
    for _ in 0..MAX_DEPTH {
        let mut reader = Reader {
            bytes: &header,
            at: 0,
        };
        match reader.number()? {
            HEADER => return Ok(header_members(&mut reader, &sizes)?),
            ENCODED_HEADER => {
                let streams = streams(&mut reader)?;
                let folder = streams.folders.first().ok_or_else(broken)?;
                if folder.coding == Coding::Encrypted {
                    return Err(Stop::Fail(Error::Encrypted));
                }
                let position = (START_HEADER as u64)
                    .checked_add(streams.pack_position)
                    .ok_or_else(broken)?;
                let packed = *streams.pack_sizes.first().ok_or_else(broken)?;
                if folder.unpack_size > MAX_NEXT_HEADER || packed > MAX_NEXT_HEADER {
                    return Err(Stop::Fail(broken()));
                }
                let length = usize::try_from(packed).map_err(|_| broken())?;
                header = decode(folder, &joined(window, position, length)?)?;
            }
            _ => return Err(Stop::Fail(broken())),
        }
    }
    Err(Stop::Fail(broken()))
}

fn dictionary(size: u32, unpacked: u64) -> u32 {
    size.min(u32::try_from(unpacked).unwrap_or(u32::MAX))
        .max(SMALLEST_DICTIONARY)
}

fn decode(folder: &Folder, packed: &[u8]) -> Result<Vec<u8>, Error> {
    let unknown = || Error::Archive("the 7z header uses an unknown method");
    let size = usize::try_from(folder.unpack_size).map_err(|_| broken())?;
    let mut output = Vec::with_capacity(size);
    match (folder.coding, &folder.coder) {
        (Coding::Copy, _) => output.extend_from_slice(packed.get(..size).ok_or_else(broken)?),
        (Coding::Compressed, Some(coder)) if coder.id == LZMA => {
            let properties: &[u8; LZMA_PROPERTIES] = coder
                .properties
                .as_slice()
                .try_into()
                .map_err(|_| broken())?;
            let stated = u32::from_le_bytes(
                properties[LZMA_DICTIONARY]
                    .try_into()
                    .map_err(|_| broken())?,
            );
            LzmaReader::new_with_props(
                packed,
                folder.unpack_size,
                properties[0],
                dictionary(stated, folder.unpack_size),
                None,
            )
            .map_err(|_| broken())?
            .take(folder.unpack_size)
            .read_to_end(&mut output)
            .map_err(|_| broken())?;
        }
        (Coding::Compressed, Some(coder)) if coder.id == LZMA2 => {
            let &[bits] = coder.properties.as_slice() else {
                return Err(broken());
            };
            if bits > LZMA2_LARGEST_DICTIONARY {
                return Err(broken());
            }
            let stated = u64::from(LZMA2_DICTIONARY_BASE | u32::from(bits & 1))
                << (u32::from(bits / 2) + LZMA2_DICTIONARY_SHIFT);
            let stated = u32::try_from(stated).unwrap_or(u32::MAX);
            Lzma2Reader::new(packed, dictionary(stated, folder.unpack_size), None)
                .take(folder.unpack_size)
                .read_to_end(&mut output)
                .map_err(|_| broken())?;
        }
        _ => return Err(unknown()),
    }
    if output.len() != size {
        return Err(broken());
    }
    Ok(output)
}

fn header_members(reader: &mut Reader<'_>, sizes: &[u64]) -> Result<Vec<Member>, Error> {
    let mut main = Streams::default();
    let mut found = Vec::new();
    loop {
        match reader.number()? {
            END => break,
            ARCHIVE_PROPERTIES => reader.skip_properties()?,
            ADDITIONAL_STREAMS => {
                streams(reader)?;
            }
            MAIN_STREAMS => main = streams(reader)?,
            FILES => found = files(reader)?,
            _ => return Err(broken()),
        }
    }
    members_of(&main, found, sizes)
}
