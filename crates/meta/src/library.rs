use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;

use crabby_config::Language;

use crate::key::{ItemKey, Kind, LibraryKind};
use crate::model::Summary;

const ARTICLES: [&str; 6] = ["the ", "a ", "an ", "der ", "die ", "das "];
const LATIN_1_START: u32 = 0xC0;
const LATIN_1_LETTERS: &[u8; 64] =
    b"aaaaaaaceeeeiiiidnooooo*ouuuuytsaaaaaaaceeeeiiiidnooooo*ouuuuyty";
const LATIN_EXTENDED_START: u32 = 0x100;
const LATIN_EXTENDED_LETTERS: &[u8; 128] = b"aaaaaaccccccccddddeeeeeeeeeegggggggghhhhiiiiiiiiiiiijjkkkllllllllllnnnnnnnnnoooooooorrrrrrssssssssttttttuuuuuuuuuuuuwwyyyzzzzzzs";
const NOT_A_LETTER: u8 = b'*';
const SHUFFLE_MULTIPLIER: u64 = 6_364_136_223_846_793_005;
const SHUFFLE_INCREMENT: u64 = 1_442_695_040_888_963_407;
const SHUFFLE_SHIFT: u32 = 33;

#[derive(Debug, PartialEq)]
pub struct Localized {
    entries: Vec<(Language, Summary)>,
}

impl Localized {
    pub fn new(english: Summary, others: Vec<(Language, Summary)>) -> Self {
        let mut entries = vec![(Language::En, english)];
        entries.extend(
            others
                .into_iter()
                .filter(|(language, _)| *language != Language::En),
        );
        Self { entries }
    }

    pub fn get(&self, language: Language) -> &Summary {
        &self
            .entries
            .iter()
            .find(|(candidate, _)| *candidate == language)
            .unwrap_or(&self.entries[0])
            .1
    }

    pub fn english(&self) -> &Summary {
        &self.entries[0].1
    }

    pub(crate) fn entries(&self) -> &[(Language, Summary)] {
        &self.entries
    }
}

#[derive(Debug, Default)]
pub struct Library {
    pub items: Vec<Arc<Localized>>,
    pub refreshed: Option<i64>,
    pub complete: bool,
}

#[derive(Debug, Default)]
pub struct Libraries {
    pub movies: Library,
    pub shows: Library,
    pub anime: Library,
}

impl Libraries {
    pub fn get(&self, kind: LibraryKind) -> &Library {
        match kind {
            LibraryKind::Movies => &self.movies,
            LibraryKind::Shows => &self.shows,
            LibraryKind::Anime => &self.anime,
        }
    }

    pub fn get_mut(&mut self, kind: LibraryKind) -> &mut Library {
        match kind {
            LibraryKind::Movies => &mut self.movies,
            LibraryKind::Shows => &mut self.shows,
            LibraryKind::Anime => &mut self.anime,
        }
    }
}

pub fn library_for(summary: &Summary) -> LibraryKind {
    match (summary.anime, summary.kind()) {
        (true, _) => LibraryKind::Anime,
        (false, Kind::Movie) => LibraryKind::Movies,
        (false, Kind::Show) => LibraryKind::Shows,
    }
}

