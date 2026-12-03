use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use crabby_sources::{Found, Identity, Wanted};

const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;
const SIZE_FILE: &str = "size";
const PARTIAL_EXTENSION: &str = "partial";
const PART_SEPARATOR: char = '-';
const HEX: u32 = 16;
const FORMAT: u32 = 1;
const READ_BYTES: u64 = 1024 * 1024;

#[derive(Default)]
struct Folder {
    size: u64,
    parts: BTreeMap<u64, u64>,
    bytes: u64,
    used: u64,
}

impl Folder {
    fn covering(&self, at: u64) -> Option<(u64, u64)> {
        self.parts
            .range(..=at)
            .rev()
            .find(|(start, length)| **start + **length > at)
            .map(|(start, length)| (*start, *length))
    }

    fn covered(&self, start: u64, end: u64) -> bool {
        let mut at = start;
        while at < end {
            let Some((part, length)) = self.covering(at) else {
                return false;
            };
            at = part + length;
        }
        true
    }
}

#[derive(Default)]
struct Index {
    folders: HashMap<String, Folder>,
    total: u64,
    clock: u64,
    writing: HashSet<String>,
}

impl Index {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn evict(&mut self, root: &Path, budget: u64, keep: &str) -> Vec<PathBuf> {
        let mut victims = Vec::new();
        while self.total > budget {
            let Some(oldest) = self
                .folders
                .iter()
                .filter(|(name, _)| name.as_str() != keep)
                .min_by_key(|(_, folder)| folder.used)
                .map(|(name, _)| name.clone())
            else {
                break;
            };
            if let Some(folder) = self.folders.remove(&oldest) {
                self.total -= folder.bytes;
                victims.push(root.join(&oldest));
            }
        }
        victims
    }
}

fn removed(victims: Vec<PathBuf>) {
    for victim in victims {
        let _ = fs::remove_dir_all(victim);
    }
}

pub struct Claim {
    cache: Arc<MediaCache>,
    name: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.cache.index().writing.remove(&self.name);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub folders: usize,
    pub bytes: u64,
}

pub struct MediaCache {
    root: PathBuf,
    budget: u64,
    index: Mutex<Index>,
    partials: AtomicU64,
    held: Mutex<HashMap<String, VecDeque<(u64, Bytes)>>>,
}

fn private_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_DIRECTORY_MODE)
        .create(path)
}

fn part_name(start: u64, length: u64) -> String {
    format!("{start:016x}{PART_SEPARATOR}{length:x}")
}

fn parse_part(name: &str) -> Option<(u64, u64)> {
    let (start, length) = name.split_once(PART_SEPARATOR)?;
    let start = u64::from_str_radix(start, HEX).ok()?;
    let length = u64::from_str_radix(length, HEX).ok()?;
    (length > 0).then_some((start, length))
}

fn written(path: &Path, partial: u64, chunks: &[Bytes]) -> io::Result<()> {
    let partial = path.with_extension(format!("{partial}.{PARTIAL_EXTENSION}"));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(PRIVATE_FILE_MODE)
        .open(&partial)?;
    for chunk in chunks {
        file.write_all(chunk)?;
    }
    file.sync_data()?;
    fs::rename(&partial, path)
}

fn read_range(path: &Path, skip: u64, length: u64) -> io::Result<Bytes> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(skip))?;
    let mut data = vec![0; usize::try_from(length).map_err(io::Error::other)?];
    file.read_exact(&mut data)?;
    Ok(Bytes::from(data))
}

