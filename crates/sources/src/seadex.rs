use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use crabby_config::seadex::{ALTERNATIVE_SCORE, API_URL, BEST_SCORE};
use crabby_egress::Bytes;
use crabby_parse::parse_episode_title;
use crabby_trash::{Pick, Standing};
use serde::Deserialize;
use serde::de::{Deserializer as _, SeqAccess, Visitor};

use crate::Error;
use crate::http::{Call, Http, Route};
use crate::model::{AniList, Found, Identity, InfoHash, Wanted};
use crate::pick::{base_name, is_extra, is_video, pick};
use crate::torbox::RemoteFile;

const RECORDS_PATH: &str = "/collections/entries/records";
const PAGE_ENTRIES: usize = 500;
const MAX_PAGES: usize = 64;
const SORT_ORDER: &str = "id";
const MAX_PAGE_BYTES: u64 = 32 * 1024 * 1024;
const FIELDS: &str = "alID,expand.trs.infoHash,expand.trs.isBest,expand.trs.dualAudio,\
                      expand.trs.releaseGroup,expand.trs.tags,expand.trs.files";
const BROKEN_TAG: &str = "Broken";
const HTTP_OK: u16 = 200;
const TOO_MANY_REQUESTS: u16 = 429;
const LIST_START: u8 = b'[';
const LIST_SEPARATOR: u8 = b',';
const LIST_END: u8 = b']';

pub const MAX_SAVED_BYTES: u64 = 256 * 1024 * 1024;
pub const ORIGIN: &str = "seadex";
const FEATURE_SHARE: u64 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub name: String,
    pub size: u64,
}

impl File {
    pub fn file_ref(&self) -> FileRef<'_> {
        FileRef {
            name: &self.name,
            size: self.size,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileRef<'a> {
    pub name: &'a str,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Torrent {
    pub hash: Option<InfoHash>,
    pub group: Box<str>,
    pub best: bool,
    pub dual_audio: bool,
    names: Box<str>,
    name_ends: Box<[u32]>,
    sizes: Box<[u64]>,
}

impl Torrent {
    pub fn new<'a>(
        hash: Option<InfoHash>,
        group: &str,
        (best, dual_audio): (bool, bool),
        files: impl Iterator<Item = FileRef<'a>> + Clone,
    ) -> Self {
        let mut names = String::with_capacity(files.clone().map(|file| file.name.len()).sum());
        let count = files.clone().count();
        let mut name_ends = Vec::with_capacity(count);
        let mut sizes = Vec::with_capacity(count);
        for file in files {
            names.push_str(file.name);
            name_ends.push(u32::try_from(names.len()).unwrap_or(u32::MAX));
            sizes.push(file.size);
        }
        Self {
            hash,
            group: group.into(),
            best,
            dual_audio,
            names: names.into_boxed_str(),
            name_ends: name_ends.into_boxed_slice(),
            sizes: sizes.into_boxed_slice(),
        }
    }

    pub fn size(&self) -> u64 {
        self.sizes
            .iter()
            .fold(0, |total, size| total.saturating_add(*size))
    }

    pub fn file_count(&self) -> usize {
        self.sizes.len()
    }

    pub fn file(&self, position: usize) -> Option<FileRef<'_>> {
        let end = usize::try_from(*self.name_ends.get(position)?).ok()?;
        let start = match position.checked_sub(1) {
            Some(previous) => usize::try_from(self.name_ends[previous]).ok()?,
            None => 0,
        };
        Some(FileRef {
            name: self.names.get(start..end)?,
            size: self.sizes[position],
        })
    }

    pub fn files(&self) -> impl Iterator<Item = FileRef<'_>> {
        (0..self.file_count()).filter_map(|position| self.file(position))
    }
}

#[derive(Deserialize)]
struct Page<'a> {
    #[serde(borrow, default)]
    items: Vec<EntryRecord<'a>>,
}

#[derive(Deserialize)]
struct EntryRecord<'a> {
    #[serde(rename = "alID", default)]
    anilist: u32,
    #[serde(borrow, default)]
    expand: Option<Expand<'a>>,
}

