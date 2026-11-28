use bytes::BytesMut;

use crate::Error;
use crate::crc::Crc32;

const OFFSET: u8 = 42;
const ESCAPE_OFFSET: u8 = 64;
const ESCAPE: u8 = b'=';
const BEGIN: &[u8] = b"=ybegin ";
const PART: &[u8] = b"=ypart ";
const END: &[u8] = b"=yend";
const NAME_FIELD: &[u8] = b"name=";
const HEX_RADIX: u32 = 16;
const DECIMAL_RADIX: u32 = 10;
const MAX_RESERVE: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    pub begin: u64,
    pub end: u64,
    pub total: u64,
}

impl Part {
    pub fn len(&self) -> u64 {
        self.end - self.begin
    }

    pub fn is_empty(&self) -> bool {
        self.end == self.begin
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Start,
    Part,
    Data,
    Done,
}

#[derive(Debug)]
pub struct Decoder {
    stage: Stage,
    multipart: bool,
    part: Part,
    crc: Crc32,
    written: u64,
    end_size: Option<u64>,
    expected_crc: Option<u32>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            stage: Stage::Start,
            multipart: false,
            part: Part {
                begin: 0,
                end: 0,
                total: 0,
            },
            crc: Crc32::default(),
            written: 0,
            end_size: None,
            expected_crc: None,
        }
    }
}

fn fields(line: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    line.split(|&byte| byte == b' ')
        .take_while(|field| !field.starts_with(NAME_FIELD))
        .filter_map(|field| {
            let position = field.iter().position(|&byte| byte == b'=')?;
            Some((&field[..position], &field[position + 1..]))
        })
}

fn field<'a>(line: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    fields(line)
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value)
}

fn number(value: &[u8], radix: u32) -> Option<u64> {
    let text = std::str::from_utf8(value).ok()?.trim();
    u64::from_str_radix(text, radix).ok()
}

fn decimal(line: &[u8], key: &[u8]) -> Option<u64> {
    field(line, key).and_then(|value| number(value, DECIMAL_RADIX))
}

fn decode_in_place(line: &mut [u8]) -> usize {
    let mut written = 0;
    let mut escaped = false;
    for index in 0..line.len() {
        let byte = line[index];
        if escaped {
            line[written] = byte.wrapping_sub(ESCAPE_OFFSET).wrapping_sub(OFFSET);
            written += 1;
            escaped = false;
        } else if byte == ESCAPE {
            escaped = true;
        } else {
            line[written] = byte.wrapping_sub(OFFSET);
            written += 1;
        }
    }
    written
}

impl Decoder {
    pub fn line(&mut self, line: &mut [u8], output: &mut BytesMut) -> Result<(), Error> {
        match self.stage {
            Stage::Start => {
                if line.starts_with(BEGIN) {
                    self.begin(line, output)?;
                }
                Ok(())
            }
            Stage::Part => {
                if !line.starts_with(PART) {
                    return Err(Error::Yenc("the part line is missing"));
                }
                let begin = decimal(line, b"begin").ok_or(Error::Yenc("no part begin"))?;
                let end = decimal(line, b"end").ok_or(Error::Yenc("no part end"))?;
                if begin == 0 || end < begin || end > self.part.total {
                    return Err(Error::Yenc("the part range is not valid"));
                }
                self.part.begin = begin - 1;
                self.part.end = end;
                self.stage = Stage::Data;
                output.reserve(usize::try_from(self.part.len().min(MAX_RESERVE)).unwrap_or(0));
                Ok(())
            }
            Stage::Data if line.starts_with(END) => {
                self.end_size = decimal(line, b"size");
                let key: &[u8] = if self.multipart { b"pcrc32" } else { b"crc32" };
                self.expected_crc = field(line, key)
                    .and_then(|value| number(value, HEX_RADIX))
                    .and_then(|value| u32::try_from(value).ok());
                self.stage = Stage::Done;
                Ok(())
            }
            Stage::Data => {
                let written = decode_in_place(line);
                let decoded = &line[..written];
                self.written += decoded.len() as u64;
                if self.written > self.part.len() {
                    return Err(Error::Yenc("the part has too much data"));
                }
                self.crc.update(decoded);
                output.extend_from_slice(decoded);
                Ok(())
            }
            Stage::Done => Ok(()),
        }
    }

    fn begin(&mut self, line: &[u8], output: &mut BytesMut) -> Result<(), Error> {
        let total = decimal(line, b"size").ok_or(Error::Yenc("no size"))?;
        self.part.total = total;
        if field(line, b"part").is_some() {
            self.multipart = true;
            self.stage = Stage::Part;
        } else {
            self.part.begin = 0;
            self.part.end = total;
            self.stage = Stage::Data;
            output.reserve(usize::try_from(total.min(MAX_RESERVE)).unwrap_or(0));
        }
        Ok(())
    }

    pub fn finish(self) -> Result<Part, Error> {
        if self.stage != Stage::Done {
            return Err(Error::Yenc("the article ends early"));
        }
        if self.written != self.part.len()
            || self.end_size.is_some_and(|size| size != self.part.len())
        {
            return Err(Error::Yenc("the part size is not correct"));
        }
        if self
            .expected_crc
            .is_some_and(|expected| expected != self.crc.finish())
        {
            return Err(Error::Checksum);
        }
        Ok(self.part)
    }
}

#[cfg(test)]
pub fn encode(data: &[u8], begin: u64, total: u64, multipart: bool) -> Vec<u8> {
    const LINE_LENGTH: usize = 128;
    let mut lines = Vec::new();
    let end = begin + data.len() as u64;
    if multipart {
        lines.extend_from_slice(
            format!("=ybegin part=1 line=128 size={total} name=test file.bin\r\n").as_bytes(),
        );
        lines.extend_from_slice(format!("=ypart begin={} end={end}\r\n", begin + 1).as_bytes());
    } else {
        lines.extend_from_slice(
            format!("=ybegin line=128 size={total} name=test.bin\r\n").as_bytes(),
        );
    }
    let mut column = 0;
    for &byte in data {
        let encoded = byte.wrapping_add(OFFSET);
        let critical = matches!(encoded, 0 | b'\n' | b'\r' | ESCAPE);
        if critical {
            lines.push(ESCAPE);
            lines.push(encoded.wrapping_add(ESCAPE_OFFSET));
            column += 2;
        } else {
            lines.push(encoded);
            column += 1;
        }
        if column >= LINE_LENGTH {
            lines.extend_from_slice(b"\r\n");
            column = 0;
        }
    }
    if column > 0 {
        lines.extend_from_slice(b"\r\n");
    }
    let crc = Crc32::of(data);
    let key = if multipart { "pcrc32" } else { "crc32" };
    lines.extend_from_slice(
        format!("=yend size={} part=1 {key}={crc:08x}\r\n", data.len()).as_bytes(),
    );
    lines
}
