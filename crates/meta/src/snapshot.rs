use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, PoisonError};
use std::time::UNIX_EPOCH;

use crabby_config::Language;
use serde::{Deserialize, Serialize};

use crate::anime::Mapping;
use crate::key::{ItemKey, Kind, LibraryKind};
use crate::library::{Libraries, Library, Localized};
use crate::model::{Details, Genre, Person, Release, Season, Summary};
use crate::{Meta, Source, write};

const SNAPSHOT_FORMAT: u32 = 2;
const FORMAT_WITHOUT_LIBRARIES: u32 = 1;
const PRIVATE_FILE_MODE: u32 = 0o600;
const PARTIAL_EXTENSION: &str = "partial";

#[derive(Serialize, Deserialize)]
struct Stored<K, V> {
    key: K,
    stored: i64,
    value: V,
}

type Entries<K, V> = Vec<Stored<K, V>>;

#[derive(Deserialize)]
struct StoredLibrary {
    kind: LibraryKind,
    refreshed: i64,
    #[serde(default)]
    complete: bool,
    items: Vec<Vec<(String, Summary)>>,
}

#[derive(Serialize)]
struct LibraryView<'a> {
    kind: LibraryKind,
    refreshed: i64,
    complete: bool,
    items: Vec<Vec<(&'static str, &'a Summary)>>,
}

#[derive(Serialize, Deserialize)]
struct Snapshot<L> {
    format: u32,
    details: Entries<(ItemKey, String), Arc<Details>>,
    seasons: Entries<(u32, u16, String), Arc<Season>>,
    people: Entries<(u32, String), Arc<Person>>,
    genres: Entries<(Kind, String), Arc<[Genre]>>,
    anime_flags: Entries<ItemKey, bool>,
    releases: Entries<ItemKey, Release>,
    #[serde(default = "Vec::new")]
    libraries: Vec<L>,
}

impl<L> Snapshot<L> {
    fn len(&self) -> usize {
        self.details.len()
            + self.seasons.len()
            + self.people.len()
            + self.genres.len()
            + self.anime_flags.len()
            + self.releases.len()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SavedMapping {
    pub entries: usize,
    pub modified: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Restored {
    pub entries: usize,
    pub titles: usize,
}

#[derive(Debug)]
pub enum SnapshotError {
    Io(io::Error),
    Format(serde_json::Error),
    Version(u32),
    TooLarge(u64),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "the file cannot be used: {error}"),
            Self::Format(error) => write!(formatter, "the file is not valid: {error}"),
            Self::Version(format) => {
                write!(formatter, "the file has the unknown format {format}")
            }
            Self::TooLarge(size) => write!(formatter, "the file is too large: {size} bytes"),
        }
    }
}

impl std::error::Error for SnapshotError {}

impl From<io::Error> for SnapshotError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for SnapshotError {
    fn from(error: serde_json::Error) -> Self {
        Self::Format(error)
    }
}

impl SnapshotError {
    pub fn missing(&self) -> bool {
        matches!(self, Self::Io(error) if error.kind() == io::ErrorKind::NotFound)
    }
}

fn stored<K, L, V>(entries: Vec<(K, V, i64)>, key: impl Fn(K) -> L) -> Vec<Stored<L, V>> {
    entries
        .into_iter()
        .map(|(cache_key, value, stored)| Stored {
            key: key(cache_key),
            stored,
            value,
        })
        .collect()
}

fn restored<K, L, V>(
    entries: Vec<Stored<L, V>>,
    key: impl Fn(L) -> Option<K>,
) -> impl Iterator<Item = (K, V, i64)> {
    entries
        .into_iter()
        .filter_map(move |entry| Some((key(entry.key)?, entry.value, entry.stored)))
}

fn code(language: Language) -> String {
    language.code().to_owned()
}

fn language(code: &str) -> Option<Language> {
    Language::from_code(code)
}

fn write_private(
    path: &Path,
    fill: impl FnOnce(&mut BufWriter<File>) -> Result<(), SnapshotError>,
) -> Result<(), SnapshotError> {
    let partial = path.with_extension(PARTIAL_EXTENSION);
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(PRIVATE_FILE_MODE)
        .open(&partial)?;
    let mut writer = BufWriter::new(file);
    fill(&mut writer)?;
    let file = writer
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    file.sync_all()?;
    fs::rename(&partial, path)?;
    Ok(())
}

pub fn save_mapping(path: &Path, bytes: &[u8]) -> Result<(), SnapshotError> {
    write_private(path, |writer| Ok(writer.write_all(bytes)?))
}

