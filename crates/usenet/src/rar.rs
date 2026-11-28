use crate::Error;
use crate::volume::Piece;
use crate::window::{Stop, Window};

pub const RAR4_SIGNATURE: &[u8] = b"Rar!\x1a\x07\x00";
pub const RAR5_SIGNATURE: &[u8] = b"Rar!\x1a\x07\x01\x00";
const MAX_BLOCKS: usize = 100_000;
const MAX_HEADER: usize = 2 * 1024 * 1024;
const MAX_VINT: usize = 10;
const VINT_BITS: u32 = 7;
const VINT_VALUE: u8 = 0x7F;
const VINT_MORE: u8 = 0x80;
const LOW_16_BITS: u32 = 0xFFFF;
const HIGH_HALF: u32 = 32;

const RAR4_BASE_HEADER: usize = 7;
const RAR4_CHECKED_FROM: usize = 2;
const RAR4_KIND: usize = 2;
const RAR4_FLAGS: usize = 3;
const RAR4_HEADER_SIZE: usize = 5;
const RAR4_SPLIT_AFTER: u16 = 0x0002;
const RAR4_LONG_HEADER: usize = 11;
const RAR4_FILE_FIELDS: usize = 32;
const RAR4_LONG_BLOCK: u16 = 0x8000;
const RAR4_MAIN: u8 = 0x73;
const RAR4_FILE: u8 = 0x74;
const RAR4_END: u8 = 0x7B;
const RAR4_HEADERS_ENCRYPTED: u16 = 0x0080;
const RAR4_SPLIT_BEFORE: u16 = 0x0001;
const RAR4_PASSWORD: u16 = 0x0004;
const RAR4_DIRECTORY_MASK: u16 = 0x00E0;
const RAR4_LARGE: u16 = 0x0100;
const RAR4_STORE: u8 = 0x30;
const RAR4_PACK_SIZE: usize = 7;
const RAR4_UNPACKED_SIZE: usize = 11;
const RAR4_METHOD: usize = 25;
const RAR4_NAME_SIZE: usize = 26;
const RAR4_HIGH_PACK_SIZE: usize = 32;
const RAR4_HIGH_UNPACKED_SIZE: usize = 36;
const RAR4_LARGE_FIELDS: usize = 8;

const RAR5_CRC: usize = 4;
const RAR5_FILE: u64 = 2;
const RAR5_ENCRYPTION: u64 = 4;
const RAR5_END: u64 = 5;
const RAR5_HAS_EXTRA: u64 = 0x0001;
const RAR5_HAS_DATA: u64 = 0x0002;
const RAR5_SPLIT_BEFORE: u64 = 0x0008;
const RAR5_SPLIT_AFTER: u64 = 0x0010;
const RAR5_DIRECTORY: u64 = 0x0001;
const RAR5_HAS_TIME: u64 = 0x0002;
const RAR5_HAS_CRC: u64 = 0x0004;
const RAR5_TIME_BYTES: usize = 4;
const RAR5_CRC_BYTES: usize = 4;
const RAR5_METHOD_SHIFT: u32 = 7;
const RAR5_METHOD_MASK: u64 = 0x7;
const RAR5_STORE: u64 = 0;
const RAR5_FILE_ENCRYPTION: u64 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub size: u64,
    pub pieces: Vec<Piece>,
    pub stored: bool,
    pub encrypted: bool,
}

impl Member {
    pub fn complete(&self) -> bool {
        self.pieces.iter().map(|piece| piece.length).sum::<u64>() == self.size
    }
}

struct Header {
    name: String,
    unpacked: u64,
    data: u64,
    length: u64,
    continued: bool,
    stored: bool,
    encrypted: bool,
    directory: bool,
}

fn add(members: &mut Vec<Member>, volume: usize, header: Header) -> Result<(), Error> {
    if header.directory {
        return Ok(());
    }
    let piece = Piece {
        volume,
        offset: header.data,
        length: header.length,
    };
    if header.continued {
        let last = members
            .last_mut()
            .filter(|member| member.name == header.name)
            .ok_or(Error::Archive("a volume is missing or out of order"))?;
        last.pieces.push(piece);
        last.stored &= header.stored;
        last.encrypted |= header.encrypted;
        return Ok(());
    }
    members.push(Member {
        name: header.name,
        size: header.unpacked,
        pieces: vec![piece],
        stored: header.stored,
        encrypted: header.encrypted,
    });
    Ok(())
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn name_of(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).replace('\\', "/")
}

