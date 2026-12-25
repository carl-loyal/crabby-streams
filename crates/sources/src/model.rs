use std::fmt;
use std::sync::{Arc, Mutex};

use crabby_trash::Protocol;

use crate::http::Route;

const HASH_BYTES: usize = 20;
const HEX_LENGTH: usize = 2 * HASH_BYTES;
const BASE32_LENGTH: usize = 32;
const BASE32_BITS: u32 = 5;
const BITS_PER_BYTE: u32 = 8;
const BITS_PER_HEX_DIGIT: u32 = 4;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
const LOW_HEX_DIGIT: u8 = 0x0f;
const BYTE_MASK: u32 = 0xff;
const HEX_RADIX: u32 = 16;
const MIN_TITLE_KEY_LETTERS: usize = 6;
const KEY_PARAMETER: &str = "apikey";
const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Wanted {
    Movie,
    Episode {
        season: u16,
        episode: u16,
        absolute: Option<u16>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AniList {
    pub id: u32,
    pub episode: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub wanted: Wanted,
    pub imdb: Option<String>,
    pub tvdb: Option<u32>,
    pub title: String,
    pub year: Option<u16>,
}

pub fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        text.push(char::from(
            HEX_DIGITS[usize::from(byte >> BITS_PER_HEX_DIGIT)],
        ));
        text.push(char::from(HEX_DIGITS[usize::from(byte & LOW_HEX_DIGIT)]));
    }
    text
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InfoHash(pub [u8; HASH_BYTES]);

impl InfoHash {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        match text.len() {
            HEX_LENGTH => Self::from_hex(text),
            BASE32_LENGTH => Self::from_base32(text),
            _ => None,
        }
    }

    fn from_hex(text: &str) -> Option<Self> {
        let mut bytes = [0u8; HASH_BYTES];
        for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
            let [high, low] = *pair;
            let high = char::from(high).to_digit(HEX_RADIX)?;
            let low = char::from(low).to_digit(HEX_RADIX)?;
            *byte = u8::try_from((high << BITS_PER_HEX_DIGIT) | low).ok()?;
        }
        Some(Self(bytes))
    }

    fn from_base32(text: &str) -> Option<Self> {
        let mut bytes = [0u8; HASH_BYTES];
        let mut buffer = 0u32;
        let mut bits = 0u32;
        let mut position = 0;
        for letter in text.bytes() {
            let value = BASE32_ALPHABET
                .iter()
                .position(|candidate| *candidate == letter.to_ascii_uppercase())?;
            buffer = (buffer << BASE32_BITS) | u32::try_from(value).ok()?;
            bits += BASE32_BITS;
            if bits >= BITS_PER_BYTE {
                bits -= BITS_PER_BYTE;
                *bytes.get_mut(position)? = u8::try_from((buffer >> bits) & BYTE_MASK).ok()?;
                position += 1;
            }
        }
        (position == HASH_BYTES).then_some(Self(bytes))
    }

    pub fn from_magnet(magnet: &str) -> Option<Self> {
        const MARKER: &str = "urn:btih:";
        let lower = magnet.to_ascii_lowercase();
        let start = lower.find(MARKER)? + MARKER.len();
        let rest = &magnet[start..];
        let end = rest.find('&').unwrap_or(rest.len());
        Self::parse(&rest[..end])
    }

    pub fn hex(&self) -> String {
        hex(&self.0)
    }

    pub fn magnet(&self) -> String {
        format!("magnet:?xt=urn:btih:{}", self.hex())
    }
}

impl fmt::Debug for InfoHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.hex())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Identity {
    Torrent(InfoHash),
    Nzb(String),
}

impl Identity {
    pub fn nzb(link: &str) -> Self {
        Self::Nzb(hex(&btls::sha::sha256(link.as_bytes())))
    }

    pub fn text(&self) -> String {
        match self {
            Self::Torrent(hash) => hash.hex(),
            Self::Nzb(key) => key.clone(),
        }
    }
}

pub fn title_key(title: &str) -> Option<String> {
    let key: String = title
        .chars()
        .filter(|letter| letter.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    (key.chars().count() >= MIN_TITLE_KEY_LETTERS).then_some(key)
}

pub fn without_key(url: &str) -> String {
    let (url, fragment) = match url.split_once('#') {
        Some((url, fragment)) => (url, Some(fragment)),
        None => (url, None),
    };
    let mut kept = match url.split_once('?') {
        Some((base, query)) => {
            let pairs: Vec<&str> = query
                .split('&')
                .filter(|pair| {
                    let name = pair.split('=').next().unwrap_or_default();
                    !pair.is_empty() && !name.eq_ignore_ascii_case(KEY_PARAMETER)
                })
                .collect();
            if pairs.is_empty() {
                base.to_owned()
            } else {
                format!("{base}?{}", pairs.join("&"))
            }
        }
        None => url.to_owned(),
    };
    if let Some(fragment) = fragment {
        kept.push('#');
        kept.push_str(fragment);
    }
    kept
}

#[derive(Clone, PartialEq, Eq)]
pub struct NzbLink {
    pub route: Route,
    pub url: String,
}

impl fmt::Debug for NzbLink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.url.split(['?', '#']).next().unwrap_or_default();
        formatter
            .debug_struct("NzbLink")
            .field("route", &self.route)
            .field("url", &path)
            .finish_non_exhaustive()
    }
}

pub type Sink = Arc<Mutex<Vec<Found>>>;

pub fn deliver(sink: &Sink, items: Vec<Found>) {
    sink.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend(items);
}

pub fn take(sink: &Sink) -> Vec<Found> {
    std::mem::take(
        &mut *sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub title: String,
    pub identity: Identity,
    pub size: u64,
    pub seeders: Option<u32>,
    pub peers: Option<u32>,
    pub age_hours: Option<f64>,
    pub file_index: Option<u32>,
    pub filename: Option<String>,
    pub nzb: Option<NzbLink>,
    pub origins: Vec<&'static str>,
    pub cached: bool,
    pub preparing: bool,
    pub immediate: bool,
    pub format_score: i32,
}

impl Found {
    pub fn protocol(&self) -> Protocol {
        match self.identity {
            Identity::Torrent(_) => Protocol::Torrent,
            Identity::Nzb(_) => Protocol::Usenet,
        }
    }
}
