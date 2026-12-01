use std::sync::LazyLock;

use crabby_parse::{Definition, Flavor, Quality};

use crate::data::{self, Sizes};
use crate::format::{CustomFormat, Release, Texts};
use crate::{catalog, guide};

const MOVIE_MAXIMUM_LIMIT: f64 = 2000.0;
const MOVIE_PREFERRED_LIMIT: f64 = 1999.0;
const SERIES_MAXIMUM_LIMIT: f64 = 1000.0;
const SERIES_PREFERRED_LIMIT: f64 = 995.0;
const MOVIE_SIZE_KIND: &str = "movie";
const ANIME_SIZE_KIND: &str = "anime";
const GERMAN_SCORE_SET_PREFIX: &str = "german";
const ANIME_SCORE_SET_PART: &str = "anime";
const DUAL_AUDIO: &str = "Anime Dual Audio";
const DUBS_ONLY: &str = "Dubs Only";
const GERMAN_SUBBED: &str = "German Subbed";
const GERMAN_AUDIO_ONLY: &str = "German";
const GERMAN_DUAL_LANGUAGE: &str = "German DL";
const VETO_SCORE: i32 = -10_000;
const DUAL_AUDIO_TIER_ABOVE_SCORE: i32 = 101;
const NO_PENALTY_SCORE: i32 = 0;
const GERMAN_SUBBED_PREFERRED_SCORE: i32 = 12_000;
const GERMAN_AUDIO_ONLY_PENALTY: i32 = -10_000;

struct DefaultSize {
    quality: Quality,
    minimum: f64,
    preferred: Option<f64>,
    maximum: Option<f64>,
}

use Quality as Q;

const MOVIE_DEFAULT_SIZES: [DefaultSize; 30] = [
    DefaultSize {
        quality: Q::Unknown,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Workprint,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Cam,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Telesync,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Telecine,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Regional,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Dvdscr,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Sdtv,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Dvd,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Dvdr,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Webdl480p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Webrip480p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Bluray480p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Bluray576p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Hdtv720p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Webdl720p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Webrip720p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Bluray720p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Hdtv1080p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Webdl1080p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Webrip1080p,
        minimum: 0.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Bluray1080p,
        minimum: 0.0,
        preferred: None,
        maximum: None,
    },
    DefaultSize {
        quality: Q::Remux1080p,
        minimum: 0.0,
        preferred: None,
        maximum: None,
    },
    DefaultSize {
        quality: Q::Hdtv2160p,
        minimum: 0.0,
        preferred: None,
        maximum: None,
    },
    DefaultSize {
        quality: Q::Webdl2160p,
        minimum: 0.0,
        preferred: None,
        maximum: None,
    },
    DefaultSize {
        quality: Q::Webrip2160p,
        minimum: 0.0,
        preferred: None,
        maximum: None,
    },
    DefaultSize {
        quality: Q::Bluray2160p,
        minimum: 0.0,
        preferred: None,
        maximum: None,
    },
    DefaultSize {
        quality: Q::Remux2160p,
        minimum: 0.0,
        preferred: None,
        maximum: None,
    },
    DefaultSize {
        quality: Q::Brdisk,
        minimum: 0.0,
        preferred: None,
        maximum: None,
    },
    DefaultSize {
        quality: Q::RawHd,
        minimum: 0.0,
        preferred: None,
        maximum: None,
    },
];

