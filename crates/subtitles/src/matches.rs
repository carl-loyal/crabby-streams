#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Match {
    Hash,
    Series,
    Title,
    Year,
    Season,
    Episode,
    Source,
    ReleaseGroup,
    AudioCodec,
    Resolution,
    VideoCodec,
    HearingImpaired,
    StreamingService,
    Edition,
    ImdbId,
    SeriesImdbId,
    TvdbId,
    SeriesTvdbId,
}

impl Match {
    pub const ALL: [Self; 18] = [
        Self::Hash,
        Self::Series,
        Self::Title,
        Self::Year,
        Self::Season,
        Self::Episode,
        Self::Source,
        Self::ReleaseGroup,
        Self::AudioCodec,
        Self::Resolution,
        Self::VideoCodec,
        Self::HearingImpaired,
        Self::StreamingService,
        Self::Edition,
        Self::ImdbId,
        Self::SeriesImdbId,
        Self::TvdbId,
        Self::SeriesTvdbId,
    ];

    const fn bit(self) -> u32 {
        1 << self as u32
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Matches(u32);

impl Matches {
    pub const EMPTY: Self = Self(0);

    pub const fn of(list: &[Match]) -> Self {
        let mut bits = 0;
        let mut index = 0;
        while index < list.len() {
            bits |= list[index].bit();
            index += 1;
        }
        Self(bits)
    }

    pub const fn contains(self, wanted: Match) -> bool {
        self.0 & wanted.bit() != 0
    }

    pub const fn contains_all(self, wanted: Self) -> bool {
        self.0 & wanted.0 == wanted.0
    }

    pub fn insert(&mut self, added: Match) {
        self.0 |= added.bit();
    }

    pub fn remove(&mut self, removed: Match) {
        self.0 &= !removed.bit();
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    #[must_use]
    pub const fn without(self, removed: Match) -> Self {
        Self(self.0 & !removed.bit())
    }

    pub fn iter(self) -> impl Iterator<Item = Match> {
        Match::ALL
            .into_iter()
            .filter(move |candidate| self.contains(*candidate))
    }
}

impl FromIterator<Match> for Matches {
    fn from_iter<I: IntoIterator<Item = Match>>(iter: I) -> Self {
        let mut matches = Self::EMPTY;
        for found in iter {
            matches.insert(found);
        }
        matches
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_match_has_its_own_bit() {
        let all: Matches = Match::ALL.into_iter().collect();
        assert_eq!(all.iter().count(), Match::ALL.len());
    }

    #[test]
    fn set_operations_keep_the_other_matches() {
        let mut matches = Matches::of(&[Match::Hash, Match::Series]);
        matches.insert(Match::Year);
        matches.remove(Match::Hash);
        assert_eq!(matches, Matches::of(&[Match::Series, Match::Year]));
        assert!(matches.contains_all(Matches::of(&[Match::Year])));
        assert!(!matches.contains_all(Matches::of(&[Match::Year, Match::Hash])));
        assert_eq!(
            matches.intersection(Matches::of(&[Match::Year, Match::Title])),
            Matches::of(&[Match::Year])
        );
    }
}