fn library_views(libraries: &Libraries) -> Vec<LibraryView<'_>> {
    LibraryKind::ALL
        .into_iter()
        .filter_map(|kind| {
            let library = libraries.get(kind);
            Some(LibraryView {
                kind,
                refreshed: library.refreshed?,
                complete: library.complete,
                items: library
                    .items
                    .iter()
                    .map(|item| {
                        item.entries()
                            .iter()
                            .map(|(language, summary)| (language.code(), summary))
                            .collect()
                    })
                    .collect(),
            })
        })
        .collect()
}

pub(crate) fn titles(libraries: &Libraries) -> usize {
    LibraryKind::ALL
        .into_iter()
        .map(|kind| libraries.get(kind).items.len())
        .sum()
}

fn named(mut summary: Summary) -> Summary {
    summary.sort_name = crate::library::sort_name(&summary.title);
    summary
}

fn localized(entries: Vec<(String, Summary)>) -> Option<Localized> {
    let mut entries = entries
        .into_iter()
        .filter_map(|(code, summary)| Some((language(&code)?, named(summary))));
    let (first, english) = entries.next()?;
    (first == Language::En).then(|| Localized::new(english, entries.collect()))
}

fn restored_libraries(stored: Vec<StoredLibrary>) -> Libraries {
    let mut libraries = Libraries::default();
    for library in stored {
        *libraries.get_mut(library.kind) = Library {
            items: library
                .items
                .into_iter()
                .filter_map(localized)
                .map(Arc::new)
                .collect(),
            refreshed: Some(library.refreshed),
            complete: library.complete,
        };
    }
    libraries
}

impl<S: Source> Meta<S> {
    pub fn save(&self, path: &Path, now: i64) -> Result<Restored, SnapshotError> {
        let _saving = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let libraries = self.libraries();
        let snapshot = Snapshot {
            format: SNAPSHOT_FORMAT,
            details: stored(self.details.entries(now), |(key, language)| {
                (key, code(language))
            }),
            seasons: stored(self.seasons.entries(now), |(show, season, language)| {
                (show, season, code(language))
            }),
            people: stored(self.people.entries(now), |(id, language)| {
                (id, code(language))
            }),
            genres: stored(self.genres.entries(now), |(kind, language)| {
                (kind, code(language))
            }),
            anime_flags: stored(self.anime_flags.entries(now), |key| key),
            releases: stored(self.releases.entries(now), |key| key),
            libraries: library_views(&libraries),
        };
        write_private(path, |writer| Ok(serde_json::to_writer(writer, &snapshot)?))?;
        Ok(Restored {
            entries: snapshot.len(),
            titles: snapshot
                .libraries
                .iter()
                .map(|library| library.items.len())
                .sum(),
        })
    }

    pub fn load_mapping(&self, path: &Path) -> Result<SavedMapping, SnapshotError> {
        let file = fs::metadata(path)?;
        if file.len() > crate::tmdb::MAX_MAPPING_BYTES {
            return Err(SnapshotError::TooLarge(file.len()));
        }
        let modified = file
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_or(0, |age| i64::try_from(age.as_secs()).unwrap_or(i64::MAX));
        let mapping = Mapping::parse(&fs::read(path)?)?;
        let entries = mapping.len();
        if entries > 0 {
            write(&self.mapping, mapping);
        }
        Ok(SavedMapping { entries, modified })
    }

    pub fn load(&self, path: &Path, now: i64) -> Result<Restored, SnapshotError> {
        let snapshot: Snapshot<StoredLibrary> = serde_json::from_slice(&fs::read(path)?)?;
        if ![SNAPSHOT_FORMAT, FORMAT_WITHOUT_LIBRARIES].contains(&snapshot.format) {
            return Err(SnapshotError::Version(snapshot.format));
        }
        let mut restored_entries = 0;
        restored_entries += self.details.restore(
            restored(snapshot.details, |(key, code)| {
                Some((key, language(&code)?))
            })
            .map(|(key, mut details, stored)| {
                let named = Arc::make_mut(&mut details);
                named.summary.sort_name = crate::library::sort_name(&named.summary.title);
                (key, details, stored)
            }),
            now,
        );
        restored_entries += self.seasons.restore(
            restored(snapshot.seasons, |(show, season, code)| {
                Some((show, season, language(&code)?))
            }),
            now,
        );
        restored_entries += self.people.restore(
            restored(snapshot.people, |(id, code)| Some((id, language(&code)?))),
            now,
        );
        restored_entries += self.genres.restore(
            restored(snapshot.genres, |(kind, code)| {
                Some((kind, language(&code)?))
            }),
            now,
        );
        restored_entries += self
            .anime_flags
            .restore(restored(snapshot.anime_flags, Some), now);
        restored_entries += self
            .releases
            .restore(restored(snapshot.releases, Some), now);
        let titles = self.restore_libraries(restored_libraries(snapshot.libraries));
        Ok(Restored {
            entries: restored_entries,
            titles,
        })
    }
}