pub fn members<W: Window>(window: &W) -> Result<Vec<Member>, Stop> {
    let mut members = Vec::new();
    for volume in 0..window.count() {
        let size = window.size(volume);
        let head = window.bytes(
            volume,
            0,
            RAR5_SIGNATURE.len().min(usize::try_from(size).unwrap_or(0)),
        )?;
        if head.starts_with(RAR5_SIGNATURE) {
            rar5_volume(window, volume, &mut members)?;
        } else if head.starts_with(RAR4_SIGNATURE) {
            rar4_volume(window, volume, &mut members)?;
        } else {
            return Err(Stop::Fail(Error::Archive("a volume has no RAR signature")));
        }
    }
    Ok(members)
}

fn rar4_volume<W: Window>(
    window: &W,
    volume: usize,
    members: &mut Vec<Member>,
) -> Result<(), Stop> {
    let size = window.size(volume);
    let mut position = RAR4_SIGNATURE.len() as u64;
    for _ in 0..MAX_BLOCKS {
        if position.saturating_add(RAR4_BASE_HEADER as u64) > size {
            return Ok(());
        }
        let base = window.bytes(volume, position, RAR4_BASE_HEADER)?;
        let kind = base[RAR4_KIND];
        let flags = u16_at(&base, RAR4_FLAGS);
        let header_size = usize::from(u16_at(&base, RAR4_HEADER_SIZE));
        if header_size < RAR4_BASE_HEADER {
            return Err(Stop::Fail(Error::Archive("a RAR header is too short")));
        }
        let header = window.bytes(volume, position, header_size)?;
        if crc32fast::hash(&header[RAR4_CHECKED_FROM..]) & LOW_16_BITS
            != u32::from(u16_at(&header, 0))
        {
            return Err(Stop::Fail(Error::Archive(
                "a RAR header checksum is not correct",
            )));
        }
        let data = position + header_size as u64;
        let extra = if flags & RAR4_LONG_BLOCK != 0 && header_size >= RAR4_LONG_HEADER {
            u64::from(u32_at(&header, RAR4_BASE_HEADER))
        } else {
            0
        };
        match kind {
            RAR4_MAIN if flags & RAR4_HEADERS_ENCRYPTED != 0 => {
                return Err(Stop::Fail(Error::Encrypted));
            }
            RAR4_END => return Ok(()),
            RAR4_FILE => {
                if header_size < RAR4_FILE_FIELDS {
                    return Err(Stop::Fail(Error::Archive("a RAR file header is too short")));
                }
                let large = flags & RAR4_LARGE != 0;
                let name_start = if large {
                    RAR4_FILE_FIELDS + RAR4_LARGE_FIELDS
                } else {
                    RAR4_FILE_FIELDS
                };
                let name_size = usize::from(u16_at(&header, RAR4_NAME_SIZE));
                let name = header
                    .get(name_start..name_start + name_size)
                    .ok_or(Stop::Fail(Error::Archive(
                        "a RAR file name is outside the header",
                    )))?;
                let high = |at: usize| {
                    if large {
                        u64::from(u32_at(&header, at)) << HIGH_HALF
                    } else {
                        0
                    }
                };
                let length = u64::from(u32_at(&header, RAR4_PACK_SIZE)) | high(RAR4_HIGH_PACK_SIZE);
                let unpacked =
                    u64::from(u32_at(&header, RAR4_UNPACKED_SIZE)) | high(RAR4_HIGH_UNPACKED_SIZE);
                add(
                    members,
                    volume,
                    Header {
                        name: name_of(name),
                        unpacked,
                        data,
                        length,
                        continued: flags & RAR4_SPLIT_BEFORE != 0,
                        stored: header[RAR4_METHOD] == RAR4_STORE,
                        encrypted: flags & RAR4_PASSWORD != 0,
                        directory: flags & RAR4_DIRECTORY_MASK == RAR4_DIRECTORY_MASK,
                    },
                )?;
                if flags & RAR4_SPLIT_AFTER != 0 {
                    return Ok(());
                }
                position = data
                    .checked_add(length)
                    .ok_or(Error::Archive("a RAR size is too large"))?;
                continue;
            }
            _ => {}
        }
        position = data
            .checked_add(extra)
            .ok_or(Error::Archive("a RAR size is too large"))?;
    }
    Err(Stop::Fail(Error::Archive(
        "the RAR volume has too many blocks",
    )))
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn vint(&mut self) -> Result<u64, Error> {
        let mut value = 0u64;
        for index in 0..MAX_VINT {
            let byte = *self
                .bytes
                .get(self.at)
                .ok_or(Error::Archive("a RAR number is outside the header"))?;
            self.at += 1;
            value |= u64::from(byte & VINT_VALUE) << (VINT_BITS * index as u32);
            if byte & VINT_MORE == 0 {
                return Ok(value);
            }
        }
        Err(Error::Archive("a RAR number is too long"))
    }

    fn skip(&mut self, count: usize) -> Result<(), Error> {
        self.at = self
            .at
            .checked_add(count)
            .filter(|&at| at <= self.bytes.len())
            .ok_or(Error::Archive("a RAR field is outside the header"))?;
        Ok(())
    }

    fn take(&mut self, count: u64) -> Result<&[u8], Error> {
        let count =
            usize::try_from(count).map_err(|_| Error::Archive("a RAR field is too large"))?;
        let start = self.at;
        self.skip(count)?;
        Ok(&self.bytes[start..self.at])
    }
}