fn scanned(path: &Path) -> Option<Folder> {
    let size = fs::read_to_string(path.join(SIZE_FILE))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let mut folder = Folder {
        size,
        ..Folder::default()
    };
    for entry in fs::read_dir(path).ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == SIZE_FILE {
            continue;
        }
        let actual = entry.metadata().ok().map(|metadata| metadata.len());
        match parse_part(&name) {
            Some((start, length))
                if actual == Some(length)
                    && start.checked_add(length).is_some_and(|end| end <= size) =>
            {
                match folder.parts.get(&start).copied() {
                    Some(kept) if kept >= length => {
                        let _ = fs::remove_file(entry.path());
                    }
                    Some(kept) => {
                        let _ = fs::remove_file(path.join(part_name(start, kept)));
                        folder.parts.insert(start, length);
                        folder.bytes = folder.bytes - kept + length;
                    }
                    None => {
                        folder.parts.insert(start, length);
                        folder.bytes += length;
                    }
                }
            }
            _ => {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Some(folder)
}

impl MediaCache {
    pub fn open(root: PathBuf, budget: u64) -> io::Result<Self> {
        private_directory(&root)?;
        let mut index = Index::default();
        for entry in fs::read_dir(&root)?.flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            match scanned(&path) {
                Some(folder) => {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    index.total += folder.bytes;
                    index.folders.insert(name, folder);
                }
                None => {
                    let _ = fs::remove_dir_all(&path);
                }
            }
        }
        removed(index.evict(&root, budget, ""));
        Ok(Self {
            root,
            budget,
            index: Mutex::new(index),
            partials: AtomicU64::new(0),
            held: Mutex::new(HashMap::new()),
        })
    }

    fn held(&self) -> MutexGuard<'_, HashMap<String, VecDeque<(u64, Bytes)>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn start_holding(&self, name: &str) {
        self.held().insert(name.to_owned(), VecDeque::new());
    }

    pub fn hold(&self, name: &str, offset: u64, data: Bytes) {
        if data.is_empty() {
            return;
        }
        if let Some(chunks) = self.held().get_mut(name) {
            chunks.push_back((offset, data));
        }
    }

    pub fn release(&self, name: &str, written_until: u64) {
        let mut held = self.held();
        let Some(chunks) = held.get_mut(name) else {
            return;
        };
        while chunks
            .front()
            .is_some_and(|(offset, data)| offset + data.len() as u64 <= written_until)
        {
            chunks.pop_front();
        }
    }

    pub fn forget_held(&self, name: &str) {
        self.held().remove(name);
    }

    fn held_read(&self, name: &str, at: u64, end: u64) -> Option<Bytes> {
        let held = self.held();
        let chunks = held.get(name)?;
        let position = chunks.partition_point(|(offset, _)| *offset <= at);
        let (offset, data) = chunks.get(position.checked_sub(1)?)?;
        let skip = usize::try_from(at - offset).ok()?;
        let take = usize::try_from(end.saturating_sub(at)).unwrap_or(usize::MAX);
        (skip < data.len() && take > 0)
            .then(|| data.slice(skip..data.len().min(skip.saturating_add(take))))
    }

    fn held_next_start(&self, name: &str, at: u64) -> Option<u64> {
        let held = self.held();
        let chunks = held.get(name)?;
        let position = chunks.partition_point(|(offset, _)| *offset <= at);
        chunks.get(position).map(|(offset, _)| *offset)
    }

    pub fn name(found: &Found, wanted: Wanted) -> String {
        let identity = match &found.identity {
            Identity::Torrent(hash) => hash.hex(),
            Identity::Nzb(identity) => identity.clone(),
        };
        let wanted = match wanted {
            Wanted::Movie => "movie".to_owned(),
            Wanted::Episode {
                season,
                episode,
                absolute,
            } => format!("{season}x{episode}a{}", absolute.unwrap_or_default()),
        };
        crate::ids::media(&[
            &FORMAT.to_string(),
            &identity,
            &wanted,
            found.filename.as_deref().unwrap_or_default(),
        ])
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn usage(&self) -> Usage {
        let index = self.index();
        Usage {
            folders: index.folders.len(),
            bytes: index.total,
        }
    }

    pub fn size(&self, name: &str) -> Option<u64> {
        self.index().folders.get(name).map(|folder| folder.size)
    }

    pub fn covering(&self, name: &str, at: u64) -> Option<(u64, u64)> {
        self.index().folders.get(name)?.covering(at)
    }

    pub fn covered(&self, name: &str, start: u64, end: u64) -> bool {
        self.index()
            .folders
            .get(name)
            .is_some_and(|folder| folder.covered(start, end))
    }

    pub fn next_start(&self, name: &str, at: u64) -> Option<u64> {
        self.index()
            .folders
            .get(name)?
            .parts
            .range(at.saturating_add(1)..)
            .next()
            .map(|(start, _)| *start)
    }

    pub fn next_readable(&self, name: &str, at: u64) -> Option<u64> {
        let stored = self.next_start(name, at);
        let held = self.held_next_start(name, at);
        stored.into_iter().chain(held).min()
    }

    pub fn read(&self, name: &str, at: u64, end: u64) -> Option<Bytes> {
        let covering = {
            let mut index = self.index();
            let tick = index.tick();
            index.folders.get_mut(name).and_then(|folder| {
                folder.used = tick;
                folder.covering(at)
            })
        };
        let Some((start, length)) = covering else {
            return self.held_read(name, at, end);
        };
        let stop = (start + length).min(end).min(at.saturating_add(READ_BYTES));
        if stop <= at {
            return None;
        }
        let path = self.root.join(name).join(part_name(start, length));
        match read_range(&path, at - start, stop - at) {
            Ok(data) => Some(data),
            Err(_) => {
                self.forget_part(name, start, length);
                None
            }
        }
    }

    pub fn claim(self: &Arc<Self>, name: &str) -> Option<Claim> {
        self.index().writing.insert(name.to_owned()).then(|| Claim {
            cache: Arc::clone(self),
            name: name.to_owned(),
        })
    }

    pub fn remove(&self, name: &str) {
        let removed = {
            let mut index = self.index();
            let folder = index.folders.remove(name);
            if let Some(folder) = &folder {
                index.total -= folder.bytes;
            }
            folder
        };
        if removed.is_some() {
            let _ = fs::remove_dir_all(self.root.join(name));
        }
    }

    fn forget_part(&self, name: &str, start: u64, length: u64) {
        let mut index = self.index();
        let Some(folder) = index.folders.get_mut(name) else {
            return;
        };
        if folder.parts.get(&start) == Some(&length) {
            folder.parts.remove(&start);
            folder.bytes -= length;
            index.total -= length;
        }
    }

    fn forget_empty(&self, name: &str) {
        let mut index = self.index();
        if index
            .folders
            .get(name)
            .is_some_and(|folder| folder.parts.is_empty())
        {
            index.folders.remove(name);
        }
    }

    fn stored(
        &self,
        folder_path: &Path,
        size: u64,
        part_path: &Path,
        chunks: &[Bytes],
    ) -> io::Result<()> {
        private_directory(folder_path)?;
        let size_path = folder_path.join(SIZE_FILE);
        let partial = self.partials.fetch_add(1, Ordering::Relaxed);
        if !size_path.exists() {
            written(&size_path, partial, &[Bytes::from(size.to_string())])?;
        }
        written(part_path, partial, chunks)
    }

    pub fn write(&self, name: &str, size: u64, start: u64, chunks: &[Bytes]) -> io::Result<bool> {
        let length = chunks.iter().map(|chunk| chunk.len() as u64).sum::<u64>();
        let Some(end) = start.checked_add(length) else {
            return Ok(false);
        };
        if length == 0 || length > self.budget || end > size {
            return Ok(false);
        }
        let folder_path = self.root.join(name);
        let (reset, victims) = {
            let mut index = self.index();
            let tick = index.tick();
            let reset = match index.folders.get_mut(name) {
                Some(folder) if folder.size != size => {
                    let dropped = folder.bytes;
                    *folder = Folder {
                        size,
                        used: tick,
                        ..Folder::default()
                    };
                    index.total -= dropped;
                    true
                }
                Some(folder) => {
                    folder.used = tick;
                    if folder.covered(start, end) {
                        return Ok(false);
                    }
                    false
                }
                None => {
                    index.folders.insert(
                        name.to_owned(),
                        Folder {
                            size,
                            used: tick,
                            ..Folder::default()
                        },
                    );
                    false
                }
            };
            index.total += length;
            let victims = index.evict(&self.root, self.budget, name);
            index.total -= length;
            if index.total.saturating_add(length) > self.budget {
                drop(index);
                removed(victims);
                return Ok(false);
            }
            (reset, victims)
        };
        removed(victims);
        if reset {
            let _ = fs::remove_dir_all(&folder_path);
        }
        let part_path = folder_path.join(part_name(start, length));
        if let Err(error) = self.stored(&folder_path, size, &part_path, chunks) {
            self.forget_empty(name);
            return Err(error);
        }
        let mut index = self.index();
        let Some(folder) = index
            .folders
            .get_mut(name)
            .filter(|folder| folder.size == size)
        else {
            let gone = !index.folders.contains_key(name);
            drop(index);
            if gone {
                let _ = fs::remove_dir_all(&folder_path);
            } else {
                let _ = fs::remove_file(part_path);
            }
            return Ok(false);
        };
        let previous = folder.parts.insert(start, length).unwrap_or_default();
        folder.bytes = folder.bytes + length - previous;
        index.total = index.total + length - previous;
        drop(index);
        if previous != 0 && previous != length {
            let _ = fs::remove_file(folder_path.join(part_name(start, previous)));
        }
        Ok(true)
    }
}
