use std::collections::{HashMap, VecDeque};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use crabby_egress::Bytes;

const PARTIAL_EXTENSION: &str = "partial";
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;

#[derive(Default)]
struct Index {
    sizes: HashMap<PathBuf, u64>,
    order: VecDeque<PathBuf>,
    total: u64,
}

impl Index {
    fn add(&mut self, path: PathBuf, size: u64) {
        self.sizes.insert(path.clone(), size);
        self.order.push_back(path);
        self.total += size;
    }

    fn remove(&mut self, path: &Path) {
        if let Some(size) = self.sizes.remove(path) {
            self.total -= size;
            self.order.retain(|stored| stored != path);
        }
    }

    fn evict(&mut self, budget: u64) -> Vec<PathBuf> {
        let mut evicted = Vec::new();
        while self.total > budget {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(size) = self.sizes.remove(&oldest) {
                self.total -= size;
                evicted.push(oldest);
            }
        }
        evicted
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoredUsage {
    pub files: usize,
    pub bytes: u64,
}

pub struct ImageStore {
    root: PathBuf,
    budget: u64,
    index: Mutex<Index>,
    partials: AtomicU64,
}

fn private_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_DIRECTORY_MODE)
        .create(path)
}

fn found_files(root: &Path) -> io::Result<Vec<(SystemTime, u64, PathBuf)>> {
    let mut found = Vec::new();
    for folder in fs::read_dir(root)? {
        let folder = folder?;
        if !folder.file_type()?.is_dir() {
            continue;
        }
        for file in fs::read_dir(folder.path())? {
            let file = file?;
            let path = file.path();
            let metadata = file.metadata()?;
            if !metadata.is_file() {
                continue;
            }
            if path
                .extension()
                .is_some_and(|extension| extension == PARTIAL_EXTENSION)
            {
                fs::remove_file(&path)?;
                continue;
            }
            found.push((metadata.modified()?, metadata.len(), path));
        }
    }
    found.sort();
    Ok(found)
}

fn remove_all(paths: Vec<PathBuf>) {
    for path in paths {
        let _ = fs::remove_file(path);
    }
}

impl ImageStore {
    pub fn open(root: PathBuf, budget: u64) -> io::Result<Self> {
        private_directory(&root)?;
        let mut index = Index::default();
        for (_, size, path) in found_files(&root)? {
            index.add(path, size);
        }
        let evicted = index.evict(budget);
        remove_all(evicted);
        Ok(Self {
            root,
            budget,
            index: Mutex::new(index),
            partials: AtomicU64::new(0),
        })
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn path(&self, size: &str, file: &str) -> PathBuf {
        self.root.join(size).join(file)
    }

    pub fn usage(&self) -> StoredUsage {
        let index = self.index();
        StoredUsage {
            files: index.sizes.len(),
            bytes: index.total,
        }
    }

    pub fn read(&self, size: &str, file: &str) -> Option<Bytes> {
        let path = self.path(size, file);
        if !self.index().sizes.contains_key(&path) {
            return None;
        }
        fs::read(&path).ok().map(Bytes::from)
    }

    pub fn write(&self, size: &str, file: &str, bytes: &[u8]) -> io::Result<()> {
        let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if length > self.budget {
            return Ok(());
        }
        let path = self.path(size, file);
        let evicted = {
            let mut index = self.index();
            if index.sizes.contains_key(&path) {
                return Ok(());
            }
            index.add(path.clone(), length);
            index.evict(self.budget)
        };
        remove_all(evicted);
        let written = self.write_file(&path, bytes);
        if written.is_err() {
            self.index().remove(&path);
        }
        written
    }

    fn write_file(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        if let Some(folder) = path.parent() {
            private_directory(folder)?;
        }
        let number = self.partials.fetch_add(1, Ordering::Relaxed);
        let partial = path.with_extension(format!("{number}.{PARTIAL_EXTENSION}"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(PRIVATE_FILE_MODE)
            .open(&partial)?;
        let written = file
            .write_all(bytes)
            .and_then(|()| fs::rename(&partial, path));
        if written.is_err() {
            let _ = fs::remove_file(&partial);
        }
        written
    }
}
