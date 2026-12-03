use std::collections::{BTreeMap, HashMap};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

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
}

impl Index {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn evict(&mut self, root: &Path, budget: u64, keep: &str) {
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
                let _ = fs::remove_dir_all(root.join(&oldest));
            }
        }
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

fn written(path: &Path, chunks: &[Bytes]) -> io::Result<()> {
    let partial = path.with_extension(PARTIAL_EXTENSION);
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
            Some((start, length)) if actual == Some(length) && start + length <= size => {
                folder.parts.insert(start, length);
                folder.bytes += length;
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
        index.evict(&root, budget, "");
        Ok(Self {
            root,
            budget,
            index: Mutex::new(index),
        })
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

    pub fn read(&self, name: &str, at: u64, end: u64) -> Option<Bytes> {
        let (start, length) = {
            let mut index = self.index();
            let tick = index.tick();
            let folder = index.folders.get_mut(name)?;
            folder.used = tick;
            folder.covering(at)?
        };
        let stop = (start + length).min(end).min(at.saturating_add(READ_BYTES));
        if stop <= at {
            return None;
        }
        let path = self.root.join(name).join(part_name(start, length));
        match read_range(&path, at - start, stop - at) {
            Ok(data) => Some(data),
            Err(_) => {
                self.forget_part(name, start);
                None
            }
        }
    }

    pub fn remove(&self, name: &str) {
        let mut index = self.index();
        if let Some(folder) = index.folders.remove(name) {
            index.total -= folder.bytes;
            let _ = fs::remove_dir_all(self.root.join(name));
        }
    }

    fn forget_part(&self, name: &str, start: u64) {
        let mut index = self.index();
        let Some(folder) = index.folders.get_mut(name) else {
            return;
        };
        if let Some(length) = folder.parts.remove(&start) {
            folder.bytes -= length;
            index.total -= length;
        }
    }

    pub fn write(&self, name: &str, size: u64, start: u64, chunks: &[Bytes]) -> io::Result<bool> {
        let length = chunks.iter().map(|chunk| chunk.len() as u64).sum::<u64>();
        let end = start.saturating_add(length);
        if length == 0 || length > self.budget || end > size {
            return Ok(false);
        }
        let folder_path = self.root.join(name);
        {
            let mut index = self.index();
            let tick = index.tick();
            let fresh = match index.folders.get_mut(name) {
                Some(folder) if folder.size != size => {
                    let removed = folder.bytes;
                    *folder = Folder::default();
                    index.total -= removed;
                    let _ = fs::remove_dir_all(&folder_path);
                    true
                }
                Some(folder) => {
                    folder.used = tick;
                    if folder.covered(start, end) {
                        return Ok(false);
                    }
                    false
                }
                None => true,
            };
            if fresh {
                index.folders.insert(
                    name.to_owned(),
                    Folder {
                        size,
                        used: tick,
                        ..Folder::default()
                    },
                );
            }
            index.total += length;
            index.evict(&self.root, self.budget, name);
            index.total -= length;
            if index.total.saturating_add(length) > self.budget {
                return Ok(false);
            }
        }
        private_directory(&folder_path)?;
        let size_path = folder_path.join(SIZE_FILE);
        if !size_path.exists() {
            written(&size_path, &[Bytes::from(size.to_string())])?;
        }
        written(&folder_path.join(part_name(start, length)), chunks)?;
        let mut index = self.index();
        let Some(folder) = index.folders.get_mut(name) else {
            let _ = fs::remove_file(folder_path.join(part_name(start, length)));
            return Ok(false);
        };
        if folder.parts.insert(start, length).is_none() {
            folder.bytes += length;
            index.total += length;
        }
        Ok(true)
    }
}