pub fn list_kind(path: &str) -> Kind {
    path.split(['/', '?'])
        .find_map(|segment| match segment {
            "movie" => Some(Kind::Movie),
            "tv" => Some(Kind::Show),
            _ => None,
        })
        .unwrap_or(Kind::Movie)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Listed,
    Name,
    Date,
    Rating,
    Popularity,
    Random(u64),
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub search: Option<String>,
    pub genres: Vec<u32>,
    pub years: Vec<u16>,
    pub sort: Sort,
    pub descending: bool,
    pub start: usize,
    pub limit: Option<usize>,
    pub only: Option<HashSet<ItemKey>>,
    pub except: HashSet<ItemKey>,
    pub kind: Option<Kind>,
    pub dated_until: Option<String>,
    pub name_prefix: Option<String>,
    pub name_from: Option<String>,
    pub name_before: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Page {
    pub items: Vec<Summary>,
    pub total: usize,
}

fn fold_letter(letter: char) -> char {
    let point = u32::from(letter);
    let folded = [
        (LATIN_1_START, LATIN_1_LETTERS.as_slice()),
        (LATIN_EXTENDED_START, LATIN_EXTENDED_LETTERS.as_slice()),
    ]
    .iter()
    .find_map(|(start, letters)| {
        let offset = usize::try_from(point.checked_sub(*start)?).ok()?;
        letters.get(offset).copied()
    })
    .filter(|folded| *folded != NOT_A_LETTER);
    folded.map_or(letter, char::from)
}

pub fn name_key(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .map(fold_letter)
        .collect()
}

fn name_rank(name: &str) -> (bool, &str) {
    (name.starts_with(|first: char| first.is_ascii()), name)
}

pub fn sort_name(title: &str) -> String {
    let lower = name_key(title);
    ARTICLES
        .iter()
        .find_map(|article| lower.strip_prefix(article))
        .map_or_else(|| lower.clone(), str::to_owned)
}

fn shuffle_key(seed: u64, position: usize) -> u64 {
    let state = (seed ^ position as u64)
        .wrapping_mul(SHUFFLE_MULTIPLIER)
        .wrapping_add(SHUFFLE_INCREMENT);
    state ^ state >> SHUFFLE_SHIFT
}

fn matches(summary: &Summary, query: &Query, search: Option<&str>) -> bool {
    if query.except.contains(&summary.key)
        || query.kind.is_some_and(|kind| summary.kind() != kind)
        || query
            .only
            .as_ref()
            .is_some_and(|only| !only.contains(&summary.key))
        || query.dated_until.as_ref().is_some_and(|until| {
            summary
                .date
                .as_ref()
                .is_none_or(|date| date.as_str() > until.as_str())
        })
        || query
            .name_prefix
            .as_ref()
            .is_some_and(|prefix| !summary.sort_name.starts_with(prefix.as_str()))
        || query
            .name_from
            .as_ref()
            .is_some_and(|from| name_rank(&summary.sort_name) < name_rank(from))
        || query
            .name_before
            .as_ref()
            .is_some_and(|before| name_rank(&summary.sort_name) >= name_rank(before))
    {
        return false;
    }
    if let Some(search) = search
        && !summary.title.to_lowercase().contains(search)
        && !summary.original_title.to_lowercase().contains(search)
    {
        return false;
    }
    if !query.genres.is_empty()
        && !query
            .genres
            .iter()
            .any(|genre| summary.genres.contains(genre))
    {
        return false;
    }
    query.years.is_empty()
        || summary
            .year()
            .is_some_and(|year| query.years.contains(&year))
}

pub fn run(items: Vec<&Summary>, query: &Query) -> Page {
    let search = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|search| !search.is_empty())
        .map(str::to_lowercase);
    let mut found: Vec<(usize, &Summary)> = items
        .into_iter()
        .filter(|summary| matches(summary, query, search.as_deref()))
        .enumerate()
        .collect();
    let compare = |left: &(usize, &Summary), right: &(usize, &Summary)| -> Ordering {
        let ordering = match query.sort {
            Sort::Listed => left.0.cmp(&right.0),
            Sort::Name => name_rank(&left.1.sort_name).cmp(&name_rank(&right.1.sort_name)),
            Sort::Date => left.1.date.cmp(&right.1.date),
            Sort::Rating => left
                .1
                .rating
                .unwrap_or(0.0)
                .total_cmp(&right.1.rating.unwrap_or(0.0)),
            Sort::Popularity => left.1.popularity.total_cmp(&right.1.popularity),
            Sort::Random(seed) => shuffle_key(seed, left.0).cmp(&shuffle_key(seed, right.0)),
        };
        let ordering = if query.descending {
            ordering.reverse()
        } else {
            ordering
        };
        ordering.then(left.0.cmp(&right.0))
    };
    found.sort_unstable_by(compare);
    let total = found.len();
    let items = found
        .into_iter()
        .skip(query.start)
        .take(query.limit.unwrap_or(usize::MAX))
        .map(|(_, summary)| summary.clone())
        .collect();
    Page { items, total }
}
