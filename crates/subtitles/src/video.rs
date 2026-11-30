use crate::guess::Release;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Kind {
    #[default]
    Movie,
    Episode,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ids {
    pub imdb: Option<String>,
    pub series_imdb: Option<String>,
    pub tmdb: Option<u64>,
    pub tvdb: Option<u64>,
    pub series_tvdb: Option<u64>,
    pub anidb: Option<u64>,
    pub anilist: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Video {
    pub kind: Kind,
    pub title: String,
    pub series: String,
    pub alternative_titles: Vec<String>,
    pub year: Option<u32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub absolute_episode: Option<u32>,
    pub anidb_episode: Option<u32>,
    pub ids: Ids,
    pub release_name: String,
    pub release: Release,
    pub original_series: bool,
    pub size: Option<u64>,
    pub movie_hash: Option<u64>,
    pub info_hash: Option<String>,
}

impl Video {
    pub fn is_special(&self) -> bool {
        self.kind == Kind::Episode && self.season == Some(0)
    }
}