#[derive(Deserialize)]
struct Expand<'a> {
    #[serde(borrow, default)]
    trs: Vec<TorrentRecord<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TorrentRecord<'a> {
    #[serde(borrow, default)]
    info_hash: Cow<'a, str>,
    #[serde(default)]
    is_best: bool,
    #[serde(default)]
    dual_audio: bool,
    #[serde(borrow, default)]
    release_group: Cow<'a, str>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(borrow, default)]
    files: Vec<FileRecord<'a>>,
}

#[derive(Deserialize)]
struct FileRecord<'a> {
    #[serde(borrow, default)]
    name: Cow<'a, str>,
    #[serde(default)]
    length: u64,
}

impl TorrentRecord<'_> {
    fn torrent(self) -> Option<Torrent> {
        if self
            .tags
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(BROKEN_TAG))
        {
            return None;
        }
        Some(Torrent::new(
            InfoHash::parse(&self.info_hash),
            self.release_group.trim(),
            (self.is_best, self.dual_audio),
            self.files
                .iter()
                .filter(|file| !file.name.is_empty())
                .map(|file| FileRef {
                    name: &file.name,
                    size: file.length,
                }),
        ))
    }
}

#[derive(Debug, Default)]
pub struct Index {
    entries: HashMap<u32, Arc<[Torrent]>>,
    torrents: usize,
}

impl Index {
    pub fn parse(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let mut pages = serde_json::Deserializer::from_slice(bytes);
        let index = pages.deserialize_seq(PagesVisitor)?;
        pages.end()?;
        Ok(index)
    }

    fn add(&mut self, page: Page) {
        for entry in page.items {
            if entry.anilist == 0 {
                continue;
            }
            let torrents: Vec<Torrent> = entry
                .expand
                .map(|expand| expand.trs)
                .unwrap_or_default()
                .into_iter()
                .filter_map(TorrentRecord::torrent)
                .collect();
            if torrents.is_empty() {
                continue;
            }
            self.torrents += torrents.len();
            let merged = match self.entries.remove(&entry.anilist) {
                Some(known) => known.iter().cloned().chain(torrents).collect(),
                None => torrents,
            };
            self.entries.insert(entry.anilist, merged.into());
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn torrents(&self) -> usize {
        self.torrents
    }

    pub fn get(&self, anilist: u32) -> Option<Arc<[Torrent]>> {
        self.entries.get(&anilist).cloned()
    }
}

struct PagesVisitor;

impl<'de> Visitor<'de> for PagesVisitor {
    type Value = Index;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a list of SeaDex pages")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut pages: A) -> Result<Index, A::Error> {
        let mut index = Index::default();
        while let Some(page) = pages.next_element::<Page>()? {
            index.add(page);
        }
        Ok(index)
    }
}

#[derive(Debug)]
pub struct Fetched {
    pub entries: usize,
    pub torrents: usize,
    pub bytes: Vec<u8>,
}

async fn page<H: Http>(http: &H, number: usize) -> Result<Bytes, Error> {
    let call = Call::get(
        Route::Public,
        format!("{API_URL}{RECORDS_PATH}"),
        MAX_PAGE_BYTES,
    )
    .query("page", number.to_string())
    .query("perPage", PAGE_ENTRIES.to_string())
    .query("skipTotal", "true")
    .query("sort", SORT_ORDER)
    .query("expand", "trs")
    .query("fields", FIELDS);
    let reply = http.send(call).await?;
    match reply.status {
        HTTP_OK => {}
        TOO_MANY_REQUESTS => return Err(Error::RateLimited),
        status => return Err(Error::Status(status)),
    }
    Ok(reply.body)
}

pub async fn fetch<H: Http>(http: &H) -> Result<(Index, Fetched), Error> {
    let mut index = Index::default();
    let mut bytes = vec![LIST_START];
    for number in 1..=MAX_PAGES {
        let body = page(http, number).await?;
        let page: Page = serde_json::from_slice(&body)
            .map_err(|_| Error::Malformed("the SeaDex page is not valid JSON"))?;
        let count = page.items.len();
        if number > 1 {
            bytes.push(LIST_SEPARATOR);
        }
        bytes.extend_from_slice(&body);
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) >= MAX_SAVED_BYTES {
            return Err(Error::Malformed("SeaDex is too large"));
        }
        index.add(page);
        if count < PAGE_ENTRIES {
            bytes.push(LIST_END);
            if index.is_empty() {
                return Err(Error::Malformed("SeaDex has no entries"));
            }
            let fetched = Fetched {
                entries: index.len(),
                torrents: index.torrents(),
                bytes,
            };
            return Ok((index, fetched));
        }
    }
    Err(Error::Malformed("SeaDex has too many pages"))
}