const SERIES_DEFAULT_SIZES: [DefaultSize; 22] = [
    DefaultSize {
        quality: Q::Unknown,
        minimum: 1.0,
        preferred: Some(95.0),
        maximum: Some(199.9),
    },
    DefaultSize {
        quality: Q::Sdtv,
        minimum: 2.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Webrip480p,
        minimum: 2.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Webdl480p,
        minimum: 2.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Dvd,
        minimum: 2.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Bluray480p,
        minimum: 2.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Bluray576p,
        minimum: 2.0,
        preferred: Some(95.0),
        maximum: Some(100.0),
    },
    DefaultSize {
        quality: Q::Hdtv720p,
        minimum: 3.0,
        preferred: Some(95.0),
        maximum: Some(125.0),
    },
    DefaultSize {
        quality: Q::Hdtv1080p,
        minimum: 4.0,
        preferred: Some(95.0),
        maximum: Some(125.0),
    },
    DefaultSize {
        quality: Q::RawHd,
        minimum: 4.0,
        preferred: Some(95.0),
        maximum: None,
    },
    DefaultSize {
        quality: Q::Webrip720p,
        minimum: 3.0,
        preferred: Some(95.0),
        maximum: Some(130.0),
    },
    DefaultSize {
        quality: Q::Webdl720p,
        minimum: 3.0,
        preferred: Some(95.0),
        maximum: Some(130.0),
    },
    DefaultSize {
        quality: Q::Bluray720p,
        minimum: 4.0,
        preferred: Some(95.0),
        maximum: Some(130.0),
    },
    DefaultSize {
        quality: Q::Webrip1080p,
        minimum: 4.0,
        preferred: Some(95.0),
        maximum: Some(130.0),
    },
    DefaultSize {
        quality: Q::Webdl1080p,
        minimum: 4.0,
        preferred: Some(95.0),
        maximum: Some(130.0),
    },
    DefaultSize {
        quality: Q::Bluray1080p,
        minimum: 4.0,
        preferred: Some(95.0),
        maximum: Some(155.0),
    },
    DefaultSize {
        quality: Q::Remux1080p,
        minimum: 35.0,
        preferred: Some(95.0),
        maximum: None,
    },
    DefaultSize {
        quality: Q::Hdtv2160p,
        minimum: 35.0,
        preferred: Some(95.0),
        maximum: Some(199.9),
    },
    DefaultSize {
        quality: Q::Webrip2160p,
        minimum: 35.0,
        preferred: Some(95.0),
        maximum: None,
    },
    DefaultSize {
        quality: Q::Webdl2160p,
        minimum: 35.0,
        preferred: Some(95.0),
        maximum: None,
    },
    DefaultSize {
        quality: Q::Bluray2160p,
        minimum: 35.0,
        preferred: Some(95.0),
        maximum: None,
    },
    DefaultSize {
        quality: Q::Remux2160p,
        minimum: 35.0,
        preferred: Some(95.0),
        maximum: None,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AnimeAudio {
    Sub,
    Dub,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SizeLimits {
    pub minimum: f64,
    pub preferred: Option<f64>,
    pub maximum: Option<f64>,
}

#[derive(Clone)]
struct Rank {
    quality: &'static str,
    rank: usize,
    allowed: bool,
}

#[derive(Clone)]
pub struct Profile {
    data: &'static data::Profile,
    flavor: Flavor,
    formats: Vec<(&'static CustomFormat, i32)>,
    ranks: Vec<Rank>,
    sizes: Option<&'static Sizes>,
    audio: Option<AnimeAudio>,
}

fn format_ids(flavor: Flavor, profile: &'static data::Profile) -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = Vec::new();
    let mut add = |id: &'static str| {
        if !ids.contains(&id) {
            ids.push(id);
        }
    };
    for id in &profile.formats {
        add(id);
    }
    for group in &guide(flavor).groups {
        if !group.default || !group.profiles.contains(&profile.id) {
            continue;
        }
        for format in &group.formats {
            if format.required || format.default {
                add(&format.id);
            }
        }
    }
    ids
}

fn is_anime(profile: &data::Profile) -> bool {
    profile
        .score_set
        .as_deref()
        .is_some_and(|set| set.contains(ANIME_SCORE_SET_PART))
}

fn default_size(flavor: Flavor, definition: &Definition) -> Option<SizeLimits> {
    let table: &[DefaultSize] = match flavor {
        Flavor::Movie => &MOVIE_DEFAULT_SIZES,
        Flavor::Series => &SERIES_DEFAULT_SIZES,
    };
    table
        .iter()
        .find(|size| size.quality == definition.quality)
        .map(|size| SizeLimits {
            minimum: size.minimum,
            preferred: size.preferred,
            maximum: size.maximum,
        })
}

fn size_table(flavor: Flavor, profile: &data::Profile) -> Option<&'static Sizes> {
    let sizes = &guide(flavor).sizes;
    match &profile.size_table {
        Some(id) => sizes.iter().find(|table| &table.id == id),
        None => {
            let kind = if is_anime(profile) {
                ANIME_SIZE_KIND
            } else {
                MOVIE_SIZE_KIND
            };
            sizes.iter().find(|table| table.kind == kind)
        }
    }
}

impl Profile {
    fn new(flavor: Flavor, profile: &'static data::Profile) -> Self {
        let catalog = catalog(flavor);
        let formats = format_ids(flavor, profile)
            .into_iter()
            .map(|id| {
                let format = catalog
                    .get(id)
                    .expect("the build script checks each format");
                (format, format.score(profile.score_set.as_deref()))
            })
            .collect();
        let count = profile.items.len();
        let ranks = profile
            .items
            .iter()
            .enumerate()
            .flat_map(|(position, item)| {
                let rank = count - 1 - position;
                let names: Vec<&'static str> = if item.qualities.is_empty() {
                    vec![item.name.as_str()]
                } else {
                    item.qualities.iter().map(String::as_str).collect()
                };
                names.into_iter().map(move |quality| Rank {
                    quality,
                    rank,
                    allowed: item.allowed,
                })
            })
            .collect();
        Self {
            data: profile,
            flavor,
            formats,
            ranks,
            sizes: size_table(flavor, profile),
            audio: None,
        }
    }

    pub fn anime(&self) -> bool {
        is_anime(self.data)
    }

    fn german(&self) -> bool {
        self.data
            .score_set
            .as_deref()
            .is_some_and(|set| set.starts_with(GERMAN_SCORE_SET_PREFIX))
    }

    pub fn for_anime_audio(&self, audio: AnimeAudio) -> Self {
        let overrides: &[(&str, i32)] = match (self.anime(), self.german(), audio) {
            (false, _, _) | (true, false, AnimeAudio::Sub) | (true, true, AnimeAudio::Dub) => &[],
            (true, false, AnimeAudio::Dub) => &[
                (DUAL_AUDIO, DUAL_AUDIO_TIER_ABOVE_SCORE),
                (DUBS_ONLY, NO_PENALTY_SCORE),
            ],
            (true, true, AnimeAudio::Sub) => &[
                (GERMAN_SUBBED, GERMAN_SUBBED_PREFERRED_SCORE),
                (GERMAN_AUDIO_ONLY, GERMAN_AUDIO_ONLY_PENALTY),
            ],
        };
        let mut adjusted = self.clone();
        adjusted.audio = self.anime().then_some(audio);
        for (format, score) in &mut adjusted.formats {
            if let Some((_, replacement)) =
                overrides.iter().find(|(name, _)| *name == format.name())
            {
                *score = *replacement;
            }
        }
        adjusted
    }

    pub fn fits_pick(&self, matched: &[(&'static CustomFormat, i32)], dual_audio: bool) -> bool {
        let has = |name: &str| matched.iter().any(|(format, _)| format.name() == name);
        if matched.iter().any(|(_, score)| *score <= VETO_SCORE) {
            return false;
        }
        match (self.german(), self.audio) {
            (_, None) => false,
            (false, Some(AnimeAudio::Sub)) => true,
            (false, Some(AnimeAudio::Dub)) => dual_audio,
            (true, Some(AnimeAudio::Sub)) => has(GERMAN_SUBBED),
            (true, Some(AnimeAudio::Dub)) => has(GERMAN_AUDIO_ONLY) || has(GERMAN_DUAL_LANGUAGE),
        }
    }

    pub fn slug(&self) -> &'static str {
        &self.data.slug
    }

    pub fn name(&self) -> &'static str {
        &self.data.name
    }

    pub fn flavor(&self) -> Flavor {
        self.flavor
    }

    pub fn language(&self) -> Option<&'static str> {
        self.data.language.as_deref()
    }

    pub fn minimum_format_score(&self) -> i32 {
        self.data.min_format_score
    }

    pub fn formats(&self) -> &[(&'static CustomFormat, i32)] {
        &self.formats
    }

    pub fn qualities(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.ranks.iter().map(|rank| rank.quality)
    }

    pub fn rank(&self, definition: &Definition) -> Option<usize> {
        self.ranks
            .iter()
            .find(|rank| rank.quality == definition.name)
            .filter(|rank| rank.allowed)
            .map(|rank| rank.rank)
    }

    pub fn matched(&self, release: &Release) -> Vec<(&'static CustomFormat, i32)> {
        let texts = Texts::new(release);
        self.formats
            .iter()
            .filter(|(format, _)| format.matches_in(release, &texts))
            .copied()
            .collect()
    }

    pub fn score(&self, release: &Release) -> i32 {
        self.matched(release).iter().map(|(_, score)| score).sum()
    }

    pub fn size_limits(&self, definition: &Definition) -> Option<SizeLimits> {
        let (maximum_limit, preferred_limit) = match self.flavor {
            Flavor::Movie => (MOVIE_MAXIMUM_LIMIT, MOVIE_PREFERRED_LIMIT),
            Flavor::Series => (SERIES_MAXIMUM_LIMIT, SERIES_PREFERRED_LIMIT),
        };
        let Some(size) = self.sizes.and_then(|sizes| {
            sizes
                .qualities
                .iter()
                .find(|size| size.quality == definition.name)
        }) else {
            return default_size(self.flavor, definition);
        };
        Some(SizeLimits {
            minimum: size.min,
            preferred: (size.preferred < preferred_limit).then_some(size.preferred),
            maximum: (size.max < maximum_limit).then_some(size.max),
        })
    }
}

fn build(flavor: Flavor) -> Vec<Profile> {
    guide(flavor)
        .profiles
        .iter()
        .map(|profile| Profile::new(flavor, profile))
        .collect()
}

static MOVIE_PROFILES: LazyLock<Vec<Profile>> = LazyLock::new(|| build(Flavor::Movie));
static SERIES_PROFILES: LazyLock<Vec<Profile>> = LazyLock::new(|| build(Flavor::Series));

pub fn profiles(flavor: Flavor) -> &'static [Profile] {
    match flavor {
        Flavor::Movie => &MOVIE_PROFILES,
        Flavor::Series => &SERIES_PROFILES,
    }
}

pub fn profile(flavor: Flavor, slug: &str) -> Option<&'static Profile> {
    profiles(flavor)
        .iter()
        .find(|profile| profile.slug() == slug)
}
