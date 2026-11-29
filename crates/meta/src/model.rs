use serde::{Deserialize, Serialize};

use crate::anime::AnimeIds;
use crate::key::{ItemKey, Kind};

const DAYS_FROM_CINEMA_TO_HOME: i64 = 90;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Images {
    pub poster: Option<String>,
    pub backdrop: Option<String>,
    pub logo: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub key: ItemKey,
    pub title: String,
    pub sort_name: String,
    pub original_title: String,
    pub overview: String,
    pub date: Option<String>,
    pub images: Images,
    pub genres: Vec<u32>,
    pub rating: Option<f32>,
    pub votes: u32,
    pub popularity: f32,
    pub original_language: String,
    pub anime: bool,
}

impl Summary {
    pub fn set_title(&mut self, title: &str) {
        title.clone_into(&mut self.title);
        self.sort_name = crate::library::sort_name(title);
    }

    pub fn kind(&self) -> Kind {
        self.key.kind().unwrap_or(Kind::Movie)
    }

    pub fn year(&self) -> Option<u16> {
        self.date.as_deref()?.get(..4)?.parse().ok()
    }

    pub fn id(&self) -> u32 {
        match self.key {
            ItemKey::Movie(id) | ItemKey::Show(id) => id,
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Genre {
    pub id: u32,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Actor,
    Director,
    Writer,
    Producer,
    Composer,
    Creator,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Credit {
    pub person: u32,
    pub name: String,
    pub role: Role,
    pub character: String,
    pub profile: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalIds {
    pub imdb: Option<String>,
    pub tvdb: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeasonSummary {
    pub number: u16,
    pub name: String,
    pub overview: String,
    pub poster: Option<String>,
    pub date: Option<String>,
    pub episode_count: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Details {
    pub summary: Summary,
    pub tagline: String,
    pub runtime_minutes: Option<u32>,
    pub genres: Vec<Genre>,
    pub keywords: Vec<u32>,
    pub status: String,
    pub end_date: Option<String>,
    pub official_rating: Option<String>,
    pub studios: Vec<String>,
    pub credits: Vec<Credit>,
    pub external: ExternalIds,
    pub trailers: Vec<String>,
    pub recommendations: Vec<Summary>,
    pub similar: Vec<Summary>,
    pub seasons: Vec<SeasonSummary>,
    pub anime_ids: Option<AnimeIds>,
    pub release: Release,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub home: Option<String>,
    pub cinema: Option<String>,
}

fn on_or_before(date: Option<&String>, limit: &str) -> bool {
    date.is_some_and(|date| date.as_str() <= limit)
}

pub fn long_after_cinema(cinema: Option<&String>, now: i64) -> bool {
    on_or_before(
        cinema,
        &crate::time::days_before(now, DAYS_FROM_CINEMA_TO_HOME),
    )
}

impl Release {
    pub fn movie_released(&self, primary: Option<&String>, now: i64) -> bool {
        match &self.home {
            Some(home) => on_or_before(Some(home), &crate::time::date(now)),
            None => long_after_cinema(self.cinema.as_ref().or(primary), now),
        }
    }
}

impl Details {
    pub fn released(&self, now: i64) -> bool {
        match self.summary.kind() {
            Kind::Show => on_or_before(self.summary.date.as_ref(), &crate::time::date(now)),
            Kind::Movie => self.release.movie_released(self.summary.date.as_ref(), now),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Episode {
    pub show: u32,
    pub season: u16,
    pub number: u16,
    pub name: String,
    pub overview: String,
    pub still: Option<String>,
    pub date: Option<String>,
    pub runtime_minutes: Option<u32>,
    pub rating: Option<f32>,
}

impl Episode {
    pub fn key(&self) -> ItemKey {
        ItemKey::Episode {
            show: self.show,
            season: self.season,
            episode: self.number,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Season {
    pub show: u32,
    pub number: u16,
    pub name: String,
    pub overview: String,
    pub poster: Option<String>,
    pub date: Option<String>,
    pub episodes: Vec<Episode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Person {
    pub id: u32,
    pub name: String,
    pub biography: String,
    pub birthday: Option<String>,
    pub deathday: Option<String>,
    pub birthplace: Option<String>,
    pub profile: Option<String>,
    pub imdb: Option<String>,
    pub known_for: Vec<Summary>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SearchHit {
    Title(Box<Summary>),
    Person {
        id: u32,
        name: String,
        profile: Option<String>,
    },
}
