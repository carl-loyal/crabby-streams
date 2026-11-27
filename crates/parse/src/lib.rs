mod episode;
mod group;
mod language;
mod movie;
mod pattern;
mod quality;
mod radarr;
mod sonarr;
mod text;

pub use episode::{Date, ParsedEpisode, SeriesTitleInfo, parse_episode_title};
pub use group::parse_release_group;
pub use language::{Language, parse_languages};
pub use movie::{ParsedMovie, parse_movie_title};
pub use quality::{
    Definition, Detection, MOVIE_QUALITIES, Modifier, Quality, QualityModel, Resolution, Revision,
    SERIES_QUALITIES, Source, parse_quality, qualities,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flavor {
    Movie,
    Series,
}

#[cfg(test)]
mod tests;