fn remote_files(torrent: &Torrent) -> Vec<RemoteFile> {
    torrent
        .files()
        .enumerate()
        .map(|(position, file)| RemoteFile {
            id: i64::try_from(position).unwrap_or(i64::MAX),
            name: file.name.to_owned(),
            size: file.size,
        })
        .collect()
}

fn episode_files(files: &[RemoteFile]) -> impl Iterator<Item = (&RemoteFile, Vec<i32>)> {
    files
        .iter()
        .filter(|file| is_video(file) && !is_extra(file))
        .filter_map(|file| {
            let parsed = parse_episode_title(base_name(&file.name))?;
            (!parsed.special).then(|| {
                let numbers = parsed
                    .episodes
                    .into_iter()
                    .chain(parsed.absolute_episodes)
                    .collect();
                (file, numbers)
            })
        })
}

fn cour_file(files: &[RemoteFile], number: u16) -> Option<&RemoteFile> {
    let number = i32::from(number);
    let mut matching = episode_files(files)
        .filter(|(_, numbers)| numbers.contains(&number))
        .map(|(file, _)| file);
    let only = matching.next()?;
    matching.next().is_none().then_some(only)
}

fn names_tmdb_number(files: &[RemoteFile], wanted: Wanted, number: u16) -> bool {
    let Wanted::Episode {
        episode, absolute, ..
    } = wanted
    else {
        return false;
    };
    let tmdb: Vec<i32> = std::iter::once(episode)
        .chain(absolute)
        .filter(|tmdb| *tmdb != number)
        .map(i32::from)
        .collect();
    episode_files(files).any(|(_, numbers)| tmdb.iter().any(|tmdb| numbers.contains(tmdb)))
}

fn file_position(torrent: &Torrent, wanted: Wanted, cour: Option<AniList>) -> Option<usize> {
    let files = remote_files(torrent);
    let chosen = match (wanted, cour) {
        (Wanted::Movie, _) => feature(&files)?,
        (
            Wanted::Episode { .. },
            Some(AniList {
                episode: Some(number),
                ..
            }),
        ) => match (pick(&files, wanted, None), cour_file(&files, number)) {
            (Some(tmdb), Some(relative)) if tmdb.id != relative.id => return None,
            (None, Some(_)) if names_tmdb_number(&files, wanted, number) => return None,
            (Some(only), _) | (None, Some(only)) => only,
            (None, None) => return None,
        },
        (Wanted::Episode { .. }, _) => pick(&files, wanted, None)?,
    };
    let position = usize::try_from(chosen.id).ok()?;
    (position < torrent.file_count()).then_some(position)
}

#[derive(Debug, Default)]
pub(crate) struct Chosen {
    positions: Vec<Option<usize>>,
}

impl Chosen {
    pub(crate) fn new(torrents: &[Torrent], wanted: Wanted, cour: Option<AniList>) -> Self {
        Self {
            positions: torrents
                .iter()
                .map(|torrent| file_position(torrent, wanted, cour))
                .collect(),
        }
    }

    fn file<'a>(&self, torrents: &'a [Torrent], position: usize) -> Option<FileRef<'a>> {
        let file = (*self.positions.get(position)?)?;
        torrents.get(position)?.file(file)
    }
}

fn feature(files: &[RemoteFile]) -> Option<&RemoteFile> {
    let mut videos: Vec<&RemoteFile> = files
        .iter()
        .filter(|file| is_video(file) && !is_extra(file))
        .collect();
    videos.sort_by_key(|file| std::cmp::Reverse(file.size));
    match videos.as_slice() {
        [only] => Some(only),
        [largest, next, ..] if next.size.saturating_mul(FEATURE_SHARE) < largest.size => {
            Some(largest)
        }
        _ => None,
    }
}

