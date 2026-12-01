mod data;
mod format;
mod profile;
mod rank;

use std::sync::LazyLock;

use crabby_parse::Flavor;

pub use format::{CustomFormat, Release, ReleaseType};
pub use profile::{AnimeAudio, Profile, SizeLimits, profile, profiles};
pub use rank::{
    Candidate, Decision, Pick, Protocol, Rejection, Standing, aggregate_languages, compare,
    evaluate, rank, ranked,
};

static DATA: LazyLock<data::Data> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/trash.json")))
        .expect("the build script writes valid data")
});

pub struct Catalog {
    flavor: Flavor,
    formats: Vec<CustomFormat>,
}

impl Catalog {
    fn new(flavor: Flavor) -> Self {
        Self {
            flavor,
            formats: guide(flavor)
                .formats
                .iter()
                .map(CustomFormat::new)
                .collect(),
        }
    }

    pub fn flavor(&self) -> Flavor {
        self.flavor
    }

    pub fn formats(&self) -> &[CustomFormat] {
        &self.formats
    }

    pub fn get(&self, id: &str) -> Option<&CustomFormat> {
        self.formats.iter().find(|format| format.id() == id)
    }

    pub fn matching(&self, release: &Release) -> Vec<&CustomFormat> {
        let texts = format::Texts::new(release);
        let mut found: Vec<&CustomFormat> = self
            .formats
            .iter()
            .filter(|format| format.matches_in(release, &texts))
            .collect();
        found.sort_by_key(|format| format.name());
        found
    }
}

static MOVIE_CATALOG: LazyLock<Catalog> = LazyLock::new(|| Catalog::new(Flavor::Movie));
static SERIES_CATALOG: LazyLock<Catalog> = LazyLock::new(|| Catalog::new(Flavor::Series));

fn guide(flavor: Flavor) -> &'static data::Guide {
    match flavor {
        Flavor::Movie => &DATA.movie,
        Flavor::Series => &DATA.series,
    }
}

pub fn catalog(flavor: Flavor) -> &'static Catalog {
    match flavor {
        Flavor::Movie => &MOVIE_CATALOG,
        Flavor::Series => &SERIES_CATALOG,
    }
}

pub fn revision() -> &'static str {
    &DATA.revision
}

#[cfg(test)]
mod tests;