fn encrypted_extra(extra: &[u8]) -> Result<bool, Error> {
    let mut cursor = Cursor {
        bytes: extra,
        at: 0,
    };
    while cursor.at < extra.len() {
        let size = cursor.vint()?;
        let record = cursor.take(size)?;
        let mut inner = Cursor {
            bytes: record,
            at: 0,
        };
        if inner.vint()? == RAR5_FILE_ENCRYPTION {
            return Ok(true);
        }
    }
    Ok(false)
}

fn rar5_volume<W: Window>(
    window: &W,
    volume: usize,
    members: &mut Vec<Member>,
) -> Result<(), Stop> {
    let size = window.size(volume);
    let mut position = RAR5_SIGNATURE.len() as u64;
    for _ in 0..MAX_BLOCKS {
        if position.saturating_add(RAR5_CRC as u64 + 1) > size {
            return Ok(());
        }
        let available =
            usize::try_from((size - position).min((RAR5_CRC + MAX_VINT) as u64)).unwrap_or(0);
        let start = window.bytes(volume, position, available)?;
        let mut cursor = Cursor {
            bytes: &start,
            at: RAR5_CRC,
        };
        let header_size = usize::try_from(cursor.vint()?)
            .map_err(|_| Error::Archive("a RAR header is too large"))?;
        if header_size == 0 || header_size > MAX_HEADER {
            return Err(Stop::Fail(Error::Archive("a RAR header size is not valid")));
        }
        let total = cursor.at + header_size;
        let header = window.bytes(volume, position, total)?;
        if crc32fast::hash(&header[RAR5_CRC..]) != u32_at(&header, 0) {
            return Err(Stop::Fail(Error::Archive(
                "a RAR header checksum is not correct",
            )));
        }
        let mut cursor = Cursor {
            bytes: &header,
            at: cursor.at,
        };
        let kind = cursor.vint()?;
        let flags = cursor.vint()?;
        let extra_size = if flags & RAR5_HAS_EXTRA != 0 {
            cursor.vint()?
        } else {
            0
        };
        let data_size = if flags & RAR5_HAS_DATA != 0 {
            cursor.vint()?
        } else {
            0
        };
        let data = position + total as u64;
        match kind {
            RAR5_ENCRYPTION => return Err(Stop::Fail(Error::Encrypted)),
            RAR5_END => return Ok(()),
            RAR5_FILE => {
                let file_flags = cursor.vint()?;
                let unpacked = cursor.vint()?;
                cursor.vint()?;
                if file_flags & RAR5_HAS_TIME != 0 {
                    cursor.skip(RAR5_TIME_BYTES)?;
                }
                if file_flags & RAR5_HAS_CRC != 0 {
                    cursor.skip(RAR5_CRC_BYTES)?;
                }
                let compression = cursor.vint()?;
                cursor.vint()?;
                let name_length = cursor.vint()?;
                let name = name_of(cursor.take(name_length)?);
                let extra_start = usize::try_from(extra_size)
                    .ok()
                    .and_then(|extra| header.len().checked_sub(extra))
                    .ok_or(Error::Archive("the RAR extra area is outside the header"))?;
                let encrypted = encrypted_extra(&header[extra_start..])?;
                add(
                    members,
                    volume,
                    Header {
                        name,
                        unpacked,
                        data,
                        length: data_size,
                        continued: flags & RAR5_SPLIT_BEFORE != 0,
                        stored: (compression >> RAR5_METHOD_SHIFT) & RAR5_METHOD_MASK == RAR5_STORE,
                        encrypted,
                        directory: file_flags & RAR5_DIRECTORY != 0,
                    },
                )?;
                if flags & RAR5_SPLIT_AFTER != 0 {
                    return Ok(());
                }
            }
            _ => {}
        }
        position = data
            .checked_add(data_size)
            .ok_or(Error::Archive("a RAR size is too large"))?;
    }
    Err(Stop::Fail(Error::Archive(
        "the RAR volume has too many blocks",
    )))
}
