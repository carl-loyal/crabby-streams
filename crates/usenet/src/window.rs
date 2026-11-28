use std::borrow::Cow;
use std::collections::HashMap;

use bytes::Bytes;

use crate::Error;
use crate::volume::{Piece, Volume};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Need { volume: usize, index: usize },
    Fail(Error),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Self::Fail(error)
    }
}

pub trait Window {
    fn count(&self) -> usize;
    fn size(&self, volume: usize) -> u64;
    fn bytes(&self, volume: usize, offset: u64, length: usize) -> Result<Cow<'_, [u8]>, Stop>;
}

fn bounded(size: u64, offset: u64, length: usize) -> Result<u64, Stop> {
    let end = offset
        .checked_add(length as u64)
        .ok_or(Stop::Fail(Error::Archive("the header is outside the file")))?;
    if end > size {
        return Err(Stop::Fail(Error::Archive("the header is outside the file")));
    }
    Ok(end)
}

#[cfg(test)]
#[derive(Debug, Default)]
pub struct Memory(pub Vec<Vec<u8>>);

#[cfg(test)]
impl Window for Memory {
    fn count(&self) -> usize {
        self.0.len()
    }

    fn size(&self, volume: usize) -> u64 {
        self.0[volume].len() as u64
    }

    fn bytes(&self, volume: usize, offset: u64, length: usize) -> Result<Cow<'_, [u8]>, Stop> {
        let end = bounded(self.size(volume), offset, length)?;
        let range = usize::try_from(offset).map_err(|_| Error::OutOfRange)?
            ..usize::try_from(end).map_err(|_| Error::OutOfRange)?;
        Ok(Cow::Borrowed(&self.0[volume][range]))
    }
}

pub struct Loaded<'a> {
    pub volumes: &'a [Volume],
    pub segments: HashMap<(usize, usize), Bytes>,
}

impl Window for Loaded<'_> {
    fn count(&self) -> usize {
        self.volumes.len()
    }

    fn size(&self, volume: usize) -> u64 {
        self.volumes[volume].size()
    }

    fn bytes(&self, volume: usize, offset: u64, length: usize) -> Result<Cow<'_, [u8]>, Stop> {
        let end = bounded(self.size(volume), offset, length)?;
        if length == 0 {
            return Ok(Cow::Borrowed(&[]));
        }
        let part_size = self.volumes[volume].part_size();
        let first = usize::try_from(offset / part_size).map_err(|_| Error::OutOfRange)?;
        let last = usize::try_from((end - 1) / part_size).map_err(|_| Error::OutOfRange)?;
        for index in first..=last {
            if !self.segments.contains_key(&(volume, index)) {
                return Err(Stop::Need { volume, index });
            }
        }
        let slice = |index: usize| -> Result<&[u8], Stop> {
            let data = &self.segments[&(volume, index)];
            let start = index as u64 * part_size;
            let from = offset.max(start) - start;
            let to = end.min(start + data.len() as u64) - start;
            let from = usize::try_from(from).map_err(|_| Error::OutOfRange)?;
            let to = usize::try_from(to).map_err(|_| Error::OutOfRange)?;
            data.get(from..to).ok_or(Stop::Fail(Error::Layout))
        };
        if first == last {
            return Ok(Cow::Borrowed(slice(first)?));
        }
        let mut joined = Vec::with_capacity(length);
        for index in first..=last {
            joined.extend_from_slice(slice(index)?);
        }
        Ok(Cow::Owned(joined))
    }
}

pub fn split(sizes: &[u64], mut offset: u64, mut length: u64) -> Result<Vec<Piece>, Error> {
    let mut pieces = Vec::new();
    for (volume, &size) in sizes.iter().enumerate() {
        if length == 0 {
            break;
        }
        if offset >= size {
            offset -= size;
            continue;
        }
        let taken = length.min(size - offset);
        pieces.push(Piece {
            volume,
            offset,
            length: taken,
        });
        length -= taken;
        offset = 0;
    }
    if length > 0 {
        return Err(Error::Archive("the data is outside the archive"));
    }
    Ok(pieces)
}

pub fn joined<W: Window>(window: &W, offset: u64, length: usize) -> Result<Vec<u8>, Stop> {
    let sizes: Vec<u64> = (0..window.count())
        .map(|volume| window.size(volume))
        .collect();
    let mut bytes = Vec::with_capacity(length);
    for piece in split(&sizes, offset, length as u64)? {
        let piece_length = usize::try_from(piece.length).map_err(|_| Error::OutOfRange)?;
        bytes.extend_from_slice(&window.bytes(piece.volume, piece.offset, piece_length)?);
    }
    Ok(bytes)
}
