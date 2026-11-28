use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;

use crate::Error;
use crate::nntp::Article;
use crate::pool::{Connect, Pool};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub number: u32,
    pub bytes: u64,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NzbFile {
    pub subject: String,
    pub segments: Vec<Segment>,
}

impl NzbFile {
    pub fn name(&self) -> &str {
        let subject = self.subject.as_str();
        if let Some(start) = subject.find('"')
            && let Some(length) = subject[start + 1..].find('"')
            && length > 0
        {
            return &subject[start + 1..start + 1 + length];
        }
        let without_counter = subject.find(" yEnc").map_or(subject, |end| &subject[..end]);
        without_counter
            .rsplit(' ')
            .find(|word| !word.is_empty())
            .unwrap_or(without_counter)
    }

    pub fn encoded_size(&self) -> u64 {
        self.segments.iter().map(|segment| segment.bytes).sum()
    }

    pub fn ordered(mut self) -> Self {
        self.segments.sort_by_key(|segment| segment.number);
        self.segments.dedup_by_key(|segment| segment.number);
        self
    }
}

#[derive(Debug)]
pub struct Volume {
    pub name: String,
    ids: Vec<String>,
    part_size: u64,
    size: u64,
}

impl Volume {
    pub fn from_first(file: &NzbFile, first: &Article) -> Result<Self, Error> {
        let numbers_match = file
            .segments
            .iter()
            .zip(1..)
            .all(|(segment, number)| segment.number == number);
        let part_size = first.part.len();
        let size = first.part.total;
        if !numbers_match || first.part.begin != 0 || part_size == 0 || size == 0 {
            return Err(Error::Layout);
        }
        let expected = size.div_ceil(part_size);
        if expected != file.segments.len() as u64 {
            return Err(Error::Layout);
        }
        Ok(Self {
            name: file.name().to_owned(),
            ids: file
                .segments
                .iter()
                .map(|segment| segment.id.clone())
                .collect(),
            part_size,
            size,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    pub fn part_size(&self) -> u64 {
        self.part_size
    }

    pub fn first_id(&self) -> &str {
        &self.ids[0]
    }

    fn locate(&self, offset: u64) -> Result<(usize, u64), Error> {
        if offset >= self.size {
            return Err(Error::OutOfRange);
        }
        let index = usize::try_from(offset / self.part_size).map_err(|_| Error::OutOfRange)?;
        Ok((index, offset % self.part_size))
    }

    pub fn check(&self, index: usize, article: &Article) -> Result<(), Error> {
        let begin = index as u64 * self.part_size;
        let end = (begin + self.part_size).min(self.size);
        if article.part.begin != begin || article.part.end != end || article.part.total != self.size
        {
            return Err(Error::Layout);
        }
        Ok(())
    }

    async fn article<C: Connect>(&self, pool: &Pool<C>, index: usize) -> Result<Bytes, Error> {
        let article = pool.body(&self.ids[index]).await?;
        self.check(index, &article)?;
        Ok(article.data)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub volume: usize,
    pub offset: u64,
    pub length: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub pieces: Vec<Piece>,
}

#[derive(Debug)]
pub struct Media {
    volumes: Arc<[Volume]>,
    entry: Entry,
    starts: Vec<u64>,
    last: Mutex<Option<((usize, usize), Bytes)>>,
}

impl Media {
    pub fn new(volumes: Arc<[Volume]>, entry: Entry) -> Result<Self, Error> {
        let mut starts = Vec::with_capacity(entry.pieces.len());
        let mut position = 0u64;
        for piece in &entry.pieces {
            let volume = volumes.get(piece.volume).ok_or(Error::Layout)?;
            let end = piece
                .offset
                .checked_add(piece.length)
                .ok_or(Error::Layout)?;
            if end > volume.size() {
                return Err(Error::Layout);
            }
            starts.push(position);
            position = position.checked_add(piece.length).ok_or(Error::Layout)?;
        }
        if position != entry.size {
            return Err(Error::Layout);
        }
        Ok(Self {
            volumes,
            entry,
            starts,
            last: Mutex::new(None),
        })
    }

    pub fn name(&self) -> &str {
        &self.entry.name
    }

    pub fn size(&self) -> u64 {
        self.entry.size
    }

    pub fn ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for piece in self.entry.pieces.iter().filter(|piece| piece.length > 0) {
            let volume = &self.volumes[piece.volume];
            let first = usize::try_from(piece.offset / volume.part_size).unwrap_or(usize::MAX);
            let last_byte = (piece.offset + piece.length).saturating_sub(1);
            let last = usize::try_from(last_byte / volume.part_size).unwrap_or(usize::MAX);
            if let Some(range) = volume
                .ids
                .get(first..=last.min(volume.ids.len().saturating_sub(1)))
            {
                ids.extend(range.iter().cloned());
            }
        }
        ids.dedup();
        ids
    }

    pub fn span_end(&self, offset: u64) -> Result<u64, Error> {
        if offset >= self.entry.size {
            return Err(Error::OutOfRange);
        }
        let index = self.starts.partition_point(|&start| start <= offset) - 1;
        let piece = self.entry.pieces[index];
        let inner = offset - self.starts[index];
        let volume = &self.volumes[piece.volume];
        let (_, within) = volume.locate(piece.offset + inner)?;
        let in_article = volume.part_size - within;
        let in_volume = volume.size - (piece.offset + inner);
        let in_piece = piece.length - inner;
        Ok(offset + in_article.min(in_volume).min(in_piece))
    }

    pub async fn read<C: Connect>(
        &self,
        pool: &Pool<C>,
        offset: u64,
        max: usize,
    ) -> Result<Bytes, Error> {
        if offset >= self.entry.size {
            return Err(Error::OutOfRange);
        }
        let index = self.starts.partition_point(|&start| start <= offset) - 1;
        let piece = self.entry.pieces[index];
        let inner = offset - self.starts[index];
        let remaining = usize::try_from(piece.length - inner).unwrap_or(usize::MAX);
        let volume = &self.volumes[piece.volume];
        let (article, within) = volume.locate(piece.offset + inner)?;
        let key = (piece.volume, article);
        let cached = self
            .last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|(last, _)| *last == key)
            .map(|(_, data)| data.clone());
        let data = match cached {
            Some(data) => data,
            None => {
                let data = volume.article(pool, article).await?;
                *self.last.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some((key, data.clone()));
                data
            }
        };
        let start = usize::try_from(within).map_err(|_| Error::OutOfRange)?;
        let end = start.saturating_add(max.min(remaining)).min(data.len());
        data.get(start..end).ok_or(Error::Layout)?;
        Ok(data.slice(start..end))
    }
}
