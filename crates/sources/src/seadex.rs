use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use crabby_config::seadex::API_URL;
use serde::Deserialize;

use crate::Error;
use crate::http::{Call, Http, Route};
use crate::model::InfoHash;

const RECORDS_PATH: &str = "/collections/entries/records";
const PAGE_ENTRIES: usize = 500;
const MAX_PAGES: usize = 64;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Torrent {
    pub hash: Option<InfoHash>,
    pub group: String,
    pub best: bool,
    pub dual_audio: bool,
    pub files: Vec<File>,
}

impl Torrent {
    pub fn size(&self) -> u64 {
        self.files
            .iter()
            .fold(0, |total, file| total.saturating_add(file.size))
    }
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    items: Vec<EntryRecord>,
}

#[derive(Deserialize)]
struct EntryRecord {
    #[serde(rename = "alID", default)]
    anilist: u32,
    #[serde(default)]
    expand: Option<Expand>,
}

#[derive(Deserialize)]
struct Expand {
    #[serde(default)]
    trs: Vec<TorrentRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TorrentRecord {
    #[serde(default)]
    info_hash: String,
    #[serde(default)]
    is_best: bool,
    #[serde(default)]
    dual_audio: bool,
    #[serde(default)]
    release_group: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    files: Vec<FileRecord>,
}

#[derive(Deserialize)]
struct FileRecord {
    #[serde(default)]
    name: String,
    #[serde(default)]
    length: u64,
}

impl TorrentRecord {
    fn torrent(self) -> Option<Torrent> {
        if self
            .tags
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(BROKEN_TAG))
        {
            return None;
        }
        Some(Torrent {
            hash: InfoHash::parse(&self.info_hash),
            group: self.release_group.trim().to_owned(),
            best: self.is_best,
            dual_audio: self.dual_audio,
            files: self
                .files
                .into_iter()
                .filter(|file| !file.name.is_empty())
                .map(|file| File {
                    name: file.name,
                    size: file.length,
                })
                .collect(),
        })
    }
}

#[derive(Debug, Default)]
pub struct Index {
    entries: HashMap<u32, Arc<[Torrent]>>,
    torrents: usize,
}

impl Index {
    pub fn parse(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let pages: Vec<Page> = serde_json::from_slice(bytes)?;
        let mut index = Self::default();
        for page in pages {
            index.add(page);
        }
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

#[derive(Debug)]
pub struct Fetched {
    pub entries: usize,
    pub torrents: usize,
    pub bytes: Vec<u8>,
}

async fn page<H: Http>(http: &H, number: usize) -> Result<(Page, Vec<u8>), Error> {
    let call = Call::get(
        Route::Public,
        format!("{API_URL}{RECORDS_PATH}"),
        MAX_PAGE_BYTES,
    )
    .query("page", number.to_string())
    .query("perPage", PAGE_ENTRIES.to_string())
    .query("skipTotal", "true")
    .query("expand", "trs")
    .query("fields", FIELDS);
    let reply = http.send(call).await?;
    match reply.status {
        HTTP_OK => {}
        TOO_MANY_REQUESTS => return Err(Error::RateLimited),
        status => return Err(Error::Status(status)),
    }
    let page = serde_json::from_slice(&reply.body)
        .map_err(|_| Error::Malformed("the SeaDex page is not valid JSON"))?;
    Ok((page, reply.body.to_vec()))
}

pub async fn fetch<H: Http>(http: &H) -> Result<(Index, Fetched), Error> {
    let mut index = Index::default();
    let mut bytes = vec![LIST_START];
    for number in 1..=MAX_PAGES {
        let (page, body) = page(http, number).await?;
        let count = page.items.len();
        if number > 1 {
            bytes.push(LIST_SEPARATOR);
        }
        bytes.extend_from_slice(&body);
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
