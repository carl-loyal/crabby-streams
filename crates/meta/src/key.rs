use std::fmt;

use serde::{Deserialize, Serialize};

const MAGIC: [u8; 3] = *b"cs1";
const GUID_BYTES: usize = 16;
const KIND_OFFSET: usize = 3;
const ID_OFFSET: usize = 4;
const ID_END: usize = 8;
const SEASON_OFFSET: usize = 8;
const SEASON_END: usize = 10;
const EPISODE_OFFSET: usize = 10;
const EPISODE_END: usize = 12;
const HEX_RADIX: u32 = 16;
const BITS_PER_HEX_DIGIT: u32 = 4;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
const LOW_HEX_DIGIT: u8 = 0x0f;

const MOVIE: u8 = 1;
const SHOW: u8 = 2;
const SEASON: u8 = 3;
const EPISODE: u8 = 4;
const PERSON: u8 = 5;
const MOVIE_GENRE: u8 = 6;
const SHOW_GENRE: u8 = 7;
const LIBRARY: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Kind {
    Movie,
    Show,
}

impl Kind {
    pub const fn path(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Show => "tv",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LibraryKind {
    Movies,
    Shows,
    Anime,
}

impl LibraryKind {
    pub const ALL: [Self; 3] = [Self::Movies, Self::Shows, Self::Anime];

    const fn number(self) -> u32 {
        match self {
            Self::Movies => 1,
            Self::Shows => 2,
            Self::Anime => 3,
        }
    }

    fn from_number(number: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.number() == number)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ItemKey {
    Movie(u32),
    Show(u32),
    Season {
        show: u32,
        season: u16,
    },
    Episode {
        show: u32,
        season: u16,
        episode: u16,
    },
    Person(u32),
    Genre {
        kind: Kind,
        id: u32,
    },
    Library(LibraryKind),
}

impl ItemKey {
    pub const fn title(kind: Kind, id: u32) -> Self {
        match kind {
            Kind::Movie => Self::Movie(id),
            Kind::Show => Self::Show(id),
        }
    }

    pub const fn kind(self) -> Option<Kind> {
        match self {
            Self::Movie(_) => Some(Kind::Movie),
            Self::Show(_) | Self::Season { .. } | Self::Episode { .. } => Some(Kind::Show),
            Self::Person(_) | Self::Genre { .. } | Self::Library(_) => None,
        }
    }

    pub const fn show(self) -> Option<u32> {
        match self {
            Self::Show(show) | Self::Season { show, .. } | Self::Episode { show, .. } => Some(show),
            _ => None,
        }
    }

    pub fn guid(self) -> Guid {
        let (kind, id, season, episode) = match self {
            Self::Movie(id) => (MOVIE, id, 0, 0),
            Self::Show(id) => (SHOW, id, 0, 0),
            Self::Season { show, season } => (SEASON, show, season, 0),
            Self::Episode {
                show,
                season,
                episode,
            } => (EPISODE, show, season, episode),
            Self::Person(id) => (PERSON, id, 0, 0),
            Self::Genre {
                kind: Kind::Movie,
                id,
            } => (MOVIE_GENRE, id, 0, 0),
            Self::Genre {
                kind: Kind::Show,
                id,
            } => (SHOW_GENRE, id, 0, 0),
            Self::Library(library) => (LIBRARY, library.number(), 0, 0),
        };
        let mut bytes = [0u8; GUID_BYTES];
        bytes[..KIND_OFFSET].copy_from_slice(&MAGIC);
        bytes[KIND_OFFSET] = kind;
        bytes[ID_OFFSET..ID_END].copy_from_slice(&id.to_be_bytes());
        bytes[SEASON_OFFSET..SEASON_END].copy_from_slice(&season.to_be_bytes());
        bytes[EPISODE_OFFSET..EPISODE_END].copy_from_slice(&episode.to_be_bytes());
        Guid(bytes)
    }

    pub fn from_guid(guid: Guid) -> Option<Self> {
        let bytes = guid.0;
        if bytes[..KIND_OFFSET] != MAGIC || bytes[EPISODE_END..].iter().any(|byte| *byte != 0) {
            return None;
        }
        let id = u32::from_be_bytes(bytes[ID_OFFSET..ID_END].try_into().ok()?);
        let season = u16::from_be_bytes(bytes[SEASON_OFFSET..SEASON_END].try_into().ok()?);
        let episode = u16::from_be_bytes(bytes[EPISODE_OFFSET..EPISODE_END].try_into().ok()?);
        let plain = season == 0 && episode == 0;
        let key = match bytes[KIND_OFFSET] {
            MOVIE if plain => Self::Movie(id),
            SHOW if plain => Self::Show(id),
            SEASON if episode == 0 => Self::Season { show: id, season },
            EPISODE => Self::Episode {
                show: id,
                season,
                episode,
            },
            PERSON if plain => Self::Person(id),
            MOVIE_GENRE if plain => Self::Genre {
                kind: Kind::Movie,
                id,
            },
            SHOW_GENRE if plain => Self::Genre {
                kind: Kind::Show,
                id,
            },
            LIBRARY if plain => Self::Library(LibraryKind::from_number(id)?),
            _ => return None,
        };
        Some(key)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Guid([u8; GUID_BYTES]);

impl Guid {
    pub fn parse(text: &str) -> Option<Self> {
        let mut bytes = [0u8; GUID_BYTES];
        let mut count = 0;
        for digit in text.bytes().filter(|byte| *byte != b'-') {
            let value = char::from(digit).to_digit(HEX_RADIX)?;
            let byte = bytes.get_mut(count / 2)?;
            *byte = *byte << BITS_PER_HEX_DIGIT | u8::try_from(value).ok()?;
            count += 1;
        }
        (count == GUID_BYTES * 2).then_some(Self(bytes))
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut text = [0u8; GUID_BYTES * 2];
        for (pair, byte) in text.as_chunks_mut::<2>().0.iter_mut().zip(self.0) {
            *pair = [
                HEX_DIGITS[usize::from(byte >> BITS_PER_HEX_DIGIT)],
                HEX_DIGITS[usize::from(byte & LOW_HEX_DIGIT)],
            ];
        }
        formatter.write_str(std::str::from_utf8(&text).map_err(|_| fmt::Error)?)
    }
}

impl fmt::Debug for Guid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Guid({self})")
    }
}
