use crate::matches::{Match, Matches};
use crate::video::{Kind, Video};

const PERCENT: u32 = 100;
const EPISODE_HASH_NEEDS: Matches =
    Matches::of(&[Match::Series, Match::Season, Match::Episode, Match::Source]);
const MOVIE_HASH_NEEDS: Matches = Matches::of(&[Match::VideoCodec, Match::Source]);
const ONLY_HASH: Matches = Matches::of(&[Match::Hash]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Score {
    pub total: u32,
    pub without_hash: u32,
}

pub const fn weight(kind: Kind, found: Match) -> u32 {
    match kind {
        Kind::Episode => match found {
            Match::Hash => 359,
            Match::Series => 160,
            Match::Year => 90,
            Match::Season | Match::Episode => 30,
            Match::Source => 25,
            Match::ReleaseGroup => 20,
            Match::AudioCodec
            | Match::Resolution
            | Match::VideoCodec
            | Match::HearingImpaired
            | Match::StreamingService => 1,
            _ => 0,
        },
        Kind::Movie => match found {
            Match::Hash => 179,
            Match::Title => 60,
            Match::Year => 40,
            Match::Source | Match::Edition => 30,
            Match::ReleaseGroup => 15,
            Match::AudioCodec
            | Match::Resolution
            | Match::VideoCodec
            | Match::HearingImpaired
            | Match::StreamingService => 1,
            _ => 0,
        },
    }
}

fn sum(kind: Kind, matches: Matches) -> u32 {
    matches.iter().map(|found| weight(kind, found)).sum()
}

pub fn maximum(kind: Kind) -> u32 {
    sum(
        kind,
        Match::ALL
            .into_iter()
            .collect::<Matches>()
            .without(Match::Hash),
    )
}

pub fn minimum(kind: Kind, percent: u32) -> u32 {
    maximum(kind) * percent / PERCENT
}

fn episode_equivalents(video: &Video, matches: Matches) -> Matches {
    let mut equivalent = Matches::EMPTY;
    let rules: [(Match, &[Match]); 5] = [
        (Match::Title, &[Match::Episode]),
        (Match::SeriesImdbId, &[Match::Series, Match::Year]),
        (
            Match::ImdbId,
            &[Match::Series, Match::Year, Match::Season, Match::Episode],
        ),
        (
            Match::TvdbId,
            &[
                Match::Series,
                Match::Year,
                Match::Season,
                Match::Episode,
                Match::Title,
            ],
        ),
        (Match::SeriesTvdbId, &[Match::Series, Match::Year]),
    ];
    for (found, implied) in rules {
        if matches.contains(found) {
            equivalent = equivalent.union(Matches::of(implied));
        }
    }
    if video.is_special()
        && matches.contains_all(Matches::of(&[Match::Title, Match::Series, Match::Year]))
    {
        equivalent = equivalent.union(Matches::of(&[Match::Season, Match::Episode]));
    }
    equivalent
}

pub fn compute(
    matches: Matches,
    hash_verifiable: bool,
    video: &Video,
    wanted_hearing_impaired: Option<bool>,
    hearing_impaired: bool,
) -> Score {
    let kind = video.kind;
    let mut original = matches;
    let mut matches = matches;
    if hash_verifiable && matches.contains(Match::Hash) {
        let needs = match kind {
            Kind::Episode => EPISODE_HASH_NEEDS,
            Kind::Movie => MOVIE_HASH_NEEDS,
        };
        if kind == Kind::Movie || !video.is_special() {
            if matches.contains_all(needs) {
                matches = matches.intersection(ONLY_HASH);
            } else {
                matches.remove(Match::Hash);
            }
        }
    } else if matches.contains(Match::Hash) {
        matches = matches.intersection(ONLY_HASH);
    }
    let equivalent = match kind {
        Kind::Episode => episode_equivalents(video, matches),
        Kind::Movie if matches.contains(Match::ImdbId) => Matches::of(&[Match::Title, Match::Year]),
        Kind::Movie => Matches::EMPTY,
    };
    matches = matches.union(equivalent);
    if wanted_hearing_impaired == Some(hearing_impaired) {
        matches.insert(Match::HearingImpaired);
        original.insert(Match::HearingImpaired);
    }
    Score {
        total: sum(kind, matches),
        without_hash: sum(kind, original.union(equivalent).without(Match::Hash)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(kind: Kind, season: u32) -> Video {
        Video {
            kind,
            season: Some(season),
            episode: Some(1),
            ..Video::default()
        }
    }

    #[test]
    fn the_maximum_scores_are_the_bazarr_sums_without_the_hash() {
        assert_eq!(maximum(Kind::Episode), 360);
        assert_eq!(maximum(Kind::Movie), 180);
        assert_eq!(
            weight(Kind::Episode, Match::Hash),
            maximum(Kind::Episode) - 1
        );
        assert_eq!(weight(Kind::Movie, Match::Hash), maximum(Kind::Movie) - 1);
    }

    #[test]
    fn the_minimum_is_a_rounded_down_share_of_the_maximum() {
        assert_eq!(minimum(Kind::Episode, 90), 324);
        assert_eq!(minimum(Kind::Movie, 70), 126);
    }

    #[test]
    fn a_verified_episode_hash_counts_alone() {
        let matches = Matches::of(&[
            Match::Hash,
            Match::Series,
            Match::Season,
            Match::Episode,
            Match::Source,
            Match::ReleaseGroup,
        ]);
        let score = compute(matches, true, &video(Kind::Episode, 1), None, false);
        assert_eq!(score.total, 359);
        assert_eq!(score.without_hash, 160 + 30 + 30 + 25 + 20);
    }

    #[test]
    fn an_unverified_hash_is_dropped() {
        let matches = Matches::of(&[Match::Hash, Match::Series, Match::Season]);
        let score = compute(matches, true, &video(Kind::Episode, 1), None, false);
        assert_eq!(score.total, 160 + 30);
    }

    #[test]
    fn a_hash_of_a_provider_without_verification_counts_alone() {
        let matches = Matches::of(&[Match::Hash, Match::Series]);
        let score = compute(matches, false, &video(Kind::Episode, 1), None, false);
        assert_eq!(score.total, 359);
    }

    #[test]
    fn a_special_keeps_its_hash_and_the_other_matches() {
        let matches = Matches::of(&[Match::Hash, Match::Series]);
        let score = compute(matches, true, &video(Kind::Episode, 0), None, false);
        assert_eq!(score.total, 359 + 160);
    }

    #[test]
    fn a_movie_hash_needs_the_video_codec_and_the_source() {
        let movie = video(Kind::Movie, 0);
        let verified = Matches::of(&[Match::Hash, Match::VideoCodec, Match::Source]);
        assert_eq!(compute(verified, true, &movie, None, false).total, 179);
        let unverified = Matches::of(&[Match::Hash, Match::Source]);
        assert_eq!(compute(unverified, true, &movie, None, false).total, 30);
    }

    #[test]
    fn identifier_matches_add_their_equivalents() {
        let episode = video(Kind::Episode, 2);
        let imdb = Matches::of(&[Match::ImdbId]);
        assert_eq!(
            compute(imdb, false, &episode, None, false).total,
            160 + 90 + 30 + 30
        );
        let tvdb = Matches::of(&[Match::TvdbId]);
        assert_eq!(
            compute(tvdb, false, &episode, None, false).total,
            160 + 90 + 30 + 30
        );
        let movie = video(Kind::Movie, 0);
        assert_eq!(compute(imdb, false, &movie, None, false).total, 60 + 40);
    }

    #[test]
    fn a_special_with_title_series_and_year_matches_season_and_episode() {
        let matches = Matches::of(&[Match::Title, Match::Series, Match::Year]);
        let special = compute(matches, false, &video(Kind::Episode, 0), None, false);
        let regular = compute(matches, false, &video(Kind::Episode, 1), None, false);
        assert_eq!(special.total, 160 + 90 + 30 + 30);
        assert_eq!(regular.total, 160 + 90 + 30);
    }

    #[test]
    fn the_wanted_hearing_impaired_state_adds_one() {
        let episode = video(Kind::Episode, 1);
        let matches = Matches::of(&[Match::Series]);
        assert_eq!(
            compute(matches, false, &episode, Some(false), false).total,
            161
        );
        assert_eq!(
            compute(matches, false, &episode, Some(false), true).total,
            160
        );
        assert_eq!(compute(matches, false, &episode, None, false).total, 160);
    }
}