pub(crate) fn candidates(torrents: &[Torrent], chosen: &Chosen) -> Vec<Found> {
    torrents
        .iter()
        .enumerate()
        .filter_map(|(position, torrent)| {
            let hash = torrent.hash?;
            let file = chosen.file(torrents, position)?;
            let name = base_name(file.name).to_owned();
            Some(Found {
                title: name.clone(),
                identity: Identity::Torrent(hash),
                size: file.size,
                seeders: None,
                peers: None,
                age_hours: None,
                file_index: None,
                filename: Some(name),
                nzb: None,
                origins: vec![ORIGIN],
                cached: false,
                preparing: false,
                immediate: false,
                format_score: 0,
            })
        })
        .collect()
}

pub(crate) fn absorb(injected: Vec<Found>, found: &[Found]) -> Vec<Found> {
    injected
        .into_iter()
        .filter_map(|mut item| {
            let Some(listed) = found.iter().find(|other| other.identity == item.identity) else {
                return Some(item);
            };
            let same_file = match (listed.filename.as_deref(), item.filename.as_deref()) {
                (None, _) => listed.file_index.is_none(),
                (Some(listed), Some(chosen)) => {
                    base_name(listed).eq_ignore_ascii_case(base_name(chosen))
                }
                (Some(_), None) => false,
            };
            same_file.then(|| {
                item.title.clone_from(&listed.title);
                item
            })
        })
        .collect()
}

pub(crate) struct Lookup<'a> {
    torrents: &'a [Torrent],
    chosen: &'a Chosen,
    sizes: Vec<u64>,
}

impl<'a> Lookup<'a> {
    pub(crate) fn new(torrents: &'a [Torrent], chosen: &'a Chosen) -> Self {
        Self {
            torrents,
            chosen,
            sizes: torrents.iter().map(Torrent::size).collect(),
        }
    }

    fn preferred(&self, chosen: impl Fn(usize, &Torrent) -> bool) -> Option<usize> {
        self.torrents
            .iter()
            .enumerate()
            .filter(|(position, torrent)| chosen(*position, torrent))
            .max_by_key(|(_, torrent)| torrent.best)
            .map(|(position, _)| position)
    }

    pub(crate) fn by_hash(&self, item: &Found) -> Option<(&'a Torrent, bool)> {
        let Identity::Torrent(hash) = item.identity else {
            return None;
        };
        let position = self.preferred(|_, torrent| torrent.hash == Some(hash))?;
        let holds = item.filename.as_deref().is_some_and(|filename| {
            self.chosen
                .file(self.torrents, position)
                .is_some_and(|file| base_name(file.name).eq_ignore_ascii_case(base_name(filename)))
        });
        Some((&self.torrents[position], holds))
    }

    pub(crate) fn by_release(&self, group: Option<&str>, size: u64) -> Option<&'a Torrent> {
        let group = group?;
        if size == 0 {
            return None;
        }
        let position = self.preferred(|position, torrent| {
            torrent.group.eq_ignore_ascii_case(group) && self.sizes[position] == size
        })?;
        Some(&self.torrents[position])
    }
}

pub(crate) fn pick_of(torrent: &Torrent) -> Pick {
    if torrent.best {
        Pick {
            standing: Standing::Best,
            score: BEST_SCORE,
            dual_audio: torrent.dual_audio,
        }
    } else {
        Pick {
            standing: Standing::Alternative,
            score: ALTERNATIVE_SCORE,
            dual_audio: torrent.dual_audio,
        }
    }
}

#[derive(Debug, Default)]
pub struct SeaDex {
    index: RwLock<Arc<Index>>,
}

impl SeaDex {
    pub fn replace(&self, index: Index) {
        *self.index.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(index);
    }

    pub fn index(&self) -> Arc<Index> {
        Arc::clone(&self.index.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn torrents(&self, anilist: u32) -> Option<Arc<[Torrent]>> {
        self.index().get(anilist)
    }

    pub async fn refresh<H: Http>(&self, http: &H) -> Result<Fetched, Error> {
        let (index, fetched) = fetch(http).await?;
        self.replace(index);
        Ok(fetched)
    }
}
