use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use bytes::Bytes;
use tokio::task::JoinSet;

use crate::Error;
use crate::nntp::Article;
use crate::pool::{Connect, Pool, stat_all};
use crate::rar::{self, Member, RAR4_SIGNATURE, RAR5_SIGNATURE};
use crate::sevenzip;
use crate::volume::{Entry, Media, NzbFile, Piece, Volume};
use crate::window::{Loaded, Stop};

const VIDEO_EXTENSIONS: [&str; 11] = [
    "mkv", "mp4", "m4v", "avi", "ts", "m2ts", "mov", "webm", "wmv", "mpg", "mpeg",
];
const SIDE_EXTENSIONS: [&str; 9] = [
    "par2", "nfo", "sfv", "srr", "nzb", "jpg", "png", "txt", "srt",
];
const MIN_UNKNOWN_BYTES: u64 = 50 * 1024 * 1024;
const MAX_HEADER_FETCHES: usize = 64;
const MATROSKA_MAGIC: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3];
const MP4_BOX_TYPE: std::ops::Range<usize> = 4..8;
const MP4_BOX_TYPES: [&[u8]; 4] = [b"ftyp", b"moov", b"mdat", b"free"];
const RIFF_MAGIC: &[u8] = b"RIFF";
const AVI_FORM: std::ops::Range<usize> = 8..12;
const AVI_FORM_TYPE: &[u8] = b"AVI ";
const TRANSPORT_SYNC: u8 = 0x47;
const TRANSPORT_PACKET: usize = 188;
const BLURAY_TRANSPORT_PACKET: usize = 192;
const BLURAY_TIMESTAMP: usize = 4;
const OLD_RAR_FIRST: u32 = 1;
const OLD_RAR_SECOND_LETTER: u32 = 101;
const RECOVERY_SUFFIX: &str = ".par2";
const RECOVERY_VOLUME: &str = ".vol";
const RECOVERY_COUNT: char = '+';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Rar,
    SevenZip,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Set {
    pub kind: Kind,
    pub name: String,
    pub files: Vec<usize>,
    pub encoded_size: u64,
}

pub fn recovery_blocks(files: &[NzbFile]) -> u64 {
    files
        .iter()
        .filter_map(|file| volume_blocks(file.name()))
        .map(u64::from)
        .sum()
}

fn volume_blocks(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(RECOVERY_SUFFIX)?;
    let (_, volume) = stem.rsplit_once(RECOVERY_VOLUME)?;
    let (_, count) = volume.split_once(RECOVERY_COUNT)?;
    digits(count)
}

fn extension_of(name: &str) -> Option<(&str, &str)> {
    name.rsplit_once('.')
}

