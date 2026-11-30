use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, DirBuilder, DirEntry, OpenOptions};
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
    pending: HashSet<PathBuf>,
    total: u64,
}

impl Index {
    fn add(&mut self, path: PathBuf, size: u64) {
        self.sizes.insert(path.clone(), size);
        self.order.push_back(path);
        self.total += size;
    }

    fn forget(&mut self, path: &Path) {
        if let Some(size) = self.sizes.remove(path) {
            self.total -= size;
            self.order.retain(|stored| stored != path);
        }
    }

    fn evict(&mut self, budget: u64) {
        while self.total > budget {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(size) = self.sizes.remove(&oldest) {
                self.total -= size;
                let _ = fs::remove_file(oldest);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoredUsage {
    pub files: usize,
    pub bytes: u64,
    pub skipped: usize,
}

pub struct ImageStore {
    root: PathBuf,
    budget: u64,
    skipped: usize,
    index: Mutex<Index>,
    partials: AtomicU64,
}

struct Found {
    files: Vec<(SystemTime, u64, PathBuf)>,
    skipped: usize,
}

fn private_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_DIRECTORY_MODE)
        .create(path)
}

fn partial(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == PARTIAL_EXTENSION)
}

fn usable(entry: &DirEntry) -> io::Result<Option<(SystemTime, u64, PathBuf)>> {
    let metadata = entry.metadata()?;
    if !metadata.is_file() {
        return Ok(None);
    }
    let path = entry.path();
    if partial(&path) || metadata.len() == 0 {
        fs::remove_file(&path)?;
        return Ok(None);
    }
    Ok(Some((metadata.modified()?, metadata.len(), path)))
}

fn scan_folder(folder: &Path, found: &mut Found) {
    let Ok(entries) = fs::read_dir(folder) else {
        found.skipped += 1;
        return;
    };
    for entry in entries {
        match entry.and_then(|entry| usable(&entry)) {
            Ok(Some(file)) => found.files.push(file),
            Ok(None) => {}
            Err(_) => found.skipped += 1,
        }
    }
}

fn found_files(root: &Path) -> io::Result<Found> {
    let mut found = Found {
        files: Vec::new(),
        skipped: 0,
    };
    for folder in fs::read_dir(root)? {
        match folder.and_then(|folder| Ok((folder.file_type()?, folder.path()))) {
            Ok((kind, path)) if kind.is_dir() => scan_folder(&path, &mut found),
            Ok(_) => {}
            Err(_) => found.skipped += 1,
        }
    }
    found.files.sort();
    Ok(found)
}

impl ImageStore {
    pub fn open(root: PathBuf, budget: u64) -> io::Result<Self> {
        private_directory(&root)?;
        let found = found_files(&root)?;
        let mut index = Index::default();
        for (_, size, path) in found.files {
            index.add(path, size);
        }
        index.evict(budget);
        Ok(Self {
            root,
            budget,
            skipped: found.skipped,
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
            skipped: self.skipped,
        }
    }

    pub fn read(&self, size: &str, file: &str) -> Option<Bytes> {
        let path = self.path(size, file);
        if !self.index().sizes.contains_key(&path) {
            return None;
        }
        match fs::read(&path) {
            Ok(bytes) => Some(Bytes::from(bytes)),
            Err(error) => {
                if error.kind() == io::ErrorKind::NotFound {
                    let mut index = self.index();
                    if !path.exists() {
                        index.forget(&path);
                    }
                }
                None
            }
        }
    }

    pub fn remove(&self, size: &str, file: &str) {
        let path = self.path(size, file);
        let mut index = self.index();
        if index.sizes.contains_key(&path) {
            index.forget(&path);
            let _ = fs::remove_file(&path);
        }
    }

    pub fn write(&self, size: &str, file: &str, bytes: &[u8]) -> io::Result<()> {
        let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if length == 0 || length > self.budget {
            return Ok(());
        }
        let path = self.path(size, file);
        {
            let mut index = self.index();
            if index.sizes.contains_key(&path) || !index.pending.insert(path.clone()) {
                return Ok(());
            }
        }
        let written = self.write_file(&path, bytes);
        let mut index = self.index();
        index.pending.remove(&path);
        if written.is_ok() {
            index.add(path, length);
            index.evict(self.budget);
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
            .and_then(|()| file.sync_data())
            .and_then(|()| fs::rename(&partial, path));
        if written.is_err() {
            let _ = fs::remove_file(&partial);
        }
        written
    }
}