fn digits(text: &str) -> Option<u32> {
    (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn classify(name: &str) -> Option<(Kind, String, u32)> {
    let lower = name.to_ascii_lowercase();
    let (stem, extension) = extension_of(&lower)?;
    let base = |length: usize| name[..length].to_owned();
    if VIDEO_EXTENSIONS.contains(&extension) {
        return Some((Kind::Plain, name.to_owned(), 0));
    }
    if SIDE_EXTENSIONS.contains(&extension) {
        return None;
    }
    if extension == "rar" {
        if let Some((inner, part)) = extension_of(stem)
            && let Some(number) = part.strip_prefix("part").and_then(digits)
        {
            return Some((Kind::Rar, base(inner.len()), number));
        }
        return Some((Kind::Rar, base(stem.len()), 0));
    }
    if let Some(number) = extension.strip_prefix('r').and_then(digits)
        && extension.len() == 3
    {
        return Some((Kind::Rar, base(stem.len()), number + OLD_RAR_FIRST));
    }
    if let Some(number) = extension.strip_prefix('s').and_then(digits)
        && extension.len() == 3
    {
        return Some((Kind::Rar, base(stem.len()), number + OLD_RAR_SECOND_LETTER));
    }
    if extension == "7z" {
        return Some((Kind::SevenZip, base(stem.len()), 0));
    }
    if let Some(number) = digits(extension) {
        if let Some((inner, "7z")) = extension_of(stem) {
            return Some((Kind::SevenZip, base(inner.len()), number));
        }
        return None;
    }
    Some((Kind::Unknown, name.to_owned(), 0))
}

pub fn sets(files: &[NzbFile]) -> Vec<Set> {
    let mut grouped: BTreeMap<(String, u8), Vec<(u32, usize)>> = BTreeMap::new();
    let mut result = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let name = file.name();
        let Some((kind, base, order)) = classify(name).or_else(|| {
            extension_of(name)
                .is_none()
                .then(|| (Kind::Unknown, name.to_owned(), 0))
        }) else {
            continue;
        };
        match kind {
            Kind::Plain => result.push(Set {
                kind,
                name: base,
                files: vec![index],
                encoded_size: file.encoded_size(),
            }),
            Kind::Unknown if file.encoded_size() >= MIN_UNKNOWN_BYTES => result.push(Set {
                kind,
                name: base,
                files: vec![index],
                encoded_size: file.encoded_size(),
            }),
            Kind::Unknown => {}
            Kind::Rar | Kind::SevenZip => {
                let key = (base, u8::from(kind == Kind::SevenZip));
                grouped.entry(key).or_default().push((order, index));
            }
        }
    }
    for ((name, seven), mut members) in grouped {
        members.sort_unstable();
        members.dedup_by_key(|(order, _)| *order);
        let indexes: Vec<usize> = members.into_iter().map(|(_, index)| index).collect();
        result.push(Set {
            kind: if seven == 1 {
                Kind::SevenZip
            } else {
                Kind::Rar
            },
            name,
            encoded_size: indexes
                .iter()
                .map(|&index| files[index].encoded_size())
                .sum(),
            files: indexes,
        });
    }
    result
}

pub struct Opened {
    pub volumes: Arc<[Volume]>,
    pub entries: Vec<Entry>,
    pub refused: Option<Error>,
}

async fn first_segments<C: Connect>(
    pool: &Arc<Pool<C>>,
    files: Vec<NzbFile>,
) -> Result<(Vec<Volume>, HashMap<(usize, usize), Bytes>), Error> {
    let mut tasks = JoinSet::new();
    for (position, file) in files.into_iter().enumerate() {
        let pool = Arc::clone(pool);
        tasks.spawn(async move {
            let id = file.segments.first().ok_or(Error::Layout)?.id.clone();
            let article: Article = pool.body(&id).await?;
            let volume = Volume::from_first(&file, &article)?;
            Ok::<_, Error>((position, volume, article.data))
        });
    }
    let mut opened = Vec::new();
    while let Some(result) = tasks.join_next().await {
        opened.push(result.map_err(|_| Error::Protocol)??);
    }
    opened.sort_unstable_by_key(|(position, _, _)| *position);
    let mut segments = HashMap::new();
    let mut volumes = Vec::with_capacity(opened.len());
    for (position, volume, data) in opened {
        segments.insert((position, 0), data);
        volumes.push(volume);
    }
    Ok((volumes, segments))
}

async fn parse<'a, C, T>(
    pool: &Pool<C>,
    loaded: &mut Loaded<'a>,
    parser: impl Fn(&Loaded<'a>) -> Result<T, Stop>,
) -> Result<T, Error>
where
    C: Connect,
{
    for _ in 0..MAX_HEADER_FETCHES.saturating_add(loaded.volumes.len()) {
        match parser(loaded) {
            Ok(value) => return Ok(value),
            Err(Stop::Fail(error)) => return Err(error),
            Err(Stop::Need { volume, index }) => {
                let target = &loaded.volumes[volume];
                let id = target.ids().get(index).ok_or(Error::Layout)?;
                let article = pool.body(id).await?;
                target.check(index, &article)?;
                loaded.segments.insert((volume, index), article.data);
            }
        }
    }
    Err(Error::Archive("the headers need too many articles"))
}

fn usable(members: Vec<Member>) -> (Vec<Entry>, Option<Error>) {
    let mut refused = None;
    let mut entries = Vec::new();
    for member in members {
        let video = extension_of(&member.name).is_some_and(|(_, extension)| {
            VIDEO_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        });
        if member.encrypted {
            if video {
                refused.get_or_insert(Error::Encrypted);
            }
            continue;
        }
        if !member.stored {
            if video {
                refused.get_or_insert(Error::Compressed);
            }
            continue;
        }
        if !member.complete() {
            if video {
                refused.get_or_insert(Error::Archive("a volume is missing"));
            }
            continue;
        }
        entries.push(Entry {
            name: member.name,
            size: member.size,
            pieces: member.pieces,
        });
    }
    (entries, refused)
}

fn detect(head: &[u8]) -> Kind {
    if head.starts_with(RAR5_SIGNATURE) || head.starts_with(RAR4_SIGNATURE) {
        Kind::Rar
    } else if head.starts_with(sevenzip::SIGNATURE) {
        Kind::SevenZip
    } else if video_magic(head) {
        Kind::Plain
    } else {
        Kind::Unknown
    }
}

fn transport(head: &[u8], start: usize, stride: usize) -> bool {
    (0..3).all(|packet| head.get(start + packet * stride) == Some(&TRANSPORT_SYNC))
}

fn video_magic(head: &[u8]) -> bool {
    head.starts_with(MATROSKA_MAGIC)
        || head
            .get(MP4_BOX_TYPE)
            .is_some_and(|kind| MP4_BOX_TYPES.contains(&kind))
        || (head.starts_with(RIFF_MAGIC) && head.get(AVI_FORM) == Some(AVI_FORM_TYPE))
        || transport(head, 0, TRANSPORT_PACKET)
        || transport(head, BLURAY_TIMESTAMP, BLURAY_TRANSPORT_PACKET)
}

pub async fn open<C: Connect>(
    pool: &Arc<Pool<C>>,
    files: &[NzbFile],
    set: &Set,
) -> Result<Opened, Error> {
    let chosen: Vec<NzbFile> = set
        .files
        .iter()
        .map(|&index| files.get(index).cloned().ok_or(Error::Layout))
        .collect::<Result<_, _>>()?;
    let (volumes, segments) = first_segments(pool, chosen).await?;
    let kind = match set.kind {
        Kind::Unknown => segments
            .get(&(0, 0))
            .map_or(Kind::Unknown, |head| detect(head)),
        kind => kind,
    };
    let (entries, refused) = match kind {
        Kind::Unknown => (Vec::new(), Some(Error::NoMedia)),
        Kind::Plain => {
            let volume = volumes.first().ok_or(Error::Layout)?;
            let entry = Entry {
                name: volume.name.clone(),
                size: volume.size(),
                pieces: vec![Piece {
                    volume: 0,
                    offset: 0,
                    length: volume.size(),
                }],
            };
            (vec![entry], None)
        }
        Kind::Rar => {
            let mut loaded = Loaded {
                volumes: &volumes,
                segments,
            };
            usable(parse(pool, &mut loaded, rar::members).await?)
        }
        Kind::SevenZip => {
            let mut loaded = Loaded {
                volumes: &volumes,
                segments,
            };
            usable(parse(pool, &mut loaded, sevenzip::members).await?)
        }
    };
    Ok(Opened {
        volumes: volumes.into(),
        entries,
        refused,
    })
}

impl Opened {
    pub fn media(&self, index: usize) -> Result<Media, Error> {
        let entry = self.entries.get(index).ok_or(Error::NoMedia)?.clone();
        Media::new(Arc::clone(&self.volumes), entry)
    }
}

pub async fn missing<C: Connect>(pool: &Arc<Pool<C>>, media: &Media) -> Result<usize, Error> {
    stat_all(pool, media.ids()).await
}
